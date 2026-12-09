//! Publish-lifetime guard.
//!
//! Emission stops by itself after a short window so a forgotten hub does not
//! keep serving content forever. The core is the single source of truth: when
//! the window ends (or the LAN changes) it stops the content server, sends the
//! explicit end-of-emission tombstone and reports the reason back, so every
//! platform's UI can leave the "live" state instead of showing a button that no
//! longer does anything.
//!
//! The decision and the clock are separated from the effects, which keeps them
//! testable without a Tauri app handle.

use serde::Serialize;
use std::net::IpAddr;
use std::time::{Duration, Instant};

/// Safety window: emission stops 5 minutes after the first item was published.
pub const MAX_PUBLISH_LIFETIME: Duration = Duration::from_secs(5 * 60);

/// How often the guard re-checks the clock and the LAN address.
pub const GUARD_POLL_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// The 5-minute safety window elapsed.
    LifetimeExpired,
    /// The LAN address changed, so the announced address is stale.
    NetworkChanged,
}

impl StopReason {
    pub fn as_str(self) -> &'static str {
        match self {
            StopReason::LifetimeExpired => "lifetime",
            StopReason::NetworkChanged => "network",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardOutcome {
    /// Stop sharing and tell the UI why.
    Stop(StopReason),
    /// The guard was cancelled (user stopped sharing, identity changed, ...).
    Cancelled,
}

/// Payload of the `publish-ended` Tauri event.
///
/// Every platform uses it to leave the "live" state: the cards go back to
/// "Emitir" and a short notice explains why emission stopped.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PublishEndedPayload {
    /// Content ids that are no longer being emitted.
    pub content_ids: Vec<String>,
    /// `"lifetime"` (5-minute safety window) or `"network"` (LAN changed).
    pub reason: String,
}

/// Pure decision for one guard tick.
pub fn evaluate(
    elapsed: Duration,
    lifetime: Duration,
    initial_ip: IpAddr,
    current_ip: Option<IpAddr>,
) -> Option<StopReason> {
    if elapsed >= lifetime {
        Some(StopReason::LifetimeExpired)
    } else if current_ip != Some(initial_ip) {
        Some(StopReason::NetworkChanged)
    } else {
        None
    }
}

/// Awaits the moment the guard must stop sharing.
///
/// `probe` reads the current LAN address; `shutdown` fires when somebody else
/// stops the emission first. Returning [`GuardOutcome::Stop`] is what makes the
/// caller tear the server down and emit the `publish-ended` event.
pub async fn wait_for_stop<F>(
    initial_ip: IpAddr,
    lifetime: Duration,
    poll_interval: Duration,
    mut probe: F,
    mut shutdown: tokio::sync::oneshot::Receiver<()>,
) -> GuardOutcome
where
    F: FnMut() -> Option<IpAddr>,
{
    let started_at = Instant::now();
    loop {
        tokio::select! {
            _ = &mut shutdown => return GuardOutcome::Cancelled,
            _ = tokio::time::sleep(poll_interval) => {}
        }

        if let Some(reason) = evaluate(started_at.elapsed(), lifetime, initial_ip, probe()) {
            return GuardOutcome::Stop(reason);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(last: u8) -> IpAddr {
        IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 1, last))
    }

    #[test]
    fn keeps_publishing_inside_the_window() {
        assert_eq!(
            evaluate(
                Duration::from_secs(60),
                MAX_PUBLISH_LIFETIME,
                ip(10),
                Some(ip(10))
            ),
            None
        );
    }

    #[test]
    fn expires_exactly_at_five_minutes() {
        assert_eq!(MAX_PUBLISH_LIFETIME, Duration::from_secs(300));
        assert_eq!(
            evaluate(MAX_PUBLISH_LIFETIME, MAX_PUBLISH_LIFETIME, ip(10), Some(ip(10))),
            Some(StopReason::LifetimeExpired)
        );
    }

    #[test]
    fn stops_when_the_lan_address_changes() {
        assert_eq!(
            evaluate(Duration::from_secs(10), MAX_PUBLISH_LIFETIME, ip(10), Some(ip(11))),
            Some(StopReason::NetworkChanged)
        );
        assert_eq!(
            evaluate(Duration::from_secs(10), MAX_PUBLISH_LIFETIME, ip(10), None),
            Some(StopReason::NetworkChanged)
        );
    }

    #[test]
    fn reason_strings_are_the_wire_values() {
        assert_eq!(StopReason::LifetimeExpired.as_str(), "lifetime");
        assert_eq!(StopReason::NetworkChanged.as_str(), "network");
    }

    #[test]
    fn publish_ended_payload_names_the_items_and_the_reason() {
        let payload = PublishEndedPayload {
            content_ids: vec!["a".to_string(), "b".to_string()],
            reason: StopReason::LifetimeExpired.as_str().to_string(),
        };
        let json = serde_json::to_value(&payload).expect("serialisable");
        assert_eq!(json["content_ids"], serde_json::json!(["a", "b"]));
        assert_eq!(json["reason"], "lifetime");
    }

    #[tokio::test]
    async fn lifetime_reached_reports_the_stop_event() {
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
        let outcome = tokio::time::timeout(
            Duration::from_secs(2),
            wait_for_stop(
                ip(10),
                Duration::from_millis(40),
                Duration::from_millis(10),
                || Some(ip(10)),
                shutdown_rx,
            ),
        )
        .await
        .expect("guard must fire before the timeout");
        assert_eq!(outcome, GuardOutcome::Stop(StopReason::LifetimeExpired));
        drop(shutdown_tx);
    }

    #[tokio::test]
    async fn network_change_reports_the_stop_event() {
        let (_shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
        let outcome = tokio::time::timeout(
            Duration::from_secs(2),
            wait_for_stop(
                ip(10),
                MAX_PUBLISH_LIFETIME,
                Duration::from_millis(10),
                || Some(ip(99)),
                shutdown_rx,
            ),
        )
        .await
        .expect("guard must fire before the timeout");
        assert_eq!(outcome, GuardOutcome::Stop(StopReason::NetworkChanged));
    }

    #[tokio::test]
    async fn shutdown_cancels_the_guard_without_events() {
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
        shutdown_tx.send(()).ok();
        let outcome = tokio::time::timeout(
            Duration::from_secs(2),
            wait_for_stop(
                ip(10),
                MAX_PUBLISH_LIFETIME,
                Duration::from_millis(10),
                || Some(ip(10)),
                shutdown_rx,
            ),
        )
        .await
        .expect("guard must observe the shutdown");
        assert_eq!(outcome, GuardOutcome::Cancelled);
    }
}
