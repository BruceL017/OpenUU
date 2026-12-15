//! A single bounded backlog shared with the writer. Do not drain it into a second
//! batch: a recovery keyframe must be able to replace frames while a write stalls.
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, Notify};

use super::flight::{Flight, Permit};
use super::relay_rate::{RelayBudget, RelayRate};
use super::{LinkMode, VideoPath};
use crate::error::{OpenUUError, Result};
use crate::protocol::{pb, VideoFrame};

const CAPACITY: usize = 12;
const KEYFRAME_RESERVE: usize = 4;
// About six frames at 30 Hz. Measure local queue residence, not capture PTS
// (which can reset when an encoder is recreated) or the network's base RTT.
const WAN_MAX_WAIT: Duration = Duration::from_millis(200);
const HINT_INTERVAL: Duration = Duration::from_millis(1500);

// QUIC may accept hundreds of KiB before the application sees backpressure.
// Use sustained *growth* over the active path's RTT floor as an earlier signal.
// A long but stable route, a single RTT spike or a P2P upgrade must not trigger it.
#[derive(Default)]
struct RelayPressure {
    floor_ms: u32,
    last_sample: Option<Instant>,
    elevated_since: Option<Instant>,
    last_backoff: Option<Instant>,
    steps: u8,
}

impl RelayPressure {
    fn observe(&mut self, now: Instant, rtt_ms: Option<u32>) -> bool {
        let Some(ms) = rtt_ms.filter(|ms| *ms > 0) else {
            *self = Self::default();
            return false;
        };
        if self
            .last_sample
            .is_none_or(|t| now.duration_since(t) > Duration::from_secs(2))
        {
            *self = Self {
                floor_ms: ms,
                ..Self::default()
            };
        }
        self.last_sample = Some(now);
        self.floor_ms = self.floor_ms.min(ms);
        if ms < self.floor_ms + 80.max(self.floor_ms / 2) {
            self.elevated_since = None;
            self.steps = 0;
            return false;
        }
        let start = *self.elevated_since.get_or_insert(now);
        if now.duration_since(start) < Duration::from_millis(200)
            || self
                .last_backoff
                .is_some_and(|last| now.duration_since(last) < HINT_INTERVAL)
            || self.steps >= 3
        {
            return false;
        }
        self.steps += 1;
        self.last_backoff = Some(now);
        true
    }
}

pub(super) struct Pending {
    pub frame: VideoFrame,
    pub reset_stream: bool,
    queued_at: Instant,
    adaptive: bool,
}

/// Lower bound on video bytes accepted by QUIC but not even sent on the
/// wire. Count *all* path traffic as progress, including audio and retries.
/// This also protects the first GOP and peers that never echo frame PTS.
#[derive(Default)]
struct DirectBacklog {
    written_through: u64,
    previous_tx: u64,
    checkpoint: Option<(Instant, u64)>,
    startup_until: Option<Instant>,
    startup_burst: Option<(u64, Instant)>,
}

impl DirectBacklog {
    fn stalled(&mut self, now: Instant, sent: u64, rtt_ms: u32, frame: &VideoFrame) -> bool {
        if sent < self.previous_tx {
            *self = Self::default();
        }
        // QUIC slow start can need multiple round trips to send the very
        // first IDR. Never extend this grace period on subsequent frames.
        if self.written_through == 0 && frame.is_keyframe() {
            let grace_ms = rtt_ms.saturating_mul(3).saturating_add(60).clamp(350, 700);
            self.startup_until = Some(now + Duration::from_millis(grace_ms.into()));
            // A 67 kB IDR followed by a 118 kB refresh can take four
            // or more congestion windows in slow start. Require measured
            // progress beyond an initial ~12 KiB window for extra time.
            // Anchor both deadlines to the original IDR so another
            // refresh cannot restart the clock.
            let burst_ms = (u64::from(rtt_ms) * 4 + 60).min(1350);
            self.startup_burst = Some((sent, now + Duration::from_millis(burst_ms)));
        }
        self.previous_tx = sent;
        let behind = self.written_through.saturating_sub(sent);
        if behind < 16 * 1024 {
            self.checkpoint = None;
        } else {
            // A large initial keyframe is allowed to drain. Only cut the
            // stream when even this earlier byte offset is still pending.
            let (since, offset) = *self.checkpoint.get_or_insert((now, self.written_through));
            if sent >= offset {
                // The first burst made progress. Don't charge the next burst
                // for time spent in slow start, even with a legacy receiver.
                let since = self.startup_until.map_or(now, |end| now.max(end));
                self.checkpoint = Some((since, self.written_through));
            } else if self.startup_until.is_none_or(|t| now >= t)
                && now.saturating_duration_since(since)
                    >= Duration::from_millis(u64::from(rtt_ms.clamp(250, 500)))
                && !self.startup_burst.is_some_and(|(base, until)| {
                    now < until && sent.saturating_sub(base) >= 24 * 1024 && behind <= 384 * 1024
                })
            {
                return true;
            }
        }
        self.written_through = self
            .written_through
            .max(sent)
            .saturating_add(frame.payload.len() as u64);
        false
    }
}

#[derive(Default)]
struct State {
    path: Option<LinkMode>,
    unsent: HashMap<u32, DirectBacklog>,
    pressure: RelayPressure,
    flight: Flight,
    rate: RelayRate,
    frames: VecDeque<Pending>,
    need_keyframe: HashSet<u32>,
    last_hint: HashMap<u32, Instant>,
    pending_hints: HashSet<u32>,
}

impl State {
    fn select(&mut self, path: VideoPath) -> bool {
        if self.path == path.mode() {
            return false;
        }
        self.path = path.mode();
        self.unsent.clear();
        self.flight = Flight::default();
        self.rate.reset_path();
        self.pressure = RelayPressure::default();
        for frame in &mut self.frames {
            frame.adaptive = false;
        }
        true
    }

    fn lose_frame(&mut self, id: u32) {
        if self.need_keyframe.insert(id) {
            self.rate.congestion();
        }
        self.pending_hints.insert(id);
    }

