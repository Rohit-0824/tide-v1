//! PT-02 / K-017: Upstox V3 Stage 2 live-feed foundation contracts.
//! Negative-path and invariant tests for URI validation, subscription caps,
//! session timestamp guards, and reconnect backoff. Zero network, zero
//! credentials, `#![forbid(unsafe_code)]`.

use market_data::contracts::InstrumentId;
use market_data::{
    upstox_v3_mode_cap, validate_authorize_uri, validate_wss_redirect_uri, UpstoxV3Mode,
    UpstoxV3ReadOnlyConfig, UpstoxV3ReconnectBackoff, UpstoxV3SessionStatus,
    UpstoxV3SubscriptionManager,
};

fn valid_authorize_uri() -> &'static str {
    "https://api.upstox.com/v3/feed/market-data-feed/authorize"
}

fn valid_wss_uri() -> &'static str {
    "wss://mumbai.upstox.com/market-data-feeder/v3/upstox-developer-api/feeds?requestId=abc123&code=xyz789"
}

fn inst_id(key: &str) -> InstrumentId {
    InstrumentId::new(key).expect("valid instrument id")
}

// ============================================================================
// URI validation
// ============================================================================

#[test]
fn authorize_uri_exact_match_passes() {
    validate_authorize_uri(valid_authorize_uri()).expect("exact authorize URI must pass");
}

#[test]
fn authorize_uri_wrong_host_rejected() {
    let err =
        validate_authorize_uri("https://api.upstox.com/v3/feed/market-data-feed/authorize/extra")
            .expect_err("trailing path must fail");
    assert!(err.to_string().contains("invalid authorize URI"));
}

#[test]
fn authorize_uri_wrong_scheme_rejected() {
    let err = validate_authorize_uri("http://api.upstox.com/v3/feed/market-data-feed/authorize")
        .expect_err("http scheme must fail");
    assert!(err.to_string().contains("invalid authorize URI"));
}

#[test]
fn authorize_uri_wrong_domain_rejected() {
    let err = validate_authorize_uri("https://api.upstox.in/v3/feed/market-data-feed/authorize")
        .expect_err("wrong domain must fail");
    assert!(err.to_string().contains("invalid authorize URI"));
}

#[test]
fn authorize_uri_empty_rejected() {
    let err = validate_authorize_uri("").expect_err("empty URI must fail");
    assert!(err.to_string().contains("invalid authorize URI"));
}

#[test]
fn wss_uri_valid_passes() {
    validate_wss_redirect_uri(valid_wss_uri()).expect("valid WSS URI must pass");
}

#[test]
fn wss_uri_with_port_443_passes() {
    validate_wss_redirect_uri(
        "wss://mumbai.upstox.com:443/market-data-feeder/v3/upstox-developer-api/feeds?requestId=r1&code=c1",
    ).expect("WSS URI with :443 port must pass");
}

#[test]
fn wss_uri_with_only_request_id_passes() {
    validate_wss_redirect_uri(
        "wss://mumbai.upstox.com/market-data-feeder/v3/upstox-developer-api/feeds?requestId=r1",
    )
    .expect("WSS URI with only requestId must pass");
}

#[test]
fn wss_uri_with_only_code_passes() {
    validate_wss_redirect_uri(
        "wss://mumbai.upstox.com/market-data-feeder/v3/upstox-developer-api/feeds?code=c1",
    )
    .expect("WSS URI with only code must pass");
}

#[test]
fn wss_uri_wrong_scheme_rejected() {
    let err = validate_wss_redirect_uri(
        "https://mumbai.upstox.com/market-data-feeder/v3/upstox-developer-api/feeds?requestId=r1&code=c1",
    )
    .expect_err("https scheme must fail");
    assert!(err.to_string().contains("invalid WSS redirect URI"));
}

#[test]
fn wss_uri_wrong_host_rejected() {
    let err = validate_wss_redirect_uri(
        "wss://mumbai.upstox.in/market-data-feeder/v3/upstox-developer-api/feeds?requestId=r1&code=c1",
    )
    .expect_err("wrong host must fail");
    assert!(err.to_string().contains("invalid WSS redirect URI"));
}

#[test]
fn wss_uri_multi_segment_subdomain_rejected() {
    let err = validate_wss_redirect_uri(
        "wss://api.mumbai.upstox.com/market-data-feeder/v3/upstox-developer-api/feeds?requestId=r1&code=c1",
    )
    .expect_err("multi-segment subdomain must fail");
    assert!(err.to_string().contains("invalid WSS redirect URI"));
}

