//! Ubuntu 26.04 GNOME Wayland Single-App Window backend.
//! Communicates with the companion `openuu-bridge@openuu.org` GNOME Shell Extension over
//! Session D-Bus (`org.openuu.GnomeBridge`) for silent window enumeration, popup topology,
//! remote window resize, focus, and window-relative input coordinate translation, paired
//! with Mutter `ScreenCast` / PipeWire per-window streaming (with live Portal `videocrop`
//! fallback when direct Mutter ScreenCast D-Bus is restricted).

use std::collections::HashMap;
use std::os::unix::io::RawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use serde::Deserialize;
use zbus::blocking::Connection as BlockingDbusConn;
use zbus::zvariant::{OwnedObjectPath, Value};

use crate::host::platform::{
    HostWindowSnapshot, GNOME_BRIDGE_DBUS_IFACE, GNOME_BRIDGE_DBUS_NAME, GNOME_BRIDGE_DBUS_PATH,
};
use crate::media::video_encoder::{
    apply_pipewire_params, is_annexb_keyframe, EncodedFrameCallback, PipeWireVideoEncoder,
    StreamEncodeParams,
};
use crate::models::{VIDEO_CODEC_H264, VIDEO_FLAG_KEYFRAME};

#[derive(Debug, Clone, Deserialize)]
struct GnomeBridgeWindowJson {
    window_id: u32,
    #[serde(default)]
    mutter_id: u64,
    #[serde(default)]
    parent_window_id: u32,
    #[serde(default)]
    kind: i32,
    #[serde(default)]
    pid: u32,
    #[serde(default)]
    wm_class: String,
    #[serde(default)]
    gtk_app_id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    x: i32,
    #[serde(default)]
    y: i32,
    #[serde(default)]
    width: i32,
    #[serde(default)]
    height: i32,
    #[serde(default)]
    ext_left: i32,
    #[serde(default)]
    ext_right: i32,
    #[serde(default)]
    ext_top: i32,
    #[serde(default)]
    ext_bottom: i32,
    #[serde(default)]
    is_minimized: bool,
    #[serde(default)]
    is_fullscreen: bool,
    #[serde(default)]
    is_maximized: bool,
    #[serde(default)]
    z_order: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GnomeMonitorGeom {
    #[serde(default)]
    pub x: i32,
    #[serde(default)]
    pub y: i32,
    #[serde(default = "default_w")]
    pub width: u32,
    #[serde(default = "default_h")]
    pub height: u32,
    #[serde(default = "default_w")]
    pub stage_width: u32,
    #[serde(default = "default_h")]
    pub stage_height: u32,
}

fn default_w() -> u32 {
    1920
}
fn default_h() -> u32 {
    1080
}

pub struct WaylandGnomeBridge {
    conn: BlockingDbusConn,
}

impl WaylandGnomeBridge {
    pub fn connect() -> Result<Self, String> {
        let conn = BlockingDbusConn::session().map_err(|e| format!("D-Bus session error: {e}"))?;
        let reply: String = conn
            .call_method(
                Some(GNOME_BRIDGE_DBUS_NAME),
                GNOME_BRIDGE_DBUS_PATH,
                Some(GNOME_BRIDGE_DBUS_IFACE),
                "Ping",
                &(),
            )
            .map_err(|e| format!("GnomeBridge Ping failed: {e}"))?
            .body()
            .deserialize()
            .map_err(|e| e.to_string())?;
        if reply != "ok" {
            return Err("unexpected GnomeBridge Ping response".to_string());
        }
        Ok(Self { conn })
    }

    pub fn monitor_geometry(&self) -> GnomeMonitorGeom {
        self.conn
            .call_method(
                Some(GNOME_BRIDGE_DBUS_NAME),
                GNOME_BRIDGE_DBUS_PATH,
                Some(GNOME_BRIDGE_DBUS_IFACE),
                "GetMonitorGeometry",
                &(),
            )
            .ok()
            .and_then(|m| m.body().deserialize::<String>().ok())
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or(GnomeMonitorGeom {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                stage_width: 1920,
                stage_height: 1080,
            })
    }

