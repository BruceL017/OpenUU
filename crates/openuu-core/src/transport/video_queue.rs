//! A single bounded backlog shared with the writer. Do not drain it into a second
//! batch: a recovery keyframe must be able to replace frames while a write stalls.
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, Notify};

use super::flight::{Flight, Permit};
use super::relay_rate::{RelayBudget, RelayRate};
use crate::error::{OpenUUError, Result};
use crate::protocol::{pb, VideoFrame};

const CAPACITY: usize = 12;
const KEYFRAME_RESERVE: usize = 4;
// About six frames at 30 Hz. Measure local queue residence, not capture PTS
// (which can reset when an encoder is recreated) or the network's base RTT.
const RELAY_MAX_WAIT: Duration = Duration::from_millis(200);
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

#[derive(Default)]
struct State {
    pressure: RelayPressure,
    flight: Flight,
    rate: RelayRate,
    frames: VecDeque<Pending>,
    need_keyframe: HashSet<u32>,
    last_hint: HashMap<u32, Instant>,
    pending_hints: HashSet<u32>,
}

impl State {
    fn lose_frame(&mut self, id: u32) {
        if self.need_keyframe.insert(id) {
            self.rate.congestion();
        }
        self.pending_hints.insert(id);
    }

    fn push(&mut self, frame: &VideoFrame, now: Instant, realtime: bool, is_relay: bool) -> bool {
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
                && is_relay
                && self.frames.iter().any(|p| {
                    p.frame.window_id == id
                        && !p.frame.is_keyframe()
                        && now.saturating_duration_since(p.queued_at) >= RELAY_MAX_WAIT
                })
            {
                return false;
            }
        }
        self.frames.push_back(Pending {
            frame: frame.clone(),
            reset_stream,
            queued_at: now,
            adaptive: realtime && is_relay && self.rate.active(now),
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
    pub fn relay_budget(&self, rtt: Option<u32>) -> RelayBudget {
        let mut state = self.shared.state.lock().unwrap();
        if rtt.is_none() {
            // A static desktop may have no new submission to wake a writer
            // waiting for feedback from a path that is no longer active.
            state.flight = Flight::default();
            self.shared.progress.notify_one();
        }
        state.rate.poll(Instant::now(), rtt)
    }

    pub fn estimated_kbps(&self) -> u32 {
        self.shared.state.lock().unwrap().rate.estimate()
    }

    // Do not clone the wake-up sender into the control reader: dropping a
    // session must still wake and terminate the video writer.
    pub fn report_sink(&self) -> impl Fn(&pb::RelayDelivery) + Send + 'static {
        let shared = Arc::clone(&self.shared);
        move |report| {
            let mut state = shared.state.lock().unwrap();
            state.rate.report(report.estimated_kbps);
            if let Some(pts) = report.received_timestamp_us {
                let now = Instant::now();
                if let Some((delay, bytes)) = state.flight.confirm(report.window_id, pts, now) {
                    state.rate.delivered(now, delay, bytes);
                    shared.progress.notify_one();
                }
            }
        }
    }

    pub fn try_send(&self, frame: &VideoFrame, realtime: bool, relay_rtt: Option<u32>) -> bool {
        if self.wake.is_closed() {
            return false;
        }
        let mut state = self.shared.state.lock().unwrap();
        let old_len = state.frames.len();
        let now = Instant::now();
        let adaptive = realtime && relay_rtt.is_some() && state.rate.active(now);
        let back_off = realtime && !adaptive && state.pressure.observe(now, relay_rtt);
        if !state.push(frame, now, realtime, relay_rtt.is_some()) {
            if realtime {
                state.lose_frame(frame.window_id);
                self.shared.congestion.notify_one();
            }
            return false;
        }
        if relay_rtt.is_none() && realtime {
            state.flight = Flight::default();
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
            if self.try_send(frame, false, None) {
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
                while i < state.frames.len() {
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
                    let permit = if pending.adaptive {
                        flight.permit(&pending.frame, now)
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

    pub fn record_write(&self, pending: &Pending, relay: Option<u32>) {
        let mut state = self.shared.state.lock().unwrap();
        if relay.is_none() {
            state.flight = Flight::default();
            return;
        }
        if !pending.adaptive {
            return;
        }
        if pending.reset_stream {
            state.flight.forget(pending.frame.window_id);
        }
        state.flight.record(&pending.frame, Instant::now());
    }

    pub fn write_failed(&self, id: u32) {
        let mut state = self.shared.state.lock().unwrap();
        state.flight.forget(id);
        state.write_failed(id);
        self.shared.space.notify_waiters();
        self.shared.congestion.notify_one();
    }
}

#[cfg(test)]
mod tests {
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
    fn relay_delivery_is_opt_in_and_pts_is_an_opaque_window_token() {
        let mut flight = Flight::default();
        let now = Instant::now();
        let at = |ms| now + Duration::from_millis(ms);
        flight.record(&large(1, 90), now);
        flight.record(&large(2, 90), now);
        flight.record(&large(1, 0), at(10));
        assert_eq!(flight.confirm(3, 90, at(20)), None);
        // Old clients do not echo PTS. Never wait for them.
        assert_eq!(flight.permit(&large(1, 91), at(40)), Permit::Send);
        assert_eq!(
            flight.confirm(1, 0, at(80)),
            Some((Duration::from_millis(70), 18 * 1024))
        );
        assert_eq!(flight.confirm(1, 90, at(85)), None);
        assert_eq!(flight.permit(&large(1, 1), at(200)), Permit::Send);
        assert!(matches!(
            flight.permit(&large(2, 91), at(200)),
            Permit::Wait(_)
        ));
        assert_eq!(
            flight.confirm(2, 90, at(215)),
            Some((Duration::from_millis(215), 18 * 1024))
        );
        assert_eq!(flight.permit(&large(2, 91), at(220)), Permit::Send);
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
            flight.permit(&delta, t + Duration::from_millis(330)),
            Permit::Wait(_)
        ));
        let done = t + Duration::from_millis(408);
        flight.confirm(1, 2, done);
        assert_eq!(flight.permit(&delta, done), Permit::Send);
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
            flight.permit(&frame(1, 44, false), t + Duration::from_millis(550)),
            Permit::Send
        );
        flight.record(&large(1, 44), t + Duration::from_millis(550));
        assert_eq!(
            flight.permit(&frame(1, 45, false), t + Duration::from_secs(3)),
            Permit::Send
        );
        assert_eq!(flight.confirm(1, 44, t + Duration::from_secs(3)), None);
    }

    #[tokio::test]
    async fn stalled_relay_needs_a_fresh_idr_without_blocking_other_windows() {
        let (tx, mut rx) = channel();
        tx.relay_budget(Some(60));
        {
            let mut g = tx.shared.state.lock().unwrap();
            let t = Instant::now() - Duration::from_millis(550);
            g.flight.record(&frame(1, 1, true), t);
            g.flight.confirm(1, 1, t + Duration::from_millis(60));
            g.flight.record(&large(1, 2), t + Duration::from_millis(65));
        }
        assert!(tx.try_send(&frame(1, 3, false), true, Some(60)));
        assert!(tx.try_send(&frame(1, 4, false), true, Some(60)));
        assert!(tx.try_send(&frame(2, 1, true), true, Some(60)));
        assert_eq!(rx.recv().await.unwrap().frame.window_id, 2);
        assert_eq!(tx.congestion_hint().await, 1);
        assert_eq!(tx.relay_budget(Some(60)).max_bitrate_kbps, 100);
        assert!(!tx.try_send(&frame(1, 5, false), true, Some(60)));
        assert!(tx.try_send(&frame(1, 6, true), true, Some(60)));
        let fresh = rx.recv().await.unwrap();
        assert_eq!(fresh.frame.timestamp_us, 6);
        assert!(fresh.reset_stream);
    }

    #[tokio::test]
    async fn direct_upgrade_forgets_relay_backlog_and_does_not_require_an_echo() {
        let (tx, mut rx) = channel();
        tx.relay_budget(Some(70));
        assert!(tx.try_send(&large(1, 1), true, Some(70)));
        let first = rx.recv().await.unwrap();
        rx.record_write(&first, Some(70));
        let report = tx.report_sink();
        report(&pb::RelayDelivery {
            estimated_kbps: 2000,
            ..Default::default()
        });
        assert!(tx.try_send(&frame(1, 2, false), true, None));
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
        tx.relay_budget(Some(70));
        {
            let mut g = tx.shared.state.lock().unwrap();
            let t = Instant::now() - Duration::from_millis(210);
            g.flight.record(&frame(1, 0, true), t);
            g.flight.confirm(1, 0, t + Duration::from_millis(70));
            g.flight.record(&large(1, 1), t + Duration::from_millis(80));
        }
        assert!(tx.try_send(&frame(1, 2, false), true, Some(70)));
        assert!(tx.try_send(&frame(1, 3, false), false, None));
        assert!(tx.try_send(&frame(2, 4, true), true, Some(70)));
        assert_eq!(rx.recv().await.unwrap().frame.window_id, 2);
        let (first, _) = tokio::join!(rx.recv(), async {
            tokio::task::yield_now().await;
            tx.relay_budget(None);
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
    fn only_stale_relay_pframes_trigger_early_rejection() {
        let mut q = State::default();
        let now = Instant::now();
        let later = now + RELAY_MAX_WAIT;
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
            assert!(tx.try_send(&frame(1, seq as u64, seq == 0), true, None));
        }
        assert!(!tx.try_send(&frame(1, 12, false), true, None));
        assert!(!tx.try_send(&frame(2, 13, false), true, None));
        let mut hints = [tx.congestion_hint().await, tx.congestion_hint().await];
        hints.sort();
        assert_eq!(hints, [1, 2]);
        assert!(tx.try_send(&frame(2, 14, true), true, None));
        assert!(tx.try_send(&frame(1, 15, true), true, None));
        assert!(tx.try_send(&frame(1, 16, true), true, None));
        assert!(tx.try_send(&frame(1, 17, false), true, None));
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
        assert!(!tx.try_send(&frame(1, 4, false), true, None));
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
            assert!(tx.try_send(&frame(i as u32, 0, true), true, None));
        }
        assert!(!tx.try_send(&frame(99, 0, true), true, None));
        assert!(!tx.try_send(&frame(99, 1, false), true, None));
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
