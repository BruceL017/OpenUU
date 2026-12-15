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

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct DetailFlight {
    pub rtt: Duration,
    pub kbps: u32,
}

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
const START: usize = 5; // 1100 kbps, 720p Auto or 1080p recovery
const RECOVERY_EDGE: u32 = 1920;
const NARROW: usize = 3; // 500 kbps
const IDLE: Duration = Duration::from_secs(2);
const PROBE_BACKOFF: Duration = Duration::from_secs(12);
// Two frames per second is normal on a quiet desktop. Allow a little
// return-path jitter, but never treat a long pause as continuous delivery.
const DETAIL_GAP: Duration = Duration::from_millis(750);

// Extra headroom is specific to a single, active manual-High relay. Keep
// the common tiers (including the direct path's release point) unchanged.
#[derive(Default)]
struct VideoHeadroom {
    reports: u8,
    candidate: u32,
    long_echo: Option<Instant>,
    extreme_echo: Option<Instant>,
    budget: Option<RelayBudget>,
}

impl VideoHeadroom {
    fn update(&mut self, now: Instant, base: u32, estimate: u32, rtt_ms: u32, report: bool) {
        // At 650 ms even 6 Mbps needs 487 kB in flight. A periodic pause
        // on the return path should reduce the rate before the next burst,
        // without cycling the encoder down to the emergency size.
        let long_echo = self
            .long_echo
            .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(7));
        let previous = self.budget.map_or(0, |b| b.max_bitrate_kbps);
        // A 1440p keyframe alone briefly increases RTT. Use a separate
        // exit threshold so that this burst does not trigger another IDR.
        let keep_1440p = previous >= 6900;
        let extreme = self
            .extreme_echo
            .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(7));
        let (edge, fps, kbps) = if extreme && base >= 2700 {
            (1920, 28, 2700)
        } else if base >= 4300 && long_echo {
            (1920, 24, 3500)
        } else if base == 6000
            && rtt_ms <= if keep_1440p { 375 } else { 320 }
            && estimate >= if keep_1440p { 8300 } else { 9000 }
        {
            // Leave space for a keyframe and control traffic in the 384 KiB
            // QUIC window. Avoid a resize when backing off just the top rate.
            if rtt_ms <= if previous == 8000 { 285 } else { 260 }
                && estimate >= if previous == 8000 { 10400 } else { 11200 }
            {
                (2560, 40, 8000)
            } else {
                (2560, 36, 6900)
            }
        } else if base == 2700 && estimate >= if previous == 3500 { 4000 } else { 4400 } {
            (1920, 24, 3500)
        } else {
            self.reports = 0;
            self.budget = None;
            return;
        };
        if self.candidate != kbps {
            self.reports = 0;
            self.candidate = kbps;
        }
        if report {
            self.reports = self.reports.saturating_add(1);
        }
        // A cut is immediate. Require two capacity reports before spending
        // more, including when leaving a long-echo interval.
        if kbps <= base {
            self.reports = 0;
        }
        if kbps > base && kbps > previous && self.reports < 2 {
            // Preserve the already confirmed 1440p setting while probing
            // 8 Mbps. A 3500 kbps probe does not qualify for 1440p.
            if previous < base {
                self.budget = None;
            }
            return;
        }
        self.budget = Some(RelayBudget {
            max_long_edge: edge,
            max_fps: fps,
            max_bitrate_kbps: kbps,
        });
    }
}

#[derive(Default)]
struct DetailProgress {
    first: Option<(Instant, Instant)>,
    last: Option<(Instant, Instant)>,
}

/// A quiet 6 fps desktop can produce only two or three distinct feedback
/// events per second. Track progress across polls on both clocks instead
/// of demanding a full one-second packet train at every poll.
#[derive(Default)]
struct DirectProgress {
    stream: DetailProgress,
    best: Option<Duration>,
}

impl DirectProgress {
    fn record(&mut self, now: Instant, delay: Duration, floor: u32, gap: Duration) {
        let Some(sent) = now.checked_sub(delay) else {
            return;
        };
        let baseline = Duration::from_millis(u64::from(floor));
        let tolerance = (baseline / 4).clamp(Duration::from_millis(55), Duration::from_millis(115));
        if floor == 0
            || delay > (baseline + tolerance).min(Duration::from_millis(720))
            || self.best.is_some_and(|best| delay > best + tolerance)
        {
            *self = Self::default();
            return;
        }
        if self.stream.last.is_some_and(|(at, tx)| {
            now.saturating_duration_since(at) > gap || sent.saturating_duration_since(tx) > gap
        }) {
            self.best = None;
        }
        self.best = Some(self.best.map_or(delay, |best| best.min(delay)));
        self.stream.record(now, sent, gap);
    }
}

impl DetailProgress {
    // Only matched non-keyframes with a receiver timestamp count. Require
    // progress on both clocks so an ACK batch cannot start a resize probe.
    fn record(&mut self, now: Instant, sent: Instant, gap: Duration) {
        if self.last.is_none_or(|(at, tx)| {
            now.saturating_duration_since(at) > gap || sent.saturating_duration_since(tx) > gap
        }) {
            self.first = Some((now, sent));
        }
        self.last = Some((now, sent));
    }

    fn steady(&self, now: Instant, gap: Duration) -> bool {
        let (Some((start, first)), Some((at, last))) = (self.first, self.last) else {
            return false;
        };
        let span = if gap > DETAIL_GAP {
            Duration::from_millis(1700)
        } else {
            Duration::from_secs(1)
        };
        now.saturating_duration_since(at) <= gap
            && at.saturating_duration_since(start) >= span
            && last.saturating_duration_since(first) >= span
    }
}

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

// Single-stream Original follows the v0.10.3 encoder ramp. A sparse desktop
// might never produce a bandwidth estimate. Count from the first submitted
// frame, not the handshake, and don't restart on a refresh IDR.
#[derive(Default)]
enum OriginalRamp {
    #[default]
    Off,
    Waiting,
    Streaming(Instant),
    Congested(Instant),
}

impl OriginalRamp {
    fn budget(&self, now: Instant) -> Option<RelayBudget> {
        let elapsed = match self {
            Self::Waiting => Duration::ZERO,
            Self::Streaming(start) => now.saturating_duration_since(*start),
            Self::Off | Self::Congested(_) => return None,
        };
        Some(RelayBudget {
            max_long_edge: 2560,
            max_fps: 30,
            max_bitrate_kbps: match elapsed.as_millis() {
                0..1500 => 1200,
                1500..3500 => 2600,
                _ => 4900,
            },
        })
    }
}

#[derive(Default)]
pub(super) struct RelayRate {
    direct_limited: bool,
    direct_progress: DirectProgress,
    cold_direct: bool,
    pub(super) prefer_detail: bool,
    locked_original: bool,
    original_ramp: OriginalRamp,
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
    last_timely_echo: Option<Instant>,
    progress: FrameProgress,
    detail: DetailProgress,
    video_detail: bool,
    headroom: VideoHeadroom,
    last_hd_video: Option<Instant>,
    detail_retry: Option<Instant>,
    narrow_at: Option<Instant>,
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
    first_keyframe: Option<Instant>,
    last_keyframe: Option<Instant>,
    bytes: u64,
    busy_since: Option<Instant>,
    failed_probe: Option<Instant>,
    probe_edge: Option<u32>,
    recovering: bool,
}

impl RelayRate {
    fn original(&self) -> bool {
        self.prefer_detail && !self.locked_original
    }

    pub(super) fn select_quality(&mut self, mode: u32) {
        if self.original() != (mode == 1) {
            if matches!(self.original_ramp, OriginalRamp::Streaming(_)) {
                self.tier = START;
            }
            self.original_ramp = OriginalRamp::Off;
        }
        if self.locked_original != (mode == 5) {
            self.detail = DetailProgress::default();
            self.direct_progress = DirectProgress::default();
            self.busy_since = None;
        }
        self.prefer_detail = matches!(mode, 1 | 5);
        self.locked_original = mode == 5;
    }

    pub(super) fn reset_path(&mut self) {
        *self = Self {
            prefer_detail: self.prefer_detail,
            locked_original: self.locked_original,
            ..Self::default()
        };
    }

    // At 1440p a locked stream can intentionally send one frame per second.
    // Allow modest jitter only for sparse, low-tier probes. Keep IDR, loss
    // and writer-stall deadlines independent of this feedback window.
    fn progress_gap(&self) -> Duration {
        if self.locked_original && self.tier <= NARROW {
            Duration::from_millis(1250)
        } else {
            DETAIL_GAP
        }
    }

    /// Non-adaptive Rust consumers keep the original congestion hints.
    pub fn active(&self, now: Instant) -> bool {
        self.last_poll
            .is_some_and(|t| now.saturating_duration_since(t) < IDLE)
    }

    pub fn tracking_detail(&self, now: Instant) -> bool {
        self.prefer_detail && self.active(now) && !self.windows.is_empty()
    }

