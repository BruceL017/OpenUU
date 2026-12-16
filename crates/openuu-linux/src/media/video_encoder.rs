//! Low-latency H.264 / HEVC Annex-B GStreamer video encoder with automatic hardware
//! probing (VA-API -> NVENC -> x264 / OpenH264 software fallback), dynamic resolution/bitrate
//! adaptation, dirty-frame skipping for X11 BGRx buffers, and direct `pipewiresrc` support
//! for Wayland Portal & GNOME Mutter streams.

use std::os::unix::io::RawFd;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;

use crate::models::{
    ClientStreamQualityConfig, StreamNetworkTier, LOCKED_ORIGINAL, VIDEO_CODEC_H264, VIDEO_CODEC_HEVC,
    VIDEO_FLAG_KEYFRAME,
};

pub type EncodedFrameCallback = Arc<
    dyn Fn(
            u8,    // codec
            u8,    // flags
            u32,   // window_id
            u64,   // pts_us
            u16,   // reported_width (2x logical points)
            u16,   // reported_height (2x logical points)
            &[u8], // annex_b_data
        ) + Send
        + Sync,
>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamEncodeParams {
    pub enc_w: u32,
    pub enc_h: u32,
    pub reported_w: u16,
    pub reported_h: u16,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub codec: u8,
}

