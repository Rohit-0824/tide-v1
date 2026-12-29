//! Transport-independent connection lifecycle for a single read-only feed.
//! The actor supplies monotonic times and validated market/book outcomes from
//! its existing normalizer. This module owns neither a socket nor a book.

use serde::{Deserialize, Serialize};

pub const BOOK_FRESHNESS_MS: u64 = 500;
pub const HEARTBEAT_TIMEOUT_MS: u64 = 15_000;
pub const CONNECT_TIMEOUT_MS: u64 = 5_000;
pub const MAX_RECONNECT_MS: u64 = 30_000;
pub const MAX_JITTER_MS: u64 = 500;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FeedStatus {
    Stopped,
    NeedsOperator,
    Waiting { retry_at_ms: u64 },
    Authorizing { generation: u64 },
    Warming { generation: u64 },
    BookReady { generation: u64 },
}

/// Execute each returned action before feeding the supervisor more events.
/// DisconnectAndReset instructs the owning actor to close the socket, clear
/// the generation's normalizer mark/strategy window, and revoke unfilled
/// entry intents while retaining confirmed positions.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum FeedAction {
    None,
    Authorize { generation: u64 },
    Subscribe { generation: u64 },
    DisconnectAndReset { generation: u64 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FeedFailure {
    Transport,
    InvalidMarketData,
    /// HTTP 401 or 403; automatic reauthorization is forbidden.
    AuthorizationDenied,
    /// HTTP 429; the explicit server delay may exceed the backoff cap.
    RateLimited { retry_after_ms: u64 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FeedEvent {
    Connected,
    /// The caller confirms both market status and calendar eligibility.
    MarketEligible(bool),
    /// Report only a genuinely fresh book from the authoritative normalizer.
    /// Duplicates, trades, pings and invalid marks must not emit this event.
    ValidatedBook { full_snapshot: bool, source_age_ms: u64 },
    Heartbeat,
    Failed(FeedFailure),
}

#[derive(Clone, Copy, Debug)]
enum State {
    Stopped,
    NeedsOperator,
    Waiting { retry_at_ms: u64 },
    Authorizing { deadline_ms: u64 },
    Streaming {
        eligible: bool,
        ready: bool,
        book_deadline_ms: u64,
        heartbeat_deadline_ms: u64,
    },
}

pub struct FeedSupervisor {
    state: State,
    generation: u64,
    last_now_ms: Option<u64>,
    last_good_book_ms: Option<u64>,
    reconnect_attempt: usize,
}

impl Default for FeedSupervisor {
    fn default() -> Self {
        Self::new()
    }
}

impl FeedSupervisor {
    pub fn new() -> Self {
        Self {
            state: State::Stopped,
            generation: 0,
            last_now_ms: None,
            last_good_book_ms: None,
            reconnect_attempt: 0,
        }
    }

    /// Current transport generation. Callbacks for other generations are stale.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn status(&self) -> FeedStatus {
        match self.state {
            State::Stopped => FeedStatus::Stopped,
            State::NeedsOperator => FeedStatus::NeedsOperator,
            State::Waiting { retry_at_ms } => FeedStatus::Waiting { retry_at_ms },
            State::Authorizing { .. } => FeedStatus::Authorizing { generation: self.generation },
            State::Streaming { ready: false, .. } => FeedStatus::Warming { generation: self.generation },
            State::Streaming { ready: true, .. } => FeedStatus::BookReady { generation: self.generation },
        }
    }

    /// The last accepted book receive time on the caller's monotonic clock.
    /// Retained for disconnected status; it does not authorize trading.
    pub fn last_good_book_ms(&self) -> Option<u64> {
        self.last_good_book_ms
    }

    /// Transport/book readiness only. Strategy warmup, risk and authorization
    /// remain the caller's responsibility. Readiness expires even before poll.
    pub fn book_ready_at(&self, now_ms: u64) -> bool {
        self.last_now_ms.is_some_and(|last| now_ms >= last)
            && matches!(self.state, State::Streaming {
                eligible: true, ready: true, book_deadline_ms, heartbeat_deadline_ms,
            } if now_ms < book_deadline_ms && now_ms < heartbeat_deadline_ms)
    }

    /// Accept data only from the eligible, unexpired transport generation.
    pub fn accepts_market_batch(&self, generation: u64, now_ms: u64) -> bool {
        generation == self.generation
            && self.last_now_ms.is_some_and(|last| now_ms >= last)
            && matches!(self.state, State::Streaming { eligible: true, .. })
            && !self.expired(now_ms)
    }

    /// Explicit operator action only. No automatic recovery from denied
    /// authorization, closed market or a failed monotonic clock.
    pub fn start(&mut self, now_ms: u64) -> FeedAction {
        if !self.advance_clock(now_ms) {
            return self.needs_operator();
        }
        if !matches!(self.state, State::Stopped | State::NeedsOperator) {
            return FeedAction::None;
        }
        self.reconnect_attempt = 0;
        self.authorize(now_ms)
    }

    pub fn stop(&mut self) -> FeedAction {
        let action = self.disconnect_action();
        self.state = State::Stopped;
        self.reconnect_attempt = 0;
        action
    }

    /// Drive timers even when no packets arrive. Jitter is caller supplied,
    /// clamped to MAX_JITTER_MS and never extends the base reconnect past 30s.
    pub fn poll(&mut self, now_ms: u64, jitter_ms: u64) -> FeedAction {
        if !self.advance_clock(now_ms) {
            return self.needs_operator();
        }
        if let State::Waiting { retry_at_ms } = self.state {
            if now_ms >= retry_at_ms {
                return self.authorize(now_ms);
            }
        }
        if self.expired(now_ms) {
            return self.retry(now_ms, jitter_ms, 0);
        }
        FeedAction::None
    }

    /// Transport callbacks must use the generation issued by Authorize.
    /// A previous generation cannot change the active book or its timers.
    pub fn event(&mut self, generation: u64, event: FeedEvent, now_ms: u64, jitter_ms: u64) -> FeedAction {
        if generation != self.generation || !self.active() {
            return FeedAction::None;
        }
        if !self.advance_clock(now_ms) {
            return self.needs_operator();
        }
        // Honor explicit transport errors even if a deadline has just expired.
        if let FeedEvent::Failed(failure) = event {
            return match failure {
                FeedFailure::AuthorizationDenied => self.needs_operator(),
                FeedFailure::RateLimited { retry_after_ms } => self.retry(now_ms, jitter_ms, retry_after_ms),
                FeedFailure::Transport | FeedFailure::InvalidMarketData => self.retry(now_ms, jitter_ms, 0),
            };
        }
        if matches!(event, FeedEvent::MarketEligible(false)) {
            return self.needs_operator();
        }
        if self.expired(now_ms) {
            return self.retry(now_ms, jitter_ms, 0);
        }
        match (self.state, event) {
            (State::Authorizing { .. }, FeedEvent::Connected) => {
                let Some(book_deadline_ms) = now_ms.checked_add(BOOK_FRESHNESS_MS) else {
                    return self.needs_operator();
                };
                let Some(heartbeat_deadline_ms) = now_ms.checked_add(HEARTBEAT_TIMEOUT_MS) else {
                    return self.needs_operator();
                };
                self.state = State::Streaming {
                    eligible: false,
                    ready: false,
                    book_deadline_ms,
                    heartbeat_deadline_ms,
                };
                FeedAction::Subscribe { generation }
            }
            (State::Streaming { .. }, FeedEvent::MarketEligible(true)) => {
                if let State::Streaming { eligible, .. } = &mut self.state {
                    *eligible = true;
                }
                FeedAction::None
            }
            (State::Streaming { eligible: true, ready, heartbeat_deadline_ms, .. },
                FeedEvent::ValidatedBook { full_snapshot, source_age_ms }) => {
                if (!ready && !full_snapshot) || source_age_ms >= BOOK_FRESHNESS_MS {
                    return self.retry(now_ms, jitter_ms, 0);
                }
                let Some(book_deadline_ms) = now_ms.checked_add(BOOK_FRESHNESS_MS - source_age_ms) else {
                    return self.needs_operator();
                };
                self.state = State::Streaming {
                    eligible: true,
                    ready: true,
                    book_deadline_ms,
                    heartbeat_deadline_ms,
                };
                self.last_good_book_ms = Some(now_ms);
                self.reconnect_attempt = 0;
                FeedAction::None
            }
            (State::Streaming { .. }, FeedEvent::Heartbeat) => {
                let Some(deadline) = now_ms.checked_add(HEARTBEAT_TIMEOUT_MS) else {
                    return self.needs_operator();
                };
                if let State::Streaming { heartbeat_deadline_ms, .. } = &mut self.state {
                    *heartbeat_deadline_ms = deadline;
                }
                FeedAction::None
            }
            // Unexpected callbacks in this generation cannot be used to warm
            // up or refresh readiness. Discard it and reauthorize.
            _ => self.retry(now_ms, jitter_ms, 0),
        }
    }

    fn active(&self) -> bool {
        matches!(self.state, State::Authorizing { .. } | State::Streaming { .. })
    }

    fn disconnect_action(&self) -> FeedAction {
        if self.active() {
            FeedAction::DisconnectAndReset { generation: self.generation }
        } else {
            FeedAction::None
        }
    }

    fn needs_operator(&mut self) -> FeedAction {
        let action = self.disconnect_action();
        self.state = State::NeedsOperator;
        action
    }

    fn advance_clock(&mut self, now_ms: u64) -> bool {
        if self.last_now_ms.is_some_and(|last| now_ms < last) {
            return false;
        }
        self.last_now_ms = Some(now_ms);
        true
    }

    fn expired(&self, now_ms: u64) -> bool {
        match self.state {
            State::Authorizing { deadline_ms } => now_ms >= deadline_ms,
            State::Streaming { book_deadline_ms, heartbeat_deadline_ms, .. } => {
                now_ms >= book_deadline_ms || now_ms >= heartbeat_deadline_ms
            }
            _ => false,
        }
    }

    fn authorize(&mut self, now_ms: u64) -> FeedAction {
        let Some(generation) = self.generation.checked_add(1) else {
            return self.needs_operator();
        };
        let Some(deadline_ms) = now_ms.checked_add(CONNECT_TIMEOUT_MS) else {
            return self.needs_operator();
        };
        self.generation = generation;
        self.state = State::Authorizing { deadline_ms };
        FeedAction::Authorize { generation }
    }

    fn retry(&mut self, now_ms: u64, jitter_ms: u64, retry_after_ms: u64) -> FeedAction {
        const BACKOFF_MS: [u64; 6] = [1_000, 2_000, 4_000, 8_000, 16_000, MAX_RECONNECT_MS];
        let action = self.disconnect_action();
        let base = BACKOFF_MS[self.reconnect_attempt];
        let delay = (base + jitter_ms.min(MAX_JITTER_MS)).min(MAX_RECONNECT_MS).max(retry_after_ms);
        let Some(retry_at_ms) = now_ms.checked_add(delay) else {
            return self.needs_operator();
        };
        self.reconnect_attempt = (self.reconnect_attempt + 1).min(BACKOFF_MS.len() - 1);
        self.state = State::Waiting { retry_at_ms };
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connect(supervisor: &mut FeedSupervisor, generation: u64, now_ms: u64) {
        assert_eq!(supervisor.event(generation, FeedEvent::Connected, now_ms, 0), FeedAction::Subscribe { generation });
        assert_eq!(supervisor.event(generation, FeedEvent::MarketEligible(true), now_ms, 0), FeedAction::None);
        assert!(!supervisor.book_ready_at(now_ms));
    }

    fn validated(full_snapshot: bool, source_age_ms: u64) -> FeedEvent {
        FeedEvent::ValidatedBook { full_snapshot, source_age_ms }
    }

    #[test]
    fn reconnect_backoff_is_capped_and_requires_reauthorization() {
        let mut supervisor = FeedSupervisor::new();
        let mut now = 0;
        assert_eq!(supervisor.start(now), FeedAction::Authorize { generation: 1 });
        for (index, delay) in [1500, 2500, 4500, 8500, 16500, 30000, 30000].into_iter().enumerate() {
            let generation = index as u64 + 1;
            assert_eq!(supervisor.event(generation, FeedEvent::Failed(FeedFailure::Transport), now, u64::MAX), FeedAction::DisconnectAndReset { generation });
            assert_eq!(supervisor.status(), FeedStatus::Waiting { retry_at_ms: now + delay });
            assert_eq!(supervisor.poll(now + delay - 1, 0), FeedAction::None);
            now += delay;
            assert_eq!(supervisor.poll(now, 0), FeedAction::Authorize { generation: generation + 1 });
        }
    }

    #[test]
    fn rate_limit_and_denial_have_distinct_recovery() {
        let mut supervisor = FeedSupervisor::new();
        assert_eq!(supervisor.start(0), FeedAction::Authorize { generation: 1 });
        assert_eq!(supervisor.event(1, FeedEvent::Failed(FeedFailure::RateLimited { retry_after_ms: 60_000 }), 10, 0), FeedAction::DisconnectAndReset { generation: 1 });
        assert_eq!(supervisor.poll(60_009, 0), FeedAction::None);
        assert_eq!(supervisor.poll(60_010, 0), FeedAction::Authorize { generation: 2 });
        assert_eq!(supervisor.event(2, FeedEvent::Failed(FeedFailure::AuthorizationDenied), 60_011, 0), FeedAction::DisconnectAndReset { generation: 2 });
        assert_eq!(supervisor.status(), FeedStatus::NeedsOperator);
        assert_eq!(supervisor.poll(100_000, 0), FeedAction::None);
        assert_eq!(supervisor.start(100_000), FeedAction::Authorize { generation: 3 });
    }

    #[test]
    fn stale_generations_and_heartbeat_cannot_restore_or_renew_book() {
        let mut supervisor = FeedSupervisor::new();
        assert_eq!(supervisor.start(0), FeedAction::Authorize { generation: 1 });
        connect(&mut supervisor, 1, 0);
        assert_eq!(supervisor.event(1, validated(true, 100), 50, 0), FeedAction::None);
        assert!(supervisor.book_ready_at(449));
        assert_eq!(supervisor.event(1, FeedEvent::Heartbeat, 449, 0), FeedAction::None);
        assert!(!supervisor.book_ready_at(450));
        assert_eq!(supervisor.poll(450, 0), FeedAction::DisconnectAndReset { generation: 1 });
        assert_eq!(supervisor.last_good_book_ms(), Some(50));
        assert_eq!(supervisor.poll(1450, 0), FeedAction::Authorize { generation: 2 });
        assert_eq!(supervisor.event(1, validated(true, 0), 5000, 0), FeedAction::None);
        connect(&mut supervisor, 2, 1450);
        assert_eq!(supervisor.event(2, validated(false, 0), 1451, 0), FeedAction::DisconnectAndReset { generation: 2 });
        assert_eq!(supervisor.poll(3451, 0), FeedAction::Authorize { generation: 3 });
        connect(&mut supervisor, 3, 3451);
        assert_eq!(supervisor.event(3, validated(true, 0), 3452, 0), FeedAction::None);
        assert!(supervisor.book_ready_at(3452));
        assert_eq!(supervisor.event(3, FeedEvent::MarketEligible(false), 3453, 0), FeedAction::DisconnectAndReset { generation: 3 });
        assert_eq!(supervisor.status(), FeedStatus::NeedsOperator);
    }

    #[test]
    fn regular_books_do_not_extend_transport_heartbeat_deadline() {
        let mut supervisor = FeedSupervisor::new();
        supervisor.start(0);
        connect(&mut supervisor, 1, 0);
        supervisor.event(1, validated(true, 0), 0, 0);
        for now in (400..HEARTBEAT_TIMEOUT_MS).step_by(400) {
            assert_eq!(supervisor.event(1, validated(false, 0), now, 0), FeedAction::None);
        }
        assert!(!supervisor.book_ready_at(HEARTBEAT_TIMEOUT_MS));
        assert_eq!(supervisor.poll(HEARTBEAT_TIMEOUT_MS, 0), FeedAction::DisconnectAndReset { generation: 1 });
    }

    #[test]
    fn market_info_and_fresh_full_snapshot_are_both_required() {
        let mut supervisor = FeedSupervisor::new();
        supervisor.start(0);
        supervisor.event(1, FeedEvent::Connected, 0, 0);
        assert_eq!(supervisor.event(1, validated(true, 0), 1, 0), FeedAction::DisconnectAndReset { generation: 1 });
        assert!(!supervisor.book_ready_at(1));
        assert_eq!(supervisor.poll(1001, 0), FeedAction::Authorize { generation: 2 });
        connect(&mut supervisor, 2, 1001);
        assert_eq!(supervisor.event(2, validated(true, BOOK_FRESHNESS_MS), 1002, 0), FeedAction::DisconnectAndReset { generation: 2 });
        assert!(!supervisor.book_ready_at(1002));
    }

    #[test]
    fn clock_regression_and_deadline_overflow_fail_closed() {
        let mut supervisor = FeedSupervisor::new();
        supervisor.start(100);
        connect(&mut supervisor, 1, 100);
        assert_eq!(supervisor.event(1, validated(true, 0), 101, 0), FeedAction::None);
        assert_eq!(supervisor.poll(100, 0), FeedAction::DisconnectAndReset { generation: 1 });
        assert_eq!(supervisor.status(), FeedStatus::NeedsOperator);
        assert_eq!(supervisor.start(99), FeedAction::None);
        assert_eq!(supervisor.start(u64::MAX), FeedAction::None);
        assert_eq!(supervisor.status(), FeedStatus::NeedsOperator);
        assert!(!supervisor.book_ready_at(u64::MAX));
    }

    #[test]
    fn handshake_timeout_and_operator_stop_disconnect() {
        let mut supervisor = FeedSupervisor::new();
        supervisor.start(0);
        assert_eq!(supervisor.poll(CONNECT_TIMEOUT_MS, 0), FeedAction::DisconnectAndReset { generation: 1 });
        assert_eq!(supervisor.poll(CONNECT_TIMEOUT_MS + 1000, 0), FeedAction::Authorize { generation: 2 });
        assert_eq!(supervisor.stop(), FeedAction::DisconnectAndReset { generation: 2 });
        assert_eq!(supervisor.poll(CONNECT_TIMEOUT_MS + 10_000, 0), FeedAction::None);
        assert_eq!(supervisor.status(), FeedStatus::Stopped);
    }

    #[test]
    fn retry_after_shorter_than_backoff_uses_backoff_floor() {
        let mut supervisor = FeedSupervisor::new();
        assert_eq!(supervisor.start(0), FeedAction::Authorize { generation: 1 });
        assert_eq!(
            supervisor.event(1, FeedEvent::Failed(FeedFailure::Transport), 0, 0),
            FeedAction::DisconnectAndReset { generation: 1 }
        );
        assert_eq!(supervisor.status(), FeedStatus::Waiting { retry_at_ms: 1_000 });
        assert_eq!(supervisor.poll(1_000, 0), FeedAction::Authorize { generation: 2 });
        // Second attempt has base backoff 2_000 ms; shorter retry_after_ms=500 must not shrink it.
        assert_eq!(
            supervisor.event(
                2,
                FeedEvent::Failed(FeedFailure::RateLimited { retry_after_ms: 500 }),
                1_000,
                0
            ),
            FeedAction::DisconnectAndReset { generation: 2 }
        );
        assert_eq!(supervisor.status(), FeedStatus::Waiting { retry_at_ms: 3_000 });
    }

    #[test]
    fn reconnect_attempt_resets_after_validated_book_recovery() {
        let mut supervisor = FeedSupervisor::new();
        assert_eq!(supervisor.start(0), FeedAction::Authorize { generation: 1 });
        assert_eq!(
            supervisor.event(1, FeedEvent::Failed(FeedFailure::Transport), 0, 0),
            FeedAction::DisconnectAndReset { generation: 1 }
        );
        assert_eq!(supervisor.poll(1_000, 0), FeedAction::Authorize { generation: 2 });
        assert_eq!(
            supervisor.event(2, FeedEvent::Failed(FeedFailure::Transport), 1_000, 0),
            FeedAction::DisconnectAndReset { generation: 2 }
        );
        // Backoff reached 2_000 ms (attempt index 2 -> next base would be 4_000 ms).
        assert_eq!(supervisor.poll(3_000, 0), FeedAction::Authorize { generation: 3 });
        connect(&mut supervisor, 3, 3_000);
        assert_eq!(supervisor.event(3, validated(true, 0), 3_010, 0), FeedAction::None);
        assert!(supervisor.book_ready_at(3_010));
        assert_eq!(
            supervisor.event(3, FeedEvent::Failed(FeedFailure::Transport), 3_020, 0),
            FeedAction::DisconnectAndReset { generation: 3 }
        );
        assert_eq!(supervisor.status(), FeedStatus::Waiting { retry_at_ms: 4_020 });
    }

    #[test]
    fn invalid_market_data_disconnects_and_retries() {
        let mut supervisor = FeedSupervisor::new();
        assert_eq!(supervisor.start(0), FeedAction::Authorize { generation: 1 });
        connect(&mut supervisor, 1, 0);
        assert_eq!(supervisor.event(1, validated(true, 0), 10, 0), FeedAction::None);
        assert_eq!(
            supervisor.event(1, FeedEvent::Failed(FeedFailure::InvalidMarketData), 20, 0),
            FeedAction::DisconnectAndReset { generation: 1 }
        );
        assert_eq!(supervisor.status(), FeedStatus::Waiting { retry_at_ms: 1_020 });
        assert!(!supervisor.book_ready_at(20));
    }

    #[test]
    fn market_batch_admission_requires_eligible_unexpired_generation() {
        let mut supervisor = FeedSupervisor::new();
        assert_eq!(supervisor.start(0), FeedAction::Authorize { generation: 1 });
        supervisor.event(1, FeedEvent::Connected, 0, 0);
        assert!(!supervisor.accepts_market_batch(1, 0));
        supervisor.event(1, FeedEvent::MarketEligible(true), 0, 0);
        assert!(!supervisor.accepts_market_batch(0, 1));
        assert!(supervisor.accepts_market_batch(1, 499));
        assert!(!supervisor.accepts_market_batch(1, 500));
    }

    #[test]
    fn event_after_expired_deadline_triggers_retry() {
        let mut supervisor = FeedSupervisor::new();
        assert_eq!(supervisor.start(0), FeedAction::Authorize { generation: 1 });
        connect(&mut supervisor, 1, 0);
        assert_eq!(supervisor.event(1, validated(true, 0), 100, 0), FeedAction::None);
        // Book deadline is 100 + 500 = 600; an event arriving at 600 must retry instead of renewing.
        assert_eq!(supervisor.event(1, validated(false, 0), 600, 0), FeedAction::DisconnectAndReset { generation: 1 });
        assert_eq!(supervisor.status(), FeedStatus::Waiting { retry_at_ms: 1_600 });
        assert!(!supervisor.book_ready_at(600));
    }
}