#[test]
fn wss_uri_wrong_port_rejected() {
    let err = validate_wss_redirect_uri(
        "wss://mumbai.upstox.com:8080/market-data-feeder/v3/upstox-developer-api/feeds?requestId=r1&code=c1",
    )
    .expect_err("non-443 port must fail");
    assert!(err.to_string().contains("invalid WSS redirect URI"));
}

#[test]
fn wss_uri_wrong_path_rejected() {
    let err = validate_wss_redirect_uri(
        "wss://mumbai.upstox.com/market-data-feeder/v3/upstox-developer-api/feed?requestId=r1&code=c1",
    )
    .expect_err("wrong path must fail");
    assert!(err.to_string().contains("invalid WSS redirect URI"));
}

#[test]
fn wss_uri_extra_path_segment_rejected() {
    let err = validate_wss_redirect_uri(
        "wss://mumbai.upstox.com/market-data-feeder/v3/upstox-developer-api/feeds/extra?requestId=r1&code=c1",
    )
    .expect_err("extra path segment must fail");
    assert!(err.to_string().contains("invalid WSS redirect URI"));
}

#[test]
fn wss_uri_extra_query_param_rejected() {
    let err = validate_wss_redirect_uri(
        "wss://mumbai.upstox.com/market-data-feeder/v3/upstox-developer-api/feeds?requestId=r1&code=c1&foo=bar",
    )
    .expect_err("extra query param must fail");
    assert!(err.to_string().contains("invalid WSS redirect URI"));
}

#[test]
fn wss_uri_duplicate_request_id_rejected() {
    let err = validate_wss_redirect_uri(
        "wss://mumbai.upstox.com/market-data-feeder/v3/upstox-developer-api/feeds?requestId=r1&requestId=r2&code=c1",
    )
    .expect_err("duplicate requestId must fail");
    assert!(err.to_string().contains("invalid WSS redirect URI"));
}

#[test]
fn wss_uri_duplicate_code_rejected() {
    let err = validate_wss_redirect_uri(
        "wss://mumbai.upstox.com/market-data-feeder/v3/upstox-developer-api/feeds?requestId=r1&code=c1&code=c2",
    )
    .expect_err("duplicate code must fail");
    assert!(err.to_string().contains("invalid WSS redirect URI"));
}

#[test]
fn wss_uri_empty_param_value_rejected() {
    let err = validate_wss_redirect_uri(
        "wss://mumbai.upstox.com/market-data-feeder/v3/upstox-developer-api/feeds?requestId=&code=c1",
    )
    .expect_err("empty param value must fail");
    assert!(err.to_string().contains("invalid WSS redirect URI"));
}

#[test]
fn wss_uri_fragment_rejected() {
    let err = validate_wss_redirect_uri(
        "wss://mumbai.upstox.com/market-data-feeder/v3/upstox-developer-api/feeds?requestId=r1&code=c1#section",
    )
    .expect_err("fragment must fail");
    assert!(err.to_string().contains("invalid WSS redirect URI"));
}

#[test]
fn wss_uri_whitespace_rejected() {
    let err = validate_wss_redirect_uri(
        "wss://mumbai.upstox.com/market-data-feeder/v3/upstox-developer-api/feeds?requestId=r 1&code=c1",
    )
    .expect_err("whitespace must fail");
    assert!(err.to_string().contains("invalid WSS redirect URI"));
}

#[test]
fn wss_uri_missing_query_rejected() {
    let err = validate_wss_redirect_uri(
        "wss://mumbai.upstox.com/market-data-feeder/v3/upstox-developer-api/feeds",
    )
    .expect_err("missing query must fail");
    assert!(err.to_string().contains("invalid WSS redirect URI"));
}

#[test]
fn wss_uri_param_without_value_rejected() {
    let err = validate_wss_redirect_uri(
        "wss://mumbai.upstox.com/market-data-feeder/v3/upstox-developer-api/feeds?requestId&code=c1",
    )
    .expect_err("param without value must fail");
    assert!(err.to_string().contains("invalid WSS redirect URI"));
}

#[test]
fn wss_uri_wrong_order_paths_rejected() {
    // Path segments in wrong order
    let err = validate_wss_redirect_uri(
        "wss://mumbai.upstox.com/v3/market-data-feeder/upstox-developer-api/feeds?requestId=r1&code=c1",
    )
    .expect_err("wrong path order must fail");
    assert!(err.to_string().contains("invalid WSS redirect URI"));
}

// ============================================================================
// Config
// ============================================================================

#[test]
fn read_only_config_valid_construction_passes() {
    let cfg = UpstoxV3ReadOnlyConfig::new("upstox-v3", valid_authorize_uri(), valid_wss_uri(), 128)
        .expect("valid config must construct");
    assert_eq!(cfg.provider_id, "upstox-v3");
    assert_eq!(cfg.authorize_uri, valid_authorize_uri());
    assert_eq!(cfg.wss_redirect_uri, valid_wss_uri());
    assert_eq!(cfg.queue_capacity, 128);
}