/// Computes adaptive encoder dimensions, FPS, and bitrate matching OpenUU's wire convention
/// (`reported_w = round(logical_w * 2) & !1`).
#[allow(clippy::too_many_arguments)]
pub fn compute_stream_params(
    logical_w: f32,
    logical_h: f32,
    phys_w: u32,
    phys_h: u32,
    base_fps: u32,
    is_popover: bool,
    dyn_res: bool,
    tier: StreamNetworkTier,
    rtt_ms: u32,
    cong_level: u32,
    q: ClientStreamQualityConfig,
) -> StreamEncodeParams {
    let reported_w = (((logical_w * 2.0).round() as u32).max(2) & !1).min(65534) as u16;
    let reported_h = (((logical_h * 2.0).round() as u32).max(2) & !1).min(65534) as u16;

    let native_w = (if phys_w > 0 { phys_w } else { logical_w.round() as u32 }).max(64) & !1;
    let native_h = (if phys_h > 0 { phys_h } else { logical_h.round() as u32 }).max(64) & !1;

    let mut enc_w = native_w;
    let mut enc_h = native_h;

    let locked = q.mode == LOCKED_ORIGINAL;
    if is_popover {
        if enc_w < 128 || enc_h < 128 {
            let scale = (128.0f32 / enc_w as f32).max(128.0f32 / enc_h as f32);
            enc_w = (((enc_w as f32 * scale).ceil() as u32).max(128)) & !1;
            enc_h = (((enc_h as f32 * scale).ceil() as u32).max(128)) & !1;
        }
    } else if !locked {
        let mut target_max_px: f32 = if dyn_res {
            match tier {
                StreamNetworkTier::Lan => 3200.0,
                StreamNetworkTier::WanDirect => {
                    if rtt_ms >= 140 || cong_level >= 2 {
                        1280.0
                    } else if rtt_ms >= 65 || cong_level == 1 {
                        1600.0
                    } else {
                        2560.0
                    }
                }
                StreamNetworkTier::WanRelay => {
                    if rtt_ms >= 260 || cong_level >= 2 {
                        1280.0
                    } else if rtt_ms >= 160 || cong_level == 1 {
                        1600.0
                    } else {
                        1920.0
                    }
                }
            }
        } else {
            match tier {
                StreamNetworkTier::WanRelay => 2560.0,
                _ => 3840.0,
            }
        };

        target_max_px = match q.mode {
            1 => target_max_px.max(if tier == StreamNetworkTier::Lan { 3200.0 } else { 2560.0 }),
            2 => target_max_px.min(1920.0),
            3 => target_max_px.min(1280.0),
            4 => target_max_px.min(960.0),
            _ => {
                if cong_level >= 2 {
                    target_max_px.min(1280.0)
                } else if cong_level == 1 {
                    target_max_px.min(1600.0)
                } else {
                    target_max_px
                }
            }
        };

        if q.max_long_edge > 0 {
            target_max_px = target_max_px.min(q.max_long_edge.max(640) as f32);
        }

        let max_edge = (native_w.max(native_h)).max(1) as f32;
        if max_edge > target_max_px {
            let scale = target_max_px / max_edge;
            enc_w = (((native_w as f32 * scale).round() as u32).max(64)) & !1;
            enc_h = (((native_h as f32 * scale).round() as u32).max(64)) & !1;
        }
    }

    // Locked streams use only source size and the viewer's preset. Other
    // popovers bypass normal dimension selection, but share the relay ceiling.
    if locked || (is_popover && tier == StreamNetworkTier::WanRelay && q.max_long_edge > 0) {
        let edge = enc_w.max(enc_h);
        let limit = if locked {
            if q.max_long_edge == 0 { 2560 } else { q.max_long_edge.clamp(64, 2560) }
        } else {
            q.max_long_edge.max(640)
        };
        if edge > limit {
            let scale = limit as f32 / edge as f32;
            enc_w = ((enc_w as f32 * scale).round() as u32).max(64) & !1;
            enc_h = ((enc_h as f32 * scale).round() as u32).max(64) & !1;
        }
    }

    let mut fps = match tier {
        StreamNetworkTier::Lan => base_fps.clamp(20, 60),
        StreamNetworkTier::WanDirect => {
            base_fps.clamp(20, if rtt_ms >= 95 || cong_level >= 1 { 30 } else { 45 })
        }
        StreamNetworkTier::WanRelay => {
            let relay_cap = if rtt_ms >= 250 || cong_level >= 2 {
                18
            } else if rtt_ms >= 160 || cong_level >= 1 {
                22
            } else if rtt_ms >= 110 {
                26
            } else {
                30
            };
            base_fps.max(15).min(relay_cap)
        }
    };
    fps = match q.mode {
        1 | LOCKED_ORIGINAL => fps.min(60),
        2 => fps.min(45),
        3 => fps.min(30),
        4 => fps.min(24),
        _ => if cong_level >= 2 { fps.min(24) } else { fps },
    };
    if q.max_fps > 0 {
        fps = fps.min(q.max_fps.max(if locked { 1 } else { 15 }));
    }

    let pixels = (enc_w as u64) * (enc_h as u64);
    let fps_factor = 0.25 + 0.75 * (fps.clamp(20, 60) as f64 / 60.0);
    let mut kbps: u32 = match tier {
        StreamNetworkTier::Lan => (((pixels as f64 * 4.2).clamp(6_000_000.0, 16_000_000.0)
            * fps_factor)
            / 1000.0) as u32,
        StreamNetworkTier::WanDirect => (((pixels as f64 * 2.1).clamp(2_400_000.0, 6_500_000.0)
            * fps_factor)
            / 1000.0) as u32,
        StreamNetworkTier::WanRelay => ((pixels as f64 * 2.1).clamp(1_500_000.0, 9_500_000.0)
            / 1000.0) as u32,
    };
    kbps = match q.mode {
        1 | LOCKED_ORIGINAL => {
            let hi_cap_kbps: u32 = match tier {
                StreamNetworkTier::Lan => 16_000,
                StreamNetworkTier::WanDirect => 10_000,
                StreamNetworkTier::WanRelay => 9_500,
            };
            let bpp = if tier == StreamNetworkTier::Lan { 4.2 } else { 2.3 };
            let hi_target = ((pixels as f64 * bpp * fps_factor) / 1000.0) as u32;
            kbps.max(hi_target).min(hi_cap_kbps)
        }
        2 => kbps.min((((pixels as f64 * 1.85 * fps_factor) / 1000.0) as u32).clamp(1_200, 3_600)),
        3 => kbps.min((((pixels as f64 * 1.25 * fps_factor) / 1000.0) as u32).clamp(750, 1_750)),
        4 => kbps.min((((pixels as f64 * 0.90 * fps_factor) / 1000.0) as u32).clamp(450, 920)),
        _ => {
            if tier == StreamNetworkTier::WanRelay {
                if rtt_ms >= 260 {
                    kbps.min(1_200)
                } else if rtt_ms >= 180 {
                    kbps.min(2_500)
                } else if rtt_ms >= 120 {
                    kbps.min(5_000)
                } else {
                    kbps.min(9_500)
                }
            } else if rtt_ms >= 160 {
                kbps.min(1_800)
            } else {
                kbps
            }
        }
    };
    if cong_level >= 2 {
        kbps = (kbps * 55 / 100).max(700);
    } else if cong_level == 1 {
        kbps = (kbps * 75 / 100).max(900);
    }
    kbps = kbps.max(600);
    if q.max_bitrate_kbps > 0 {
        // Apply the ceiling last so a 500 kbit/s relay tier survives the normal floor.
        let floor = if locked {
            1
        } else if tier == StreamNetworkTier::WanRelay {
            350
        } else {
            600
        };
        kbps = kbps.min(q.max_bitrate_kbps.max(floor));
    }
    if locked && tier != StreamNetworkTier::Lan {
        // Reserve 0.08 bits per pixel per frame. Reduce cadence before size.
        fps = fps.min((kbps as u64 * 12_500 / pixels).max(1) as u32);
    }

    let want_hevc = !q.hevc_unsupported
        && !is_popover
        && (q.prefer_hevc || matches!(q.mode, 3 | 4))
        && has_hevc_encoder();
    let codec = if want_hevc {
        VIDEO_CODEC_HEVC
    } else {
        VIDEO_CODEC_H264
    };

    StreamEncodeParams {
        enc_w,
        enc_h,
        reported_w,
        reported_h,
        fps,
        bitrate_kbps: kbps,
        codec,
    }
}

