//! Relay writes complete when QUIC buffers the bytes. Track actual delivery
//! separately, without retaining payloads or comparing clocks across devices.
use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::relay_rate::DetailFlight;
use crate::protocol::VideoFrame;

const HISTORY: usize = 96;

struct Sent {
    window: u32,
    pts: u64,
    at: Instant,
    key: bool,
    bytes: usize,
}

#[derive(Default)]
pub(super) struct Flight {
    sent: VecDeque<Sent>,
    // Presence requires a matching echo. Older peers send only a rate.
    floor: Option<Duration>,
    last_write: Option<Instant>,
    last_ack: Option<Instant>,
    timing: RelayTiming,
    direct_rtt: Option<Duration>,
}

/// Arrival intervals minus send intervals reveal growth of the *forward*
/// queue. The two clocks have arbitrary origins. Never use capture PTS as
/// a clock, and never count the return trip as video queueing.
#[derive(Default)]
struct RelayTiming {
    origin: Option<Instant>,
    floor_us: i128,
    next_min: Option<i128>,
    epoch: Option<Instant>,
    reverse_peak: Option<(Instant, Duration)>,
    last_base: Option<(Instant, Duration)>,
}

impl RelayTiming {
    fn sample(&mut self, now: Instant, rtt: Duration, rx_us: u64) -> Option<Duration> {
        let sent = now.checked_sub(rtt)?;
        let Some(origin) = self.origin else {
            self.origin = Some(sent);
            self.epoch = Some(now);
            self.floor_us = rx_us.into();
            return None;
        };
        let offset = i128::from(rx_us) - sent.checked_duration_since(origin)?.as_micros() as i128;
        // Keep the minimum across the current and preceding ten seconds
        // to tolerate clock drift and an occasional change of base latency.
        if now.saturating_duration_since(self.epoch?) >= Duration::from_secs(10) {
            self.epoch = Some(now);
            self.floor_us = self.next_min.take().unwrap_or(offset);
        }
        self.next_min = Some(self.next_min.unwrap_or(offset).min(offset));
        self.floor_us = self.floor_us.min(offset);
        let extra = Duration::from_micros((offset - self.floor_us).try_into().ok()?);
        // Reject inconsistent clocks/reports, including reordered windows.
        if extra > rtt + Duration::from_millis(5) {
            return None;
        }
        let base = rtt.saturating_sub(extra);
        self.last_base = Some((now, base));
        if self.reverse_peak.is_none_or(|(at, peak)| {
            base >= peak || now.saturating_duration_since(at) > Duration::from_secs(2)
        }) {
            self.reverse_peak = Some((now, base));
        }
        Some(extra)
    }
}

#[derive(Debug, PartialEq)]
pub(super) enum Permit {
    Send,
    Wait(Duration),
    Recover,
}

impl Flight {
    // State::select replaces the entire flight when changing paths.
    pub fn set_direct_rtt(&mut self, ms: u32) {
        self.direct_rtt = (ms != 0).then(|| Duration::from_millis(ms.min(500).into()));
    }

    pub fn relay_delay(&mut self, now: Instant, rtt: Duration, rx_us: u64) -> Option<Duration> {
        self.timing.sample(now, rtt, rx_us)
    }

    pub fn forget(&mut self, window: u32) {
        self.sent.retain(|f| f.window != window);
    }

    // On a severely delayed relay the first echo can arrive many seconds
    // late, or fall out of the history before establishing an RTT floor.
    // Reset only this window and replace its stale chain with a fresh IDR.
    pub fn expire_unconfirmed(&mut self, window: u32, now: Instant) -> bool {
        if !self.sent.iter().any(|f| {
            f.window == window && now.saturating_duration_since(f.at) >= Duration::from_millis(1500)
        }) {
            return false;
        }
        self.forget(window);
        if self.sent.is_empty() {
            self.floor = None;
        }
        true
    }

    pub fn record(&mut self, frame: &VideoFrame, now: Instant) {
        if self.sent.len() == HISTORY {
            self.sent.pop_front();
        }
        self.last_write = Some(now);
        self.sent.push_back(Sent {
            window: frame.window_id,
            pts: frame.timestamp_us,
            at: now,
            key: frame.is_keyframe(),
            bytes: frame.payload.len(),
        });
    }