#[test]
fn read_only_config_invalid_authorize_uri_rejected() {
    let err = UpstoxV3ReadOnlyConfig::new(
        "upstox-v3",
        "https://evil.example.com/authorize",
        valid_wss_uri(),
        128,
    )
    .expect_err("invalid authorize URI must fail");
    assert!(err.to_string().contains("invalid authorize URI"));
}

#[test]
fn read_only_config_invalid_wss_uri_rejected() {
    let err = UpstoxV3ReadOnlyConfig::new(
        "upstox-v3",
        valid_authorize_uri(),
        "https://mumbai.upstox.com/feeds?requestId=r1&code=c1",
        128,
    )
    .expect_err("invalid WSS URI must fail");
    assert!(err.to_string().contains("invalid WSS redirect URI"));
}

#[test]
fn read_only_config_empty_provider_id_rejected() {
    let err = UpstoxV3ReadOnlyConfig::new("", valid_authorize_uri(), valid_wss_uri(), 128)
        .expect_err("empty provider ID must fail");
    assert!(err.to_string().contains("invalid provider ID"));
}

#[test]
fn read_only_config_queue_capacity_zero_rejected() {
    let err = UpstoxV3ReadOnlyConfig::new("upstox-v3", valid_authorize_uri(), valid_wss_uri(), 0)
        .expect_err("zero queue capacity must fail");
    assert!(err.to_string().contains("invalid queue capacity"));
}

#[test]
fn read_only_config_queue_capacity_over_limit_rejected() {
    let err = UpstoxV3ReadOnlyConfig::new("upstox-v3", valid_authorize_uri(), valid_wss_uri(), 257)
        .expect_err("over-limit queue capacity must fail");
    assert!(err.to_string().contains("invalid queue capacity"));
}

#[test]
fn read_only_config_revalidate_passes() {
    let cfg = UpstoxV3ReadOnlyConfig::new("upstox-v3", valid_authorize_uri(), valid_wss_uri(), 128)
        .expect("valid config must construct");
    cfg.validate().expect("re-validation must pass");
}

// ============================================================================
// Subscription manager caps
// ============================================================================

#[test]
fn subscription_manager_ltpc_cap_enforced() {
    let mut mgr = UpstoxV3SubscriptionManager::new();
    let cap = upstox_v3_mode_cap(UpstoxV3Mode::Ltpc, false);
    assert_eq!(cap, 5000);
    for i in 0..cap {
        mgr.subscribe(
            &inst_id(&format!("NSE_EQ|INE{i:011}")),
            UpstoxV3Mode::Ltpc,
            1_000 + i as u64,
        )
        .expect("ltpc subscribe under cap must pass");
    }
    assert_eq!(mgr.mode_count(UpstoxV3Mode::Ltpc), cap);
    // One more must exceed the cap.
    let err = mgr
        .subscribe(&inst_id("NSE_EQ|INE99999999999"), UpstoxV3Mode::Ltpc, 2_000)
        .expect_err("ltpc over cap must fail");
    assert!(err.to_string().contains("subscription limit exceeded"));
}

#[test]
fn subscription_manager_full_cap_enforced() {
    let mut mgr = UpstoxV3SubscriptionManager::new();
    let cap = upstox_v3_mode_cap(UpstoxV3Mode::Full, false);
    assert_eq!(cap, 2000);
    for i in 0..cap {
        mgr.subscribe(
            &inst_id(&format!("NSE_EQ|INE{i:011}")),
            UpstoxV3Mode::Full,
            1_000 + i as u64,
        )
        .expect("full subscribe under cap must pass");
    }
    let err = mgr
        .subscribe(&inst_id("NSE_EQ|INE99999999999"), UpstoxV3Mode::Full, 2_000)
        .expect_err("full over cap must fail");
    assert!(err.to_string().contains("subscription limit exceeded"));
}

#[test]
fn subscription_manager_full_d30_cap_enforced() {
    let mut mgr = UpstoxV3SubscriptionManager::new();
    let cap = upstox_v3_mode_cap(UpstoxV3Mode::FullD30, false);
    assert_eq!(cap, 50);
    for i in 0..cap {
        mgr.subscribe(
            &inst_id(&format!("NSE_EQ|INE{i:011}")),
            UpstoxV3Mode::FullD30,
            1_000 + i as u64,
        )
        .expect("full_d30 subscribe under cap must pass");
    }
    let err = mgr
        .subscribe(
            &inst_id("NSE_EQ|INE99999999999"),
            UpstoxV3Mode::FullD30,
            2_000,
        )
        .expect_err("full_d30 over cap must fail");
    assert!(err.to_string().contains("subscription limit exceeded"));
}