fn has_hevc_encoder() -> bool {
    let _ = gst::init();
    ["vah265lpenc", "vah265enc", "nvh265enc", "x265enc"]
        .iter()
        .any(|&name| gst::ElementFactory::find(name).is_some())
}

fn build_encoder_stage(codec: u8, bitrate_kbps: u32, _fps: u32) -> Result<(u8, String), String> {
    let _ = gst::init();
    // Use ultra-long GOPs within each GStreamer plugin's valid ParamSpec range so encoders never
    // blow bitrate every 2 seconds on periodic IDRs; keyframes are triggered on demand via UpstreamForceKeyUnit.
    const VA_MAX_GOP: u32 = 1024; // GstVa key-int-max ParamSpec ceiling
    const SW_MAX_GOP: u32 = 36_000;
    let bps = bitrate_kbps * 1000;

    if codec == VIDEO_CODEC_HEVC {
        if gst::ElementFactory::find("vah265lpenc").is_some() {
            return Ok((
                VIDEO_CODEC_HEVC,
                format!(
                    "vah265lpenc name=codec bitrate={bitrate_kbps} key-int-max={VA_MAX_GOP} target-usage=7 ! \
                     h265parse config-interval=-1 ! video/x-h265,stream-format=byte-stream,alignment=au"
                ),
            ));
        }
        if gst::ElementFactory::find("vah265enc").is_some() {
            return Ok((
                VIDEO_CODEC_HEVC,
                format!(
                    "vah265enc name=codec bitrate={bitrate_kbps} key-int-max={VA_MAX_GOP} target-usage=7 ! \
                     h265parse config-interval=-1 ! video/x-h265,stream-format=byte-stream,alignment=au"
                ),
            ));
        }
        if gst::ElementFactory::find("nvh265enc").is_some() {
            return Ok((
                VIDEO_CODEC_HEVC,
                format!(
                    "nvh265enc name=codec bitrate={bitrate_kbps} gop-size=-1 preset=low-latency-hq zerolatency=true ! \
                     h265parse config-interval=-1 ! video/x-h265,stream-format=byte-stream,alignment=au"
                ),
            ));
        }
    }

    // H.264 hardware -> software cascade
    if gst::ElementFactory::find("vah264lpenc").is_some() {
        return Ok((
            VIDEO_CODEC_H264,
            format!(
                "vah264lpenc name=codec bitrate={bitrate_kbps} key-int-max={VA_MAX_GOP} target-usage=7 ! \
                 h264parse config-interval=-1 ! video/x-h264,stream-format=byte-stream,alignment=au"
            ),
        ));
    }
    if gst::ElementFactory::find("vah264enc").is_some() {
        return Ok((
            VIDEO_CODEC_H264,
            format!(
                "vah264enc name=codec bitrate={bitrate_kbps} key-int-max={VA_MAX_GOP} target-usage=7 ! \
                 h264parse config-interval=-1 ! video/x-h264,stream-format=byte-stream,alignment=au"
            ),
        ));
    }
    if gst::ElementFactory::find("nvh264enc").is_some() {
        return Ok((
            VIDEO_CODEC_H264,
            format!(
                "nvh264enc name=codec bitrate={bitrate_kbps} gop-size=-1 preset=low-latency-hq zerolatency=true ! \
                 h264parse config-interval=-1 ! video/x-h264,stream-format=byte-stream,alignment=au"
            ),
        ));
    }
    if gst::ElementFactory::find("openh264enc").is_some() {
        return Ok((
            VIDEO_CODEC_H264,
            format!(
                "openh264enc name=codec bitrate={bps} gop-size={SW_MAX_GOP} complexity=low rate-control=bitrate usage-type=screen ! \
                 video/x-h264,profile=constrained-baseline ! \
                 h264parse config-interval=-1 ! video/x-h264,stream-format=byte-stream,alignment=au"
            ),
        ));
    }
    if gst::ElementFactory::find("x264enc").is_some() {
        return Ok((
            VIDEO_CODEC_H264,
            format!(
                "x264enc name=codec bitrate={bitrate_kbps} key-int-max={SW_MAX_GOP} tune=zerolatency speed-preset=ultrafast bframes=0 threads=4 ! \
                 video/x-h264,profile=constrained-baseline ! \
                 h264parse config-interval=-1 ! video/x-h264,stream-format=byte-stream,alignment=au"
            ),
        ));
    }

    Err("No H.264/HEVC GStreamer encoder plugin found (install gstreamer1.0-plugins-bad / ugly)".to_string())
}

