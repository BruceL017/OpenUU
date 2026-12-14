//! The receiver measures media delivery. Only the host sets encoder limits.
//! All time and inputs are explicit so path changes can be tested without I/O.
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

/// Per active window. All zeros release the transport limit on a direct path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct RelayBudget {
    pub max_long_edge: u32,
    pub max_fps: u32,
    pub max_bitrate_kbps: u32,
}

pub const RELAY_POLL_MS: u64 = 125;

// Estimated payload capacity, long edge, fps, target kbps. Leave room for
// audio/input, keyframes and encoder overshoot. Avoid a continuous stream of
// tiny format changes on platforms that have to restart the encoder.
const TIERS: &[(u32, u32, u32, u32)] = &[
    (0, 480, 6, 100),
    (255, 640, 8, 175),
    (490, 800, 11, 300),
    (825, 960, 15, 500),
    (1200, 960, 18, 750),
    (1750, 1280, 20, 1100),
    (2500, 1280, 22, 1500),
    (3100, 1440, 24, 2050),
    (4000, 1600, 28, 2700),
    (6700, 1920, 30, 4300),
    (8900, 1920, 30, 6000),
];
const START: usize = 5;
const NARROW: usize = 3; // 500 kbps
const IDLE: Duration = Duration::from_secs(2);
const PROBE_BACKOFF: Duration = Duration::from_secs(12);

/// One second of matched frame echoes. At 6 fps a single poll often has
/// no frame, and a small delta may never yield a packet-train estimate.
/// Only use this as evidence of keeping up, not as a capacity estimate.
#[derive(Default)]
struct FrameProgress(VecDeque<(Instant, u32, usize)>);

impl FrameProgress {
    fn record(&mut self, now: Instant, delay: Duration, bytes: usize) {
        if self.0.len() == 96 {
            self.0.pop_front();
        }
        self.0.push_back((now, delay.as_millis() as u32, bytes));
    }

    // On a cellular relay even the control messages can arrive in bursts.
    // A complete frame every few hundred ms, with no rising delay trend, is
    // enough to *try* a small step. This is not a throughput measurement.
    // Called after steady_kbps has aged out samples older than one second.
    fn relay_progress(&self, now: Instant) -> Option<u32> {
        let &(last, delay, _) = self.0.back()?;
        let &(start, first_delay, _) = self.0.front()?;
        if self.0.len() < 4
            || last.saturating_duration_since(start) < Duration::from_millis(550)
            || now.saturating_duration_since(last) > Duration::from_millis(300)
            || delay > 600
        {
            return None;
        }
        let mut best = [u32::MAX; 2];
        let mut prev = first_delay;
        let mut rising = true;
        let mut total = 0u64;
        let mut largest = 0;
        for &(t, ms, size) in &self.0 {
            let half = usize::from(now.saturating_duration_since(t) <= Duration::from_millis(500));
            best[half] = best[half].min(ms);
            if ms < prev {
                rising = false;
            }
            prev = ms;
            total += size as u64;
            largest = largest.max(size as u64);
        }
        if best[0] > 500
            || best[1] > 500
            || best[1] > best[0] + 80
            || delay > best[0] + 240
            || (rising && delay > first_delay.saturating_add(32))
        {
            return None;
        }
        Some(((total - largest) * 8 / 1000) as u32)
    }

    fn steady_kbps(&mut self, now: Instant, floor: u32, fps: u32) -> Option<u32> {
        self.0
            .retain(|(at, _, _)| now.saturating_duration_since(*at) <= Duration::from_secs(1));
        let &(last, delay, _) = self.0.back()?;
        if self.0.len() < 4
            || now.saturating_duration_since(last)
                > Duration::from_millis((2000 / u64::from(fps)).max(RELAY_POLL_MS))
            || last.saturating_duration_since(self.0.front()?.0) < Duration::from_millis(550)
            || delay > floor.saturating_add(100).max(350)
        {
            return None;
        }
        // Compare the best round trip in each half to tolerate ACK
        // batching, but reject growing queues and a late tail.
        let mut first = u32::MAX;
        let mut second = u32::MAX;
        let mut bytes = 0u64;
        let mut largest = 0;
        for &(at, ms, size) in &self.0 {
            if now.saturating_duration_since(at) > Duration::from_millis(500) {
                first = first.min(ms);
            } else {
                second = second.min(ms);
            }
            bytes += size as u64;
            largest = largest.max(size as u64);
        }
        // Discount the largest delta too. A single screen change on an
        // otherwise idle desktop is not a reason to keep probing.
        (second <= first.saturating_add(32)
            && second <= floor.saturating_add(65).max(180)
            && delay <= first.saturating_add(95))
        .then_some(((bytes - largest) * 8 / 1000) as u32)
    }
}

#[derive(Default)]
pub(super) struct RelayRate {
    direct_limited: bool,
    pub(super) prefer_detail: bool,
    last_relay_progress: Option<(Instant, u32)>,
    forward: Option<(Instant, Duration)>,
    queued_since: Option<Instant>,
    slow_resize: Option<Instant>,
    windows: HashMap<u32, Instant>,
    last_poll: Option<Instant>,
    last_change: Option<Instant>,
    last_report: Option<Instant>,
    last_quick_delivery: Option<Instant>,
    last_delivery: Option<Instant>,
    progress: FrameProgress,
    pending_kbps: Option<u32>,
    estimate: u32,
    tier: usize,
    higher: u8,
    lower: u8,
    floor: u32,
    prev_rtt: u32,
    elevated_since: Option<Instant>,
    stable_since: Option<(Instant, u32)>,
    lost: bool,
    emergency: bool,
    last_keyframe: Option<Instant>,
    bytes: u64,
    busy_since: Option<Instant>,
    failed_probe: Option<Instant>,
    probe_edge: Option<u32>,
    recovering: bool,
}

impl RelayRate {
    /// Non-adaptive Rust consumers keep the original congestion hints.
    pub fn active(&self, now: Instant) -> bool {
        self.last_poll
            .is_some_and(|t| now.saturating_duration_since(t) < IDLE)
    }