    pub fn confirm(&mut self, window: u32, pts: u64, now: Instant) -> Option<(Duration, usize)> {
        // Each window uses an ordered QUIC stream. Match by equality, never
        // ordering: a new encoder can restart its timestamps at zero.
        let index = self
            .sent
            .iter()
            .position(|f| f.window == window && f.pts == pts)?;
        let frame = &self.sent[index];
        let delay = now.saturating_duration_since(frame.at);
        // Only count the matched delta. An IDR or a delayed cumulative
        // acknowledgement must not look like sustained encoder demand.
        let bytes = if frame.key { 0 } else { frame.bytes };
        self.last_ack = Some(now);
        self.floor = Some(self.floor.map_or(delay, |old| old.min(delay)));
        let mut left = index + 1;
        self.sent.retain(|f| {
            let keep = left == 0 || f.window != window;
            left = left.saturating_sub(1);
            keep
        });
        Some((delay, bytes))
    }

    pub fn permit(
        &mut self,
        frame: &VideoFrame,
        now: Instant,
        detail: Option<DetailFlight>,
    ) -> Permit {
        if self
            .last_write
            .is_some_and(|t| now.saturating_duration_since(t) >= Duration::from_secs(2))
        {
            *self = Self::default();
        }
        let Some(floor) = self.floor else {
            return Permit::Send;
        };
        let Some(first) = self.sent.iter().find(|f| f.window == frame.window_id) else {
            return Permit::Send;
        };
        // Allow normal RTT, jitter and a larger initial IDR burst. Stop
        // feeding QUIC while feedback catches up. Hold the *queued* frame so
        // an incoming IDR can still replace it, even during the wait.
        // At the low tiers the price of an extra IDR exceeds several
        // frames. Cellular ACKs can arrive in bursts. A few KiB alone do
        // not justify interrupting playback, even with substantial jitter.
        let mut bytes = 0usize;
        let mut largest_idr = 0usize;
        let mut delta_bytes = 0usize;
        for sent in self.sent.iter().filter(|f| f.window == frame.window_id) {
            bytes += sent.bytes;
            if sent.key {
                largest_idr = largest_idr.max(sent.bytes);
            } else {
                delta_bytes += sent.bytes;
            }
        }
        if bytes < 16 * 1024 {
            return Permit::Send;
        }
        // Serializing a 20 KiB IDR at 500 kbps alone takes ~330 ms.
        // Hold following deltas before declaring that IDR lost.
        let slack = if first.key { 110 } else { 28 };
        let mut soft = floor + (floor / 4).max(Duration::from_millis(slack));
        let burst = bytes.saturating_add(frame.payload.len());
        if let Some(rtt) = self.direct_rtt {
            // A cold direct path may first echo a large IDR. Its full
            // serialization delay is not the baseline for the next GOP.
            soft = soft.min(rtt + Duration::from_millis(320));
            if largest_idr > 0
                && !frame.is_keyframe()
                && burst <= 224 * 1024
                && delta_bytes + frame.payload.len() <= 16 * 1024
            {
                // A resize can land behind an unconfirmed delta. Only
                // tiny dependent frames get this grace, measured from the
                // oldest outstanding frame. DirectBacklog still cuts a
                // stalled sender independently of these echo deadlines.
                let base = rtt.min(floor + Duration::from_millis(100));
                soft = soft
                    .max((base * 3 + Duration::from_millis(60)).min(Duration::from_millis(1300)));
            }
        }
        let detail_rtt = detail.map(|d| d.rtt);
        if let Some(rtt) = detail_rtt.filter(|_| burst <= 96 * 1024) {
            soft = soft.max(rtt + Duration::from_millis(35));
            // A small flight may include a resize IDR behind an earlier
            // delta. A fast minimum echo should not cut this chain in half.
            if (first.key && first.bytes <= 64 * 1024) || (burst <= 48 * 1024 && floor < rtt) {
                soft = soft.max(rtt * 2);
            }
        }
        // The peak can expire between two ACKs. During that gap keep the
        // latest valid measurement instead of falling back to a much older
        // minimum. The next ACK starts a new peak interval as usual.
        let reverse = self.timing.reverse_peak.map(|(at, peak)| {
            if detail_rtt.is_some() && now.saturating_duration_since(at) >= Duration::from_secs(2) {
                self.timing.last_base.unwrap_or((at, peak))
            } else {
                (at, peak)
            }
        });
        if let Some((at, peak)) = reverse {
            // A quiet desktop can leave QUIC with a cold congestion window.
            // A resize IDR may need two additional round trips. Only allow
            // tiny deltas behind that one keyframe, never a growing backlog.
            if detail_rtt.is_some()
                && first.key
                && first.bytes <= 36 * 1024
                && bytes - first.bytes + frame.payload.len() <= 4096
                && now.saturating_duration_since(at) < Duration::from_secs(3)
            {
                let base = peak.min(floor + Duration::from_millis(300));
                soft = soft.max(base + (base * 2).min(Duration::from_millis(740)));
            }
            // ACK batching must not reset a healthy reference chain. A cold
            // resize IDR can take a second congestion window after tiny deltas.
            // Bound this grace by time and in-flight bytes, even on silence.
            // At 2.7 Mbps and 500 ms even a healthy flight holds ~169 kB.
            if now.saturating_duration_since(at) < Duration::from_secs(2) && bytes <= 384 * 1024 {
                let base = peak.min(floor + Duration::from_millis(300));
                soft = soft.max(base + Duration::from_millis(35));
                // A fixed byte cutoff makes a high bitrate stream look
                // stalled even when the entire forward path is clear. Bound
                // the grace by the encoder's actual budget (kb/s * ms / 8)
                // plus one frame. A timed-out or growing forward queue has
                // no detail allowance, regardless of the requested quality.
                if let Some(detail) = detail {
                    let jitter = base.saturating_sub(floor) / 2;
                    // A first ACK burst can arrive before we have measured
                    // its peak. Allow a round trip and a half of variation,
                    // with a hard time ceiling even on very slow routes.
                    let window = (peak.max(detail.rtt) + jitter.max(detail.rtt + detail.rtt / 2))
                        .min(Duration::from_millis(820));
                    let flight = detail.kbps as usize * window.as_millis() as usize / 8;
                    let frame_room = (detail.kbps as usize * 100 / 8)
                        .clamp(16 * 1024, 48 * 1024)
                        .max(largest_idr.min(72 * 1024));
                    // A 175/300 kbps recovery probe also needs a full
                    // feedback window. Otherwise a pause in reverse ACKs
                    // can repeatedly tear down the same tiny stream.
                    if detail.kbps >= 175 && burst <= (flight + frame_room).min(384 * 1024) {
                        soft = soft.max(window);
                    } else if burst <= 64 * 1024 {
                        soft = soft.max((base + jitter).min(Duration::from_millis(700)));
                    }
                }
                if first.key && first.bytes <= 48 * 1024 && bytes <= 72 * 1024 {
                    soft = soft.max(base + base.min(Duration::from_millis(380)));
                }
            }
        }
        let late = now.saturating_duration_since(first.at);
        // Modest dips still deliver a continuous stream. Let the rate
        // estimator downshift without paying for an additional recovery IDR.
        let draining = self
            .last_ack
            .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(65));
        let drain_base = self.direct_rtt.map_or(floor, |rtt| floor.min(rtt));
        if late < soft || (draining && late < drain_base + Duration::from_millis(275)) {
            return Permit::Send;
        }
        let deadline = soft + Duration::from_millis(if first.key { 245 } else { 130 });
        if late >= deadline {
            // Wait for a new delivery sample before declaring a second
            // stall. The replacement IDR can sit behind old TCP bytes.
            self.forget(frame.window_id);
            if self.sent.is_empty() {
                self.floor = None;
            }
            return Permit::Recover;
        }
        Permit::Wait(deadline - late)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forward_growth_is_independent_of_handset_clock_and_ack_delay() {
        let mut timing = RelayTiming::default();
        let start = Instant::now();
        let mut sample = |sent_ms, rtt_ms, received_ms| {
            let rtt = Duration::from_millis(rtt_ms);
            timing.sample(
                start + Duration::from_millis(sent_ms) + rtt,
                rtt,
                9_100_000_000u64 + 1000u64 * received_ms,
            )
        };
        assert_eq!(sample(0, 300, 50u64), None);
        assert_eq!(sample(250, 500, 300), Some(Duration::ZERO));
        assert_eq!(sample(500, 310, 550), Some(Duration::ZERO));
        assert_eq!(sample(750, 470, 960), Some(Duration::from_millis(160)));
        assert_eq!(sample(1000, 300, 1050), Some(Duration::ZERO));
        assert_eq!(sample(1250, 300, 9000), None);
    }
}