/// Checks Annex-B byte-stream NALU headers to detect IDR/CRA keyframes reliably across
/// hardware & software encoders (in addition to `BufferFlags::DELTA_UNIT`).
pub fn is_annexb_keyframe(codec: u8, data: &[u8]) -> bool {
    let mut i = 0usize;
    while i + 4 < data.len() {
        let sc_len = if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            3
        } else if i + 5 < data.len()
            && data[i] == 0
            && data[i + 1] == 0
            && data[i + 2] == 0
            && data[i + 3] == 1
        {
            4
        } else {
            i += 1;
            continue;
        };
        let hdr = data[i + sc_len];
        if codec == VIDEO_CODEC_HEVC {
            let nal_type = (hdr >> 1) & 0x3F;
            // IDR_W_RADL(19), IDR_N_LP(20), CRA_NUT(21)
            if (19..=21).contains(&nal_type) {
                return true;
            }
        } else {
            let nal_type = hdr & 0x1F;
            // H.264 IDR slice = 5
            if nal_type == 5 {
                return true;
            }
        }
        i += sc_len + 1;
    }
    false
}

fn now_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

const MAX_IDLE_REFINE_PASSES: u8 = 6;
const IDLE_REFINE_START: Duration = Duration::from_millis(180);
const IDLE_REFINE_DONE_BYTES: usize = 512;

/// Pure decision helper for X11 post-motion multi-pass residual refinement.
fn should_run_idle_refine(
    refine_remaining: &mut u8,
    last_encoded_bytes: usize,
    since_motion: Duration,
    since_push: Duration,
    fps: u32,
) -> bool {
    if *refine_remaining == 0 {
        return false;
    }
    if last_encoded_bytes < IDLE_REFINE_DONE_BYTES {
        *refine_remaining = 0;
        return false;
    }
    let min_step = Duration::from_millis((1000 / fps.max(1)).max(40) as u64);
    if since_motion < IDLE_REFINE_START || since_push < min_step {
        return false;
    }
    *refine_remaining -= 1;
    true
}

/// Raw BGRx frame encoder used by X11 full-screen and `XComposite` single-window capture.
pub struct BgraVideoEncoder {
    pipeline: gst::Pipeline,
    appsrc: gst_app::AppSrc,
    params: StreamEncodeParams,
    actual_codec: u8,
    start_instant: Instant,
    last_hash: u64,
    frames_pushed: u64,
    last_motion_at: Instant,
    last_push_at: Instant,
    refine_remaining: u8,
    last_encoded_bytes: Arc<AtomicUsize>,
}