    pub fn submitted(&mut self, now: Instant, id: u32, bytes: usize, keyframe: bool) {
        if keyframe {
            self.last_keyframe = Some(now);
        }
        self.windows.insert(id, now);
        self.bytes += bytes as u64;
    }

    pub fn congestion(&mut self) {
        self.lost = true;
        self.higher = 0;
        self.busy_since = None;
    }

    /// The writer detected a severe delivery backlog. Do not wait out the
    /// normal post-change cooldown or trust feedback for pre-stall frames.
    pub fn emergency(&mut self) {
        self.emergency = true;
    }

    pub fn delivered(&mut self, now: Instant, delay: Duration, bytes: usize) {
        self.progress.record(now, delay, bytes);
        self.last_delivery = Some(now);
        let limit = self.floor.saturating_add(65).clamp(180, 350);
        if delay <= Duration::from_millis(u64::from(limit)) {
            self.last_quick_delivery = Some(now);
        }
    }

    pub fn relay_delivered(&mut self, now: Instant, extra: Duration, bytes: usize) {
        if self.forward.is_none() {
            // Do not mix full round trips with forward queue samples.
            self.progress = FrameProgress::default();
        }
        // Flight discounts an IDR to zero bytes. A large cost even at
        // 540p argues against another blind resize on a quiet desktop.
        if bytes == 0 && extra > Duration::from_millis(300) {
            self.slow_resize = Some(now);
        }
        let draining = self
            .forward
            .is_some_and(|(_, prev)| prev > extra + Duration::from_millis(20));
        self.forward = Some((now, extra));
        self.last_delivery = Some(now);
        self.progress.record(now, extra, bytes);
        if extra >= Duration::from_millis(135) && !draining {
            self.queued_since.get_or_insert(now);
            self.last_relay_progress = None;
        } else {
            self.queued_since = None;
            if extra <= Duration::from_millis(65) {
                self.last_quick_delivery = Some(now);
            }
        }
    }

    // Let the next budget update reach the encoder before a congestion
    // hint requests an expensive IDR at the previous resolution. Bound this
    // wait even if an adaptive consumer unexpectedly stops polling.
    pub fn hint_delay(&self, now: Instant) -> Option<Duration> {
        if !self.emergency || self.tier == 0 {
            return None;
        }
        let elapsed = now.saturating_duration_since(self.last_poll?);
        let max_wait = Duration::from_millis(RELAY_POLL_MS + 20);
        (elapsed < max_wait).then(|| max_wait - elapsed)
    }

    fn drained(&self, now: Instant) -> bool {
        self.tier < NARROW
            && self
                .last_quick_delivery
                .is_some_and(|t| now.saturating_duration_since(t) <= Duration::from_millis(550))
    }

    pub fn report(&mut self, kbps: u32) {
        if kbps > 0 {
            self.pending_kbps = Some(kbps.clamp(100, 30_000));
        }
    }

    pub fn estimate(&self) -> u32 {
        self.estimate
    }

    fn change(&mut self, now: Instant, tier: usize) {
        let failed = tier < self.tier && self.probe_edge.is_some();
        if failed {
            self.failed_probe = Some(now);
        }
        if failed || tier >= NARROW {
            self.recovering = false;
        }
        self.tier = tier;
        self.higher = 0;
        self.lower = 0;
        self.busy_since = None;
        self.last_change = Some(now);
        if !failed || self.probe_edge.is_some_and(|w| w >= TIERS[tier].1) {
            self.probe_edge = None;
        }
    }

    fn apply_delivery(
        &mut self,
        now: Instant,
        recent: bool,
        elevated: bool,
        steady_long_path: bool,
        changed_ago: Duration,
    ) {
        let target = TIERS
            .iter()
            .rposition(|t| self.estimate >= t.0)
            .unwrap_or(0);
        let threshold = TIERS[self.tier].0;
        let bitrate = TIERS[self.tier].3;
        if target < self.tier
            && self.estimate < threshold * 9 / 10
            && (self.estimate < 1100 || (recent && (elevated || self.estimate < threshold * 4 / 5)))
            && (self.tier >= START
                || elevated
                || (!steady_long_path && self.estimate < bitrate * 11 / 10))
        {
            self.higher = 0;
            self.lower = self.lower.saturating_add(1);
            // At low rates the first IDR and a few small frames alone
            // should not force a second resolution change.
            if self.tier >= START || elevated || self.lower >= 3 {
                self.change(now, target);
            }
        } else if target > self.tier && !elevated {
            self.lower = 0;
            self.higher = self.higher.saturating_add(1);
            if self.higher >= 2 && changed_ago >= Duration::from_millis(1500) {
                // Confirm that the recovered path can carry a normal
                // stream before jumping from a tiny stream to HD.
                let next = if self.tier < START {
                    target.min(START)
                } else {
                    target
                };
                self.change(now, next);
            }
        } else {
            self.lower = 0;
            self.higher = 0;
        }
    }

    // During a bitrate-only probe the encoder is still working with the
    // *old* pixel count. A 480px HEVC stream may not use 500 kbps even
    // on moving content. Don't demand that it do so before resizing.
    fn has_demand(&self, delivered_kbps: u32) -> bool {
        let current = TIERS[self.tier].3;
        let original = self
            .probe_edge
            .and_then(|edge| TIERS.iter().find(|t| t.1 == edge).map(|t| t.3));
        delivered_kbps >= original.unwrap_or(current).min(current) / 4
    }