#[test]
fn subscription_manager_option_greeks_cap_enforced() {
    let mut mgr = UpstoxV3SubscriptionManager::new();
    let cap = upstox_v3_mode_cap(UpstoxV3Mode::OptionGreeks, false);
    assert_eq!(cap, 3000);
    for i in 0..cap {
        mgr.subscribe(
            &inst_id(&format!("NSE_FO|NIFTY{i:011}CE")),
            UpstoxV3Mode::OptionGreeks,
            1_000 + i as u64,
        )
        .expect("option_greeks subscribe under cap must pass");
    }
    let err = mgr
        .subscribe(
            &inst_id("NSE_FO|NIFTY99999999999CE"),
            UpstoxV3Mode::OptionGreeks,
            2_000,
        )
        .expect_err("option_greeks over cap must fail");
    assert!(err.to_string().contains("subscription limit exceeded"));
}

#[test]
fn subscription_manager_duplicate_subscription_rejected() {
    let mut mgr = UpstoxV3SubscriptionManager::new();
    let inst = inst_id("NSE_EQ|INE002A01018");
    mgr.subscribe(&inst, UpstoxV3Mode::Ltpc, 1_000)
        .expect("first subscribe must pass");
    let err = mgr
        .subscribe(&inst, UpstoxV3Mode::Ltpc, 1_001)
        .expect_err("duplicate subscribe must fail");
    assert!(err.to_string().contains("duplicate subscription"));
}

#[test]
fn subscription_manager_same_instrument_different_modes_allowed() {
    let mut mgr = UpstoxV3SubscriptionManager::new();
    let inst = inst_id("NSE_EQ|INE002A01018");
    mgr.subscribe(&inst, UpstoxV3Mode::Ltpc, 1_000)
        .expect("ltpc subscribe must pass");
    mgr.subscribe(&inst, UpstoxV3Mode::Full, 1_001)
        .expect("full subscribe must pass");
    mgr.subscribe(&inst, UpstoxV3Mode::FullD30, 1_002)
        .expect("full_d30 subscribe must pass");
    mgr.subscribe(&inst, UpstoxV3Mode::OptionGreeks, 1_003)
        .expect("option_greeks subscribe must pass");
    assert_eq!(mgr.total_subscribed(), 4);
}

#[test]
fn subscription_manager_unsubscribe_works() {
    let mut mgr = UpstoxV3SubscriptionManager::new();
    let inst = inst_id("NSE_EQ|INE002A01018");
    mgr.subscribe(&inst, UpstoxV3Mode::Ltpc, 1_000)
        .expect("subscribe must pass");
    assert_eq!(mgr.mode_count(UpstoxV3Mode::Ltpc), 1);
    assert!(mgr.unsubscribe(&inst, UpstoxV3Mode::Ltpc, 1_001));
    assert_eq!(mgr.mode_count(UpstoxV3Mode::Ltpc), 0);
    assert!(!mgr.unsubscribe(&inst, UpstoxV3Mode::Ltpc, 1_002));
}

#[test]
fn subscription_manager_provenance_metadata() {
    let mut mgr = UpstoxV3SubscriptionManager::new();
    let prov = mgr.provenance();
    assert_eq!(prov.source, "upstox-v3-read-only");
    assert!(prov.simulated);
    assert_eq!(prov.total_subscriptions, 0);
    assert_eq!(prov.total_rejections, 0);

    let inst1 = inst_id("NSE_EQ|INE002A01018");
    let inst2 = inst_id("NSE_EQ|INE002A01019");
    mgr.subscribe(&inst1, UpstoxV3Mode::Ltpc, 1_000)
        .expect("subscribe 1 must pass");
    mgr.subscribe(&inst2, UpstoxV3Mode::Full, 1_001)
        .expect("subscribe 2 must pass");
    // Force a rejection by exceeding full_d30 cap.
    for i in 0..25 {
        mgr.subscribe(
            &inst_id(&format!("NSE_EQ|INE{i:011}")),
            UpstoxV3Mode::FullD30,
            1_002 + i as u64,
        )
        .expect("full_d30 subscribe under cap must pass");
    }
    let err = mgr
        .subscribe(
            &inst_id("NSE_EQ|INE99999999999"),
            UpstoxV3Mode::FullD30,
            2_000,
        )
        .expect_err("full_d30 over cap must fail");
    assert!(matches!(
        err,
        market_data::UpstoxV3Error::SubscriptionLimitExceeded { .. }
    ));

    let prov = mgr.provenance();
    assert_eq!(prov.total_subscriptions, 27);
    assert_eq!(prov.total_rejections, 1);
    assert!(prov.simulated);
    assert_eq!(prov.source, "upstox-v3-read-only");
}