    fn push(
        &mut self,
        frame: &VideoFrame,
        now: Instant,
        realtime: bool,
        managed_wan: bool,
    ) -> bool {
        let id = frame.window_id;
        let mut reset_stream = false;
        if frame.is_keyframe() {
            // Never evict another window's reference chain. Keep a few extra
            // slots for recovery when all regular slots belong to other windows.
            let before = self.frames.len();
            self.frames.retain(|p| p.frame.window_id != id);
            if self.frames.len() >= CAPACITY + KEYFRAME_RESERVE {
                return false;
            }
            reset_stream = self.need_keyframe.remove(&id) || before != self.frames.len();
            self.pending_hints.remove(&id);
        } else {
            if self.need_keyframe.contains(&id) || self.frames.len() >= CAPACITY {
                return false;
            }
            // A slow initial IDR alone is not evidence of a P-frame backlog.
            if realtime
                && managed_wan
                && self.frames.iter().any(|p| {
                    p.frame.window_id == id
                        && !p.frame.is_keyframe()
                        && now.saturating_duration_since(p.queued_at) >= WAN_MAX_WAIT
                })
            {
                return false;
            }
        }
        self.frames.push_back(Pending {
            frame: frame.clone(),
            reset_stream,
            queued_at: now,
            adaptive: realtime && managed_wan && self.rate.active(now),
        });
        true
    }

    fn write_failed(&mut self, id: u32) {
        // A new IDR may have arrived during the failed write. Its entire chain
        // is valid and must not be put back into the waiting state.
        if self
            .frames
            .iter()
            .any(|p| p.frame.window_id == id && p.frame.is_keyframe())
        {
            return;
        }
        self.frames.retain(|p| p.frame.window_id != id);
        self.lose_frame(id);
    }

    fn next_hint(&mut self, now: Instant) -> std::result::Result<u32, Option<Duration>> {
        if !self.pending_hints.is_empty() {
            if let Some(delay) = self.rate.hint_delay(now) {
                return Err(Some(delay));
            }
        }
        self.last_hint
            .retain(|_, last| now.saturating_duration_since(*last) < HINT_INTERVAL);
        if let Some(id) = self
            .pending_hints
            .iter()
            .find(|id| !self.last_hint.contains_key(id))
            .copied()
        {
            self.pending_hints.remove(&id);
            self.last_hint.insert(id, now);
            return Ok(id);
        }
        Err(self
            .pending_hints
            .iter()
            .map(|id| {
                HINT_INTERVAL.saturating_sub(now.saturating_duration_since(self.last_hint[id]))
            })
            .min())
    }
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    space: Notify,
    congestion: Notify,
    progress: Notify,
}

pub(super) struct Sender {
    shared: Arc<Shared>,
    wake: mpsc::Sender<()>,
}

pub(super) struct Receiver {
    shared: Arc<Shared>,
    wake: mpsc::Receiver<()>,
}

pub(super) fn channel() -> (Sender, Receiver) {
    // This channel carries only a wake-up, and closes when PeerSession drops.
    let (tx, rx) = mpsc::channel(1);
    let shared = Arc::new(Shared::default());
    (
        Sender {
            shared: shared.clone(),
            wake: tx,
        },
        Receiver { shared, wake: rx },
    )
}

impl Sender {
    pub fn relay_budget(&self, path: VideoPath) -> RelayBudget {
        let mut state = self.shared.state.lock().unwrap();
        if state.select(path) {
            // Release a writer waiting on an echo from the old path even if
            // the desktop has gone static and no new frames arrive.
            self.shared.progress.notify_one();
        }
        let now = Instant::now();
        match path {
            VideoPath::Direct { rtt_ms, .. } => state.rate.poll_direct(now, rtt_ms),
            _ => state.rate.poll(now, path.rtt()),
        }
    }

    pub fn estimated_kbps(&self) -> u32 {
        self.shared.state.lock().unwrap().rate.estimate()
    }

    // Do not clone the wake-up sender into the control reader: dropping a
    // session must still wake and terminate the video writer.
    pub fn quality_sink(&self) -> impl Fn(u32) + Send + 'static {
        let shared = Arc::clone(&self.shared);
        // Both Original modes probe for detail. The encoder owns the resolution
        // lock, so the transport still enforces pacing, bitrate and queue limits.
        move |mode| shared.state.lock().unwrap().rate.select_quality(mode)
    }

    pub fn report_sink(&self) -> impl Fn(&pb::RelayDelivery) + Send + 'static {
        let shared = Arc::clone(&self.shared);
        move |report| {
            let mut state = shared.state.lock().unwrap();
            // A late relay report must not constrain the new direct path.
            let direct = state.path == Some(LinkMode::WanDirect);
            // Older peers send only the rate. With active frame tracking
            // a late report from a replaced stream must match a live PTS.
            let now = Instant::now();
            if !direct
                && (report.received_timestamp_us.is_none() || !state.rate.tracking_detail(now))
            {
                state.rate.report(report.estimated_kbps);
            }
            if let Some(pts) = report.received_timestamp_us {
                if let Some((delay, bytes)) = state.flight.confirm(report.window_id, pts, now) {
                    state.rate.report(report.estimated_kbps);
                    if direct {
                        // A matching echo is stronger evidence than the local
                        // byte counter. Flight tracks the remaining frames.
                        state.unsent.remove(&report.window_id);
                    }
                    let forward = report
                        .receiver_elapsed_us
                        .filter(|_| state.path == Some(LinkMode::WanRelay))
                        .and_then(|rx| state.flight.relay_delay(now, delay, rx));
                    if let Some(extra) = forward {
                        state.rate.relay_delivered(now, delay, extra, bytes);
                    } else {
                        state.rate.delivered(now, delay, bytes);
                    }
                    shared.progress.notify_one();
                }
            }
        }
    }

    pub fn try_send(&self, frame: &VideoFrame, realtime: bool, path: VideoPath) -> bool {
        if self.wake.is_closed() {
            return false;
        }
        let mut state = self.shared.state.lock().unwrap();
        let old_len = state.frames.len();
        let now = Instant::now();
        if realtime && state.select(path) {
            self.shared.progress.notify_one();
        }
        let adaptive = realtime && path.mode().is_some() && state.rate.active(now);
        let back_off = realtime && !adaptive && state.pressure.observe(now, path.rtt());
        if !state.push(frame, now, realtime, path.mode().is_some()) {
            if realtime {
                state.lose_frame(frame.window_id);
                self.shared.congestion.notify_one();
            }
            return false;
        }
        if adaptive {
            state.rate.submitted(
                now,
                frame.window_id,
                frame.payload.len(),
                frame.is_keyframe(),
            );
        }
        // A queued keyframe clears a pending *recovery* request, but should
        // not mask new pressure. No frame was lost, so keep sending deltas.
        if back_off {
            state.pending_hints.insert(frame.window_id);
            self.shared.congestion.notify_one();
        }
        if state.frames.len() < old_len {
            self.shared.space.notify_waiters();
        }
        // A different window may be waiting for feedback.
        let _ = self.wake.try_send(());
        true
    }

    pub async fn send(&self, frame: &VideoFrame) -> Result<()> {
        loop {
            let space = self.shared.space.notified();
            if self.try_send(frame, false, VideoPath::Unmanaged) {
                return Ok(());
            }
            if !frame.is_keyframe()
                && self
                    .shared
                    .state
                    .lock()
                    .unwrap()
                    .need_keyframe
                    .contains(&frame.window_id)
            {
                return Err(OpenUUError::Protocol(
                    "video needs a recovery keyframe".into(),
                ));
            }
            tokio::select! {
                _ = space => {},
                _ = self.wake.closed() => return Err(OpenUUError::Protocol("video send stream closed".into())),
            }
        }
    }

    // Polled alongside control events. A second stall within the cooldown
    // must still request recovery even when a static desktop stops producing.
    pub async fn congestion_hint(&self) -> u32 {
        loop {
            let notified = self.shared.congestion.notified();
            let delay = self.shared.state.lock().unwrap().next_hint(Instant::now());
            match delay {
                Ok(id) => return id,
                Err(None) => notified.await,
                Err(Some(delay)) => tokio::select! {
                    _ = notified => {},
                    _ = tokio::time::sleep(delay) => {},
                },
            }
        }
    }
}

