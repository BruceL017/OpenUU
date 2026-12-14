//! Relay writes complete when QUIC buffers the bytes. Track actual delivery
//! separately, without retaining payloads or comparing clocks across devices.
use std::collections::VecDeque;
use std::time::{Duration, Instant};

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
}

#[derive(Debug, PartialEq)]
pub(super) enum Permit {
    Send,
    Wait(Duration),
    Recover,
}

impl Flight {
    pub fn forget(&mut self, window: u32) {
        self.sent.retain(|f| f.window != window);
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

    pub fn permit(&mut self, frame: &VideoFrame, now: Instant) -> Permit {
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
        let bytes: usize = self
            .sent
            .iter()
            .filter(|f| f.window == frame.window_id)
            .map(|f| f.bytes)
            .sum();
        if bytes < 16 * 1024 {
            return Permit::Send;
        }
        // Serializing a 20 KiB IDR at 500 kbps alone takes ~330 ms.
        // Hold following deltas before declaring that IDR lost.
        let slack = if first.key { 110 } else { 28 };
        let soft = floor + (floor / 4).max(Duration::from_millis(slack));
        let late = now.saturating_duration_since(first.at);
        // Modest dips still deliver a continuous stream. Let the rate
        // estimator downshift without paying for an additional recovery IDR.
        let draining = self
            .last_ack
            .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(65));
        if late < soft || (draining && late < floor + Duration::from_millis(275)) {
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
