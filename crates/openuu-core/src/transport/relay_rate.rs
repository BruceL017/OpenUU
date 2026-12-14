//! The receiver measures media delivery. Only the host sets encoder limits.
//! All time and inputs are explicit so path changes can be tested without I/O.
use std::collections::HashMap;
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
    (0, 960, 15, 500),
    (1200, 960, 18, 750),
    (1750, 1280, 20, 1100),
    (2500, 1280, 22, 1500),
    (3100, 1440, 24, 2050),
    (4000, 1600, 28, 2700),
    (6700, 1920, 30, 4300),
    (8900, 1920, 30, 6000),
];
const START: usize = 2;
const IDLE: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(super) struct RelayRate {
    windows: HashMap<u32, Instant>,
    last_poll: Option<Instant>,
    last_change: Option<Instant>,
    last_report: Option<Instant>,
    pending_kbps: Option<u32>,
    estimate: u32,
    tier: usize,
    higher: u8,
    floor: u32,
    prev_rtt: u32,
    elevated_since: Option<Instant>,
    stable_since: Option<(Instant, u32)>,
    lost: bool,
    last_keyframe: Option<Instant>,
    bytes: u64,
    busy_since: Option<Instant>,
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

    pub fn report(&mut self, kbps: u32) {
        if kbps > 0 {
            self.pending_kbps = Some(kbps.clamp(100, 30_000));
        }
    }

    pub fn estimate(&self) -> u32 {
        self.estimate
    }

    fn change(&mut self, now: Instant, tier: usize) {
        self.tier = tier;
        self.higher = 0;
        self.busy_since = None;
        self.last_change = Some(now);
    }

    pub fn poll(&mut self, now: Instant, rtt: Option<u32>) -> RelayBudget {
        let Some(ms) = rtt else {
            *self = Self::default();
            return RelayBudget::default();
        };
        if !self.active(now) {
            *self = Self {
                tier: START,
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
        let elevated = over >= 35.max(self.floor / 3);
        let changed_ago = self
            .last_change
            .map_or(Duration::MAX, |t| now.saturating_duration_since(t));
        let recent = self
            .last_report
            .is_some_and(|t| now.saturating_duration_since(t) < IDLE);
        let sample = self.pending_kbps.take();
        if let Some(rate) = sample {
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
        let pressure = (spike
            || (sustained && (growth > 0 || changed_ago >= Duration::from_secs(2))))
            && bytes > 0
            && changed_ago >= Duration::from_millis(900);
        if (lost && changed_ago >= Duration::from_millis(400)) || pressure {
            let steps = if lost || spike || over >= 90 { 3 } else { 1 };
            self.change(now, self.tier.saturating_sub(steps));
        } else if sample.is_some() {
            let target = TIERS
                .iter()
                .rposition(|t| self.estimate >= t.0)
                .unwrap_or(0);
            if target < self.tier
                && self.estimate < TIERS[self.tier].0 * 9 / 10
                && (self.estimate < 1100
                    || (recent && (elevated || self.estimate < TIERS[self.tier].0 * 4 / 5)))
            {
                self.change(now, target);
            } else if target > self.tier && !elevated {
                self.higher = self.higher.saturating_add(1);
                if self.higher >= 2 && changed_ago >= Duration::from_millis(1500) {
                    self.change(now, target);
                }
            } else {
                self.higher = 0;
            }
        } else if !recent && !elevated && self.tier + 1 < TIERS.len() {
            // Older receivers and very small frames provide no train estimates.
            // Only test one step up after sustained demand and a flat RTT.
            if dt > 0 && bytes * 8 >= dt * u64::from(TIERS[self.tier].3) / 2 {
                let start = *self.busy_since.get_or_insert(now);
                if now.saturating_duration_since(start) >= Duration::from_secs(2)
                    && changed_ago >= Duration::from_secs(4)
                {
                    self.change(now, self.tier + 1);
                }
            } else {
                self.busy_since = None;
            }
        } else {
            self.busy_since = None;
        }
        // The encoders share a session budget, subject to the common MFT
        // minimum of 500 kbit/s per active stream.
        let kbps = (TIERS[self.tier].3 / self.windows.len().max(1) as u32).max(500);
        let &(_, max_long_edge, max_fps, _) = TIERS.iter().rev().find(|t| t.3 <= kbps).unwrap();
        RelayBudget {
            max_long_edge,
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
        assert_eq!(p.rate.poll(now, Some(250)).max_bitrate_kbps, 1100);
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
