//! Contract tests for V6-36 provider-neutral [`BrokerPort`] and
//! [`MockBrokerServer`] (no external broker credentials, zero `serde_json`).

use core_types::{PaperOnlyProof, Price, Qty, Side, TradingMode};
use simulator::broker::{
    BrokerAuthContract, BrokerConnectionState, BrokerError, BrokerOrderRequest, BrokerOrderState,
    BrokerOrderType, BrokerPort, MockBrokerServer, MockOrderBehavior,
};
use simulator::EventClassification;

fn valid_auth(expiry_ms: u64) -> BrokerAuthContract {
    BrokerAuthContract {
        provider_id: "mock-nse-sandbox".to_owned(),
        session_expiry_ms: expiry_ms,
        static_ip_verified: true,
        two_factor_verified: true,
    }
}

fn buy_req(client_id: &str, price: i64, qty: i64, mode: TradingMode) -> BrokerOrderRequest {
    BrokerOrderRequest {
        client_order_id: client_id.to_owned(),
        symbol: "INFY-EQ".to_owned(),
        side: Side::Buy,
        order_type: BrokerOrderType::Limit,
        limit_price: Some(Price(price)),
        qty: Qty(qty),
        mode,
    }
}

#[test]
fn live_execution_is_permanently_locked_and_non_paper_modes_rejected() {
    let mut server = MockBrokerServer::new(valid_auth(100_000), 10, 10);
    assert!(server.capabilities().live_execution_locked());
    assert!(!server.capabilities().allows_live_order_submission());
    server.connect(1_000).unwrap();

    let proof = PaperOnlyProof::simulation_only();
    for bad_mode in [TradingMode::LiveExecutionLocked, TradingMode::Halted] {
        assert_eq!(
            server
                .submit_order(buy_req("c-bad", 150_000, 10, bad_mode), proof, 1_100)
                .unwrap_err(),
            BrokerError::LiveExecutionLocked
        );
    }
}

#[test]
fn ack_reject_partial_fill_and_full_fill_are_simulation_only_with_unique_exec_ids() {
    let mut server = MockBrokerServer::new(valid_auth(100_000), 20, 20);
    server.connect(1_000).unwrap();
    let proof = PaperOnlyProof::simulation_only();

    server.script_order("o-rej", MockOrderBehavior::Reject("rms".to_owned()));
    server.script_order(
        "o-part",
        MockOrderBehavior::PartialFill {
            fill_price: Price(150_010),
            fill_qty: Qty(4),
        },
    );
    server.script_order(
        "o-full",
        MockOrderBehavior::FullFill {
            fill_price: Price(150_020),
        },
    );

    let ack = server
        .submit_order(buy_req("o-ack", 150_000, 10, TradingMode::LivePaper), proof, 1_100)
        .unwrap();
    assert_eq!(ack.state, BrokerOrderState::Accepted);
    assert_eq!(ack.classification, EventClassification::SIMULATION_ONLY);

    let rej = server
        .submit_order(buy_req("o-rej", 150_000, 10, TradingMode::LivePaper), proof, 1_200)
        .unwrap();
    assert_eq!(rej.state, BrokerOrderState::Rejected);

    let part = server
        .submit_order(buy_req("o-part", 150_010, 10, TradingMode::LivePaper), proof, 1_300)
        .unwrap();
    assert_eq!(part.state, BrokerOrderState::PartiallyFilled);
    assert_eq!(part.filled_qty, Qty(4));

    let full = server
        .submit_order(buy_req("o-full", 150_020, 10, TradingMode::LivePaper), proof, 1_400)
        .unwrap();
    assert_eq!(full.state, BrokerOrderState::Filled);
    assert_eq!(full.filled_qty, Qty(10));

    let report = server.reconcile(1_500).unwrap();
    assert_eq!(report.fills.len(), 2);
    assert_ne!(report.fills[0].execution_id, report.fills[1].execution_id);
    assert_eq!(report.classification, EventClassification::SIMULATION_ONLY);
}