impl Receiver {
    pub async fn recv(&mut self) -> Option<Pending> {
        loop {
            let mut delay = None;
            {
                let mut state = self.shared.state.lock().unwrap();
                let now = Instant::now();
                let mut i = 0;
                let unresponsive =
                    state.path == Some(LinkMode::WanRelay) && state.rate.unresponsive_relay(now);
                while i < state.frames.len() {
                    let detail_flight = state.rate.detail_flight(now);
                    let State { frames, flight, .. } = &mut *state;
                    let pending = &frames[i];
                    let id = pending.frame.window_id;
                    // Do not block another window or reorder a reference chain.
                    if frames
                        .iter()
                        .take(i)
                        .any(|earlier| earlier.frame.window_id == id)
                    {
                        i += 1;
                        continue;
                    }
                    let permit =
                        if pending.adaptive && unresponsive && flight.expire_unconfirmed(id, now) {
                            Permit::Recover
                        } else if pending.adaptive {
                            flight.permit(&pending.frame, now, detail_flight)
                        } else {
                            Permit::Send
                        };
                    match permit {
                        Permit::Send => {
                            self.shared.space.notify_waiters();
                            return state.frames.remove(i);
                        }
                        Permit::Wait(d) => {
                            delay = Some(d.min(delay.unwrap_or(d)));
                            i += 1;
                        }
                        Permit::Recover => {
                            state.rate.emergency();
                            state.unsent.remove(&id);
                            state.write_failed(id);
                            if let Some(key) =
                                state.frames.iter_mut().find(|p| p.frame.window_id == id)
                            {
                                key.reset_stream = true;
                            }
                            self.shared.space.notify_waiters();
                            self.shared.congestion.notify_one();
                        }
                    }
                }
            }
            if let Some(d) = delay {
                tokio::select! {
                    _ = self.shared.progress.notified() => {},
                    _ = tokio::time::sleep(d) => {},
                    wake = self.wake.recv() => wake?,
                }
            } else {
                self.wake.recv().await?;
            }
        }
    }

    // A false result requires the writer to reset this window's stream.
    pub fn record_write(&self, pending: &Pending, path: VideoPath) -> bool {
        let mut state = self.shared.state.lock().unwrap();
        if !pending.adaptive || state.path != path.mode() {
            return true;
        }
        let id = pending.frame.window_id;
        if pending.reset_stream {
            state.flight.forget(id);
            state.unsent.remove(&id);
        }
        let now = Instant::now();
        if let VideoPath::Direct { rtt_ms, sent_bytes } = path {
            let stalled = state.unsent.entry(id).or_default().stalled(
                now,
                sent_bytes,
                rtt_ms,
                &pending.frame,
            );
            if stalled && !pending.frame.is_keyframe() {
                state.rate.emergency();
                drop(state);
                self.write_failed(id);
                return false;
            }
            state.flight.set_direct_rtt(rtt_ms);
        }
        state.flight.record(&pending.frame, now);
        true
    }