// ============================================================================
// Session state timestamp guards
// ============================================================================

#[test]
fn session_state_first_tick_accepted() {
    let mut state = market_data::UpstoxV3MarketSessionState::new(1);
    assert_eq!(state.status(), UpstoxV3SessionStatus::Stopped);
    state
        .observe_tick(1_000, 1_000)
        .expect("first tick must be accepted");
    assert_eq!(state.status(), UpstoxV3SessionStatus::Streaming);
    assert_eq!(state.last_good_tick_ms(), Some(1_000));
}

#[test]
fn session_state_monotonic_tick_accepted() {
    let mut state = market_data::UpstoxV3MarketSessionState::new(1);
    state
        .observe_tick(1_000, 1_000)
        .expect("first tick must pass");
    state
        .observe_tick(2_000, 2_000)
        .expect("monotonic tick must pass");
    state
        .observe_tick(3_000, 3_000)
        .expect("monotonic tick must pass");
    assert_eq!(state.last_good_tick_ms(), Some(3_000));
}

#[test]
fn session_state_future_timestamp_rejected() {
    let mut state = market_data::UpstoxV3MarketSessionState::new(1);
    state
        .observe_tick(1_000, 1_000)
        .expect("first tick must pass");
    // Tick 2 seconds in the future exceeds 100ms tolerance.
    let err = state
        .observe_tick(3_001, 1_000)
        .expect_err("future timestamp must fail");
    assert!(err.to_string().contains("future timestamp"));
    assert_eq!(state.status(), UpstoxV3SessionStatus::Future);
}

#[test]
fn session_state_within_future_tolerance_accepted() {
    let mut state = market_data::UpstoxV3MarketSessionState::new(1);
    state
        .observe_tick(1_000, 1_000)
        .expect("first tick must pass");
    // 100ms future is within the tightened 100ms tolerance (tick <= now + tolerance).
    state
        .observe_tick(1_050, 1_000)
        .expect("tick within future tolerance must pass");
}

#[test]
fn session_state_stale_timestamp_rejected() {
    let mut state = market_data::UpstoxV3MarketSessionState::new(1);
    state
        .observe_tick(10_000, 10_000)
        .expect("first tick must pass");
    // Tick more than max_staleness_ms (30s) in the past relative to now.
    let err = state
        .observe_tick(1, 40_000)
        .expect_err("stale timestamp must fail");
    assert!(err.to_string().contains("stale timestamp"));
    assert_eq!(state.status(), UpstoxV3SessionStatus::Stale);
}

#[test]
fn session_state_drift_rejected() {
    let mut state = market_data::UpstoxV3MarketSessionState::new(1);
    state
        .observe_tick(1_000, 1_000)
        .expect("first tick must pass");
    // Drift > max_drift_ms (5000) relative to now.
    let err = state
        .observe_tick(1_000, 7_000)
        .expect_err("drift must fail");
    assert!(err.to_string().contains("timestamp drift"));
    assert_eq!(state.status(), UpstoxV3SessionStatus::Drifted);
}

#[test]
fn session_state_within_drift_accepted() {
    let mut state = market_data::UpstoxV3MarketSessionState::new(1);
    state
        .observe_tick(1_000, 1_000)
        .expect("first tick must pass");
    // Drift exactly 5000ms is within max_drift_ms.
    state
        .observe_tick(6_000, 6_000)
        .expect("drift at boundary must pass");
}

#[test]
fn session_state_regression_rejected() {
    let mut state = market_data::UpstoxV3MarketSessionState::new(1);
    state
        .observe_tick(5_000, 5_000)
        .expect("first tick must pass");
    // Regression within drift tolerance still rejected.
    let err = state
        .observe_tick(4_000, 6_000)
        .expect_err("regression must fail");
    assert!(err.to_string().contains("session timestamp regression"));
    assert_eq!(state.status(), UpstoxV3SessionStatus::Drifted);
}

#[test]
fn session_state_begin_authorization() {
    let mut state = market_data::UpstoxV3MarketSessionState::new(1);
    state.begin_authorization(2);
    assert_eq!(state.status(), UpstoxV3SessionStatus::Authorizing);
    assert_eq!(state.generation(), 2);
}

#[test]
fn session_state_require_operator() {
    let mut state = market_data::UpstoxV3MarketSessionState::new(1);
    state.require_operator();
    assert_eq!(state.status(), UpstoxV3SessionStatus::NeedsOperator);
}