    // A slow first echo can look like an excellent forward sample because
    // there is no earlier clock offset to compare against. A timely matched
    // echo overrides stale transport statistics as soon as the route drains.
    pub fn unresponsive_relay(&self, now: Instant) -> bool {
        self.prefer_detail
            && self.prev_rtt >= 1500
            && self
                .last_timely_echo
                .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(1))
    }

    fn recently_narrow(&self, now: Instant) -> bool {
        self.prefer_detail
            && self
                .narrow_at
                .is_some_and(|at| now.saturating_duration_since(at) < Duration::from_secs(5))
    }

    // A tiny complete frame can be echoed much faster than the relay's
    // transport RTT. Do not use that minimum as the sole writer deadline
    // for a burst. Revoke this allowance on queue growth or stale feedback.
    pub fn detail_flight(&self, now: Instant) -> Option<DetailFlight> {
        let (at, extra) = self.forward?;
        // Keep the allowance until the *same* cold IDR has had a chance
        // to drain. Its next 2 fps delta can arrive after the usual gap.
        let awaiting_idr = self.last_keyframe.is_some_and(|key| {
            key > at
                && key.duration_since(at) <= DETAIL_GAP
                && now.saturating_duration_since(key) <= Duration::from_millis(1400)
        });
        (self.prefer_detail
            && !self.emergency
            && !self.lost
            && (awaiting_idr || now.saturating_duration_since(at) <= DETAIL_GAP)
            && extra <= Duration::from_millis(85))
        .then(|| DetailFlight {
            rtt: Duration::from_millis(u64::from(self.prev_rtt.min(300))),
            kbps: if self.windows.len() == 1
                && matches!(self.original_ramp, OriginalRamp::Streaming(_))
            {
                self.original_ramp
                    .budget(now)
                    .map_or(0, |b| b.max_bitrate_kbps)
            } else if self.windows.len() == 1 && !self.recently_narrow(now) {
                self.headroom
                    .budget
                    .map_or(TIERS[self.tier].3, |b| b.max_bitrate_kbps)
            } else {
                0
            },
        })
    }

    // Manual High trades temporal resolution for text detail. Keep the same
    // raster for adjacent bitrate steps to avoid extra IDRs. The probe and
    // the final budget must agree about the current encoder dimensions.
    fn edge(&self, tier: usize) -> u32 {
        if self.direct_limited && self.prefer_detail && self.windows.len() == 1 {
            // Keep the same reference chain through 175/300/500 kbps.
            // A resize IDR can cost more than a second of desktop deltas.
            match TIERS[tier].3 {
                175..=500 => return 960,
                750..=1500 if self.slow_resize.is_none() => return 1280,
                2050 => return 1600,
                2700.. => return 1920,
                _ => {}
            }
        }
        // During congestion recovery keep 1080p while probing bitrate.
        if !self.direct_limited
            && self.prefer_detail
            && !self.locked_original
            && self.windows.len() <= 1
            && self.slow_resize.is_none()
            && tier >= START
        {
            return RECOVERY_EDGE;
        }
        if self.video_detail {
            match TIERS[tier].3 {
                750..=1500 => return 1280,
                2050 => return 1600,
                2700.. => return 1920,
                _ => {}
            }
        }
        TIERS[tier].1
    }

    pub fn submitted(&mut self, now: Instant, id: u32, bytes: usize, keyframe: bool) {
        if matches!(self.original_ramp, OriginalRamp::Waiting) {
            self.original_ramp = OriginalRamp::Streaming(now);
        }
        if keyframe {
            self.first_keyframe.get_or_insert(now);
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
        if delay < Duration::from_secs(1) {
            self.last_timely_echo = Some(now);
        }
        self.detail = DetailProgress::default();
        if self.direct_limited && self.prefer_detail && bytes > 0 {
            self.direct_progress
                .record(now, delay, self.floor, self.progress_gap());
        }
        self.progress.record(now, delay, bytes);
        self.last_delivery = Some(now);
        let ceiling = if self.direct_limited { 650 } else { 350 };
        let limit = self.floor.saturating_add(65).clamp(180, ceiling);
        if delay <= Duration::from_millis(u64::from(limit)) {
            self.last_quick_delivery = Some(now);
        }
    }

    pub fn relay_delivered(&mut self, now: Instant, rtt: Duration, extra: Duration, bytes: usize) {
        if self.prefer_detail && rtt.saturating_sub(extra) >= Duration::from_millis(450) {
            self.headroom.long_echo = Some(now);
            if rtt.saturating_sub(extra) >= Duration::from_millis(710) {
                self.headroom.extreme_echo = Some(now);
            }
        }
        if rtt < Duration::from_secs(1) {
            self.last_timely_echo = Some(now);
        }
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
        if (self.prefer_detail || self.tier <= START)
            && extra <= Duration::from_millis(85)
            && rtt < Duration::from_secs(1)
        {
            if bytes != 0 {
                if let Some(sent) = now.checked_sub(rtt) {
                    self.detail.record(now, sent, self.progress_gap());
                }
            }
        } else {
            self.detail = DetailProgress::default();
        }
        // A cold IDR is a burst, not a sustained queue of delta frames.
        if extra >= Duration::from_millis(135) && !draining && (!self.prefer_detail || bytes != 0) {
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
        if !failed || self.probe_edge.is_some_and(|w| w >= self.edge(tier)) {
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
        confirm_abrupt_drop: bool,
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
            // A short, slow packet train must not collapse a healthy
            // desktop to a thumbnail. Leave normal video backoff intact.
            let abrupt = confirm_abrupt_drop && self.tier >= START && target <= NARROW;
            if (self.tier >= START && (!abrupt || self.lower >= 2)) || elevated || self.lower >= 3 {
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

    fn probe_next(
        &mut self,
        now: Instant,
        dt: u64,
        bytes: u64,
        confirmed: bool,
        fast: bool,
        rebound: bool,
    ) {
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
        let dwell = if fast || (rebound && self.tier < NARROW) {
            Duration::from_millis(625)
        } else {
            Duration::from_secs(dwell)
        };
        // Keep the timer alive across a sparse desktop's normal inter-frame
        // gap, but commit an upward step only beside a recent frame echo.
        if fast
            && self.prefer_detail
            && self
                .last_delivery
                .is_none_or(|at| now.saturating_duration_since(at) > Duration::from_millis(300))
        {
            return;
        }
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
            .then_some(self.probe_edge.unwrap_or(self.edge(self.tier)));
        self.change(now, self.tier + 1);
        self.probe_edge =
            old_edge.filter(|&edge| !self.video_detail || edge < self.edge(self.tier));
    }

    pub fn poll_direct(&mut self, now: Instant, ms: u32) -> RelayBudget {
        self.update(now, Some(ms), true)
    }

    pub fn poll(&mut self, now: Instant, rtt: Option<u32>) -> RelayBudget {
        self.update(now, rtt, false)
    }

    fn update(&mut self, now: Instant, rtt: Option<u32>, direct: bool) -> RelayBudget {
        let Some(ms) = rtt else {
            self.reset_path();
            return RelayBudget::default();
        };
        let emergency = std::mem::take(&mut self.emergency);
        if !self.active(now) {
            self.reset_path();
            // Propagation delay does not measure relay throughput. Start at
            // a modest bitrate and wait for actual delivery or queue data.
            self.tier = START;
        }
        let dt = self
            .last_poll
            .replace(now)
            .map_or(0, |t| now.saturating_duration_since(t).as_millis() as u64);
        let bytes = std::mem::take(&mut self.bytes);
        self.windows
            .retain(|_, t| now.saturating_duration_since(*t) < IDLE);
        let lost = std::mem::take(&mut self.lost);
        // On a long path a pair of full-resolution IDRs can exhaust several
        // congestion windows before any frame can be acknowledged. Start
        // with one legible 540p frame; only the first flight gets this rule.
        if direct
            && self.prefer_detail
            && !self.direct_limited
            && ms >= 180
            && self.windows.is_empty()
            && self.last_delivery.is_none()
            && self.last_keyframe.is_none()
            && !lost
            && !emergency
        {
            self.direct_limited = true;
            self.cold_direct = true;
            self.tier = NARROW;
        }
        if lost || emergency || !direct || !self.prefer_detail || self.windows.len() != 1 {
            self.direct_progress = DirectProgress::default();
        }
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
        if lost || emergency || direct {
            self.detail = DetailProgress::default();
        }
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
        let steady_detail = self.detail.steady(now, self.progress_gap());
        let forward = self.forward.filter(|(at, _)| {
            !direct
                && (steady_detail
                    || now.saturating_duration_since(*at) < Duration::from_millis(400))
        });
        let clear = forward.is_some_and(|(_, extra)| extra <= Duration::from_millis(85));
        let queued = forward.is_some_and(|(at, _)| {
            self.queued_since.is_some_and(|since| {
                at.saturating_duration_since(since) >= Duration::from_millis(125)
            })
        });
        let detail_window = !direct && self.prefer_detail && self.windows.len() == 1 && !silent;
        let video_kbps = delivered_kbps.or(relay_progress).unwrap_or_default();
        if !detail_window || queued {
            self.video_detail = false;
            if !detail_window {
                self.last_hd_video = None;
            }
        } else if clear && !lost && !emergency && video_kbps >= 125 {
            self.video_detail = true;
            if self.tier >= START - 1 && self.probe_edge.is_none() && video_kbps >= 350 {
                self.last_hd_video = Some(now);
            }
        }
        let direct_steady = direct
            && self.direct_limited
            && self.prefer_detail
            && self.windows.len() == 1
            && over <= 35
            && !lost
            && !emergency
            && self.direct_progress.stream.steady(now, self.progress_gap());
        let keeping_up = (steady_detail
            || delivered_kbps.is_some()
            || relay_progress.is_some()
            || direct_steady)
            && !lost
            && !emergency
            && forward.is_none_or(|_| clear);
        // At 480x270 a whole HEVC delta can fit in one datagram. A bitrate
        // probe alone may never make those deltas bigger. Allow a quiet
        // desktop with confirmed forward progress to regain its starting size.
        // Repeatedly probing 720p on small acknowledgements can itself
        // cause a stall on every resize IDR. Remember a failed direct
        // resize until the path resets. Real demand or a measured rate
        // still lets moving content advance beyond this quiet-screen cap.
        if direct
            && self.direct_limited
            && self.prefer_detail
            && emergency
            && self.tier >= START
            && self
                .last_keyframe
                .is_some_and(|key| now.saturating_duration_since(key) < Duration::from_secs(1))
        {
            self.slow_resize = Some(now);
        }
        self.slow_resize = self
            .slow_resize
            .filter(|&t| direct || now.saturating_duration_since(t) < Duration::from_secs(30));
        let slow_resize = self.slow_resize.is_some();
        let detail_limit = if slow_resize {
            TIERS[NARROW].1
        } else {
            self.edge(START)
        };
        // A direct path can stall on the first large IDR after migration.
        // A quiet desktop at 480x270 may then never generate even
        // 25 kbps. Let timely, matched deltas prove that a small step is
        // safe. Keep the normal demand check above the 720p detail limit.
        let direct_detail = direct
            && self.direct_limited
            && self.prefer_detail
            && self.windows.len() == 1
            && over <= 22
            && delivered_kbps.is_some()
            && self
                .progress
                .0
                .iter()
                .filter(|&&(_, delay, bytes)| bytes > 0 && delay <= self.floor.saturating_add(40))
                .count()
                >= 4;
        let quiet_relay = !direct && clear && steady_detail && self.windows.len() == 1;
        let detail_progress = quiet_relay
            || (self.prefer_detail
                && (steady_detail || relay_progress.is_some() || direct_detail || direct_steady));
        let small_stream = (detail_progress
            && self.probe_edge.unwrap_or(self.edge(self.tier)) < detail_limit)
            || (relay_progress.is_some_and(|kbps| kbps >= 8) && self.tier < NARROW);
        let demand = keeping_up && (small_stream || self.has_demand(video_kbps));
        // A burst can force a small replacement IDR even on a link that
        // just carried HD. After a second of clean, matched deltas, retest
        // the bitrate at the old size. Never infer recovery from RTT alone.
        let rebound = self.tier <= NARROW
            && demand
            && steady_detail
            && clear
            && self
                .last_hd_video
                .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(7))
            && relay_progress.is_some_and(|k| k >= 45)
            && self
                .failed_probe
                .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(3));
        // Size changes are delayed by the platform encoder. Protect a
        // recently healthy stream from RTT-only cuts starting at the actual
        // IDR submission, not the earlier decision to change its size.
        let resizing = self.prefer_detail
            && !direct
            && !lost
            && !emergency
            && self.queued_since.is_none()
            && self.last_keyframe.is_some_and(|key| {
                now.saturating_duration_since(key) < Duration::from_millis(900)
                    && self.forward.is_some_and(|(at, extra)| {
                        extra <= Duration::from_millis(85)
                            && key.saturating_duration_since(at) <= DETAIL_GAP
                    })
            });
        // A recovery clears the previous flight. An RTT spike from that
        // flight must not cut the replacement IDR again before its echo.
        // Any new writer failure or forward queue still wins immediately.
        let awaiting_retry = self.prefer_detail
            && !direct
            && !lost
            && !emergency
            && self.forward.is_none()
            && self
                .detail_retry
                .is_some_and(|at| now.saturating_duration_since(at) < DETAIL_GAP);
        // At 6–10 fps the last clear delivery may be just outside the
        // 400 ms measurement window when cellular ACKs are batched. This
        // grace only suppresses an RTT-only cut; it cannot authorize growth.
        let waiting_for_echo = detail_window
            && !lost
            && !emergency
            && self.tier <= START
            && self.queued_since.is_none()
            && self.forward.is_some_and(|(at, extra)| {
                now.saturating_duration_since(at) <= DETAIL_GAP
                    && extra <= Duration::from_millis(65)
            });
        // A full desktop IDR may span several cold QUIC windows. Only
        // suppress RTT-only cuts for this first burst. Later keyframes
        // cannot extend it, and a real queue or writer failure still wins.
        let starting = !direct
            && self.windows.len() == 1
            && !lost
            && !emergency
            && self.last_change.is_none()
            && self.first_keyframe.is_some_and(|at| {
                let grace = self.floor.saturating_mul(3).clamp(350, 900);
                now.saturating_duration_since(at) < Duration::from_millis(grace.into())
            });
        let drained =
            if forward.is_some() || resizing || awaiting_retry || waiting_for_echo || starting {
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
        // Emergency resets deliberately discard the old capacity estimate.
        // Retain evidence of a narrow path separately so the next few
        // small deltas cannot immediately trigger another oversized probe.
        if !self.prefer_detail || direct {
            self.narrow_at = None;
        } else if queued
            || (sample.is_some_and(|rate| rate < TIERS[2].0)
                && (lost || emergency || !clear || self.tier >= NARROW))
        {
            // A short packet train at 100–300 kbps can simply measure
            // the encoder. Require pressure at those rates. Otherwise
            // each small delta can postpone the very next probe forever.
            self.narrow_at = Some(now);
        } else if sample.is_some_and(|rate| rate >= TIERS[NARROW].0)
            || (rebound
                && self
                    .narrow_at
                    .is_some_and(|t| now.saturating_duration_since(t) >= Duration::from_secs(2))
                && !(recent || sample.is_some()))
            || (clear
                && !lost
                && !emergency
                && sample.is_some_and(|rate| rate >= TIERS[NARROW].3 * 11 / 10))
        {
            self.narrow_at = None;
        }
        if let Some(rate) = sample {
            self.recovering = false;
            self.last_report = Some(now);
            self.estimate = if !recent || rate < self.estimate * 2 / 3 {
                rate
            } else {
                (self.estimate * 2 + rate) / 3
            };
        }
        // Keep the estimate for fallback, but never mistake a quiet desktop,
        // a slow reverse path or one large IDR for forward congestion.
        // Queue overflow, a writer stall, or sustained forward delay hands
        // control back to the adaptive tiers until clean deliveries resume.
        let original = self.original() && !direct && self.windows.len() <= 1;
        if !original {
            self.original_ramp = OriginalRamp::Off;
        } else {
            if lost || emergency || queued {
                self.original_ramp = OriginalRamp::Congested(now);
            } else if let OriginalRamp::Congested(since) = self.original_ramp {
                // Do not replace a low-rate probe with a 1440p IDR just
                // because its tiny deltas arrived on time. Let the adaptive
                // path first prove a full starting tier at the new size.
                if now.saturating_duration_since(since) >= Duration::from_secs(4)
                    && !self.recently_narrow(now)
                    && self.tier >= START
                    && self.probe_edge.is_none()
                    && (!recent || self.estimate >= 4400)
                    && ((steady_detail && clear)
                        || (self.forward.is_none() && delivered_kbps.is_some()))
                {
                    self.original_ramp = OriginalRamp::Streaming(now);
                }
            } else if matches!(
                self.original_ramp,
                OriginalRamp::Off | OriginalRamp::Waiting
            ) {
                self.original_ramp = if self.windows.is_empty() {
                    OriginalRamp::Waiting
                } else {
                    OriginalRamp::Streaming(now)
                };
            }
            if let Some(budget) = self.original_ramp.budget(now) {
                // Start any later backoff at the nearest ordinary tier.
                self.tier = TIERS
                    .iter()
                    .rposition(|t| t.3 <= budget.max_bitrate_kbps)
                    .unwrap();
                self.probe_edge = None;
                self.busy_since = None;
                self.headroom.budget = None;
                self.narrow_at = None;
                return budget;
            }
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
        // At desktop rates one moderately late RTT sample can be return
        // jitter. Wait for sustained pressure unless the actual frame queue
        // grows. Keep immediate backoff on heavier streams and severe spikes.
        let spike = elevated && growth >= 23 && !idr_burst && (direct || self.tier > START);
        let pressure = (queued
            || spike
            || (sustained && (growth > 0 || changed_ago >= Duration::from_secs(2))))
            && bytes > 0
            && changed_ago >= Duration::from_millis(900);
        // One medium-rate IDR on a 2 Mbps path can add ~220 ms briefly.
        // Real delivery stalls signalled by the writer have no RTT guard.
        let unresponsive = !direct && self.unresponsive_relay(now);
        let severe = emergency
            || unresponsive
            || (queued && forward.is_some_and(|(_, extra)| extra >= Duration::from_millis(300)))
            || (!drained
                && !self.windows.is_empty()
                && over >= 320.max(self.floor / 2)
                && growth >= 40);
        // A healthy hole-punched path keeps the viewer's own quality
        // settings. Do not treat a high but flat cellular RTT or one slow
        // packet train as congestion. Start adapting on actual pressure.
        let cold_idr = direct
            && !self.direct_limited
            && self.prefer_detail
            && self.windows.len() == 1
            && self.last_delivery.is_none()
            && emergency
            && lost
            && ms > 0
            && ms < 180
            && over <= 35
            && self
                .last_keyframe
                .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(1));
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
        // The writer must replace a broken reference chain even if it was
        // only the ACKs that paused. With recent, clean forward timing, try
        // one lower-fps replacement at 540p or 720p. A second stall, a growing queue
        // or a known narrow path still takes the full emergency cut.
        // Spend a single retry on a smaller IDR after a healthy direct
        // flight. A second stall, missing progress or a proven narrow
        // uplink must still engage the emergency tier immediately.
        let direct_retry = direct
            && self.prefer_detail
            && emergency
            && lost
            && self.windows.len() == 1
            && self.tier >= START
            && self
                .last_quick_delivery
                .is_some_and(|t| now.saturating_duration_since(t) < DETAIL_GAP)
            && self
                .detail_retry
                .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(6))
            && over <= 45
            && !self.cold_direct
            && (!(recent || sample.is_some()) || self.estimate >= TIERS[NARROW].0);
        let retry_detail = emergency
            && lost
            && !direct
            && !unresponsive
            && self.prefer_detail
            && self.windows.len() == 1
            && !self.recently_narrow(now)
            && self.tier >= NARROW
            && self.probe_edge.is_none_or(|edge| edge >= TIERS[NARROW].1)
            && (!(recent || sample.is_some()) || self.estimate >= TIERS[NARROW].0)
            && self.forward.is_some_and(|(at, extra)| {
                now.saturating_duration_since(at) <= DETAIL_GAP
                    && extra <= Duration::from_millis(65)
            })
            && self
                .detail_retry
                .is_none_or(|at| now.saturating_duration_since(at) >= Duration::from_secs(4));
        if self.prefer_detail && (lost || emergency) {
            self.forward = None;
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
            let retry_tier = if self.video_detail
                && self.tier >= START
                && recent
                && self.probe_edge.is_none_or(|w| w >= TIERS[START].1)
            {
                if self.estimate >= TIERS[START].0 {
                    START
                } else {
                    START - 1
                }
            } else {
                NARROW
            };
            self.last_report = None;
            self.estimate = 0;
            if cold_idr {
                // The first 1440p IDR outran slow start. Try one 540p
                // replacement at a low cadence. A second stall cuts fully.
                self.detail_retry = Some(now);
                self.change(now, 2);
            } else if direct_retry {
                self.detail_retry = Some(now);
                self.change(now, NARROW);
            } else if retry_detail {
                self.detail_retry = Some(now);
                self.change(now, retry_tier);
                if retry_tier == START {
                    // The replacement must actually be smaller than the
                    // stalled 1080p IDR. Reuse normal probe confirmation.
                    self.probe_edge = Some(TIERS[START].1);
                }
            } else {
                self.video_detail = false;
                self.change(now, 0);
            }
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
            // A short, encoder-limited packet train is a poor estimate.
            // Allow a single extra tier of real video with a flat RTT and
            // sustained matched progress. Don't ignore a measured deficit.
            let direct_room = direct_steady
                && self.tier < START
                && self.estimate >= TIERS[self.tier].3 * 11 / 10
                && self
                    .failed_probe
                    .is_none_or(|at| now.saturating_duration_since(at) >= PROBE_BACKOFF);
            let detail_room = direct_room
                || healthy_detail
                    && (self.tier == 0
                        || self.estimate >= (TIERS[self.tier].3 * 11 / 10).max(TIERS[1].0)
                        || (!recent
                            && sample.is_none()
                            && delivered_kbps.is_some_and(|k| k > self.estimate)));
            if let Some(rate) = sample {
                // The first train can be limited by QUIC slow start. Do not
                // cut on a stale average when the latest train already covers
                // the current rate and frame timing shows no forward backlog.
                let catching_up = clear && !lost && rate >= TIERS[self.tier].3 * 11 / 10;
                if (catching_up
                    || detail_room
                    || (keeping_up && self.estimate >= TIERS[self.tier].3 * 11 / 10))
                    && self.estimate < TIERS[self.tier].0
                {
                    self.lower = 0;
                    self.higher = 0;
                } else {
                    self.apply_delivery(
                        now,
                        recent,
                        elevated,
                        steady_long_path,
                        changed_ago,
                        starting || steady_detail || resizing || clear,
                    );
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
                && (clear || direct_steady)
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
            let fast =
                direct
                    && confirmed
                    && (direct_steady
                        || (over <= 22
                            && self.progress.0.back().is_some_and(|&(_, delay, _)| {
                                delay <= self.floor.saturating_add(40)
                            })));
            // Try one higher bitrate using the existing video rather than
            // padding or a second stream. Only moving content with matched
            // deltas may go past 1600 without a packet-train estimate.
            let active_video = direct_steady
                && delivered_kbps.is_some_and(|kbps| kbps >= TIERS[self.tier].3 * 2 / 5)
                && self.tier == TIERS.len() - 3
                && no_report;
            let probe = if self.last_delivery.is_some() {
                confirmed
                    && (TIERS[self.tier].1 < 1600 || active_video)
                    && (no_report || headroom || measured_room || detail_room)
            } else {
                no_report || headroom
            };
            if !silent
                && !lost
                && !elevated
                && !(self.tier >= 1 && self.recently_narrow(now))
                && probe
                && self.tier + 1 < TIERS.len()
                && (self.tier < NARROW || self.probe_edge.is_none() || fast)
            {
                self.probe_next(now, dt, bytes, confirmed, fast, rebound);
            } else {
                self.busy_since = None;
            }
        }
        // Probing at a new resolution would spend the extra capacity on an
        // IDR before we even know whether the higher bitrate is sustainable.
        let measured = (recent || sample.is_some()) && self.estimate >= TIERS[self.tier].0;
        let proven = (self.tier >= NARROW || (small_stream && self.tier >= 2)) && demand;
        let ready = proven || (measured && (self.last_delivery.is_none() || keeping_up));
        let hold = if rebound && proven && self.tier == NARROW && !self.recently_narrow(now) {
            750
        } else if proven && self.tier < START {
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
            if self.probe_edge != Some(self.edge(self.tier)) {
                self.last_change = Some(now);
            }
            self.probe_edge = None;
            if proven {
                self.failed_probe = None;
            }
        }
        if self.last_delivery.is_some() || severe {
            self.cold_direct = false;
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
            self.direct_progress = DirectProgress::default();
            return RelayBudget::default();
        }
        let kbps = (TIERS[self.tier].3 / self.windows.len().max(1) as u32).max(TIERS[0].3);
        // A 128 KiB resize IDR alone takes 105 ms on a 10 Mbps relay.
        // Keep a confirmed size through that one burst. It cannot prove
        // additional headroom or mask a queue of subsequent deltas.
        let hold_size = self.headroom.budget.is_some()
            && self.last_keyframe.is_some_and(|key| {
                now.saturating_duration_since(key) < Duration::from_millis(900)
                    && self
                        .last_quick_delivery
                        .is_some_and(|t| key.saturating_duration_since(t) <= DETAIL_GAP)
                    && self.forward.is_some_and(|(at, extra)| {
                        now.saturating_duration_since(at) <= DETAIL_GAP
                            && extra <= Duration::from_millis(160)
                    })
            });
        if !original
            && detail_window
            && self.video_detail
            && self.probe_edge.is_none()
            && !lost
            && !severe
            && !pressure
            && !elevated
            && !self.recently_narrow(now)
            && (recent || sample.is_some())
            && (clear || hold_size)
        {
            self.headroom.update(
                now,
                kbps,
                self.estimate,
                ms,
                sample.is_some() && steady_detail && clear,
            );
            if let Some(budget) = self.headroom.budget {
                return budget;
            }
        } else {
            self.headroom.reports = 0;
            self.headroom.budget = None;
            if !detail_window {
                self.headroom.long_echo = None;
                self.headroom.extreme_echo = None;
            }
        }
        let tier = TIERS.iter().rposition(|t| t.3 <= kbps).unwrap();
        let max_long_edge = self.probe_edge.unwrap_or(u32::MAX).min(self.edge(tier));
        let max_fps = if direct && self.prefer_detail && self.windows.len() == 1 {
            match TIERS[tier].3 {
                175..=300 => 6,
                500 => 11,
                _ => TIERS[tier].2,
            }
        } else if !direct && max_long_edge == RECOVERY_EDGE {
            // Leave enough bits per frame for text. Hosts which know the
            // actual pixel count can pace more precisely under these caps.
            match TIERS[tier].3 {
                1100 => 8,
                1500 => 10,
                2050 => 14,
                _ => TIERS[tier].2,
            }
        } else {
            TIERS[tier].2
        };
        let retrying = self.prefer_detail
            && !direct
            && (NARROW..=START).contains(&self.tier)
            && self
                .detail_retry
                .is_some_and(|at| now.saturating_duration_since(at) < IDLE);
        RelayBudget {
            max_long_edge,
            max_fps: if retrying { max_fps.min(10) } else { max_fps },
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
    fn original_direct_replaces_cold_idr_once_without_repeated_resizes() {
        let mut rate = RelayRate {
            prefer_detail: true,
            ..Default::default()
        };
        let now = Instant::now();
        assert_eq!(rate.poll_direct(now, 62), RelayBudget::default());
        rate.submitted(now, 1, 136_000, true);
        rate.congestion();
        rate.emergency();
        let b = rate.poll_direct(now + Duration::from_millis(550), 70);
        assert_eq!(
            (b.max_long_edge, b.max_fps, b.max_bitrate_kbps),
            (960, 6, 300)
        );
        assert_eq!(rate.edge(1), rate.edge(2));
        assert_eq!(rate.edge(2), rate.edge(3));
        rate.congestion();
        rate.emergency();
        assert_eq!(
            rate.poll_direct(now + Duration::from_millis(750), 70)
                .max_long_edge,
            480
        );
    }

    #[test]
    fn original_direct_cold_start_and_sparse_recovery_need_matched_deltas() {
        for (delay, key, expected) in [(465, false, 1280), (756, false, 480), (415, true, 480)] {
            let start = Instant::now();
            let at = |i| start + Duration::from_millis(i * 125u64);
            let mut rate = RelayRate {
                prefer_detail: true,
                ..Default::default()
            };
            let first = rate.poll_direct(start, 410);
            assert_eq!((first.max_long_edge, first.max_bitrate_kbps), (960, 500));
            rate.submitted(start, 1, 20_000, true);
            rate.emergency();
            let mut budget = rate.poll_direct(at(1u64), 411);
            assert_eq!(budget.max_long_edge, 480);
            // Only 2 fps, below the normal four-delta threshold.
            for i in 2u64..100 {
                if i % 4 == 0 {
                    rate.submitted(at(i), 1, 95, key);
                    rate.delivered(
                        at(i),
                        Duration::from_millis(delay),
                        if key { 0 } else { 95 },
                    );
                }
                budget = rate.poll_direct(at(i), 410);
            }
            assert_eq!(budget.max_long_edge, expected);
            assert!(budget.max_bitrate_kbps <= 1100);
            rate.emergency();
            assert_eq!(rate.poll_direct(at(100u64), 411).max_long_edge, 480);
        }
    }

    #[test]
    fn direct_probe_uses_video_demand_and_expires_on_silence() {
        let start = Instant::now();
        for (bytes, expected_edge) in [(800, 1920), (26_000, 0)] {
            let mut rate = RelayRate {
                prefer_detail: true,
                ..Default::default()
            };
            assert_eq!(rate.poll_direct(start, 60), RelayBudget::default());
            rate.direct_limited = true;
            rate.tier = TIERS.len() - 3;
            let mut budget = RelayBudget::default();
            for i in 1..=48 {
                let now = start + Duration::from_millis(i * 125);
                rate.submitted(now, 1, bytes, false);
                rate.delivered(now, Duration::from_millis(74), bytes);
                budget = rate.poll_direct(now, 62);
            }
            assert_eq!(budget.max_long_edge, expected_edge);
        }
        let mut rate = RelayRate {
            prefer_detail: true,
            ..Default::default()
        };
        rate.poll_direct(start, 405);
        for i in 1..=96 {
            let now = start + Duration::from_millis(i * 125);
            rate.submitted(now, 1, 95, false);
            // Four sparse echoes arm a probe, then the receiver vanishes
            // before it can confirm the next step.
            if i <= 12 && i % 3 == 0 {
                rate.delivered(now, Duration::from_millis(424), 95);
            }
            assert_eq!(rate.poll_direct(now, 405).max_long_edge, 960);
        }
    }

    #[test]
    fn direct_retry_keeps_detail_only_once_then_cuts_on_repeated_stall() {
        let start = Instant::now();
        let mut rate = RelayRate {
            prefer_detail: true,
            ..Default::default()
        };
        rate.poll_direct(start, 60);
        rate.submitted(start, 1, 18_000, false);
        rate.delivered(start, Duration::from_millis(68), 18_000);
        for (i, expected) in [(1, 960), (2, 480)] {
            rate.congestion();
            rate.emergency();
            assert_eq!(
                rate.poll_direct(start + Duration::from_millis(i * 125), 65)
                    .max_long_edge,
                expected
            );
        }
    }

    #[test]
    fn quiet_direct_desktop_recovers_detail_after_a_stalled_first_idr() {
        for (high, echo_ms, bytes, expected_edge) in [
            (true, 64, 95, 1280),
            (false, 64, 95, 480),
            (true, 230, 95, 480),
            (true, 64, 0, 480), // Keyframes alone cannot prove recovery.
        ] {
            let start = Instant::now();
            let mut rate = RelayRate {
                prefer_detail: high,
                ..RelayRate::default()
            };
            assert_eq!(rate.poll_direct(start, 57), RelayBudget::default());
            rate.emergency();
            let at = |i: u64| start + Duration::from_millis(125 * i);
            let mut budget = rate.poll_direct(at(1), 57);
            assert_eq!(budget.max_long_edge, 480);
            for i in 2..=100 {
                let now = at(i);
                // 6 fps with a quiet desktop, no packet-train estimates.
                if i % 4 != 0 {
                    rate.submitted(now, 1, bytes, bytes == 0);
                    rate.delivered(now, Duration::from_millis(echo_ms), bytes);
                }
                budget = rate.poll_direct(now, 60);
                assert!(budget.max_long_edge <= expected_edge);
            }
            assert_eq!(budget.max_long_edge, expected_edge);
            rate.emergency();
            assert_eq!(rate.poll_direct(at(101), 60).max_long_edge, 480);
        }
    }

    #[test]
    fn failed_direct_resize_requires_demand_before_another_hd_probe() {
        let start = Instant::now();
        let mut rate = RelayRate {
            prefer_detail: true,
            ..RelayRate::default()
        };
        rate.poll_direct(start, 60);
        rate.direct_limited = true;
        rate.tier = START;
        rate.submitted(start, 1, 24_000, true);
        rate.emergency();
        let at = |i: u64| start + Duration::from_millis(125 * i);
        let mut budget = rate.poll_direct(at(4), 61);
        assert_eq!(budget.max_long_edge, 480);
        for i in 5..=320 {
            let now = at(i);
            rate.submitted(now, 1, 95, false);
            rate.delivered(now, Duration::from_millis(67), 95);
            budget = rate.poll_direct(now, 61);
            assert!(budget.max_long_edge <= 960);
        }
        assert_eq!(budget.max_long_edge, 960);
        for i in 321..=384 {
            let now = at(i);
            rate.submitted(now, 1, 9000, false);
            rate.delivered(now, Duration::from_millis(67), 9000);
            rate.report(9500);
            budget = rate.poll_direct(now, 61);
        }
        assert_eq!(budget, RelayBudget::default());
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
    fn relay_latency_alone_does_not_reduce_the_starting_budget() {
        let start = Instant::now();
        for rtt in [101, 165, 239, 269, 660] {
            let mut rate = RelayRate::default();
            let initial = rate.poll(start, Some(rtt));
            assert_eq!(
                (initial.max_long_edge, initial.max_bitrate_kbps),
                (1280, 1100)
            );
            let mut p = Path { start, rate };
            assert_eq!(p.frame(375, rtt, 5000), initial);
            for t in (750..=2625).step_by(375) {
                p.frame(t, rtt, 5000);
            }
            assert_eq!(p.frame(3000, rtt, 5000).max_bitrate_kbps, 2700);
        }
    }

    #[test]
    fn original_ramps_from_first_frame_even_without_packet_trains() {
        for rtt in [239, 269] {
            let start = Instant::now();
            let mut rate = RelayRate::default();
            assert_eq!(rate.poll(start, Some(rtt)).max_long_edge, 1280);
            rate.select_quality(1);
            let expected = |max_bitrate_kbps| RelayBudget {
                max_long_edge: 2560,
                max_fps: 30,
                max_bitrate_kbps,
            };
            for i in 0..=40 {
                let now = start + Duration::from_millis(i * RELAY_POLL_MS);
                assert_eq!(rate.poll(now, Some(rtt)), expected(1200));
            }
            let start = start + Duration::from_secs(5);
            rate.submitted(start, 1, 214_000, true);
            for i in 1..=480 {
                let now = start + Duration::from_millis(i * RELAY_POLL_MS);
                if i % 4 == 0 {
                    rate.submitted(now, 1, 625, false);
                    rate.relay_delivered(
                        now,
                        Duration::from_millis(rtt.into()),
                        Duration::ZERO,
                        625,
                    );
                }
                if i == 16 {
                    rate.select_quality(1);
                    rate.submitted(now, 1, 214_000, true);
                }
                let kbps = match i {
                    1..=11 => 1200,
                    12..=27 => 2600,
                    _ => 4900,
                };
                assert_eq!(rate.poll(now, Some(rtt)), expected(kbps));
            }
            assert_eq!(rate.estimate(), 0);
            rate.select_quality(0);
            assert_eq!(
                rate.poll(start + Duration::from_secs(60), Some(rtt))
                    .max_long_edge,
                1280
            );
        }
    }

    #[test]
    fn original_ignores_sparse_estimates_but_yields_to_a_forward_queue() {
        let mut p = Path::new();
        p.rate.select_quality(1);
        let start = p.start;
        let at = |ms| start + Duration::from_millis(ms);
        p.rate.poll(start, Some(269));
        p.rate.submitted(start, 1, 260_000, true);
        for ms in (125..=4000).step_by(125) {
            p.rate
                .relay_delivered(at(ms), Duration::from_millis(269), Duration::ZERO, 650);
            let budget = p.frame(ms, if ms % 250 == 0 { 790 } else { 269 }, 290);
            assert_eq!(budget.max_long_edge, 2560);
            if ms >= 3500 {
                assert_eq!(budget.max_bitrate_kbps, 4900);
                assert_eq!(p.rate.detail_flight(at(ms)).unwrap().kbps, 4900);
            }
        }
        for (ms, delay, expected) in [(4125, 150, 2560), (4250, 350, 480)] {
            p.rate.relay_delivered(
                at(ms),
                Duration::from_millis(650),
                Duration::from_millis(delay),
                4000,
            );
            assert_eq!(p.frame(ms, 269, 7000).max_long_edge, expected);
        }
    }

    #[test]
    fn original_respects_multi_window_sharing_and_restarts_after_a_path_change() {
        let mut p = Path::new();
        p.rate.select_quality(1);
        let first = p.rate.poll(p.start, Some(269));
        p.rate.submitted(p.start, 1, 200_000, true);
        for i in 1..=32 {
            // A single motionless frame still gets the two refinement stages.
            let at = p.start + Duration::from_millis(i * RELAY_POLL_MS);
            let budget = p.rate.poll(at, Some(269));
            if i >= 28 {
                assert_eq!(budget.max_bitrate_kbps, 4900);
            }
        }
        let t = p.start + Duration::from_secs(4);
        p.rate.submitted(t, 1, 1000, false);
        p.rate.submitted(t, 2, 1000, true);
        let shared = p.rate.poll(t, Some(269));
        assert!(shared.max_long_edge < 2560 && shared.max_bitrate_kbps <= 2450);
        assert_eq!(p.rate.poll(t, None), RelayBudget::default());
        assert_eq!(p.rate.poll(t, Some(269)), first);
        p.rate.select_quality(5);
        assert_eq!(p.rate.poll(t, Some(269)).max_bitrate_kbps, 1100);
    }

    #[test]
    fn first_idr_grace_is_bounded_and_does_not_hide_real_pressure() {
        let mut p = Path::new();
        p.rate.select_quality(1);
        p.rate.poll(p.start, Some(269));
        p.rate.submitted(p.start, 1, 214_000, true);
        assert_eq!(p.frame(375, 625, 0).max_long_edge, 2560);
        // A second IDR and RTT growth alone do not prove a forward queue.
        p.rate
            .submitted(p.start + Duration::from_millis(750), 1, 72_000, true);
        assert_eq!(p.frame(1000, 830, 0).max_long_edge, 2560);
        p.rate.emergency();
        assert_eq!(p.frame(1125, 830, 0).max_long_edge, 480);

        for mode in [0, 1, 5] {
            let mut p = Path::new();
            p.rate.select_quality(mode);
            p.rate.submitted(p.start, 1, 72_000, true);
            let initial = p.frame(125, 83, 270).max_bitrate_kbps;
            let repeat = p.frame(250, 83, 270).max_bitrate_kbps;
            assert_eq!(
                (initial, repeat),
                if mode == 1 { (1200, 1200) } else { (1100, 175) }
            );
            p.rate.emergency();
            assert_eq!(p.frame(375, 83, 5000).max_bitrate_kbps, 100);
        }
    }

    #[test]
    fn a_recovering_packet_train_does_not_resize_a_clear_relay() {
        for mode in [0, 1] {
            let mut p = Path::new();
            p.rate.select_quality(mode);
            let initial = p.rate.poll(p.start, Some(269));
            p.rate.submitted(p.start, 1, 32_768, true);
            // The first two trains are ACK-clocked by the cold IDR. The
            // average is still below 1100 when the second one clears it.
            for (ms, rate) in [(1000, 675), (1250, 1250), (1625, 5000)] {
                p.rate.relay_delivered(
                    p.start + Duration::from_millis(ms),
                    Duration::from_millis(269),
                    Duration::ZERO,
                    6500,
                );
                let budget = p.frame(ms, 269, rate);
                assert!(budget.max_long_edge >= initial.max_long_edge);
            }
        }
    }

    #[test]
    fn quiet_relay_recovers_only_with_continuous_forward_progress() {
        for (mode, target) in [(0, (1280, 1100)), (1, (2560, 4900))] {
            let mut p = Path::new();
            p.rate.select_quality(mode);
            p.rate.emergency();
            let mut budget = p.frame(125, 269, 0);
            assert_eq!(budget.max_long_edge, 480);
            for i in 2..=240 {
                let now = p.start + Duration::from_millis(i * RELAY_POLL_MS);
                if i % 4 == 0 {
                    p.rate.submitted(now, 1, 250, false);
                    if i > 64 {
                        p.rate.relay_delivered(
                            now,
                            Duration::from_millis(269),
                            Duration::ZERO,
                            250,
                        );
                    }
                }
                budget = p.rate.poll(now, Some(269));
                if i <= 64 {
                    assert_eq!(budget.max_long_edge, 480);
                }
            }
            assert_eq!((budget.max_long_edge, budget.max_bitrate_kbps), target);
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
        // A measured narrow link, not the long handshake, selects 175 kbps.
        assert_eq!(p.frame(0, 620, 270).max_bitrate_kbps, 175);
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
        p.rate.poll(p.start, Some(230));
        // Start with a confirmed weak tier and no remaining capacity reports.
        p.rate.tier = 1;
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
    fn a_late_rtt_sample_cannot_charge_the_same_interruption_twice() {
        let mut p = Path::new();
        p.rate.prefer_detail = true;
        p.rate.tier = NARROW + 1;
        p.rate
            .relay_delivered(p.start, Duration::from_millis(240), Duration::ZERO, 2000);
        p.rate.emergency();
        p.rate.congestion();
        let retry = p.frame(375, 275, 0);
        assert_eq!(retry.max_long_edge, 960);
        assert_eq!(p.frame(625, 745, 0), retry);
        // A new writer failure has priority over any previous RTT grace.
        p.rate.emergency();
        p.rate.congestion();
        assert_eq!(p.frame(750, 740, 0).max_long_edge, 480);
    }

    #[test]
    fn multi_second_echoes_do_not_prove_a_relay_has_recovered() {
        let mut p = Path::new();
        p.rate.select_quality(1);
        p.rate.original_ramp = OriginalRamp::Congested(p.start);
        for i in 1..=48 {
            let ms = i * RELAY_POLL_MS;
            let now = p.start + Duration::from_millis(ms);
            p.rate
                .relay_delivered(now, Duration::from_secs(12), Duration::ZERO, 3000);
            assert_eq!(p.frame(ms, 9999, 5500).max_bitrate_kbps, 100);
        }
        let now = p.start + Duration::from_millis(6125);
        p.rate
            .relay_delivered(now, Duration::from_millis(280), Duration::ZERO, 3000);
        assert!(!p.rate.unresponsive_relay(now));
        assert!(p.rate.unresponsive_relay(now + Duration::from_secs(1)));
        p.rate.prefer_detail = false;
        assert!(!p.rate.unresponsive_relay(now + Duration::from_secs(1)));
    }

    #[test]
    fn a_drained_video_burst_can_retest_before_the_narrow_timeout() {
        // A real 280 kbps report supports the 640px/175 kbps tier, but
        // cannot authorize the blind 500 kbps recovery used in case one.
        for (had_hd, weak_sample, expected_edge) in
            [(true, false, 960), (false, false, 480), (true, true, 640)]
        {
            let mut p = Path::new();
            p.rate.prefer_detail = true;
            for i in 1..=10 {
                let ms = i * RELAY_POLL_MS;
                p.rate.relay_delivered(
                    p.start + Duration::from_millis(ms),
                    Duration::from_millis(260),
                    Duration::ZERO,
                    if had_hd { 9000 } else { 1100 },
                );
                p.frame(ms, 260, 0);
            }
            assert_eq!(p.rate.last_hd_video.is_some(), had_hd);
            p.rate.emergency();
            let mut budget = p.frame(1375, 290, 280);
            assert_eq!(budget.max_long_edge, 480);
            for i in 1..=39 {
                let ms = 1375 + i * RELAY_POLL_MS;
                p.rate.relay_delivered(
                    p.start + Duration::from_millis(ms),
                    Duration::from_millis(260),
                    Duration::from_millis(5),
                    1500,
                );
                budget = p.frame(ms, 260, if weak_sample && i % 4 == 0 { 280 } else { 0 });
                if weak_sample {
                    assert!(budget.max_bitrate_kbps <= 175);
                }
                if i <= 16 {
                    assert_eq!(budget.max_long_edge, 480);
                }
            }
            assert_eq!(
                budget.max_long_edge, expected_edge,
                "{had_hd} {weak_sample}"
            );
        }
    }

    #[test]
    fn small_clean_trains_do_not_pin_a_video_probe_to_the_lowest_rates() {
        let mut p = Path::new();
        p.rate.select_quality(1);
        p.rate.original_ramp = OriginalRamp::Congested(p.start);
        p.rate.tier = 2;
        for (i, kbps) in [410, 562, 619].into_iter().enumerate() {
            let ms = (i as u64 + 1) * RELAY_POLL_MS;
            let t = p.start + Duration::from_millis(ms);
            p.rate
                .relay_delivered(t, Duration::from_millis(270), Duration::ZERO, 3000);
            p.frame(ms, 270, kbps);
            assert!(!p.rate.recently_narrow(t));
            assert_eq!(p.rate.detail_flight(t).unwrap().kbps, 300);
        }
        // A low estimate accompanied by a queue must still stop the probe.
        let t = p.start + Duration::from_millis(500);
        p.rate.relay_delivered(
            t,
            Duration::from_millis(450),
            Duration::from_millis(180),
            3000,
        );
        p.frame(500, 450, 410);
        assert!(p.rate.recently_narrow(t));
        assert_eq!(p.rate.detail_flight(t), None);
    }

    #[test]
    fn a_low_estimate_outlives_an_emergency_until_new_evidence_arrives() {
        let mut p = Path::new();
        p.rate.prefer_detail = true;
        p.rate.emergency();
        p.frame(125, 300, 280);
        assert_eq!(p.rate.estimate(), 0);
        let start = p.start;
        let at = |ms| start + Duration::from_millis(ms);
        assert!(p.rate.recently_narrow(at(3000)));
        assert!(!p.rate.recently_narrow(at(5250)));
        p.rate
            .relay_delivered(at(250), Duration::from_millis(290), Duration::ZERO, 600);
        assert_eq!(p.rate.detail_flight(at(250)).unwrap().kbps, 0);
        p.frame(375, 260, 4500);
        assert!(!p.rate.recently_narrow(at(375)));
        assert!(p.rate.detail_flight(at(375)).unwrap().kbps > 0);
    }

    #[test]
    fn locked_video_uses_confirmed_room_at_five_megabits() {
        let mut p = Path::new();
        p.rate.select_quality(5);
        let mut budget = RelayBudget::default();
        for i in 1..=32 {
            let now = p.start + Duration::from_millis(i * RELAY_POLL_MS);
            p.rate.relay_delivered(
                now,
                Duration::from_millis(310),
                Duration::from_millis(8),
                16000,
            );
            budget = p.frame(i * RELAY_POLL_MS, 270, 5000);
        }
        assert_eq!(
            (
                budget.max_long_edge,
                budget.max_fps,
                budget.max_bitrate_kbps
            ),
            (1920, 24, 3500)
        );
        let now = p.start + Duration::from_millis(4125);
        p.rate.relay_delivered(
            now,
            Duration::from_millis(320),
            Duration::from_millis(12),
            14000,
        );
        assert_eq!(p.frame(4125, 270, 130).max_long_edge, 1920);
        p.rate.select_quality(0);
        // Change only the user preference; a new rate report would also
        // move the smoothed estimate after the deliberately slow sample.
        assert_eq!(p.frame(4250, 270, 0).max_long_edge, 1600);
        assert!(p.rate.detail_flight(now).is_none());
    }

    #[test]
    fn locked_relay_budget_uses_1440p_only_on_a_single_responsive_video_stream() {
        for (rtt, rate, fps, kbps) in [(65, 14000, 40, 8000), (270, 9600, 36, 6900)] {
            let mut p = Path::new();
            p.rate.select_quality(5);
            let mut b = RelayBudget::default();
            for i in 1..=48 {
                let t = i * RELAY_POLL_MS;
                let now = p.start + Duration::from_millis(t);
                p.rate.relay_delivered(
                    now,
                    Duration::from_millis(rtt),
                    Duration::from_millis(8),
                    17000,
                );
                b = p.frame(t, rtt as u32, rate);
                if i < 9 {
                    assert!(b.max_long_edge <= 1920);
                }
            }
            assert_eq!(
                (b.max_long_edge, b.max_fps, b.max_bitrate_kbps),
                (2560, fps, kbps)
            );
            let now = p.start + Duration::from_millis(6125);
            assert_eq!(p.rate.detail_flight(now).unwrap().kbps, kbps);
            // A slow echo on a still clear forward path should not send
            // 8 Mbps into a flight that can no longer accommodate it.
            p.rate.relay_delivered(
                now,
                Duration::from_millis(650),
                Duration::from_millis(5),
                15000,
            );
            b = p.frame(6125, 275, rate);
            assert_eq!((b.max_long_edge, b.max_bitrate_kbps), (1920, 3500));
            p.rate.submitted(now, 2, 500, false);
            b = p.frame(6250, 280, rate);
            assert!(b.max_bitrate_kbps <= 3000);
            assert!(p.rate.headroom.budget.is_none());
        }
    }

    #[test]
    fn a_1440p_keyframe_may_exceed_the_entry_rtt_but_cannot_mask_a_queue() {
        let mut p = Path::new();
        p.rate.select_quality(5);
        let origin = p.start;
        let at = |ms| origin + Duration::from_millis(ms);
        for i in 1..=32 {
            let ms = i * RELAY_POLL_MS;
            p.rate
                .relay_delivered(at(ms), Duration::from_millis(290), Duration::ZERO, 22000);
            p.frame(ms, 290, 9400);
        }
        let wide = p.rate.headroom.budget.unwrap();
        assert_eq!(wide.max_long_edge, 2560);
        p.rate.submitted(at(4040), 1, 128 * 1024, true);
        p.rate.relay_delivered(
            at(4450),
            Duration::from_millis(410),
            Duration::from_millis(120),
            0,
        );
        assert_eq!(p.frame(4500, 340, 0), wide);
        for ms in [4625, 4750, 4875] {
            p.rate.relay_delivered(
                at(ms),
                Duration::from_millis(450),
                Duration::from_millis(150),
                12000,
            );
            let b = p.frame(ms, 340, 0);
            if ms >= 4750 {
                assert!(b.max_long_edge < 2560);
            }
        }
    }

    #[test]
    fn late_batched_echoes_do_not_repeat_a_cut_or_trigger_a_growth_probe() {
        let mut p = Path::new();
        p.rate.select_quality(1);
        p.rate.original_ramp = OriginalRamp::Congested(p.start);
        p.rate.tier = NARROW;
        p.rate
            .relay_delivered(p.start, Duration::from_millis(305), Duration::ZERO, 1400);
        assert_eq!(p.frame(425, 500, 0).max_bitrate_kbps, 500);
        assert_eq!(p.frame(690, 530, 0).max_bitrate_kbps, 500);
        assert_eq!(p.frame(840, 660, 0).max_bitrate_kbps, 100);
    }

    #[test]
    fn a_very_long_return_trip_blocks_only_the_extra_headroom() {
        let mut p = Path::new();
        p.rate.select_quality(5);
        let mut b = RelayBudget::default();
        for i in 1..=104 {
            let ms = i * RELAY_POLL_MS;
            let rtt = if i == 32 { 795 } else { 265 };
            let now = p.start + Duration::from_millis(ms);
            p.rate
                .relay_delivered(now, Duration::from_millis(rtt), Duration::ZERO, 13000);
            b = p.frame(ms, 260, 5000);
            if (32..88).contains(&i) {
                assert_eq!((b.max_long_edge, b.max_bitrate_kbps), (1920, 2700));
            }
        }
        assert_eq!(b.max_bitrate_kbps, 3500);
    }

    #[test]
    fn unconfirmed_or_automatic_video_keeps_the_common_ceiling() {
        for locked in [true, false] {
            let mut p = Path::new();
            p.rate.select_quality(if locked { 5 } else { 0 });
            for i in 1..=48 {
                let t = i * RELAY_POLL_MS;
                let now = p.start + Duration::from_millis(t);
                if !locked {
                    p.rate
                        .relay_delivered(now, Duration::from_millis(70), Duration::ZERO, 17000);
                }
                let budget = p.frame(t, 70, 16000);
                assert!(budget.max_long_edge <= 1920);
                assert!(budget.max_bitrate_kbps <= 6000);
            }
        }
    }

    #[test]
    fn high_bitrate_retry_falls_back_to_720p_then_yields_to_a_second_stall() {
        let mut p = Path::new();
        p.rate.prefer_detail = true;
        p.rate.video_detail = true;
        p.rate.tier = 8;
        p.rate.last_report = Some(p.start);
        p.rate.estimate = 5000;
        for (i, edge, kbps) in [(1, 1280, 1100), (2, 480, 100)] {
            let t = i * 625;
            p.rate.relay_delivered(
                p.start + Duration::from_millis(t - 470),
                Duration::from_millis(260),
                Duration::from_millis(10),
                13000,
            );
            p.rate.emergency();
            p.rate.congestion();
            let b = p.frame(t, 280, 0);
            assert_eq!((b.max_long_edge, b.max_bitrate_kbps), (edge, kbps));
            assert!(b.max_fps <= 10);
        }
    }

    #[test]
    fn a_quiet_720p_replacement_can_recover_original_after_a_stall() {
        let mut p = Path::new();
        p.rate.select_quality(1);
        p.rate.video_detail = true;
        p.rate.tier = 8;
        p.rate.last_report = Some(p.start);
        p.rate.estimate = 5000;
        p.rate
            .relay_delivered(p.start, Duration::from_millis(269), Duration::ZERO, 12_000);
        p.rate.emergency();
        p.rate.congestion();
        let mut budget = p.frame(375, 269, 0);
        assert_eq!(budget.max_long_edge, 1280);
        for ms in (500..=6500).step_by(125) {
            let now = p.start + Duration::from_millis(ms);
            p.rate.submitted(now, 1, 625, false);
            p.rate
                .relay_delivered(now, Duration::from_millis(269), Duration::ZERO, 625);
            budget = p.rate.poll(now, Some(269));
        }
        assert_eq!(budget.max_long_edge, 2560);
        assert_eq!(budget.max_bitrate_kbps, 2600);
    }

    #[test]
    fn only_one_recent_clean_original_stall_can_keep_540p() {
        for (high, queue_ms, estimate, expected) in [
            (true, 8, 1700, 960),
            (true, 170, 1700, 480),
            (true, 8, 280, 480),
            (false, 8, 1700, 480),
        ] {
            let mut p = Path::new();
            p.rate.prefer_detail = high;
            p.rate.tier = NARROW + 1;
            p.rate.estimate = estimate;
            p.rate.last_report = Some(p.start);
            for i in 1..=2 {
                let t = p.start + Duration::from_millis(500 * i);
                p.rate.relay_delivered(
                    t - Duration::from_millis(320),
                    Duration::from_millis(260),
                    Duration::from_millis(queue_ms),
                    1500,
                );
                p.rate.emergency();
                p.rate.congestion();
                let b = p.frame(500 * i, 285, 0);
                assert_eq!(b.max_long_edge, if i == 1 { expected } else { 480 });
                assert!(b.max_fps <= 10);
                assert_eq!(p.rate.detail_flight(t), None);
            }
        }
    }

    #[test]
    fn a_cold_keyframe_can_outlast_one_sparse_ack_gap_but_not_a_disconnect() {
        let mut p = Path::new();
        let at = |ms| p.start + Duration::from_millis(ms);
        p.rate.prefer_detail = true;
        p.rate.poll(at(125), Some(380));
        p.rate
            .relay_delivered(at(500), Duration::from_millis(300), Duration::ZERO, 400);
        p.rate.submitted(at(650), 1, 18000, true);
        assert_eq!(
            p.rate.detail_flight(at(1650)).map(|d| d.rtt),
            Some(Duration::from_millis(300))
        );
        assert_eq!(p.rate.detail_flight(at(2100)), None);
        p.rate.submitted(at(2200), 1, 18000, true);
        assert_eq!(p.rate.detail_flight(at(2200)), None);
    }

    #[test]
    fn locked_original_probes_at_one_fps_only_with_continuous_delta_echoes() {
        for direct in [false, true] {
            for (mode, interval, bytes, recovers) in [
                (5, 8, 4500, true),
                (5, 8, 0, false),
                (5, 12, 4500, false),
                (1, 8, 4500, false),
            ] {
                let start = Instant::now();
                let mut rate = RelayRate::default();
                rate.select_quality(mode);
                let poll = |r: &mut RelayRate, t| {
                    if direct {
                        r.poll_direct(t, 310)
                    } else {
                        r.poll(t, Some(310))
                    }
                };
                poll(&mut rate, start);
                rate.emergency();
                let mut budget = poll(&mut rate, start + Duration::from_millis(125));
                assert_eq!(budget.max_bitrate_kbps, 100);
                for i in 2..=144 {
                    let now = start + Duration::from_millis(i * RELAY_POLL_MS);
                    if i % interval == 0 {
                        let rtt = Duration::from_millis(330 + (i % 3) * 8);
                        rate.submitted(now, 1, 4500, bytes == 0);
                        if direct {
                            rate.delivered(now, rtt, bytes);
                        } else {
                            rate.relay_delivered(now, rtt, Duration::from_millis(15), bytes);
                        }
                    }
                    budget = poll(&mut rate, now);
                }
                assert_eq!(
                    budget.max_bitrate_kbps >= 750,
                    recovers,
                    "direct={direct} mode={mode} interval={interval} bytes={bytes} {budget:?}"
                );
                rate.emergency();
                assert_eq!(
                    poll(&mut rate, start + Duration::from_secs(19)).max_bitrate_kbps,
                    100
                );
            }
        }
    }

    #[test]
    fn sparse_detail_requires_continuous_timed_deltas() {
        let start = Instant::now();
        let mut rate = RelayRate {
            prefer_detail: true,
            ..Default::default()
        };
        let mut budget = rate.poll(start, Some(340));
        for i in 1..=144 {
            let now = start + Duration::from_millis(i * RELAY_POLL_MS);
            if i % 4 == 0 {
                rate.submitted(now, 1, 250, false);
                rate.relay_delivered(
                    now,
                    Duration::from_millis(320 + (i % 3) * 40),
                    Duration::from_millis(15),
                    250,
                );
            }
            budget = rate.poll(now, Some([315, 410, 290, 480][i as usize % 4]));
        }
        assert!(budget.max_long_edge >= 1280, "{budget:?}");
        assert_eq!(rate.estimate(), 0);
        rate.emergency();
        for i in 145..=200 {
            let now = start + Duration::from_millis(i * RELAY_POLL_MS);
            rate.submitted(now, 1, 300, false);
            assert_eq!(rate.poll(now, Some(340)).max_long_edge, 480);
        }
    }

    #[test]
    fn delayed_ack_batch_and_keyframes_alone_cannot_prove_detail() {
        let mut p = Path::new();
        p.rate.prefer_detail = true;
        let now = p.start + Duration::from_secs(1);
        for rtt in [880, 630, 380, 130] {
            p.rate
                .relay_delivered(now, Duration::from_millis(rtt), Duration::ZERO, 300);
        }
        assert!(!p.rate.detail.steady(now, DETAIL_GAP));
        for i in 1..=8 {
            let t = now + Duration::from_millis(i * 500);
            p.rate
                .relay_delivered(t, Duration::from_millis(300), Duration::ZERO, 0);
            assert!(!p.rate.detail.steady(t, DETAIL_GAP));
        }
    }

    #[test]
    fn original_resize_uses_the_submitted_keyframe_and_respects_a_real_stall() {
        let mut p = Path::new();
        p.rate.select_quality(1);
        p.rate.original_ramp = OriginalRamp::Congested(p.start);
        p.rate.tier = NARROW;
        p.rate.last_change = Some(p.start);
        let at = |ms| p.start + Duration::from_millis(ms);
        p.rate
            .relay_delivered(at(475), Duration::from_millis(320), Duration::ZERO, 500);
        p.rate.submitted(at(600), 1, 14000, true);
        assert_eq!(p.frame(1100, 240, 0).max_long_edge, 960);
        p.rate.emergency();
        assert_eq!(p.frame(1225, 240, 0).max_long_edge, 480);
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
            p.rate.relay_delivered(
                now,
                Duration::from_millis(340),
                Duration::from_millis(i % 25),
                bytes,
            );
            if i == 6 {
                // A short train at startup, then no packet train.
                p.rate.report(149);
            }
            budget = p.rate.poll(now, Some([375, 210, 560, 325][i as usize % 4]));
        }
        assert!(budget.max_long_edge >= 1280, "{budget:?}");
        for (t, queue) in [(18125, 170), (18250, 365)] {
            let now = p.start + Duration::from_millis(t);
            p.rate.relay_delivered(
                now,
                Duration::from_millis(400),
                Duration::from_millis(queue),
                2000,
            );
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
        assert_eq!(budget.max_long_edge, 1920, "{budget:?}");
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
        assert_eq!(p.frame(1125, 130, 2000), initial);
        assert!(p.frame(1375, 135, 2000).max_fps < initial.max_fps);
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
        assert_eq!(reconnect.max_bitrate_kbps, 1100);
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