impl BgraVideoEncoder {
    pub fn new(
        window_id: u32,
        src_w: u32,
        src_h: u32,
        params: StreamEncodeParams,
        on_encoded: EncodedFrameCallback,
    ) -> Result<Self, String> {
        let _ = gst::init();
        let (actual_codec, enc_stage) =
            build_encoder_stage(params.codec, params.bitrate_kbps, params.fps)?;

        let scale_stage = if src_w != params.enc_w || src_h != params.enc_h {
            format!(
                "videoscale ! video/x-raw,width={},height={} ! ",
                params.enc_w, params.enc_h
            )
        } else {
            String::new()
        };

        let desc = format!(
            "appsrc name=src is-live=true format=time do-timestamp=true \
             caps=\"video/x-raw,format=BGRx,width={src_w},height={src_h},framerate={}/1\" ! \
             {scale_stage}videoconvert ! video/x-raw,format=I420 ! \
             {enc_stage} ! appsink name=sink sync=false max-buffers=4 drop=true emit-signals=true",
            params.fps
        );

        let elem = gst::parse::launch(&desc).map_err(|e| format!("encoder launch failed: {e}"))?;
        let pipeline = elem
            .dynamic_cast::<gst::Pipeline>()
            .map_err(|_| "encoder pipeline cast failed".to_string())?;
        let appsrc = pipeline
            .by_name("src")
            .and_then(|e| e.dynamic_cast::<gst_app::AppSrc>().ok())
            .ok_or_else(|| "missing encoder appsrc".to_string())?;
        let appsink = pipeline
            .by_name("sink")
            .and_then(|e| e.dynamic_cast::<gst_app::AppSink>().ok())
            .ok_or_else(|| "missing encoder appsink".to_string())?;

        let rep_w = params.reported_w;
        let rep_h = params.reported_h;
        let last_encoded_bytes = Arc::new(AtomicUsize::new(usize::MAX));
        let encoded_bytes_cb = last_encoded_bytes.clone();

        appsink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let buffer = sample.buffer().ok_or(gst::FlowError::Error)?;
                    let is_delta = buffer.flags().contains(gst::BufferFlags::DELTA_UNIT);
                    let map = buffer.map_readable().map_err(|_| gst::FlowError::Error)?;
                    let data = map.as_slice();
                    if !data.is_empty() {
                        let kf = !is_delta || is_annexb_keyframe(actual_codec, data);
                        encoded_bytes_cb.store(
                            if kf { usize::MAX } else { data.len() },
                            Ordering::Relaxed,
                        );
                        let flags = if kf { VIDEO_FLAG_KEYFRAME } else { 0 };
                        on_encoded(actual_codec, flags, window_id, now_us(), rep_w, rep_h, data);
                    }
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );

        pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| format!("failed to start encoder pipeline: {e}"))?;

        let now = Instant::now();
        Ok(Self {
            pipeline,
            appsrc,
            params,
            actual_codec,
            start_instant: now,
            last_hash: 0,
            frames_pushed: 0,
            last_motion_at: now,
            last_push_at: now,
            refine_remaining: MAX_IDLE_REFINE_PASSES,
            last_encoded_bytes,
        })
    }

    pub fn params(&self) -> StreamEncodeParams {
        self.params
    }

    /// Keep the encoder and its references when only its live bitrate changed.
    pub fn apply_params(&mut self, next: StreamEncodeParams) -> bool {
        if self.params == next {
            return true;
        }
        if (StreamEncodeParams {
            bitrate_kbps: next.bitrate_kbps,
            ..self.params
        }) != next
            || !set_live_bitrate(&self.pipeline, next.bitrate_kbps)
        {
            return false;
        }
        self.params = next;
        true
    }

    pub fn actual_codec(&self) -> u8 {
        self.actual_codec
    }

    pub fn request_keyframe(&self) {
        let ev = gstreamer_video::UpstreamForceKeyUnitEvent::builder()
            .all_headers(true)
            .build();
        // Upstream requests must travel from the sink through the encoder.
        let _ = self.pipeline.send_event(ev);
    }

    /// Pushes a BGRx frame (`src_w * src_h * 4` bytes). Automatically skips identical idle frames
    /// after running up to 6 post-motion residual refinement passes (starting 180 ms after motion stops
    /// and terminating early once an encoded residual delta is < 512 B).
    pub fn push_bgrx_frame(&mut self, bgrx: &[u8], force_push: bool) -> Result<bool, String> {
        let now = Instant::now();
        let hash = fast_sample_hash(bgrx);
        if !force_push && self.frames_pushed > 3 && hash == self.last_hash {
            let last_bytes = self.last_encoded_bytes.load(Ordering::Relaxed);
            if !should_run_idle_refine(
                &mut self.refine_remaining,
                last_bytes,
                now.saturating_duration_since(self.last_motion_at),
                now.saturating_duration_since(self.last_push_at),
                self.params.fps,
            ) {
                return Ok(false);
            }
        } else {
            self.last_hash = hash;
            self.last_motion_at = now;
            self.refine_remaining = MAX_IDLE_REFINE_PASSES;
            self.last_encoded_bytes.store(usize::MAX, Ordering::Relaxed);
        }

        if force_push {
            self.request_keyframe();
        }

        let mut buf = gst::Buffer::with_size(bgrx.len()).map_err(|e| e.to_string())?;
        {
            let buf_ref = buf.get_mut().ok_or_else(|| "buffer mut failed".to_string())?;
            let pts_ns = self.start_instant.elapsed().as_nanos() as u64;
            buf_ref.set_pts(gst::ClockTime::from_nseconds(pts_ns));
            let mut map = buf_ref.map_writable().map_err(|e| e.to_string())?;
            map.as_mut_slice().copy_from_slice(bgrx);
        }

        self.appsrc
            .push_buffer(buf)
            .map_err(|e| format!("appsrc push failed: {e}"))?;
        self.last_push_at = now;
        self.frames_pushed += 1;
        Ok(true)
    }
}