#[test]
fn session_state_reset_after_reconnect() {
    let mut state = market_data::UpstoxV3MarketSessionState::new(1);
    state
        .observe_tick(1_000, 1_000)
        .expect("first tick must pass");
    state.reset_after_reconnect(3, 10_000);
    assert_eq!(state.status(), UpstoxV3SessionStatus::Streaming);
    assert_eq!(state.generation(), 3);
    assert_eq!(state.last_good_tick_ms(), Some(1_000));
}

#[test]
fn session_state_reset_after_reconnect_needs_operator_stays_locked() {
    let mut state = market_data::UpstoxV3MarketSessionState::new(1);
    state
        .observe_tick(1_000, 1_000)
        .expect("first tick must pass");
    state.require_operator();
    assert_eq!(state.status(), UpstoxV3SessionStatus::NeedsOperator);
    state.reset_after_reconnect(3, 10_000);
    assert_eq!(state.status(), UpstoxV3SessionStatus::NeedsOperator);
    assert_eq!(state.generation(), 1);
}

#[test]
fn session_state_reset_after_reconnect_now_ms_regression() {
    let mut state = market_data::UpstoxV3MarketSessionState::new(1);
    state
        .observe_tick(1_000, 5_000)
        .expect("first tick must pass");
    state.reset_after_reconnect(3, 10_000);
    assert_eq!(state.generation(), 3);
    assert_eq!(state.status(), UpstoxV3SessionStatus::Streaming);
    assert_eq!(state.last_good_tick_ms(), Some(1_000));
    // now_ms regression (8_000 < 10_000) must not mutate state.
    state.reset_after_reconnect(5, 8_000);
    assert_eq!(state.generation(), 3);
    assert_eq!(state.status(), UpstoxV3SessionStatus::Streaming);
    assert_eq!(state.last_good_tick_ms(), Some(1_000));
}

// ============================================================================
// Reconnect backoff
// ============================================================================

#[test]
fn reconnect_backoff_exponential_growth() {
    let mut bo = UpstoxV3ReconnectBackoff::new();
    let d1 = bo.next_delay_ms().expect("delay 1 must exist");
    let d2 = bo.next_delay_ms().expect("delay 2 must exist");
    let d3 = bo.next_delay_ms().expect("delay 3 must exist");
    let d4 = bo.next_delay_ms().expect("delay 4 must exist");
    assert_eq!(d1, 1_000);
    assert_eq!(d2, 2_000);
    assert_eq!(d3, 4_000);
    assert_eq!(d4, 8_000);
    assert!(bo.attempts() == 4);
}

#[test]
fn reconnect_backoff_capped_at_max() {
    let mut bo = UpstoxV3ReconnectBackoff::new();
    // Advance attempts to reach the cap.
    for _ in 0..8 {
        bo.next_delay_ms().expect("delay must exist");
    }
    assert!(bo.exhausted());
    assert_eq!(bo.next_delay_ms(), None);
}

#[test]
fn reconnect_backoff_reset() {
    let mut bo = UpstoxV3ReconnectBackoff::new();
    bo.next_delay_ms().expect("delay 1 must exist");
    bo.next_delay_ms().expect("delay 2 must exist");
    assert_eq!(bo.attempts(), 2);
    bo.reset();
    assert_eq!(bo.attempts(), 0);
    assert_eq!(bo.next_delay_ms().expect("delay after reset"), 1_000);
    assert!(!bo.exhausted());
}

#[test]
fn reconnect_backoff_default_not_exhausted() {
    let bo = UpstoxV3ReconnectBackoff::new();
    assert!(!bo.exhausted());
    assert_eq!(bo.attempts(), 0);
}

// ============================================================================
// K-017 regression tests (Goldfish 992bf88c MINOR + MAJOR)
// ============================================================================