#[test]
fn cancel_preserves_partial_fill_and_rejects_already_filled_or_canceled() {
    let mut server = MockBrokerServer::new(valid_auth(100_000), 10, 10);
    server.connect(1_000).unwrap();
    let proof = PaperOnlyProof::simulation_only();

    server.script_order(
        "o-part",
        MockOrderBehavior::PartialFill {
            fill_price: Price(150_000),
            fill_qty: Qty(3),
        },
    );
    server.script_order(
        "o-full",
        MockOrderBehavior::FullFill {
            fill_price: Price(150_000),
        },
    );
    server
        .submit_order(buy_req("o-part", 150_000, 10, TradingMode::LivePaper), proof, 1_100)
        .unwrap();
    server
        .submit_order(buy_req("o-full", 150_000, 10, TradingMode::LivePaper), proof, 1_200)
        .unwrap();

    let canceled = server.cancel_order("o-part", 1_300).unwrap();
    assert_eq!(canceled.state, BrokerOrderState::Canceled);
    assert_eq!(canceled.filled_qty, Qty(3));
    assert_eq!(
        server.cancel_order("o-part", 1_350).unwrap_err(),
        BrokerError::AlreadyCanceled("o-part".to_owned())
    );
    assert_eq!(
        server.cancel_order("o-full", 1_400).unwrap_err(),
        BrokerError::AlreadyFilled("o-full".to_owned())
    );
}

#[test]
fn idempotency_returns_original_on_match_and_rejects_mutated_retry() {
    let mut server = MockBrokerServer::new(valid_auth(100_000), 10, 10);
    server.connect(1_000).unwrap();
    let proof = PaperOnlyProof::simulation_only();

    server.script_order(
        "idem-1",
        MockOrderBehavior::FullFill {
            fill_price: Price(150_000),
        },
    );
    let req = buy_req("idem-1", 150_000, 10, TradingMode::LivePaper);
    let first = server.submit_order(req.clone(), proof, 1_100).unwrap();
    let retry = server.submit_order(req, proof, 1_200).unwrap();
    assert_eq!(first, retry);
    assert_eq!(server.reconcile(1_300).unwrap().fills.len(), 1);

    let mutated = buy_req("idem-1", 150_000, 20, TradingMode::LivePaper);
    assert_eq!(
        server.submit_order(mutated, proof, 1_400).unwrap_err(),
        BrokerError::IdempotencyConflict("idem-1".to_owned())
    );
}

#[test]
fn timeout_and_ambiguous_responses_commit_before_fault_and_reconcile_cleanly() {
    let mut server = MockBrokerServer::new(valid_auth(100_000), 10, 10);
    server.connect(1_000).unwrap();
    let proof = PaperOnlyProof::simulation_only();

    server.script_order("o-to", MockOrderBehavior::TimeoutAfterAccept);
    server.script_order(
        "o-amb",
        MockOrderBehavior::AmbiguousAfterFullFill {
            fill_price: Price(150_050),
        },
    );
    assert_eq!(
        server
            .submit_order(buy_req("o-to", 150_000, 5, TradingMode::LivePaper), proof, 1_100)
            .unwrap_err(),
        BrokerError::Timeout("o-to".to_owned())
    );
    assert_eq!(
        server
            .submit_order(buy_req("o-amb", 150_050, 5, TradingMode::LivePaper), proof, 1_200)
            .unwrap_err(),
        BrokerError::AmbiguousResponse("o-amb".to_owned())
    );

    // Disconnect and reconnect, then reconcile authoritative state.
    server.disconnect("socket reset");
    assert_eq!(server.connection_state(), BrokerConnectionState::Disconnected);
    assert_eq!(server.reconcile(1_300).unwrap_err(), BrokerError::Disconnected);

    server.connect(1_400).unwrap();
    let report = server.reconcile(1_500).unwrap();
    assert_eq!(report.orders.len(), 2);
    assert_eq!(report.fills.len(), 1);
    assert_eq!(
        server.cancel_order("o-amb", 1_600).unwrap_err(),
        BrokerError::AlreadyFilled("o-amb".to_owned())
    );
    // Identical retry converges to committed Filled state without a second fill.
    let converged = server
        .submit_order(buy_req("o-amb", 150_050, 5, TradingMode::LivePaper), proof, 1_700)
        .unwrap();
    assert_eq!(converged.state, BrokerOrderState::Filled);
    assert_eq!(server.reconcile(1_800).unwrap().fills.len(), 1);
}