    pub fn list_windows(&self) -> Result<(Vec<HostWindowSnapshot>, HashMap<u32, u64>), String> {
        let json: String = self
            .conn
            .call_method(
                Some(GNOME_BRIDGE_DBUS_NAME),
                GNOME_BRIDGE_DBUS_PATH,
                Some(GNOME_BRIDGE_DBUS_IFACE),
                "ListWindows",
                &(),
            )
            .map_err(|e| format!("GnomeBridge.ListWindows failed: {e}"))?
            .body()
            .deserialize()
            .map_err(|e| e.to_string())?;

        let parsed: Vec<GnomeBridgeWindowJson> =
            serde_json::from_str(&json).map_err(|e| e.to_string())?;

        let mut mutter_ids = HashMap::new();
        let mut out = Vec::with_capacity(parsed.len());
        for w in parsed {
            if w.width < 24 || w.height < 20 {
                continue;
            }
            let mid = if w.mutter_id > 0 {
                w.mutter_id
            } else {
                w.window_id as u64
            };
            mutter_ids.insert(w.window_id, mid);
            out.push(HostWindowSnapshot {
                window_id: w.window_id,
                parent_window_id: w.parent_window_id,
                kind: w.kind,
                pid: w.pid,
                wm_class: w.wm_class,
                gtk_app_id: w.gtk_app_id,
                title: w.title,
                x: w.x,
                y: w.y,
                width: w.width as u32,
                height: w.height as u32,
                frame_extents: (w.ext_left, w.ext_right, w.ext_top, w.ext_bottom),
                is_minimized: w.is_minimized,
                is_fullscreen: w.is_fullscreen,
                is_maximized: w.is_maximized,
                z_order: w.z_order,
            });
        }
        Ok((out, mutter_ids))
    }

    pub fn focus_window(&self, window_id: u32) {
        let _ = self.conn.call_method(
            Some(GNOME_BRIDGE_DBUS_NAME),
            GNOME_BRIDGE_DBUS_PATH,
            Some(GNOME_BRIDGE_DBUS_IFACE),
            "FocusWindow",
            &(window_id,),
        );
    }

    pub fn resize_window(&self, window_id: u32, width: u32, height: u32) {
        let _ = self.conn.call_method(
            Some(GNOME_BRIDGE_DBUS_NAME),
            GNOME_BRIDGE_DBUS_PATH,
            Some(GNOME_BRIDGE_DBUS_IFACE),
            "ResizeWindow",
            &(window_id, width as i32, height as i32),
        );
    }

    pub fn move_resize_window(&self, window_id: u32, x: i32, y: i32, width: u32, height: u32) {
        let _ = self.conn.call_method(
            Some(GNOME_BRIDGE_DBUS_NAME),
            GNOME_BRIDGE_DBUS_PATH,
            Some(GNOME_BRIDGE_DBUS_IFACE),
            "MoveResizeWindow",
            &(window_id, x, y, width as i32, height as i32),
        );
    }

    pub fn close_window(&self, window_id: u32) {
        let _ = self.conn.call_method(
            Some(GNOME_BRIDGE_DBUS_NAME),
            GNOME_BRIDGE_DBUS_PATH,
            Some(GNOME_BRIDGE_DBUS_IFACE),
            "CloseWindow",
            &(window_id,),
        );
    }