    pub fn write_failed(&self, id: u32) {
        let mut state = self.shared.state.lock().unwrap();
        state.flight.forget(id);
        state.unsent.remove(&id);
        state.write_failed(id);
        self.shared.space.notify_waiters();
        self.shared.congestion.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::super::relay_rate::DetailFlight;
    use super::*;
    use crate::protocol::{VideoCodec, VIDEO_FLAG_KEYFRAME};

    fn frame(window_id: u32, seq: u64, key: bool) -> VideoFrame {
        VideoFrame {
            codec: VideoCodec::H264,
            flags: if key { VIDEO_FLAG_KEYFRAME } else { 0 },
            window_id,
            timestamp_us: seq,
            width: 640,
            height: 480,
            payload: bytes::Bytes::from_static(&[1, 2, 3]),
        }
    }

    fn large(id: u32, pts: u64) -> VideoFrame {
        let mut f = frame(id, pts, false);
        f.payload = vec![0; 18 * 1024].into();
        f
    }

    #[test]
    fn cold_direct_idr_can_span_several_round_trips_but_not_block_indefinitely() {
        let mut backlog = DirectBacklog::default();
        let start = Instant::now();
        let mut key = large(1, 0);
        key.flags = VIDEO_FLAG_KEYFRAME;
        let mut send =
            |ms, sent| backlog.stalled(start + Duration::from_millis(ms), sent, 180, &key);
        assert!(!send(0, 0));
        assert!(!send(33, 900));
        assert!(!send(330, 8000));
        assert!(!send(520, 15_000));
        assert!(send(600, 16_000));
    }

    #[test]
    fn direct_cold_pair_needs_wire_progress_and_a_bounded_backlog() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut first = frame(1, 1, true);
        first.payload = vec![0; 67_210].into();
        let mut second = frame(1, 2, true);
        second.payload = vec![0; 118_124].into();
        let delta = frame(1, 3, false);
        for (sent, stall_at_714) in [(12_000, true), (36_000, false)] {
            let mut b = DirectBacklog::default();
            // An established path can have a large pre-video TX counter.
            let base = 500_000;
            assert!(!b.stalled(start, base, 410, &first));
            assert!(!b.stalled(at(34), base + 12_000, 410, &delta));
            assert!(!b.stalled(at(189), base + 12_000, 410, &second));
            assert_eq!(b.stalled(at(714), base + sent, 410, &delta), stall_at_714);
            if !stall_at_714 {
                assert!(!b.stalled(at(850), base + 84_000, 410, &delta));
                assert!(!b.stalled(at(1260), base + 180_000, 410, &delta));
                assert!(!b.stalled(at(1400), base + 190_000, 410, &delta));
            }
        }
        let mut b = DirectBacklog::default();
        assert!(!b.stalled(start, 0, 410, &first));
        assert!(!b.stalled(at(189), 12_000, 410, &second));
        assert!(!b.stalled(at(714), 36_000, 410, &delta));
        assert!(b.stalled(at(1350), 36_000, 410, &delta));
        let mut b = DirectBacklog::default();
        assert!(!b.stalled(start, 0, 410, &first));
        for t in [34, 90, 150, 220] {
            assert!(!b.stalled(at(t), 12_000, 410, &second));
        }
        assert!(b.stalled(at(714), 36_000, 410, &delta));
    }