#[test]
fn rate_limit_does_not_starve_cancel_or_reconcile_and_clock_is_monotonic() {
    let mut server = MockBrokerServer::new(valid_auth(100_000), 1, 1);
    server.connect(1_000).unwrap();
    let proof = PaperOnlyProof::simulation_only();

    server
        .submit_order(buy_req("rl-1", 150_000, 5, TradingMode::LivePaper), proof, 1_100)
        .unwrap();
    assert_eq!(
        server
            .submit_order(buy_req("rl-2", 150_000, 5, TradingMode::LivePaper), proof, 1_200)
            .unwrap_err(),
        BrokerError::RateLimitExceeded
    );
    // Emergency cancel and reconcile still succeed inside the saturated window.
    assert_eq!(
        server.cancel_order("rl-1", 1_250).unwrap().state,
        BrokerOrderState::Canceled
    );
    assert_eq!(server.reconcile(1_260).unwrap().orders.len(), 1);
    assert_eq!(
        server.query_order("rl-1", 1_270).unwrap().state,
        BrokerOrderState::Canceled
    );
    assert_eq!(
        server.query_order("rl-1", 1_280).unwrap_err(),
        BrokerError::RateLimitExceeded
    );
    // Clock regression fails closed.
    assert_eq!(server.reconcile(1_000).unwrap_err(), BrokerError::ClockRegression);
}

#[test]
fn auth_expiration_and_missing_flags_fail_closed() {
    let mut no_2fa = valid_auth(100_000);
    no_2fa.two_factor_verified = false;
    let mut s1 = MockBrokerServer::new(no_2fa, 10, 10);
    assert_eq!(s1.connect(1_000).unwrap_err(), BrokerError::AuthExpired);

    let mut s2 = MockBrokerServer::new(valid_auth(2_000), 10, 10);
    s2.connect(1_000).unwrap();
    assert_eq!(
        s2.submit_order(
            buy_req("exp-1", 150_000, 5, TradingMode::LivePaper),
            PaperOnlyProof::simulation_only(),
            2_000,
        )
        .unwrap_err(),
        BrokerError::AuthExpired
    );
}

#[test]
fn crash_recovery_snapshot_roundtrip_preserves_orders_fills_and_idempotency() {
    let mut server = MockBrokerServer::new(valid_auth(100_000), 10, 10);
    server.connect(1_000).unwrap();
    let proof = PaperOnlyProof::simulation_only();
    server.script_order(
        "snap-1",
        MockOrderBehavior::FullFill {
            fill_price: Price(150_000),
        },
    );
    let req = buy_req("snap-1", 150_000, 5, TradingMode::LivePaper);
    let original = server.submit_order(req.clone(), proof, 1_100).unwrap();
    let saved = server.export_snapshot();

    let mut restored = MockBrokerServer::new(valid_auth(100_000), 10, 10);
    restored.seed_snapshot(saved).unwrap();
    restored.connect(1_200).unwrap();
    assert_eq!(restored.reconcile(1_300).unwrap().fills.len(), 1);
    assert_eq!(restored.submit_order(req, proof, 1_400).unwrap(), original);
    assert_eq!(restored.reconcile(1_500).unwrap().fills.len(), 1);
}