#[test]
fn change_mode_success_and_limit_rollback() {
    let mut mgr = UpstoxV3SubscriptionManager::new();
    let inst = inst_id("NSE_EQ|INE002A01018");
    mgr.subscribe(&inst, UpstoxV3Mode::Ltpc, 1_000)
        .expect("ltpc subscribe must pass");
    mgr.change_mode(&inst, UpstoxV3Mode::Full, 1_001)
        .expect("change_mode must succeed");
    assert_eq!(mgr.mode_count(UpstoxV3Mode::Ltpc), 0);
    assert_eq!(mgr.mode_count(UpstoxV3Mode::Full), 1);
    mgr.change_mode(&inst, UpstoxV3Mode::Ltpc, 1_002)
        .expect("change_mode back must succeed");
    assert_eq!(mgr.mode_count(UpstoxV3Mode::Ltpc), 1);
    assert_eq!(mgr.mode_count(UpstoxV3Mode::Full), 0);
    // Rollback: fill Full to cap, then change_mode Ltpc->Full must fail and
    // leave the Ltpc subscription (and all other state) untouched.
    let rollback_inst = inst_id("NSE_EQ|INE002A01019");
    let cap = upstox_v3_mode_cap(UpstoxV3Mode::Full, true);
    mgr.subscribe(&rollback_inst, UpstoxV3Mode::Ltpc, 1_003)
        .expect("rollback ltpc subscribe must pass");
    for i in 0..cap {
        mgr.subscribe(
            &inst_id(&format!("NSE_EQ|INE{i:011}")),
            UpstoxV3Mode::Full,
            1_004 + i as u64,
        )
        .expect("full subscribe under cap must pass");
    }
    assert_eq!(mgr.mode_count(UpstoxV3Mode::Full), cap);
    let err = mgr
        .change_mode(&rollback_inst, UpstoxV3Mode::Full, 9_999)
        .expect_err("change_mode over Full cap must fail");
    assert!(matches!(
        err,
        market_data::UpstoxV3Error::SubscriptionLimitExceeded { .. }
    ));
    // State unchanged: rollback_inst still in Ltpc, Full count at cap.
    assert_eq!(mgr.mode_count(UpstoxV3Mode::Ltpc), 2);
    assert_eq!(mgr.mode_count(UpstoxV3Mode::Full), cap);
}

#[test]
fn change_mode_duplicate_target_rejected() {
    let mut mgr = UpstoxV3SubscriptionManager::new();
    let inst = inst_id("NSE_EQ|INE002A01018");
    mgr.subscribe(&inst, UpstoxV3Mode::Ltpc, 1_000)
        .expect("ltpc subscribe must pass");
    mgr.subscribe(&inst, UpstoxV3Mode::Full, 1_001)
        .expect("full subscribe must pass");
    let err = mgr
        .change_mode(&inst, UpstoxV3Mode::Ltpc, 1_002)
        .expect_err("duplicate change must fail");
    assert!(matches!(
        err,
        market_data::UpstoxV3Error::DuplicateSubscription { .. }
    ));
}

#[test]
fn subscription_manager_mixed_mode_caps_enforced() {
    let mut mgr = UpstoxV3SubscriptionManager::new();

    // dynamic mode_cap() reflects mixed state: solo cap before mixed mode.
    let ltpc_cap_solo = mgr.mode_cap(UpstoxV3Mode::Ltpc);
    assert_eq!(ltpc_cap_solo, 5000);

    // Subscribe 2001 Ltpc solo (succeeds under 5000 cap).
    for i in 0..2001 {
        mgr.subscribe(
            &inst_id(&format!("NSE_EQ|INE{i:011}")),
            UpstoxV3Mode::Ltpc,
            1_000 + i as u64,
        )
        .expect("ltpc solo subscribe under cap must pass");
    }
    assert_eq!(mgr.mode_count(UpstoxV3Mode::Ltpc), 2001);

    // Attempt to subscribe Full -> mixed mode: Ltpc cap drops to 2000, so
    // retroactive solo-to-mixed rejection fires for Ltpc count 2001 > 2000.
    let err = mgr
        .subscribe(&inst_id("NSE_EQ|INE_MIXED_FULL"), UpstoxV3Mode::Full, 9_999)
        .expect_err("mixed subscribe must fail: Ltpc count exceeds mixed cap");
    assert!(matches!(
        err,
        market_data::UpstoxV3Error::SubscriptionLimitExceeded {
            mode: UpstoxV3Mode::Ltpc,
            count: 2001,
            limit: 2000,
        }
    ));
    // State unchanged: Full count stays 0, Ltpc stays 2001.
    assert_eq!(mgr.mode_count(UpstoxV3Mode::Full), 0);
    assert_eq!(mgr.mode_count(UpstoxV3Mode::Ltpc), 2001);

    // change_mode of one Ltpc to Full (leaving 2000 Ltpc + 1 Full -> mixed, succeeds).
    let change_inst = inst_id("NSE_EQ|INE00000000000");
    mgr.change_mode(&change_inst, UpstoxV3Mode::Full, 10_000)
        .expect("change_mode Ltpc->Full leaving 2000 Ltpc must succeed");
    assert_eq!(mgr.mode_count(UpstoxV3Mode::Ltpc), 2000);
    assert_eq!(mgr.mode_count(UpstoxV3Mode::Full), 1);

    // Now mixed mode is active: dynamic mode_cap reflects mixed caps.
    assert_eq!(mgr.mode_cap(UpstoxV3Mode::Ltpc), 2000);
    assert_eq!(mgr.mode_cap(UpstoxV3Mode::Full), 1500);
    assert_eq!(mgr.mode_cap(UpstoxV3Mode::OptionGreeks), 2000);

    // Try change_mode with 2002 Ltpc solo -> fails with count 2001, limit 2000.
    // First subscribe back to 2001 Ltpc to set up the scenario.
    mgr.subscribe(&inst_id("NSE_EQ|INE_EXTRA_1"), UpstoxV3Mode::Ltpc, 10_001)
        .expect("re-subscribe ltpc must pass");
    assert_eq!(mgr.mode_count(UpstoxV3Mode::Ltpc), 2001);
    // Subscribe 2 fresh Ltpc (so Ltpc == 2002, Full == 1), THEN call change_mode -> projects 2001 Ltpc + 2 Full -> fails
    mgr.subscribe(&inst_id("NSE_EQ|INE_EXTRA_2"), UpstoxV3Mode::Ltpc, 10_003)
        .expect("extra ltpc subscribe must pass");
    assert_eq!(mgr.mode_count(UpstoxV3Mode::Ltpc), 2002);
    let err2 = mgr
        .change_mode(&inst_id("NSE_EQ|INE_EXTRA_1"), UpstoxV3Mode::Full, 10_002)
        .expect_err("change_mode must fail: projected Ltpc exceeds mixed cap");
    assert!(matches!(
        err2,
        market_data::UpstoxV3Error::SubscriptionLimitExceeded {
            mode: UpstoxV3Mode::Ltpc,
            count: 2001,
            limit: 2000,
        }
    ));
    // State unchanged.
    assert_eq!(mgr.mode_count(UpstoxV3Mode::Ltpc), 2001);
    assert_eq!(mgr.mode_count(UpstoxV3Mode::Full), 1);

    // Clear mixed mode: unsubscribe the Full subscription.
    let unsub_result = mgr.unsubscribe(&change_inst, UpstoxV3Mode::Full, 20_001);
    assert!(unsub_result, "unsubscribe must return true for existing subscription");
    assert_eq!(mgr.mode_count(UpstoxV3Mode::Full), 0);

    // Now Ltpc should use solo cap again (dynamic mode_cap).
    assert_eq!(mgr.mode_cap(UpstoxV3Mode::Ltpc), 5000);
}