impl Drop for BgraVideoEncoder {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

fn set_live_bitrate(pipeline: &gst::Pipeline, kbps: u32) -> bool {
    let Some(enc) = pipeline.by_name("codec") else {
        return false;
    };
    let Some(prop) = enc.find_property("bitrate") else {
        return false;
    };
    if !prop.flags().contains(gst::PARAM_FLAG_MUTABLE_PLAYING)
        || prop.value_type() != u32::static_type()
    {
        return false;
    }
    // OpenH264 expects bits per second. x264, VA and NVENC use kbit/s.
    let bps = enc.factory().is_some_and(|f| f.name() == "openh264enc");
    enc.set_property("bitrate", if bps { kbps * 1000 } else { kbps });
    true
}

/// Retain the PipeWire source, portal fd and logical coordinates across link changes.
/// Only the worker updates this state. The appsink callback never takes this mutex.
pub(crate) fn apply_pipewire_params(
    pipeline: &gst::Pipeline,
    previous: &Mutex<StreamEncodeParams>,
    params: StreamEncodeParams,
) {
    let mut old = previous.lock().expect("PipeWire encoder parameters");
    if *old == params {
        return;
    }
    if old.bitrate_kbps != params.bitrate_kbps && !set_live_bitrate(pipeline, params.bitrate_kbps) {
        tracing::warn!("PipeWire encoder does not support live bitrate changes");
    }
    if old.fps != params.fps {
        if let Some(rate) = pipeline.by_name("pace") {
            rate.set_property("max-rate", params.fps as i32);
        }
    }
    if (old.enc_w, old.enc_h) != (params.enc_w, params.enc_h) {
        if let Some(filter) = pipeline.by_name("scaled") {
            let caps = gst::Caps::builder("video/x-raw")
                .field("format", "I420")
                .field("width", params.enc_w as i32)
                .field("height", params.enc_h as i32)
                .build();
            filter.set_property("caps", caps);
        }
    }
    *old = params;
}

/// Direct PipeWire stream encoder used for Wayland `xdg-desktop-portal` and Ubuntu 26.04
/// GNOME Mutter `RecordWindow` streams.
pub struct PipeWireVideoEncoder {
    pipeline: gst::Pipeline,
    params: Mutex<StreamEncodeParams>,
    stopped: Arc<AtomicBool>,
}

impl PipeWireVideoEncoder {
    pub fn new(
        window_id: u32,
        pipewire_node_id: u32,
        pipewire_fd: Option<RawFd>,
        params: StreamEncodeParams,
        on_encoded: EncodedFrameCallback,
    ) -> Result<Self, String> {
        let _ = gst::init();
        let (actual_codec, enc_stage) =
            build_encoder_stage(params.codec, params.bitrate_kbps, params.fps)?;

        let fd_prop = match pipewire_fd {
            Some(fd) if fd >= 0 => format!("fd={fd} "),
            _ => String::new(),
        };

        let desc = format!(
            "pipewiresrc name=pwsrc {fd_prop}path={pipewire_node_id} do-timestamp=true keepalive-time=1000 ! \
             videorate name=pace drop-only=true max-rate={} ! \
             videoscale ! videoconvert ! \
             capsfilter name=scaled caps=\"video/x-raw,format=I420,width={},height={}\" ! \
             {enc_stage} ! appsink name=sink sync=false max-buffers=4 drop=true emit-signals=true",
            params.fps, params.enc_w, params.enc_h
        );

        let elem =
            gst::parse::launch(&desc).map_err(|e| format!("pipewiresrc launch failed: {e}"))?;
        let pipeline = elem
            .dynamic_cast::<gst::Pipeline>()
            .map_err(|_| "pipewire pipeline cast failed".to_string())?;
        let appsink = pipeline
            .by_name("sink")
            .and_then(|e| e.dynamic_cast::<gst_app::AppSink>().ok())
            .ok_or_else(|| "missing appsink".to_string())?;

        let stopped = Arc::new(AtomicBool::new(false));
        let stop_cb = stopped.clone();
        let rep_w = params.reported_w;
        let rep_h = params.reported_h;

        appsink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    if stop_cb.load(Ordering::Relaxed) {
                        return Err(gst::FlowError::Eos);
                    }
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let buffer = sample.buffer().ok_or(gst::FlowError::Error)?;
                    let is_delta = buffer.flags().contains(gst::BufferFlags::DELTA_UNIT);
                    let map = buffer.map_readable().map_err(|_| gst::FlowError::Error)?;
                    let data = map.as_slice();
                    if !data.is_empty() {
                        let kf = !is_delta || is_annexb_keyframe(actual_codec, data);
                        let flags = if kf { VIDEO_FLAG_KEYFRAME } else { 0 };
                        on_encoded(actual_codec, flags, window_id, now_us(), rep_w, rep_h, data);
                    }
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );

        pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| format!("failed to start PipeWire encoder pipeline: {e}"))?;

        Ok(Self {
            pipeline,
            stopped,
            params: Mutex::new(params),
        })
    }

    pub fn apply_params(&self, next: StreamEncodeParams) {
        apply_pipewire_params(&self.pipeline, &self.params, next);
    }

    pub fn request_keyframe(&self) {
        let ev = gstreamer_video::UpstreamForceKeyUnitEvent::builder()
            .all_headers(true)
            .build();
        let _ = self.pipeline.send_event(ev);
    }
}

impl Drop for PipeWireVideoEncoder {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// Fast strided FNV-1a sample hash across the frame buffer (~2048 samples) to detect unchanged
/// windows in < 20 microseconds without hashing every single pixel on 4K frames.
fn fast_sample_hash(buf: &[u8]) -> u64 {
    if buf.is_empty() {
        return 0;
    }
    let mut h: u64 = 0xcbf29ce484222325;
    let step = (buf.len() / 2048).max(4) & !3;
    let mut idx = 0usize;
    while idx + 3 < buf.len() {
        // Ignore byte 3 (X/Alpha padding byte in BGRx)
        h ^= buf[idx] as u64;
        h = h.wrapping_mul(0x100000001b3);
        h ^= buf[idx + 1] as u64;
        h = h.wrapping_mul(0x100000001b3);
        h ^= buf[idx + 2] as u64;
        h = h.wrapping_mul(0x100000001b3);
        idx += step;
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locked_original_keeps_dimensions_as_budget_and_path_change() {
        use crate::models::RelayBudget;
        let q = ClientStreamQualityConfig::preset(LOCKED_ORIGINAL);
        assert_eq!((q.max_long_edge, q.max_fps, q.max_bitrate_kbps), (2560, 60, 8500));
        let budget = RelayBudget { max_long_edge: 480, max_fps: 6, max_bitrate_kbps: 100 };
        let constrained = budget.limit(q);
        for tier in [StreamNetworkTier::WanRelay, StreamNetworkTier::WanDirect] {
            for dynamic in [false, true] {
                let stream = |w, h, cfg| {
                    compute_stream_params(1920., 1080., w, h, 60, false, dynamic, tier, 410, 3, cfg)
                };
                let slow = stream(3840, 2160, constrained);
                let fast = stream(3840, 2160, q);
                assert_eq!((slow.enc_w, slow.enc_h), (2560, 1440));
                assert_eq!((fast.enc_w, fast.enc_h), (slow.enc_w, slow.enc_h));
                assert_eq!((slow.fps, slow.bitrate_kbps), (1, 100));
                assert!(fast.fps > slow.fps && fast.bitrate_kbps <= 8500);
                let small = stream(800, 600, constrained);
                assert_eq!((small.enc_w, small.enc_h), (800, 600));
                let limited = stream(1920, 1080, ClientStreamQualityConfig {
                    max_long_edge: 1280, max_fps: 3, ..q
                });
                assert_eq!((limited.enc_w, limited.enc_h, limited.fps), (1280, 720, 3));
            }
        }
        let lan = compute_stream_params(1920., 1080., 3840, 2160, 60, false, true,
            StreamNetworkTier::Lan, 0, 0, q);
        assert_eq!((lan.enc_w, lan.enc_h, lan.fps), (2560, 1440, 60));
        assert_eq!(budget.limit(ClientStreamQualityConfig::preset(1)).max_long_edge, 480);

        // Multi-pass idle residual refinement helper
        let mut rem = MAX_IDLE_REFINE_PASSES;
        assert!(!should_run_idle_refine(
            &mut rem,
            4096,
            Duration::from_millis(120),
            Duration::from_millis(50),
            60
        ));
        assert_eq!(rem, 6);
        assert!(should_run_idle_refine(
            &mut rem,
            4096,
            Duration::from_millis(200),
            Duration::from_millis(45),
            60
        ));
        assert_eq!(rem, 5);
        // Converged delta (< 512 B) zeroes remaining passes immediately
        assert!(!should_run_idle_refine(
            &mut rem,
            240,
            Duration::from_millis(260),
            Duration::from_millis(45),
            60
        ));
        assert_eq!(rem, 0);
    }

    #[test]
    #[ignore = "requires GStreamer videotestsrc and H.264 plugins"]
    fn live_pipeline_adapts_without_reopening_the_source() {
        gst::init().unwrap();
        let initial = StreamEncodeParams {
            enc_w: 640,
            enc_h: 360,
            reported_w: 1280,
            reported_h: 720,
            fps: 30,
            bitrate_kbps: 1200,
            codec: VIDEO_CODEC_H264,
        };
        let (_, stage) =
            build_encoder_stage(initial.codec, initial.bitrate_kbps, initial.fps).unwrap();
        // A live video source exercises the same negotiation as PipeWire without a desktop.
        let desc = format!(
            "videotestsrc is-live=true ! video/x-raw,width=640,height=360,framerate=30/1 ! \
             videorate name=pace drop-only=true max-rate=30 ! videoscale ! videoconvert ! \
             capsfilter name=scaled caps=\"video/x-raw,format=I420,width=640,height=360\" ! \
             {stage} ! appsink name=sink sync=false max-buffers=2 drop=true"
        );
        let pipe = gst::parse::launch(&desc)
            .unwrap()
            .dynamic_cast::<gst::Pipeline>()
            .unwrap();
        let sink = pipe
            .by_name("sink")
            .unwrap()
            .dynamic_cast::<gst_app::AppSink>()
            .unwrap();
        let params = Mutex::new(initial);
        pipe.set_state(gst::State::Playing).unwrap();
        let sample_width = || {
            let sample = sink
                .try_pull_sample(gst::ClockTime::from_seconds(2))
                .expect("encoded frame");
            sample
                .caps()
                .unwrap()
                .structure(0)
                .unwrap()
                .get::<i32>("width")
                .unwrap()
        };
        assert_eq!(sample_width(), 640);
        let low = StreamEncodeParams {
            enc_w: 320,
            enc_h: 180,
            fps: 15,
            bitrate_kbps: 500,
            ..initial
        };
        let locked = compute_stream_params(
            640., 360., 640, 360, 30, false, true, StreamNetworkTier::WanRelay, 410, 0,
            crate::models::RelayBudget {
                max_long_edge: 480,
                max_fps: 6,
                max_bitrate_kbps: 100,
            }.limit(ClientStreamQualityConfig::preset(LOCKED_ORIGINAL)),
        );
        assert_eq!((locked.enc_w, locked.enc_h, locked.fps), (640, 360, 5));
        for next in [low, locked, initial] {
            apply_pipewire_params(&pipe, &params, next);
            assert!((0..12).any(|_| sample_width() == next.enc_w as i32));
            let enc = pipe.by_name("codec").unwrap();
            let scale = if enc.factory().unwrap().name() == "openh264enc" {
                1000
            } else {
                1
            };
            assert_eq!(enc.property::<u32>("bitrate"), next.bitrate_kbps * scale);
            assert_eq!(
                pipe.by_name("pace").unwrap().property::<i32>("max-rate"),
                next.fps as i32
            );
        }
        pipe.set_state(gst::State::Null).unwrap();
    }
}
