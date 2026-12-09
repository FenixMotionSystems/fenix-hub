//! Liveness bookkeeping for announcements seen from peers.
//!
//! Cards used to blink: a single lost mDNS message, or the emitter's periodic
//! re-announce (which unregisters and registers again), made the card vanish
//! and come back half a second later. This tracker keeps the timeline:
//!
//! * an implicit disappearance (mDNS removal / goodbye) starts a grace period
//!   instead of deleting the card right away;
//! * an announcement arriving inside that grace period cancels the removal, so
//!   a lost heartbeat or a re-announce never flickers;
//! * an explicit end-of-emission tombstone (`gone = true`) removes the card
//!   immediately — the emitter said it stopped, we do not wait for any cache.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Time a card survives an implicit removal before it is really dropped.
pub const DEFAULT_GONE_GRACE: Duration = Duration::from_millis(2500);

#[derive(Debug, Clone, Copy)]
struct Entry {
    last_seen: Instant,
    removal_requested_at: Option<Instant>,
}

#[derive(Debug, Clone)]
pub struct PeerTracker {
    gone_grace: Duration,
    entries: HashMap<String, Entry>,
}

impl PeerTracker {
    pub fn new(gone_grace: Duration) -> Self {
        Self {
            gone_grace,
            entries: HashMap::new(),
        }
    }

    /// Records that `content_id` was just announced by a peer.
    ///
    /// Returns `true` when the card is newly known (or was about to be removed
    /// and got rescued), `false` when it was already tracked.
    pub fn available(&mut self, content_id: &str, now: Instant) -> bool {
        match self.entries.get_mut(content_id) {
            Some(entry) => {
                let rescued = entry.removal_requested_at.take().is_some();
                entry.last_seen = now;
                rescued
            }
            None => {
                self.entries.insert(
                    content_id.to_string(),
                    Entry {
                        last_seen: now,
                        removal_requested_at: None,
                    },
                );
                true
            }
        }
    }

    /// Records that a peer announced the end of `content_id`.
    ///
    /// Explicit endings (tombstone) are returned straight away so the caller can
    /// drop the card now. Implicit ones (mDNS removal only) start the grace
    /// period and are resolved by [`PeerTracker::poll`].
    pub fn gone(&mut self, content_id: &str, explicit: bool, now: Instant) -> Option<String> {
        if explicit {
            self.entries.remove(content_id);
            return Some(content_id.to_string());
        }
        if let Some(entry) = self.entries.get_mut(content_id) {
            entry.removal_requested_at.get_or_insert(now);
        }
        None
    }

    /// Removes the content ids whose grace period elapsed. Call periodically.
    pub fn poll(&mut self, now: Instant) -> Vec<String> {
        let mut expired = Vec::new();
        self.entries.retain(|content_id, entry| {
            let Some(requested_at) = entry.removal_requested_at else {
                return true;
            };
            if now.saturating_duration_since(requested_at) >= self.gone_grace {
                expired.push(content_id.clone());
                return false;
            }
            true
        });
        expired
    }

    pub fn is_tracked(&self, content_id: &str) -> bool {
        self.entries.contains_key(content_id)
    }

    pub fn tracked(&self) -> Vec<String> {
        self.entries.keys().cloned().collect()
    }

    /// Drops everything (identity change, hub closed).
    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fixed base instant: every offset is measured from the same origin, like
    /// a real clock would.
    struct Clock(Instant);

    impl Clock {
        fn new() -> Self {
            Self(Instant::now())
        }

        fn at(&self, offset: Duration) -> Instant {
            self.0 + offset
        }
    }

    fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    #[test]
    fn heartbeat_loss_does_not_blink_the_card() {
        let clock = Clock::new();
        let mut tracker = PeerTracker::new(DEFAULT_GONE_GRACE);

        assert!(tracker.available("c1", clock.at(ms(0))));
        // One heartbeat / re-announce removed the record...
        assert!(tracker.gone("c1", false, clock.at(ms(500))).is_none());
        // ...but the card is still there during the grace window.
        assert!(tracker.poll(clock.at(ms(1000))).is_empty());
        assert!(tracker.is_tracked("c1"));

        // A new announcement inside the grace rescues it: no removal, no event.
        assert!(tracker.available("c1", clock.at(ms(1500))));
        assert!(tracker.poll(clock.at(ms(10_000))).is_empty());
        assert!(tracker.is_tracked("c1"));
    }

    #[test]
    fn implicit_removal_lands_after_the_grace_period() {
        let clock = Clock::new();
        let mut tracker = PeerTracker::new(DEFAULT_GONE_GRACE);
        tracker.available("c1", clock.at(ms(0)));
        tracker.gone("c1", false, clock.at(ms(0)));

        assert!(tracker.poll(clock.at(DEFAULT_GONE_GRACE / 2)).is_empty());
        assert_eq!(
            tracker.poll(clock.at(DEFAULT_GONE_GRACE + ms(1))),
            vec!["c1".to_string()]
        );
        assert!(!tracker.is_tracked("c1"));
    }

    #[test]
    fn explicit_fin_removes_the_card_immediately() {
        let clock = Clock::new();
        let mut tracker = PeerTracker::new(DEFAULT_GONE_GRACE);
        tracker.available("c1", clock.at(ms(0)));

        assert_eq!(
            tracker.gone("c1", true, clock.at(ms(10))),
            Some("c1".to_string())
        );
        assert!(!tracker.is_tracked("c1"));
        // Nothing left to expire on the next poll.
        assert!(tracker.poll(clock.at(ms(10_000))).is_empty());
    }

    #[test]
    fn explicit_fin_for_unknown_content_is_reported() {
        let clock = Clock::new();
        let mut tracker = PeerTracker::new(DEFAULT_GONE_GRACE);
        assert_eq!(
            tracker.gone("nunca-visto", true, clock.at(ms(0))),
            Some("nunca-visto".to_string())
        );
    }
}