    /// Attempts to start a dedicated Mutter `RecordWindow` PipeWire stream for `mutter_window_id`.
    pub fn try_start_mutter_window_stream(
        &self,
        window_id: u32,
        mutter_window_id: u64,
        params: StreamEncodeParams,
        on_encoded: EncodedFrameCallback,
    ) -> Result<GnomeWindowStreamHandle, String> {
        let mut create_opts: HashMap<&str, Value<'_>> = HashMap::new();
        create_opts.insert("remote-desktop-session-id", Value::from(""));

        let session_path: OwnedObjectPath = self
            .conn
            .call_method(
                Some("org.gnome.Mutter.ScreenCast"),
                "/org/gnome/Mutter/ScreenCast",
                Some("org.gnome.Mutter.ScreenCast"),
                "CreateSession",
                &(HashMap::<&str, Value<'_>>::new(),),
            )
            .map_err(|e| format!("Mutter CreateSession denied/failed: {e}"))?
            .body()
            .deserialize()
            .map_err(|e| e.to_string())?;
        let session_path_owned = session_path.to_string();

        let mut rec_opts: HashMap<&str, Value<'_>> = HashMap::new();
        rec_opts.insert("window-id", Value::U64(mutter_window_id));
        rec_opts.insert("cursor-mode", Value::U32(1));

        let stream_path: OwnedObjectPath = self
            .conn
            .call_method(
                Some("org.gnome.Mutter.ScreenCast"),
                session_path_owned.as_str(),
                Some("org.gnome.Mutter.ScreenCast.Session"),
                "RecordWindow",
                &(rec_opts,),
            )
            .map_err(|e| format!("Mutter RecordWindow failed: {e}"))?
            .body()
            .deserialize()
            .map_err(|e| e.to_string())?;
        let stream_path_owned = stream_path.to_string();

        // Listen for `PipeWireStreamAdded(u)` signal while calling `Session.Start()`
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface("org.gnome.Mutter.ScreenCast.Stream")
            .map_err(|e| e.to_string())?
            .path(stream_path_owned.as_str())
            .map_err(|e| e.to_string())?
            .member("PipeWireStreamAdded")
            .map_err(|e| e.to_string())?
            .build();
        let mut iter =
            zbus::blocking::MessageIterator::for_match_rule(rule, &self.conn, Some(8))
                .map_err(|e| e.to_string())?;

        self.conn
            .call_method(
                Some("org.gnome.Mutter.ScreenCast"),
                session_path_owned.as_str(),
                Some("org.gnome.Mutter.ScreenCast.Session"),
                "Start",
                &(),
            )
            .map_err(|e| format!("Mutter Session.Start failed: {e}"))?;

        let mut node_id_opt = None;
        for msg in iter.by_ref().take(4).flatten() {
            if let Ok((nid,)) = msg.body().deserialize::<(u32,)>() {
                node_id_opt = Some(nid);
                break;
            }
        }
        let node_id = node_id_opt.ok_or_else(|| "no PipeWireStreamAdded signal".to_string())?;

        let encoder = PipeWireVideoEncoder::new(window_id, node_id, None, params, on_encoded)?;
        Ok(GnomeWindowStreamHandle::MutterDirect {
            conn: self.conn.clone(),
            session_path: session_path_owned,
            encoder,
        })
    }
}

pub enum GnomeWindowStreamHandle {
    MutterDirect {
        conn: BlockingDbusConn,
        session_path: String,
        encoder: PipeWireVideoEncoder,
    },
    PortalCropped {
        pipeline: gst::Pipeline,
        videocrop: gst::Element,
        params: Mutex<StreamEncodeParams>,
        stopped: Arc<AtomicBool>,
    },
}

impl GnomeWindowStreamHandle {
    /// Fallback single-window streamer using the authorized Portal monitor PipeWire stream
    /// dynamically cropped to the target window's live stage geometry `(x, y, w, h)`.
    #[allow(clippy::too_many_arguments)]
    pub fn new_portal_cropped(
        window_id: u32,
        portal_node_id: u32,
        portal_fd: RawFd,
        mon_w: u32,
        mon_h: u32,
        win_snap: &HostWindowSnapshot,
        params: StreamEncodeParams,
        on_encoded: EncodedFrameCallback,
    ) -> Result<Self, String> {
        let _ = gst::init();
        let (left, right, top, bottom) = compute_crop_margins(mon_w, mon_h, win_snap);
        let gop = (params.fps * 2).max(30);
        let bps = params.bitrate_kbps * 1000;

        let enc_elem = if gst::ElementFactory::find("vah264lpenc").is_some() {
            format!(
                "vah264lpenc name=codec bitrate={} key-int-max={gop}",
                params.bitrate_kbps
            )
        } else if gst::ElementFactory::find("vah264enc").is_some() {
            format!(
                "vah264enc name=codec bitrate={} key-int-max={gop}",
                params.bitrate_kbps
            )
        } else if gst::ElementFactory::find("openh264enc").is_some() {
            format!(
                "openh264enc name=codec bitrate={bps} gop-size={gop} complexity=low usage-type=screen ! video/x-h264,profile=constrained-baseline"
            )
        } else {
            format!(
                "x264enc name=codec bitrate={} key-int-max={gop} tune=zerolatency speed-preset=ultrafast bframes=0",
                params.bitrate_kbps
            )
        };

        let desc = format!(
            "pipewiresrc fd={portal_fd} path={portal_node_id} do-timestamp=true keepalive-time=1000 ! \
             videorate name=pace drop-only=true max-rate={} ! \
             videocrop name=crop left={left} right={right} top={top} bottom={bottom} ! \
             videoscale ! videoconvert ! capsfilter name=scaled caps=\"video/x-raw,format=I420,width={},height={}\" ! \
             {enc_elem} ! h264parse config-interval=-1 ! video/x-h264,stream-format=byte-stream,alignment=au ! \
             appsink name=sink sync=false max-buffers=4 drop=true emit-signals=true",
            params.fps, params.enc_w, params.enc_h
        );

        let elem = gst::parse::launch(&desc).map_err(|e| format!("cropped launch error: {e}"))?;
        let pipeline = elem
            .dynamic_cast::<gst::Pipeline>()
            .map_err(|_| "pipeline cast failed".to_string())?;
        let videocrop = pipeline
            .by_name("crop")
            .ok_or_else(|| "missing videocrop".to_string())?;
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
                        let kf = !is_delta || is_annexb_keyframe(VIDEO_CODEC_H264, data);
                        let flags = if kf { VIDEO_FLAG_KEYFRAME } else { 0 };
                        let ts = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_micros() as u64)
                            .unwrap_or(0);
                        on_encoded(VIDEO_CODEC_H264, flags, window_id, ts, rep_w, rep_h, data);
                    }
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );

        pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| format!("cropped pipeline play failed: {e}"))?;

        Ok(Self::PortalCropped {
            pipeline,
            videocrop,
            params: Mutex::new(params),
            stopped,
        })
    }

    pub fn update_crop(&self, mon_w: u32, mon_h: u32, win_snap: &HostWindowSnapshot) {
        if let Self::PortalCropped { videocrop, .. } = self {
            let (left, right, top, bottom) = compute_crop_margins(mon_w, mon_h, win_snap);
            videocrop.set_property("left", left);
            videocrop.set_property("right", right);
            videocrop.set_property("top", top);
            videocrop.set_property("bottom", bottom);
        }
    }

    pub fn apply_params(&self, next: StreamEncodeParams) {
        match self {
            Self::MutterDirect { encoder, .. } => encoder.apply_params(next),
            Self::PortalCropped {
                pipeline, params, ..
            } => {
                apply_pipewire_params(pipeline, params, next);
            }
        }
    }

    pub fn request_keyframe(&self) {
        match self {
            Self::MutterDirect { encoder, .. } => encoder.request_keyframe(),
            Self::PortalCropped { pipeline, .. } => {
                let ev = gstreamer_video::UpstreamForceKeyUnitEvent::builder()
                    .all_headers(true)
                    .build();
                let _ = pipeline.send_event(ev);
            }
        }
    }
}

impl Drop for GnomeWindowStreamHandle {
    fn drop(&mut self) {
        match self {
            Self::MutterDirect {
                conn, session_path, ..
            } => {
                let _ = conn.call_method(
                    Some("org.gnome.Mutter.ScreenCast"),
                    session_path.as_str(),
                    Some("org.gnome.Mutter.ScreenCast.Session"),
                    "Stop",
                    &(),
                );
            }
            Self::PortalCropped {
                pipeline, stopped, ..
            } => {
                stopped.store(true, Ordering::Relaxed);
                let _ = pipeline.set_state(gst::State::Null);
            }
        }
    }
}

fn compute_crop_margins(mon_w: u32, mon_h: u32, win: &HostWindowSnapshot) -> (i32, i32, i32, i32) {
    let mw = mon_w.max(64) as i32;
    let mh = mon_h.max(64) as i32;
    let left = win.x.clamp(0, mw - 32) & !1;
    let top = win.y.clamp(0, mh - 32) & !1;
    let w = (win.width as i32).clamp(32, mw - left) & !1;
    let h = (win.height as i32).clamp(32, mh - top) & !1;
    let right = (mw - left - w).max(0) & !1;
    let bottom = (mh - top - h).max(0) & !1;
    (left, right, top, bottom)
}