    fn probe_next(&mut self, now: Instant, dt: u64, bytes: u64, confirmed: bool, fast: bool) {
        if !confirmed && (dt == 0 || bytes * 8 < dt * u64::from(TIERS[self.tier].3) / 2) {
            // At 6 fps every fourth 125 ms poll is empty.
            if bytes > 0
                || !self
                    .windows
                    .values()
                    .any(|t| now.saturating_duration_since(*t) < Duration::from_millis(250))
            {
                self.busy_since = None;
            }
            return;
        }
        let start = *self.busy_since.get_or_insert(now);
        // After a proven fast route drains, tiny frames may give no
        // measurement at all. Resume one step per second up to 500 kbps
        // without changing resolution. Older peers without echoes wait longer.
        let dwell = if self.recovering || confirmed { 1 } else { 2 };
        let retry = if self.tier < NARROW || fast {
            dwell
        } else if confirmed {
            2
        } else {
            4
        };
        // Permit one small probe out of the emergency tier when the
        // receiver keeps up again. Keep the full backoff on higher tiers.
        // Once the direct path has returned to baseline, a failed probe
        // during the previous dip should not pin the new path at 500 kbps.
        let backoff = if fast
            || ((self.tier == 0 || (confirmed && self.tier < NARROW)) && self.drained(now))
        {
            Duration::from_secs(3)
        } else {
            PROBE_BACKOFF
        };
        let dwell = if fast {
            Duration::from_millis(625)
        } else {
            Duration::from_secs(dwell)
        };
        if now.saturating_duration_since(start) < dwell
            || self
                .last_change
                .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(retry))
            || self
                .failed_probe
                .is_some_and(|t| now.saturating_duration_since(t) < backoff)
        {
            return;
        }
        let old_edge = (!fast && (self.tier < NARROW || confirmed))
            .then_some(self.probe_edge.unwrap_or(TIERS[self.tier].1));
        self.change(now, self.tier + 1);
        self.probe_edge = old_edge;
    }

    pub fn poll_direct(&mut self, now: Instant, ms: u32) -> RelayBudget {
        self.update(now, Some(ms), true)
    }

    pub fn poll(&mut self, now: Instant, rtt: Option<u32>) -> RelayBudget {
        self.update(now, rtt, false)
    }

    fn update(&mut self, now: Instant, rtt: Option<u32>, direct: bool) -> RelayBudget {
        let Some(ms) = rtt else {
            *self = Self::default();
            return RelayBudget::default();
        };
        let emergency = std::mem::take(&mut self.emergency);
        if !self.active(now) {
            *self = Self {
                prefer_detail: self.prefer_detail,
                // A slow handshake warrants a smaller first IDR. This is
                // only a starting point, never a cap on a high-RTT route.
                tier: match ms {
                    180.. => 1,
                    140.. => 2,
                    _ => START,
                },
                ..Self::default()
            };
        }
        let dt = self
            .last_poll
            .replace(now)
            .map_or(0, |t| now.saturating_duration_since(t).as_millis() as u64);
        let bytes = std::mem::take(&mut self.bytes);
        self.windows
            .retain(|_, t| now.saturating_duration_since(*t) < IDLE);
        let lost = std::mem::take(&mut self.lost);
        // A killed controller can leave the previous QUIC path reporting
        // a perfectly flat RTT until timeout. Once the peer has opted in,
        // never interpret silence as spare bandwidth for a new probe.
        let silent = self
            .last_delivery
            .is_some_and(|t| now.saturating_duration_since(t) >= IDLE);
        // A route change can permanently raise the base RTT. Re-learn it
        // after an idle interval or sustained stability, never during a climb.
        if self
            .stable_since
            .is_none_or(|(_, base)| ms.abs_diff(base) > 12)
            || lost
        {
            self.stable_since = Some((now, ms));
        }
        if ms > 0
            && (self.floor == 0
                || ms < self.floor
                || self.windows.is_empty()
                || self.stable_since.is_some_and(|(t, _)| {
                    now.saturating_duration_since(t) >= Duration::from_secs(5)
                }))
        {
            self.floor = ms;
            self.stable_since = Some((now, ms));
        }
        let growth = ms.saturating_sub(self.prev_rtt);
        self.prev_rtt = ms;
        let over = ms.saturating_sub(self.floor);
        // The transport RTT can remain inflated for seconds after the
        // backlog drains. Recent full-frame round trips are fresher evidence
        // for resuming low-rate probes. A new writer stall always wins.
        let delivered_kbps = self
            .progress
            .steady_kbps(now, self.floor, TIERS[self.tier].2);
        // Don't let one empty 125 ms poll on a 6 fps stream or one noisy
        // RTT sample undo a whole probe. Real stalls invalidate this credit.
        if lost || emergency {
            self.last_relay_progress = None;
        } else if !direct {
            if let Some(kbps) = self.progress.relay_progress(now) {
                self.last_relay_progress = Some((now, kbps));
            }
        }
        let relay_progress = self
            .last_relay_progress
            .filter(|(at, _)| {
                !direct
                    && now.saturating_duration_since(*at) <= Duration::from_millis(375)
                    && self.last_delivery.is_some_and(|last| {
                        now.saturating_duration_since(last) <= Duration::from_millis(330)
                    })
            })
            .map(|(_, kbps)| kbps);
        let forward = self.forward.filter(|(at, _)| {
            !direct && now.saturating_duration_since(*at) < Duration::from_millis(400)
        });
        let clear = forward.is_some_and(|(_, extra)| extra <= Duration::from_millis(85));
        let queued = forward.is_some_and(|(at, _)| {
            self.queued_since.is_some_and(|since| {
                at.saturating_duration_since(since) >= Duration::from_millis(125)
            })
        });
        let keeping_up = (delivered_kbps.is_some() || relay_progress.is_some())
            && !lost
            && !emergency
            && forward.is_none_or(|_| clear);
        // At 480x270 a whole HEVC delta can fit in one datagram. A bitrate
        // probe alone may never make those deltas bigger. For manual High
        // allow confirmed static content to recover to a legible size too.
        let slow_resize = self
            .slow_resize
            .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(30));
        let detail_limit = if slow_resize {
            TIERS[NARROW].1
        } else {
            TIERS[START].1
        };
        let small_stream = relay_progress.is_some_and(|kbps| {
            (self.prefer_detail && self.probe_edge.unwrap_or(TIERS[self.tier].1) < detail_limit)
                || (kbps >= 8 && self.tier < NARROW)
        });
        let demand = keeping_up
            && (small_stream
                || self.has_demand(delivered_kbps.or(relay_progress).unwrap_or_default()));
        let drained = if forward.is_some() {
            !queued
        } else {
            self.drained(now) || keeping_up
        };
        let elevated = queued || (!drained && over >= 35.max(self.floor / 3));
        let changed_ago = self
            .last_change
            .map_or(Duration::MAX, |t| now.saturating_duration_since(t));
        let recent = self
            .last_report
            .is_some_and(|t| now.saturating_duration_since(t) < IDLE);
        let sample = self.pending_kbps.take();
        if let Some(rate) = sample {
            self.recovering = false;
            self.last_report = Some(now);
            self.estimate = if !recent || rate < self.estimate * 2 / 3 {
                rate
            } else {
                (self.estimate * 2 + rate) / 3
            };
        }
        // A sharp RTT increase can reach us before the next receiver report.
        // Do not keep cutting while an earlier backlog is draining.
        let sustained = if elevated {
            let since = *self.elevated_since.get_or_insert(now);
            now.saturating_duration_since(since) >= Duration::from_millis(250)
        } else {
            self.elevated_since = None;
            false
        };
        // A periodic IDR can lift one RTT sample on a healthy route. Give
        // its burst time to drain unless the queue has grown substantially.
        let idr_burst = over < 80
            && self
                .last_keyframe
                .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(450));
        let spike = elevated && growth >= 23 && !idr_burst;
        let pressure = (queued
            || spike
            || (sustained && (growth > 0 || changed_ago >= Duration::from_secs(2))))
            && bytes > 0
            && changed_ago >= Duration::from_millis(900);
        // One medium-rate IDR on a 2 Mbps path can add ~220 ms briefly.
        // Real delivery stalls signalled by the writer have no RTT guard.
        let severe = emergency
            || (queued && forward.is_some_and(|(_, extra)| extra >= Duration::from_millis(300)))
            || (!drained
                && !self.windows.is_empty()
                && over >= 320.max(self.floor / 2)
                && growth >= 40);
        // A healthy hole-punched path keeps the viewer's own quality
        // settings. Do not treat a high but flat cellular RTT or one slow
        // packet train as congestion. Start adapting on actual pressure.
        if direct && !self.direct_limited {
            if !severe && !lost && !(pressure && sustained) {
                return RelayBudget::default();
            }
            self.direct_limited = true;
            self.tier = TIERS
                .iter()
                .rposition(|t| self.estimate >= t.0)
                .unwrap_or_default()
                .max(START);
        }
        if severe {
            // At the minimum tier another RTT-only spike cannot lower the
            // encoder further. Keep collecting the one-second ACK window.
            // Otherwise spikes 500 ms apart can prevent recovery forever.
            if emergency || self.tier != 0 || direct {
                self.progress = FrameProgress::default();
            }
            self.last_quick_delivery = None;
            self.recovering |= self.tier >= START && self.estimate >= TIERS[START].0;
            self.last_report = None;
            self.estimate = 0;
            self.change(now, 0);
        } else if (lost && changed_ago >= Duration::from_millis(400)) || pressure {
            let steps = if queued {
                2
            } else if !lost && self.probe_edge.is_some() && over < 140 {
                1
            } else if lost || spike || over >= 90 {
                3
            } else {
                1
            };
            self.change(now, self.tier.saturating_sub(steps));
        } else {
            if !recent || elevated {
                self.higher = 0;
                self.lower = 0;
            }
            // Small trains can be ACK-clocked on long routes. When the
            // route stays flat, do not let those trains pin a tiny stream
            // below its own sending rate. A climbing RTT always wins.
            let steady_long_path = self.floor >= 300
                && over <= 12
                && self.tier < START
                && self.estimate * 2 >= TIERS[self.tier].3;
            // Short ACK-clocked trains can underestimate throughput.
            // Avoid immediately undoing a successful probe when the
            // measured path still has a margin over the new bitrate.
            let healthy_detail = clear && self.prefer_detail && !lost && !emergency;
            let detail_room = healthy_detail
                && (self.tier == 0
                    || self.estimate >= (TIERS[self.tier].3 * 11 / 10).max(TIERS[1].0)
                    || (!recent
                        && sample.is_none()
                        && delivered_kbps.is_some_and(|k| k > self.estimate)));
            if sample.is_some() {
                if (detail_room || (keeping_up && self.estimate >= TIERS[self.tier].3 * 11 / 10))
                    && self.estimate < TIERS[self.tier].0
                {
                    self.lower = 0;
                    self.higher = 0;
                } else {
                    self.apply_delivery(now, recent, elevated, steady_long_path, changed_ago);
                }
            }
            // Tiny frame trains can underestimate a healthy route. Probe
            // only if reports stopped or the next bitrate has headroom.
            let headroom = (recent || sample.is_some())
                && self.tier < START
                && self.lower == 0
                && self.higher == 0
                && ((steady_long_path && forward.is_none())
                    || self.estimate >= TIERS[self.tier + 1].3 * 11 / 10);
            // Sparse reports expire for smoothing before they stop being
            // useful as a warning against a blind probe on a narrow link.
            // A weak sample predating a recovery shouldn't hold a drained
            // 175 kbps stream down for twelve seconds. Only re-test the
            // bitrate here. A failed test must wait before another attempt.
            let retry_low = self.tier < 2
                && clear
                && demand
                && self
                    .failed_probe
                    .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(7));
            let too_slow = self.tier < START
                && self.estimate < TIERS[self.tier + 1].3
                && self.last_report.is_some_and(|t| {
                    now.saturating_duration_since(t)
                        < if retry_low {
                            Duration::from_secs(3)
                        } else {
                            PROBE_BACKOFF
                        }
                });
            let no_report = !recent
                && sample.is_none()
                && !too_slow
                && (self.tier >= NARROW || drained || over <= 12);
            let confirmed = demand;
            // The jump to 1080p costs a large IDR and another 1.6 Mbps.
            // Require the normal two capacity reports for that jump.
            let measured_room = self.tier >= START
                && self.tier + 1 < TIERS.len()
                && (recent || sample.is_some())
                && self.estimate >= TIERS[self.tier + 1].3 * 12 / 10;
            // Small UDP frames may never span enough reads for a bandwidth
            // estimate. After a drop, probe one step at a time when both the
            // path RTT and the last complete frame are close to baseline.
            let fast = direct
                && confirmed
                && over <= 22
                && self
                    .progress
                    .0
                    .back()
                    .is_some_and(|&(_, delay, _)| delay <= self.floor.saturating_add(40));
            let probe = if self.last_delivery.is_some() {
                confirmed
                    && TIERS[self.tier].1 < 1600
                    && (no_report || headroom || measured_room || detail_room)
            } else {
                no_report || headroom
            };
            if !silent
                && !lost
                && !elevated
                && probe
                && self.tier + 1 < TIERS.len()
                && (self.tier < NARROW || self.probe_edge.is_none() || fast)
            {
                self.probe_next(now, dt, bytes, confirmed, fast);
            } else {
                self.busy_since = None;
            }
        }
        // Probing at a new resolution would spend the extra capacity on an
        // IDR before we even know whether the higher bitrate is sustainable.
        let measured = (recent || sample.is_some()) && self.estimate >= TIERS[self.tier].0;
        let proven = (self.tier >= NARROW || (small_stream && self.tier >= 2)) && demand;
        let ready = proven || (measured && (self.last_delivery.is_none() || keeping_up));
        let hold = if proven && self.tier < START {
            1250
        } else {
            2000
        };
        if self.probe_edge.is_some()
            && !elevated
            && self.lower == 0
            && ready
            && self
                .last_change
                .is_some_and(|t| now.saturating_duration_since(t) >= Duration::from_millis(hold))
        {
            // Releasing the size limit causes a fresh IDR. Give it the
            // same RTT grace as a measured format change. An actual
            // delivery stall still overrides this cooldown immediately.
            if self.probe_edge != Some(TIERS[self.tier].1) {
                self.last_change = Some(now);
            }
            self.probe_edge = None;
            if proven {
                self.failed_probe = None;
            }
        }
        if direct
            && !elevated
            && !lost
            && !severe
            && !pressure
            && self.tier >= TIERS.len() - 2
            && self.probe_edge.is_none()
            && (keeping_up || self.last_delivery.is_none())
            && self
                .last_change
                .is_some_and(|t| now.saturating_duration_since(t) >= Duration::from_secs(2))
        {
            self.direct_limited = false;
            return RelayBudget::default();
        }
        let kbps = (TIERS[self.tier].3 / self.windows.len().max(1) as u32).max(TIERS[0].3);
        let &(_, max_long_edge, max_fps, _) = TIERS.iter().rev().find(|t| t.3 <= kbps).unwrap();
        RelayBudget {
            max_long_edge: self.probe_edge.unwrap_or(max_long_edge).min(max_long_edge),
            max_fps,
            max_bitrate_kbps: kbps,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Path {
        start: Instant,
        rate: RelayRate,
    }

    impl Path {
        fn new() -> Self {
            let start = Instant::now();
            let mut rate = RelayRate::default();
            rate.poll(start, Some(80));
            Self { start, rate }
        }
        fn frame(&mut self, ms: u64, rtt: u32, feedback: u32) -> RelayBudget {
            let now = self.start + Duration::from_millis(ms);
            self.rate.submitted(now, 1, 20_000, false);
            self.rate.report(feedback);
            self.rate.poll(now, Some(rtt))
        }
    }

    #[test]
    fn direct_resumes_after_a_failed_probe_only_with_fresh_progress() {
        let start = Instant::now();
        let mut rate = RelayRate::default();
        rate.poll_direct(start, 95);
        rate.direct_limited = true;
        rate.tier = NARROW;
        rate.failed_probe = Some(start);
        let mut budget = RelayBudget::default();
        for i in 1..=32 {
            let now = start + Duration::from_millis(125 * i);
            rate.submitted(now, 1, 7000, false);
            rate.delivered(now, Duration::from_millis(112), 7000);
            budget = rate.poll_direct(now, 99);
            if i < 24 {
                assert_eq!(budget.max_bitrate_kbps, 500);
            }
        }
        assert!(budget.max_bitrate_kbps > 500);
    }

    #[test]
    fn high_stable_rtt_does_not_limit_direct_and_recovery_releases_the_cap() {
        let start = Instant::now();
        let mut rate = RelayRate::default();
        let mut budget = rate.poll_direct(start, 200);
        for i in 1..=20 {
            assert_eq!(budget, RelayBudget::default());
            let now = start + Duration::from_millis(i * 125);
            rate.submitted(now, 1, 12_000, false);
            rate.report(325);
            budget = rate.poll_direct(now, if i == 10 { 310 } else { 200 });
        }
        assert_eq!(budget, RelayBudget::default());
        rate.emergency();
        assert_eq!(
            rate.poll_direct(start + Duration::from_millis(2625), 205)
                .max_bitrate_kbps,
            100
        );
        for i in 22..=72 {
            let now = start + Duration::from_millis(i * 125);
            rate.submitted(now, 1, 5000, false);
            rate.delivered(now, Duration::from_millis(210), 5000);
            rate.report(9500);
            budget = rate.poll_direct(now, 205);
        }
        assert_eq!(budget, RelayBudget::default());
    }

    #[test]
    fn confirms_recovery_but_cuts_immediately_when_delivery_falls() {
        let mut p = Path::new();
        let startup = p.frame(375, 85, 5000);
        assert_eq!(startup.max_long_edge, 1280);
        let healthy = p.frame(750, 85, 5000);
        assert_eq!(
            healthy,
            RelayBudget {
                max_long_edge: 1600,
                max_fps: 28,
                max_bitrate_kbps: 2700,
            }
        );
        for t in (1125..3000).step_by(375) {
            assert_eq!(p.frame(t, 86, 3920), healthy);
        }
        let low = p.frame(3000, 89, 1800);
        assert_eq!(low.max_bitrate_kbps, 1100);
        assert_eq!(p.frame(3375, 90, 5000), low);
        for t in (3750..6000).step_by(375) {
            p.frame(t, 84, 5000);
        }
        assert_eq!(p.frame(6000, 81, 5000), healthy);
    }

    #[test]
    fn slow_handshake_limits_the_first_idr_not_the_steady_rate() {
        let start = Instant::now();
        for (rtt, initial) in [(101, 1100), (165, 300), (230, 175), (660, 175)] {
            let mut rate = RelayRate::default();
            assert_eq!(rate.poll(start, Some(rtt)).max_bitrate_kbps, initial);
            let mut p = Path { start, rate };
            assert_eq!(p.frame(375, rtt, 5000).max_bitrate_kbps, initial);
            for t in (750..=2625).step_by(375) {
                p.frame(t, rtt, 5000);
            }
            assert_eq!(p.frame(3000, rtt, 5000).max_bitrate_kbps, 2700);
        }
    }

    #[test]
    fn delivery_backlog_overrides_cooldown_and_stale_reports() {
        let mut p = Path::new();
        p.frame(375, 80, 5000);
        assert_eq!(p.frame(750, 80, 5000).max_bitrate_kbps, 2700);
        p.rate.emergency();
        let floor = p.frame(875, 80, 5000);
        assert_eq!(floor.max_bitrate_kbps, 100);
        assert_eq!((floor.max_long_edge, floor.max_fps), (480, 6));
        assert_eq!(p.rate.estimate(), 0);
        assert_eq!(p.frame(1250, 80, 5000), floor);
        assert_eq!(p.frame(1625, 80, 5000), floor);
        assert_eq!(p.frame(2375, 80, 5000).max_bitrate_kbps, 1100);
        // A growing queue can be visible in RTT before a delivery report.
        assert_eq!(p.frame(2500, 450, 0), floor);
        p.rate.emergency();
        let now = p.start + Duration::from_millis(2625);
        assert_eq!(p.rate.poll(now, None), RelayBudget::default());
        assert_eq!(p.rate.poll(now, Some(80)).max_bitrate_kbps, 1100);
    }

    #[test]
    fn moderate_drop_does_not_turn_the_replacement_idr_into_a_stall() {
        let mut p = Path::new();
        p.frame(375, 90, 5000);
        p.frame(750, 90, 5000);
        let reduced = p.frame(2000, 166, 2189);
        assert_eq!(reduced.max_bitrate_kbps, 1100);
        p.rate
            .submitted(p.start + Duration::from_millis(2005), 1, 32768, true);
        assert_eq!(p.frame(2375, 310, 2191), reduced);
        assert_eq!(p.frame(2750, 140, 2100), reduced);
    }

    #[test]
    fn short_trains_on_a_flat_long_route_can_still_probe() {
        let mut p = Path::new();
        p.rate = RelayRate::default();
        p.rate.poll(p.start, Some(620));
        let mut budget = RelayBudget::default();
        for t in (125..=5500).step_by(125) {
            let report = if t % 375 != 0 {
                0
            } else if t < 2400 {
                126
            } else {
                346
            };
            budget = p.frame(t, 614, report);
            assert!(budget.max_bitrate_kbps >= 175);
        }
        assert_eq!(budget.max_bitrate_kbps, 500);
    }

    #[test]
    fn weak_link_probes_do_not_restart_a_640_pixel_encoder_repeatedly() {
        let mut p = Path::new();
        p.rate = RelayRate::default();
        let initial = p.rate.poll(p.start, Some(230));
        assert_eq!(initial.max_bitrate_kbps, 175);
        for t in (125..=2000).step_by(125) {
            assert_eq!(p.frame(t, 145, 0), initial);
        }
        let probe = p.frame(2125, 145, 0);
        assert_eq!(probe.max_bitrate_kbps, 300);
        assert_eq!(probe.max_long_edge, initial.max_long_edge);
        for (t, rate) in [(2500, 270), (2875, 260), (3250, 275)] {
            assert_eq!(p.frame(t, 145, rate).max_long_edge, initial.max_long_edge);
        }
        for t in (3375..=15000).step_by(125) {
            assert_eq!(p.frame(t, 145, 0), initial);
        }
    }

    #[test]
    fn sparse_frames_can_recover_without_feedback_at_six_fps() {
        let mut p = Path::new();
        p.rate.emergency();
        let initial = p.rate.poll(p.start, Some(80));
        let mut current = initial;
        for n in 1..=36 {
            let now = p.start + Duration::from_millis(n * RELAY_POLL_MS);
            if n % 4 != 0 {
                p.rate.submitted(now, 1, 2083, false);
            }
            current = p.rate.poll(now, Some(80));
            if n == 26 {
                assert_eq!(current.max_bitrate_kbps, 175);
            }
        }
        assert_eq!(current.max_bitrate_kbps, 300);
        assert_eq!(current.max_long_edge, initial.max_long_edge);
        assert_eq!(p.frame(4625, 80, 0).max_long_edge, initial.max_long_edge);
        assert_eq!(p.frame(6375, 80, 540).max_long_edge, 800);
    }

    #[test]
    fn expired_weak_sample_still_delays_an_unmeasured_upgrade() {
        let mut p = Path::new();
        let low = p.frame(375, 82, 270);
        assert_eq!(low.max_bitrate_kbps, 175);
        for t in (500..12000).step_by(125) {
            assert_eq!(p.frame(t, 82, 0), low);
        }
    }

    #[test]
    fn drained_fast_route_reaches_measurable_frames_without_a_new_idr() {
        let mut p = Path::new();
        p.frame(375, 80, 5000);
        p.frame(750, 80, 5000);
        p.rate.emergency();
        let low = p.frame(875, 400, 0);
        for t in (1000..3000).step_by(125) {
            assert_eq!(p.frame(t, 350, 0), low);
        }
        for t in (3000..6500).step_by(125) {
            let b = p.frame(t, 80, 0);
            assert_eq!(b.max_long_edge, low.max_long_edge);
            assert!(b.max_bitrate_kbps <= 500);
        }
        assert_eq!(p.frame(6500, 80, 0).max_bitrate_kbps, 500);
    }

    #[test]
    fn a_failed_probe_can_leave_emergency_after_fresh_delivery_evidence() {
        let mut p = Path::new();
        p.rate.probe_edge = Some(480);
        p.rate.emergency();
        assert!(p.rate.hint_delay(p.start).is_some());
        assert!(p
            .rate
            .hint_delay(p.start + Duration::from_millis(160))
            .is_none());
        assert_eq!(p.frame(125, 280, 0).max_bitrate_kbps, 100);
        assert!(p.rate.hint_delay(p.start).is_none());
        for t in (250..3125).step_by(125) {
            p.rate.delivered(
                p.start + Duration::from_millis(t),
                Duration::from_millis(105),
                1800,
            );
            assert_eq!(p.frame(t, 270, 0).max_bitrate_kbps, 100);
        }
        let recovered = p.frame(3125, 270, 0);
        assert_eq!(recovered.max_bitrate_kbps, 175);
        assert_eq!(recovered.max_long_edge, 480);
    }

    #[test]
    fn a_force_closed_receiver_never_triggers_a_blind_upgrade() {
        let mut p = Path::new();
        p.rate.delivered(p.start, Duration::from_millis(90), 1800);
        p.rate.emergency();
        for t in (125..20_000).step_by(125) {
            assert_eq!(p.frame(t, 80, 0).max_bitrate_kbps, 100);
        }
        for t in (20_000..22_125).step_by(125) {
            p.rate.delivered(
                p.start + Duration::from_millis(t),
                Duration::from_millis(80),
                1800,
            );
            p.frame(t, 80, 0);
        }
        assert_eq!(p.frame(22_125, 80, 0).max_bitrate_kbps, 175);
    }

    #[test]
    fn uneven_video_on_a_jittery_relay_recovers_without_packet_trains() {
        let mut p = Path::new();
        p.rate.emergency();
        let mut budget = p.frame(125, 330, 0);
        assert_eq!(budget.max_long_edge, 480);
        let mut first_probe = None;
        for i in 2..=96 {
            let now = p.start + Duration::from_millis(i * RELAY_POLL_MS);
            // Six frames per second. Alternate large and small deltas, with
            // no packet train long enough to produce a capacity report.
            if i % 4 != 0 {
                let bytes = budget.max_bitrate_kbps as usize * [0, 20, 4, 18][i as usize % 4];
                p.rate.submitted(now, 1, bytes, false);
                p.rate
                    .delivered(now, Duration::from_millis(155 + (i % 3) * 11), bytes);
            }
            budget = p.rate.poll(now, Some([290, 350, 403, 312][i as usize % 4]));
            if budget.max_bitrate_kbps > 100 {
                first_probe.get_or_insert(budget);
            }
        }
        assert_eq!(first_probe.unwrap().max_long_edge, 480);
        assert!(budget.max_long_edge >= 1280, "{budget:?}");
        assert_eq!(p.rate.estimate(), 0);
    }

    #[test]
    fn manual_relay_uses_forward_progress_but_still_cuts_a_real_queue() {
        let mut p = Path::new();
        p.rate.prefer_detail = true;
        p.rate.emergency();
        let mut budget = p.frame(125, 340, 0);
        for i in 2..=144 {
            let now = p.start + Duration::from_millis(i * RELAY_POLL_MS);
            let bytes = budget.max_bitrate_kbps as usize * 15;
            p.rate.submitted(now, 1, bytes, false);
            p.rate
                .relay_delivered(now, Duration::from_millis(i % 25), bytes);
            if i == 6 {
                // A short train at startup, then no packet train.
                p.rate.report(149);
            }
            budget = p.rate.poll(now, Some([375, 210, 560, 325][i as usize % 4]));
        }
        assert!(budget.max_long_edge >= 1280, "{budget:?}");
        for (t, queue) in [(18125, 170), (18250, 365)] {
            let now = p.start + Duration::from_millis(t);
            p.rate
                .relay_delivered(now, Duration::from_millis(queue), 2000);
            budget = p.frame(t, 320, 5000);
        }
        assert_eq!(budget.max_long_edge, 480);
    }

    #[test]
    fn original_quality_recovers_a_compressible_desktop_despite_jitter() {
        let mut p = Path::new();
        p.rate.prefer_detail = true;
        p.rate.emergency();
        let mut budget = p.frame(125, 380, 0);
        for i in 2..=144 {
            let now = p.start + Duration::from_millis(i * RELAY_POLL_MS);
            // About 6 fps and 4–25 kbps on the phone, with no packet trains.
            if i % 4 != 0 {
                let bytes = [0, 460, 90, 205][i as usize % 4];
                p.rate.submitted(now, 1, bytes, false);
                let ms = [290, 418, 360, 288, 335, 452][i as usize % 6];
                p.rate.delivered(now, Duration::from_millis(ms), bytes);
            }
            budget = p.rate.poll(now, Some([326, 470, 290, 510][i as usize % 4]));
        }
        assert_eq!(budget.max_long_edge, 1280, "{budget:?}");
        assert_eq!(p.rate.estimate(), 0);
        p.rate.emergency();
        assert_eq!(p.frame(18125, 450, 0).max_long_edge, 480);
        for t in (18250..26000).step_by(125) {
            assert_eq!(p.frame(t, 420, 0).max_long_edge, 480);
        }
    }

    #[test]
    fn small_compressible_frames_can_finish_a_bitrate_only_probe() {
        let mut p = Path::new();
        p.rate.emergency();
        let mut b = p.frame(125, 310, 0);
        for i in 2..=64 {
            let now = p.start + Duration::from_millis(i * RELAY_POLL_MS);
            // Roughly 40 kbps at 480x270. Even after raising the cap,
            // the low pixel count still limits the size of each delta.
            if i % 4 != 0 {
                p.rate.submitted(now, 1, 850, false);
                p.rate.delivered(now, Duration::from_millis(120), 850);
            }
            b = p.rate.poll(now, Some(310));
        }
        assert_eq!(b.max_long_edge, 960);
        assert_eq!(b.max_bitrate_kbps, 500);
    }

    #[test]
    fn resizing_after_a_probe_allows_the_first_idr_to_drain() {
        let mut p = Path::new();
        p.rate.tier = NARROW;
        p.rate.probe_edge = Some(480);
        p.rate.last_change = Some(p.start);
        for i in 1..=10 {
            let now = p.start + Duration::from_millis(i * RELAY_POLL_MS);
            p.rate.delivered(now, Duration::from_millis(105), 7500);
            p.frame(i * RELAY_POLL_MS, 95, 0);
        }
        assert_eq!(p.rate.probe_edge, None);
        p.rate
            .submitted(p.start + Duration::from_millis(1260), 1, 18_432, true);
        assert_eq!(p.frame(1650, 200, 0).max_long_edge, 960);
        p.rate.emergency();
        assert_eq!(p.frame(1775, 220, 0).max_long_edge, 480);
    }

    #[test]
    fn five_megabit_reports_do_not_trigger_repeated_1080p_probes() {
        let mut p = Path::new();
        for i in 1..=160 {
            let now = p.start + Duration::from_millis(i * RELAY_POLL_MS);
            p.rate.delivered(now, Duration::from_millis(96), 38_000);
            let b = p.frame(i * RELAY_POLL_MS, 90, if i % 3 == 0 { 5400 } else { 0 });
            if i >= 6 {
                assert_eq!((b.max_long_edge, b.max_bitrate_kbps), (1600, 2700));
            }
        }
    }

    #[test]
    fn sustained_frame_echoes_use_headroom_between_measured_tiers() {
        let mut p = Path::new();
        for i in 1..=80 {
            let now = p.start + Duration::from_millis(i * RELAY_POLL_MS);
            p.rate.delivered(now, Duration::from_millis(95), 15_000);
            let b = p.frame(i * RELAY_POLL_MS, 90, if i % 3 == 0 { 1900 } else { 0 });
            if i > 24 {
                assert_eq!(b.max_bitrate_kbps, 1500);
            }
        }
        // No collection of old confirmations may mask a new stall.
        p.rate.emergency();
        assert_eq!(p.frame(10_125, 90, 5000).max_bitrate_kbps, 100);
        for i in 82..120 {
            assert_eq!(p.frame(i * RELAY_POLL_MS, 90, 0).max_bitrate_kbps, 100);
        }
    }

    #[test]
    fn idle_delta_frames_and_a_single_large_burst_do_not_probe() {
        let mut p = Path::new();
        p.rate.emergency();
        for i in 1..=120 {
            let now = p.start + Duration::from_millis(i * RELAY_POLL_MS);
            let bytes = if i == 30 { 18_000 } else { 90 };
            p.rate.delivered(now, Duration::from_millis(95), bytes);
            assert_eq!(p.frame(i * RELAY_POLL_MS, 90, 0).max_bitrate_kbps, 100);
        }
    }

    #[test]
    fn rising_echo_delay_or_a_single_ack_batch_is_not_steady_delivery() {
        let start = Instant::now();
        let mut rising = FrameProgress::default();
        let mut burst = FrameProgress::default();
        for i in 0..=8 {
            let now = start + Duration::from_millis(i * RELAY_POLL_MS);
            rising.record(now, Duration::from_millis(75 + i * 12), 12_000);
            burst.record(start, Duration::from_millis(85), 12_000);
        }
        assert_eq!(
            rising.steady_kbps(start + Duration::from_secs(1), 80, 6),
            None
        );
        assert_eq!(burst.steady_kbps(start, 80, 6), None);
    }

    #[test]
    fn periodic_keyframe_does_not_persistently_lower_the_budget() {
        let mut p = Path::new();
        let initial = p.frame(250, 80, 2000);
        let now = p.start + Duration::from_millis(400);
        p.rate.submitted(now, 1, 25_000, true);
        assert_eq!(p.frame(625, 125, 2000), initial);
        assert_eq!(p.frame(750, 91, 2000), initial);
        assert_eq!(p.frame(875, 83, 2000), initial);
        assert!(p.frame(1125, 130, 2000).max_fps < initial.max_fps);
    }

    #[test]
    fn windows_share_capacity_and_direct_paths_reset_history() {
        let mut p = Path::new();
        p.frame(375, 82, 5000);
        let full = p.frame(750, 81, 5000);
        p.rate
            .submitted(p.start + Duration::from_millis(800), 2, 4000, false);
        let half = p.frame(875, 82, 5000);
        assert_eq!(2 * half.max_bitrate_kbps, full.max_bitrate_kbps);
        assert!(half.max_long_edge < full.max_long_edge && half.max_fps < full.max_fps);
        for t in (1000..3000).step_by(125) {
            p.frame(t, 82, 5000);
        }
        assert_eq!(p.frame(3000, 82, 5000), full);
        let now = p.start + Duration::from_secs(4);
        assert_eq!(p.rate.poll(now, None), RelayBudget::default());
        assert_eq!(p.rate.estimate(), 0);
        let reconnect = p.rate.poll(now, Some(250));
        assert_eq!(reconnect.max_bitrate_kbps, 175);
        assert_eq!(reconnect, RelayRate::default().poll(now, Some(250)));
    }

    #[test]
    fn no_feedback_uses_demand_and_real_congestion_not_capture_idle_time() {
        let mut p = Path::new();
        for t in (125..4000).step_by(125) {
            let now = p.start + Duration::from_millis(t);
            p.rate.submitted(now, 1, 120, false);
            assert_eq!(p.rate.poll(now, Some(80)).max_bitrate_kbps, 1100);
        }
        for t in (4000..6250).step_by(125) {
            p.frame(t, 80, 0);
        }
        assert_eq!(p.frame(6250, 80, 0).max_bitrate_kbps, 1500);
        p.frame(6500, 80, 0);
        p.rate.congestion();
        assert_eq!(p.frame(6625, 80, 0).max_bitrate_kbps, 500);
    }

    #[test]
    fn gradual_queue_growth_and_new_stable_high_rtt_are_distinct() {
        let mut p = Path::new();
        p.frame(375, 80, 5000);
        let healthy = p.frame(750, 80, 5000);
        for t in (875..2000).step_by(125) {
            p.frame(t, 81, 5000);
        }
        for n in 1..=12 {
            p.frame(2000 + 125 * n, 80 + 6 * n as u32, 0);
        }
        assert!(p.frame(3625, 160, 0).max_bitrate_kbps < healthy.max_bitrate_kbps);
        for t in (3750..12000).step_by(375) {
            p.frame(t, 160, 5000);
        }
        assert_eq!(p.frame(12000, 160, 5000), healthy);
    }
}