    #[test]
    fn only_small_direct_deltas_can_follow_a_slow_refresh() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut key = frame(1, 2, true);
        key.payload = vec![0; 118_124].into();
        for direct in [true, false] {
            let mut flight = Flight::default();
            flight.record(&frame(1, 1, false), at(0));
            flight.confirm(1, 1, at(410)).unwrap();
            if direct {
                flight.set_direct_rtt(410);
            }
            flight.record(&key, at(500));
            let delta = frame(1, 3, false);
            if !direct {
                assert_eq!(flight.permit(&delta, at(1300), None), Permit::Recover);
                continue;
            }
            assert!(matches!(
                flight.permit(&large(1, 3), at(1100), None),
                Permit::Wait(_)
            ));
            assert_eq!(flight.permit(&delta, at(1300), None), Permit::Send);
            assert_eq!(flight.permit(&delta, at(1700), None), Permit::Send);
            assert_eq!(flight.permit(&delta, at(2100), None), Permit::Recover);
        }
    }

    #[test]
    fn high_rtt_slow_start_does_not_consume_the_next_bursts_deadline() {
        let mut backlog = DirectBacklog::default();
        let start = Instant::now();
        let mut key = large(1, 0);
        key.flags = VIDEO_FLAG_KEYFRAME;
        assert!(!backlog.stalled(start, 0, 180, &key));
        for (ms, sent) in [(33, 900), (405, 19_000), (680, 33_000), (798, 58_000)] {
            let now = start + Duration::from_millis(ms);
            assert!(!backlog.stalled(now, sent, 180, &large(1, ms)));
        }
    }

    #[test]
    fn direct_progress_handles_bursts_and_resets_the_path_counter() {
        let mut backlog = DirectBacklog::default();
        let start = Instant::now();
        let mut send =
            |ms, sent| backlog.stalled(start + Duration::from_millis(ms), sent, 100, &large(1, ms));
        assert!(!send(0, 0));
        assert!(!send(40, 5000));
        // The outstanding amount is still large but the first burst drained.
        assert!(!send(320, 19_000));
        assert!(!send(600, 1));
        assert!(!send(640, 1000));
        assert!(!send(889, 2000));
        assert!(send(890, 3000));
    }

    #[tokio::test]
    async fn direct_stalled_first_gop_recovers_without_any_echo() {
        let (tx, mut rx) = channel();
        let direct = VideoPath::Direct {
            rtt_ms: 90,
            sent_bytes: 10_000,
        };
        assert_eq!(tx.relay_budget(direct), RelayBudget::default());
        assert!(tx.try_send(&large(1, 1), true, direct));
        let first = rx.recv().await.unwrap();
        assert!(rx.record_write(&first, direct));
        {
            let mut state = tx.shared.state.lock().unwrap();
            let start = Instant::now() - Duration::from_millis(360);
            let backlog = state.unsent.get_mut(&1).unwrap();
            assert!(!backlog.stalled(start, 11_000, 90, &large(1, 2)));
        }
        let slow = VideoPath::Direct {
            rtt_ms: 95,
            sent_bytes: 12_000,
        };
        assert!(tx.try_send(&large(1, 2), true, slow));
        assert!(tx.try_send(&large(2, 1), true, slow));
        let stale = rx.recv().await.unwrap();
        assert!(!rx.record_write(&stale, slow));
        assert_eq!(tx.relay_budget(slow).max_bitrate_kbps, 100);
        assert_eq!(tx.congestion_hint().await, 1);
        assert!(!tx.try_send(&large(1, 3), true, slow));
        assert!(tx.try_send(&frame(1, 4, true), true, slow));
        assert_eq!(rx.recv().await.unwrap().frame.window_id, 2);
        let recovered = rx.recv().await.unwrap();
        assert!(recovered.reset_stream && recovered.frame.is_keyframe());
        assert!(rx.record_write(&recovered, slow));
        assert_eq!(
            tx.relay_budget(VideoPath::Unmanaged),
            RelayBudget::default()
        );
        assert!(tx.shared.state.lock().unwrap().unsent.is_empty());
    }

    #[test]
    fn locked_original_preserves_probing_until_the_user_switches_modes() {
        let (tx, _rx) = channel();
        let select = tx.quality_sink();
        for mode in [5, 0, 1, 2, 5, 3, 4, 99] {
            select(mode);
            assert_eq!(
                tx.shared.state.lock().unwrap().rate.prefer_detail,
                matches!(mode, 1 | 5)
            );
        }
    }

    #[tokio::test]
    async fn relay_keeps_quality_across_path_switches_but_not_old_reports() {
        let (tx, mut rx) = channel();
        let relay = VideoPath::Relay(300);
        tx.quality_sink()(1);
        tx.relay_budget(relay);
        assert!(tx.try_send(&large(1, 28), true, relay));
        let pending = rx.recv().await.unwrap();
        assert!(rx.record_write(&pending, relay));
        tx.relay_budget(VideoPath::Unmanaged);
        tx.relay_budget(relay);
        assert!(tx.shared.state.lock().unwrap().rate.prefer_detail);
        assert!(tx.try_send(&large(1, 29), true, relay));
        let pending = rx.recv().await.unwrap();
        assert!(rx.record_write(&pending, relay));
        let report = tx.report_sink();
        report(&pb::RelayDelivery {
            window_id: 1,
            received_timestamp_us: Some(28),
            estimated_kbps: 100,
            ..Default::default()
        });
        tx.relay_budget(relay);
        assert_eq!(tx.estimated_kbps(), 0);
        report(&pb::RelayDelivery {
            estimated_kbps: 1500,
            ..Default::default()
        });
        tx.relay_budget(relay);
        assert_eq!(tx.estimated_kbps(), 1500);
    }

    #[tokio::test]
    async fn direct_ignores_late_relay_feedback_and_matches_its_own_frames() {
        let (tx, mut rx) = channel();
        let relay = VideoPath::Relay(85);
        let direct = VideoPath::Direct {
            rtt_ms: 160,
            sent_bytes: 0,
        };
        let report = tx.report_sink();
        let echo = |pts| {
            report(&pb::RelayDelivery {
                window_id: 1,
                received_timestamp_us: Some(pts),
                estimated_kbps: 5000,
                ..Default::default()
            })
        };
        tx.relay_budget(relay);
        assert!(tx.try_send(&large(1, 7), true, relay));
        let frame = rx.recv().await.unwrap();
        assert!(rx.record_write(&frame, relay));
        assert_eq!(tx.relay_budget(direct), RelayBudget::default());
        echo(7);
        tx.relay_budget(direct);
        assert_eq!(tx.estimated_kbps(), 0);
        assert!(tx.try_send(&large(1, 8), true, direct));
        let next = rx.recv().await.unwrap();
        assert!(rx.record_write(&next, direct));
        echo(8);
        assert_eq!(tx.relay_budget(direct), RelayBudget::default());
        assert_eq!(tx.estimated_kbps(), 5000);
        assert_eq!(tx.relay_budget(relay).max_bitrate_kbps, 1100);
        assert_eq!(tx.estimated_kbps(), 0);
    }

    #[test]
    fn relay_delivery_is_opt_in_and_pts_is_an_opaque_window_token() {
        let mut flight = Flight::default();
        let now = Instant::now();
        let at = |ms| now + Duration::from_millis(ms);
        flight.record(&large(1, 90), now);
        flight.record(&large(2, 90), now);
        flight.record(&large(1, 0), at(10));
        assert_eq!(flight.confirm(3, 90, at(20)), None);
        // Old clients do not echo PTS. Never wait for them.
        assert_eq!(flight.permit(&large(1, 91), at(40), None), Permit::Send);
        assert_eq!(
            flight.confirm(1, 0, at(80)),
            Some((Duration::from_millis(70), 18 * 1024))
        );
        assert_eq!(flight.confirm(1, 90, at(85)), None);
        assert_eq!(flight.permit(&large(1, 1), at(200), None), Permit::Send);
        assert!(matches!(
            flight.permit(&large(2, 91), at(200), None),
            Permit::Wait(_)
        ));
        assert_eq!(
            flight.confirm(2, 90, at(215)),
            Some((Duration::from_millis(215), 18 * 1024))
        );
        assert_eq!(flight.permit(&large(2, 91), at(220), None), Permit::Send);
    }

    #[test]
    fn timed_relay_allows_a_full_bdp_but_stops_after_feedback_disappears() {
        let mut flight = Flight::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        for (seq, sent, ack) in [(1, 0, 300), (2, 400, 895)] {
            let f = frame(1, seq, false);
            flight.record(&f, at(sent));
            let (delay, _) = flight.confirm(1, seq, at(ack)).unwrap();
            flight.relay_delay(at(ack), delay, sent * 1000 + 50_000);
        }
        for i in 0..9 {
            flight.record(&large(1, 3 + i), at(900 + i * 50));
        }
        let next = large(1, 12);
        assert_eq!(flight.permit(&next, at(1380), None), Permit::Send);
        assert!(matches!(
            flight.permit(&next, at(1450), None),
            Permit::Wait(_)
        ));
        assert_eq!(flight.permit(&next, at(1600), None), Permit::Recover);
    }

    #[test]
    fn a_first_cellular_ack_burst_can_finish_a_500_kbps_probe() {
        let mut flight = Flight::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        for (seq, sent, ack) in [(1, 0, 300), (2, 350, 660)] {
            flight.record(&frame(1, seq, false), at(sent));
            let (delay, _) = flight.confirm(1, seq, at(ack)).unwrap();
            flight.relay_delay(at(ack), delay, sent * 1000 + 50000);
        }
        let mut delta = frame(1, 3, false);
        delta.payload = vec![0; 4166].into();
        for i in 0..12 {
            delta.timestamp_us = 3 + i;
            flight.record(&delta, at(700 + 66 * i));
        }
        let detail = Some(DetailFlight {
            rtt: Duration::from_millis(300),
            kbps: 500,
        });
        assert!(matches!(
            flight.permit(&delta, at(1490), detail),
            Permit::Wait(_)
        ));
        assert!(flight.confirm(1, 14, at(1500)).is_some());
        assert_eq!(flight.permit(&delta, at(1500), detail), Permit::Send);
    }

    #[test]
    fn a_large_video_flight_requires_both_clear_forward_timing_and_bitrate_room() {
        let mut flight = Flight::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        for (seq, sent, ack) in [(1, 0, 230), (2, 300, 800)] {
            flight.record(&frame(1, seq, false), at(sent));
            let (delay, _) = flight.confirm(1, seq, at(ack)).unwrap();
            flight.relay_delay(at(ack), delay, sent * 1000 + 25000);
        }
        for i in 0..10 {
            flight.record(&large(1, 3 + i), at(850 + i * 50));
        }
        let next = large(1, 13);
        let budget = |kbps| {
            Some(DetailFlight {
                rtt: Duration::from_millis(275),
                kbps,
            })
        };
        let now = at(1430);
        assert_eq!(flight.permit(&next, now, budget(2700)), Permit::Send);
        assert!(matches!(
            flight.permit(&next, now, budget(750)),
            Permit::Wait(_)
        ));
        assert!(matches!(flight.permit(&next, now, None), Permit::Wait(_)));
        assert_eq!(
            flight.permit(&next, at(1800), budget(2700)),
            Permit::Recover
        );
    }

    #[test]
    fn small_relay_probe_survives_a_return_pause_but_still_expires() {
        let mut flight = Flight::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        for (seq, sent, ack) in [(1, 0, 200), (2, 100, 375)] {
            flight.record(&frame(1, seq, false), at(sent));
            let (rtt, _) = flight.confirm(1, seq, at(ack)).unwrap();
            flight.relay_delay(at(ack), rtt, sent * 1000 + 20_000);
        }
        flight.record(&large(1, 3), at(400));
        let next = frame(1, 4, false);
        let probe = Some(DetailFlight {
            rtt: Duration::from_millis(290),
            kbps: 300,
        });
        assert_eq!(flight.permit(&next, at(1030), probe), Permit::Send);
        assert_eq!(flight.permit(&next, at(1300), probe), Permit::Recover);
    }

    #[test]
    fn expired_relay_peak_keeps_the_last_measurement_for_a_bounded_burst() {
        let mut flight = Flight::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        for (seq, sent, ack) in [(1, 0, 225), (2, 250, 750), (3, 2150, 2600)] {
            flight.record(&frame(1, seq, false), at(sent));
            let (delay, _) = flight.confirm(1, seq, at(ack)).unwrap();
            flight.relay_delay(at(ack), delay, sent * 1000 + 20_000);
        }
        let mut pending = large(1, 4);
        pending.payload = vec![0; 52 * 1024].into();
        flight.record(&pending, at(2300));
        let next = frame(1, 5, false);
        let detail = Some(DetailFlight {
            rtt: Duration::from_millis(250),
            kbps: 0,
        });
        // The 500 ms peak has expired, but the 450 ms sample is recent.
        assert_eq!(flight.permit(&next, at(2770), detail), Permit::Send);
        assert!(matches!(
            flight.permit(&next, at(2950), detail),
            Permit::Wait(_)
        ));
        assert_eq!(flight.permit(&next, at(3000), detail), Permit::Recover);
    }

    #[test]
    fn a_fast_echo_does_not_force_the_next_relay_burst_to_recover_early() {
        let mut flight = Flight::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut rate = RelayRate::default();
        rate.prefer_detail = true;
        rate.poll(start, Some(260));
        for (seq, sent, ack, extra) in [(1, 0, 30, 0), (2, 100, 138, 8)] {
            flight.record(&frame(1, seq, false), at(sent));
            let (delay, bytes) = flight.confirm(1, seq, at(ack)).unwrap();
            if let Some(queue) = flight.relay_delay(at(ack), delay, (sent + 15 + extra) * 1000) {
                rate.relay_delivered(at(ack), delay, queue, bytes);
            }
        }
        flight.record(&large(1, 3), at(150));
        let next = frame(1, 4, false);
        let check = at(405);
        assert_eq!(
            flight.permit(&next, check, rate.detail_flight(check)),
            Permit::Send
        );
        let later = at(690);
        assert!(matches!(
            flight.permit(&next, later, rate.detail_flight(later)),
            Permit::Wait(_)
        ));
        let stalled = at(825);
        assert_eq!(
            flight.permit(&next, stalled, rate.detail_flight(stalled)),
            Permit::Recover
        );
        assert_eq!(rate.detail_flight(at(900)), None);
        rate.relay_delivered(
            at(950),
            Duration::from_millis(290),
            Duration::from_millis(170),
            400,
        );
        assert_eq!(rate.detail_flight(at(950)), None);
    }

    #[test]
    fn timed_original_idr_only_gets_extra_time_for_small_deltas() {
        let mut flight = Flight::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        for (seq, sent, ack) in [(1, 0, 300), (2, 400, 800)] {
            flight.record(&frame(1, seq, false), at(sent));
            let (delay, _) = flight.confirm(1, seq, at(ack)).unwrap();
            flight.relay_delay(at(ack), delay, sent * 1000 + 50_000);
        }
        let mut idr = large(1, 3);
        idr.flags = VIDEO_FLAG_KEYFRAME;
        flight.record(&idr, at(850));
        let tiny = frame(1, 4, false);
        assert!(matches!(
            flight.permit(&tiny, at(1750), None),
            Permit::Wait(_)
        ));
        assert!(matches!(
            flight.permit(
                &large(1, 4),
                at(1750),
                Some(DetailFlight {
                    rtt: Duration::from_millis(300),
                    kbps: 0
                })
            ),
            Permit::Wait(_)
        ));
        assert_eq!(
            flight.permit(
                &tiny,
                at(1750),
                Some(DetailFlight {
                    rtt: Duration::from_millis(300),
                    kbps: 0
                })
            ),
            Permit::Send
        );
        assert_eq!(
            flight.permit(
                &tiny,
                at(2300),
                Some(DetailFlight {
                    rtt: Duration::from_millis(300),
                    kbps: 0
                })
            ),
            Permit::Recover
        );
    }

    #[test]
    fn a_large_idr_on_a_narrow_route_can_drain_without_a_second_idr() {
        let mut flight = Flight::default();
        let now = Instant::now();
        let t = now + Duration::from_millis(80);
        flight.record(&frame(1, 1, true), now);
        assert_eq!(
            flight.confirm(1, 1, t),
            Some((Duration::from_millis(80), 0))
        );
        let mut key = frame(1, 2, true);
        key.payload = vec![0; 20 * 1024].into();
        flight.record(&key, t);
        let delta = frame(1, 3, false);
        assert!(matches!(
            flight.permit(&delta, t + Duration::from_millis(330), None),
            Permit::Wait(_)
        ));
        let done = t + Duration::from_millis(408);
        flight.confirm(1, 2, done);
        assert_eq!(flight.permit(&delta, done, None), Permit::Send);
    }

    #[test]
    fn small_cellular_bursts_and_idle_restart_do_not_break_the_chain() {
        let mut flight = Flight::default();
        let now = Instant::now();
        flight.record(&large(1, 42), now);
        let t = now + Duration::from_millis(70);
        flight.confirm(1, 42, t);
        flight.record(&frame(1, 43, false), t);
        assert_eq!(
            flight.permit(&frame(1, 44, false), t + Duration::from_millis(550), None),
            Permit::Send
        );
        flight.record(&large(1, 44), t + Duration::from_millis(550));
        assert_eq!(
            flight.permit(&frame(1, 45, false), t + Duration::from_secs(3), None),
            Permit::Send
        );
        assert_eq!(flight.confirm(1, 44, t + Duration::from_secs(3)), None);
    }

    #[tokio::test]
    async fn original_relay_can_reset_a_cold_chain_before_the_first_echo() {
        let (tx, mut rx) = channel();
        tx.quality_sink()(1);
        let path = VideoPath::Relay(2200);
        // A slow handshake alone is not a missed frame deadline.
        assert_eq!(tx.relay_budget(path).max_bitrate_kbps, 1200);
        {
            let mut state = tx.shared.state.lock().unwrap();
            let t = Instant::now() - Duration::from_millis(1600);
            // Even a tiny frame and no RTT floor must be bounded.
            state.flight.record(&frame(1, 1, true), t);
        }
        assert!(tx.try_send(&frame(1, 2, false), true, path));
        assert!(tx.try_send(&frame(2, 1, true), true, path));
        assert_eq!(rx.recv().await.unwrap().frame.window_id, 2);
        assert_eq!(tx.congestion_hint().await, 1);
        assert_eq!(tx.relay_budget(path).max_bitrate_kbps, 100);
        assert!(tx.try_send(&frame(1, 3, true), true, path));
        let fresh = rx.recv().await.unwrap();
        assert!(fresh.reset_stream);
        assert_eq!(fresh.frame.timestamp_us, 3);
        assert!(rx.record_write(&fresh, path));
        assert!(tx.try_send(&frame(1, 4, false), true, path));
        assert_eq!(rx.recv().await.unwrap().frame.timestamp_us, 4);
    }

    #[tokio::test]
    async fn stalled_relay_needs_a_fresh_idr_without_blocking_other_windows() {
        let (tx, mut rx) = channel();
        tx.relay_budget(VideoPath::Relay(60));
        {
            let mut g = tx.shared.state.lock().unwrap();
            let t = Instant::now() - Duration::from_millis(550);
            g.flight.record(&frame(1, 1, true), t);
            g.flight.confirm(1, 1, t + Duration::from_millis(60));
            g.flight.record(&large(1, 2), t + Duration::from_millis(65));
        }
        assert!(tx.try_send(&frame(1, 3, false), true, VideoPath::Relay(60)));
        assert!(tx.try_send(&frame(1, 4, false), true, VideoPath::Relay(60)));
        assert!(tx.try_send(&frame(2, 1, true), true, VideoPath::Relay(60)));
        assert_eq!(rx.recv().await.unwrap().frame.window_id, 2);
        assert_eq!(tx.congestion_hint().await, 1);
        assert_eq!(tx.relay_budget(VideoPath::Relay(60)).max_bitrate_kbps, 100);
        assert!(!tx.try_send(&frame(1, 5, false), true, VideoPath::Relay(60)));
        assert!(tx.try_send(&frame(1, 6, true), true, VideoPath::Relay(60)));
        let fresh = rx.recv().await.unwrap();
        assert_eq!(fresh.frame.timestamp_us, 6);
        assert!(fresh.reset_stream);
    }

    #[tokio::test]
    async fn direct_upgrade_forgets_relay_backlog_and_does_not_require_an_echo() {
        let (tx, mut rx) = channel();
        tx.relay_budget(VideoPath::Relay(70));
        assert!(tx.try_send(&large(1, 1), true, VideoPath::Relay(70)));
        let first = rx.recv().await.unwrap();
        rx.record_write(&first, VideoPath::Relay(70));
        let report = tx.report_sink();
        report(&pb::RelayDelivery {
            estimated_kbps: 2000,
            ..Default::default()
        });
        assert!(tx.try_send(&frame(1, 2, false), true, VideoPath::Unmanaged));
        assert_eq!(rx.recv().await.unwrap().frame.timestamp_us, 2);
        assert_eq!(
            tx.shared
                .state
                .lock()
                .unwrap()
                .flight
                .confirm(1, 1, Instant::now()),
            None
        );
        drop(tx);
        assert!(rx.recv().await.is_none());
    }

    #[tokio::test]
    async fn path_switch_releases_a_waiting_window_in_order_without_a_new_frame() {
        let (tx, mut rx) = channel();
        tx.relay_budget(VideoPath::Relay(70));
        {
            let mut g = tx.shared.state.lock().unwrap();
            let t = Instant::now() - Duration::from_millis(210);
            g.flight.record(&frame(1, 0, true), t);
            g.flight.confirm(1, 0, t + Duration::from_millis(70));
            g.flight.record(&large(1, 1), t + Duration::from_millis(80));
        }
        assert!(tx.try_send(&frame(1, 2, false), true, VideoPath::Relay(70)));
        assert!(tx.try_send(&frame(1, 3, false), false, VideoPath::Unmanaged));
        assert!(tx.try_send(&frame(2, 4, true), true, VideoPath::Relay(70)));
        assert_eq!(rx.recv().await.unwrap().frame.window_id, 2);
        let (first, _) = tokio::join!(rx.recv(), async {
            tokio::task::yield_now().await;
            tx.relay_budget(VideoPath::Unmanaged);
        });
        assert_eq!(first.unwrap().frame.timestamp_us, 2);
        assert_eq!(rx.recv().await.unwrap().frame.timestamp_us, 3);
    }

    #[test]
    fn pressure_requires_sustained_inflation_and_resets_on_direct_or_idle() {
        let mut p = RelayPressure::default();
        let start = Instant::now();
        let mut sample = |t, rtt| p.observe(start + Duration::from_millis(t), rtt);
        assert!(!sample(0, Some(240)));
        assert!(!sample(500, Some(245)));
        assert!(!sample(600, Some(440)));
        assert!(!sample(700, Some(250)));
        assert!(!sample(800, Some(400)));
        assert!(!sample(999, Some(410)));
        assert!(sample(1000, Some(420)));
        assert!(!sample(2400, Some(440)));
        assert!(sample(2500, Some(460)));
        assert!(sample(4000, Some(480)));
        assert!(!sample(5500, Some(500)));
        assert!(!sample(5600, None));
        assert!(!sample(5900, Some(510)));
        assert!(!sample(6200, Some(510)));
        assert!(!sample(6300, Some(800)));
        assert!(!sample(8900, Some(820)));
        assert!(!sample(9200, Some(820)));
    }

    #[test]
    fn only_stale_wan_pframes_trigger_early_rejection() {
        let mut q = State::default();
        let now = Instant::now();
        let later = now + WAN_MAX_WAIT;
        assert!(q.push(&frame(1, 1, true), now, true, true));
        assert!(q.push(&frame(2, 2, false), now, true, true));
        assert!(q.push(&frame(1, 3, false), later, true, true));
        assert!(!q.push(&frame(2, 4, false), later, true, true));
        assert!(q.push(&frame(2, 5, false), later, true, false));
    }

    #[tokio::test]
    async fn recovery_supersedes_only_its_window_and_never_overtakes_its_idr() {
        let (tx, mut rx) = channel();
        for seq in 0..CAPACITY {
            assert!(tx.try_send(&frame(1, seq as u64, seq == 0), true, VideoPath::Unmanaged));
        }
        assert!(!tx.try_send(&frame(1, 12, false), true, VideoPath::Unmanaged));
        assert!(!tx.try_send(&frame(2, 13, false), true, VideoPath::Unmanaged));
        let mut hints = [tx.congestion_hint().await, tx.congestion_hint().await];
        hints.sort();
        assert_eq!(hints, [1, 2]);
        assert!(tx.try_send(&frame(2, 14, true), true, VideoPath::Unmanaged));
        assert!(tx.try_send(&frame(1, 15, true), true, VideoPath::Unmanaged));
        assert!(tx.try_send(&frame(1, 16, true), true, VideoPath::Unmanaged));
        assert!(tx.try_send(&frame(1, 17, false), true, VideoPath::Unmanaged));
        drop(tx);
        for seq in [14, 16, 17] {
            let p = rx.recv().await.unwrap();
            assert_eq!(p.frame.timestamp_us, seq);
            assert_eq!(p.reset_stream, seq != 17);
        }
        assert!(rx.recv().await.is_none());
    }

    #[tokio::test]
    async fn write_failure_discards_dependent_frames_and_recovers_without_more_capture() {
        let (tx, mut rx) = channel();
        tx.send(&frame(1, 1, true)).await.unwrap();
        tx.send(&frame(1, 2, false)).await.unwrap();
        tx.send(&frame(2, 3, true)).await.unwrap();
        let first = rx.recv().await.unwrap();
        rx.write_failed(first.frame.window_id);
        assert_eq!(tx.congestion_hint().await, 1);
        assert_eq!(rx.recv().await.unwrap().frame.timestamp_us, 3);
        assert!(!tx.try_send(&frame(1, 4, false), true, VideoPath::Unmanaged));
        assert!(tx.send(&frame(1, 5, false)).await.is_err());
        tx.send(&frame(1, 6, true)).await.unwrap();
        tx.send(&frame(1, 7, false)).await.unwrap();
        // The failure notification raced with an already queued replacement.
        rx.write_failed(1);
        assert_eq!(rx.recv().await.unwrap().frame.timestamp_us, 6);
        assert_eq!(rx.recv().await.unwrap().frame.timestamp_us, 7);
        assert!(tx.shared.state.lock().unwrap().pending_hints.is_empty());
    }

    #[test]
    fn a_second_loss_during_cooldown_is_deferred_and_a_new_idr_cancels_it() {
        let mut state = State::default();
        let start = Instant::now();
        state.lose_frame(7);
        assert_eq!(state.next_hint(start), Ok(7));
        state.lose_frame(7);
        let later = start + Duration::from_secs(1);
        assert_eq!(
            state.next_hint(later),
            Err(Some(Duration::from_millis(500)))
        );
        assert_eq!(state.next_hint(start + HINT_INTERVAL), Ok(7));
        state.lose_frame(7);
        assert!(state.push(&frame(7, 8, true), start + HINT_INTERVAL, true, true));
        assert_eq!(state.next_hint(start + HINT_INTERVAL * 2), Err(None));
    }

    #[tokio::test]
    async fn backpressure_is_bounded_and_waiters_wake_on_receiver_close() {
        let (tx, rx) = channel();
        for i in 0..CAPACITY + KEYFRAME_RESERVE {
            assert!(tx.try_send(&frame(i as u32, 0, true), true, VideoPath::Unmanaged));
        }
        assert!(!tx.try_send(&frame(99, 0, true), true, VideoPath::Unmanaged));
        assert!(!tx.try_send(&frame(99, 1, false), true, VideoPath::Unmanaged));
        assert_eq!(tx.congestion_hint().await, 99);
        let f = frame(99, 2, true);
        let mut waiting = std::pin::pin!(tx.send(&f));
        tokio::select! {
            biased;
            _ = &mut waiting => panic!("queue was full"),
            _ = tokio::task::yield_now() => {}
        }
        drop(rx);
        assert!(waiting.await.is_err());
    }
}
