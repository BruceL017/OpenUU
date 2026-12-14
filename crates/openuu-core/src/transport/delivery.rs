//! Passive measurement shared by the native and WebAssembly receivers.
//! Use one monotonically increasing local clock. No sender clock, capture PTS,
//! cross-device clock synchronization or diagnostic padding is needed.

/// Coalescing can put several QUIC packets in the first relay read. Count
/// only bytes arriving *after* the initial burst. Guessing one MTU instead
/// badly overestimates short frames on TCP-backed relays.
pub(crate) async fn read_payload(
    stream: &mut iroh::endpoint::RecvStream,
    payload: &mut [u8],
    clock_us: impl Fn() -> u64,
) -> Result<(u64, u64, usize), ()> {
    let start = clock_us();
    let mut buffered = 0;
    while buffered < payload.len() {
        let n = stream
            .read(&mut payload[buffered..])
            .await
            .map_err(|_| ())?
            .ok_or(())?;
        if clock_us().saturating_sub(start) >= 1000 {
            stream
                .read_exact(&mut payload[buffered + n..])
                .await
                .map_err(|_| ())?;
            break;
        }
        buffered += n;
    }
    Ok((start, clock_us(), payload.len() - buffered))
}

#[derive(Default)]
pub(crate) struct DeliveryMeter {
    start_us: Option<u64>,
    rates: Vec<u32>,
}

impl DeliveryMeter {
    /// Time the packet train of a frame, starting *after* its header arrives.
    /// Gaps between frames are mostly capture/encoder idle time. Including them
    /// would make an encoder capped at 1 Mb/s look like a 1 Mb/s path forever.
    pub(crate) fn record(&mut self, start_us: u64, end_us: u64, bytes: usize) -> Option<u32> {
        let elapsed = end_us.checked_sub(start_us)?;
        // Tiny frames, and frames already buffered when read, carry very little
        // timing information.
        if bytes < 1400 || elapsed < 1000 {
            return None;
        }
        if self
            .start_us
            .is_none_or(|t| end_us.saturating_sub(t) > 1_500_000)
        {
            self.start_us = Some(start_us);
            self.rates.clear();
        }
        // A relay TCP read can also end halfway through a QUIC datagram.
        // Discount half a typical 1200-byte datagram for the unobservable
        // leading fraction. It matters most on short low-bitrate frames.
        let rate = ((bytes - 600) as u64 * 8000 / elapsed).clamp(100, 30_000) as u32;
        if self.rates.len() < 128 {
            self.rates.push(rate);
        }
        // A median rejects occasional retransmissions and coalesced TCP reads.
        // A single cold-start IDR can span multiple congestion windows.
        if self.rates.len() < 3 || end_us.saturating_sub(self.start_us?) < 300_000 {
            return None;
        }
        let middle = self.rates.len() / 2;
        let kbps = *self.rates.select_nth_unstable(middle).1;
        self.start_us = Some(end_us);
        self.rates.clear();
        Some(kbps)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_capture_idle_time_tiny_frames_and_outliers() {
        let mut m = DeliveryMeter::default();
        assert_eq!(m.record(0, 30_000, 100), None);
        assert_eq!(m.record(0, 20, 20_000), None);
        assert_eq!(m.record(0, 160_000, 20_000), None);
        assert_eq!(m.record(180_000, 200_000, 13_100), None);
        assert_eq!(m.record(380_000, 400_000, 13_100), Some(5000));
        assert_eq!(m.record(5_000_000, 5_020_000, 13_100), None);
    }
}
