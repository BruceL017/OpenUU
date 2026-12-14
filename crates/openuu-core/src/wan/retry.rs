//! Supplement Iroh's initial hole punches and its periodic path check.
//! Only the authenticated dialer runs this, and only while the selected
//! transport is a relay. Iroh remains responsible for validating and
//! migrating paths on the original connection.

use iroh::{endpoint::Connection, Endpoint};
use std::time::Duration;
use tokio::time::{sleep, timeout};

// Leave the first few seconds to native discovery. Space out unsuccessful
// attempts and avoid synchronized bursts after suspension or a slow dial.
fn delay(round: usize) -> Duration {
    const GAPS: [u64; 5] = [8, 9, 12, 16, 30];
    Duration::from_secs(GAPS[round.min(GAPS.len() - 1)])
}

async fn probe(ep: &Endpoint, session: &Connection) {
    // Iroh 1.5 has no public "retry now" API. A new authenticated QUIC
    // connection on the SAME endpoint triggers the peer's shared path
    // discovery. Do not bind another endpoint (it would evict our relay
    // registration), send Hello, or open any application streams.
    let dial = ep.connect(session.remote_id(), session.alpn());
    let Ok(Ok(aux)) = timeout(Duration::from_secs(3), dial).await else {
        return;
    };
    // The traversal round can run on either connection. Give it time to
    // finish. Older OpenUU hosts treat a close before Hello as a lost race.
    let _ = timeout(Duration::from_secs(2), aux.closed()).await;
    aux.close(0u32.into(), b"path check complete");
}

pub(crate) async fn maintain(ep: Endpoint, session: Connection) {
    if !session.side().is_client() {
        return;
    }
    let mut paths = session.paths_stream();
    while paths
        .wait_any(|p| p.is_selected() && p.is_relay())
        .await
        .is_some()
    {
        let retry = async {
            let mut round = 0;
            loop {
                sleep(delay(round)).await;
                if ep.is_closed() || session.close_reason().is_some() {
                    return;
                }
                // A path update and the timer can be ready in the same poll.
                if session
                    .paths()
                    .iter()
                    .any(|p| p.is_selected() && p.is_relay())
                {
                    probe(&ep, &session).await;
                    round = round.saturating_add(1);
                }
            }
        };
        tokio::select! {
            biased;
            _ = session.closed() => return,
            changed = paths.wait_none(|p| p.is_selected() && p.is_relay()) => {
                if changed.is_none() { return; }
            }
            _ = retry => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_back_off_but_never_stop_on_a_persistent_relay() {
        assert!(delay(0) >= Duration::from_secs(5));
        for i in 1..20 {
            assert!(delay(i) >= delay(i - 1));
        }
        assert_eq!(delay(usize::MAX), Duration::from_secs(30));
        assert!(delay(0) + delay(1) + delay(2) < Duration::from_secs(40));
    }
}