#[test]
fn session_state_needs_operator_blocks_observe_tick() {
    let mut state = market_data::UpstoxV3MarketSessionState::new(1);
    state
        .observe_tick(1_000, 1_000)
        .expect("first tick must pass");
    state.require_operator();
    assert_eq!(state.status(), UpstoxV3SessionStatus::NeedsOperator);
    let err = state
        .observe_tick(2_000, 2_000)
        .expect_err("NeedsOperator must block ticks");
    assert!(matches!(
        err,
        market_data::UpstoxV3Error::NeedsOperatorLocked { .. }
    ));
    assert_eq!(state.status(), UpstoxV3SessionStatus::NeedsOperator);
}

#[test]
fn session_state_now_ms_regression_rejected() {
    let mut state = market_data::UpstoxV3MarketSessionState::new(1);
    state
        .observe_tick(1_000, 5_000)
        .expect("first tick must pass");
    let err = state
        .observe_tick(2_000, 3_000)
        .expect_err("now_ms regression must fail");
    assert!(matches!(
        err,
        market_data::UpstoxV3Error::SessionTimestampRegression { .. }
    ));
}

#[test]
fn session_state_begin_authorization_non_monotonic_noop() {
    let mut state = market_data::UpstoxV3MarketSessionState::new(5);
    state.begin_authorization(3);
    assert_eq!(state.generation(), 5);
    assert_eq!(state.status(), UpstoxV3SessionStatus::Stopped);
    state.begin_authorization(10);
    assert_eq!(state.generation(), 10);
    assert_eq!(state.status(), UpstoxV3SessionStatus::Authorizing);
}

#[test]
fn session_state_begin_authorization_needs_operator_stays_locked() {
    let mut state = market_data::UpstoxV3MarketSessionState::new(1);
    state.require_operator();
    assert_eq!(state.status(), UpstoxV3SessionStatus::NeedsOperator);
    state.begin_authorization(10);
    assert_eq!(state.status(), UpstoxV3SessionStatus::NeedsOperator);
    assert_eq!(state.generation(), 1);
}

#[test]
fn session_state_reset_after_reconnect_monotonic_gen_and_now() {
    let mut state = market_data::UpstoxV3MarketSessionState::new(1);
    state
        .observe_tick(1_000, 1_000)
        .expect("first tick must pass");
    state.reset_after_reconnect(5, 10_000);
    assert_eq!(state.generation(), 5);
    assert_eq!(state.last_good_tick_ms(), Some(1_000));
    state.reset_after_reconnect(3, 20_000);
    assert_eq!(state.generation(), 5);
    assert_eq!(state.last_good_tick_ms(), Some(1_000));
}
