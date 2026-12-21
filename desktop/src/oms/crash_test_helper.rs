#![forbid(unsafe_code)]

use core_types::{Money, Price, Qty, Side};
use core_types::fees::FeePolicyVersion;
use event_journal::test_barrier::enable_barrier;
use oms::OrderManager;
use market_data::{InstrumentId, MarketDataConfig, Normalizer, PriceLevelInput, RawSnapshot, SourceClass, SourceEvent, StreamId};
use risk_engine::{MarketDataSnapshot, RiskConfig, SessionStatus};
use std::env;
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

fn current_timestamp_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn test_config() -> RiskConfig {
    RiskConfig {
        max_capital: Money(100_000_000_00),
        max_order_size: Money(10_000_000_00),
        max_position_exposure: Money(5_000_000_00),
        max_daily_loss: Money(500_000_00),
        max_drawdown: Money(1_000_000_00),
        max_mtm_drawdown: Money(2_000_000_00),
        max_mark_age_ms: 10000,
        stale_data_threshold_ms: 5000,
        max_order_rate_per_sec: 100,
        live_trading_enabled: false,
        session_id: risk_engine::RiskEngine::generate_session_id(),
    }
}

fn md_for(symbol: &str) -> MarketDataSnapshot {
    MarketDataSnapshot {
        instrument_id: symbol.to_string(),
        bid: Price(2500_00),
        ask: Price(2501_00),
        timestamp_ms: current_timestamp_ms(),
    }
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 {
        eprintln!("Usage: crash_test_helper <journal_path>");
        std::process::exit(1);
    }
    let journal_path = PathBuf::from(&args[1]);

    let cfg = test_config();
    let session_id = 999;
    let account_id = 8888;
    let start_capital = Money(100_000_000);

    let mut oms = OrderManager::new_with_account(
        cfg,
        Some(journal_path.clone()),
        session_id,
        account_id,
        start_capital,
        1_000_000_000,
    )
    .unwrap();

    let versioned = env::var_os("TIDE_CRASH_VERSIONED_FEE").is_some();
    let (order_id, fill_price, fill_qty) = if versioned {
        let mut normalizer = Normalizer::new(MarketDataConfig::default());
        normalizer.normalize(
            SourceEvent::Snapshot(RawSnapshot {
                stream_id: StreamId::new("fixture").unwrap(),
                instrument_id: InstrumentId::new("RELIANCE").unwrap(),
                source_class: SourceClass::Synthetic,
                sequence: None,
                source_time_ms: 1_000,
                bids: vec![PriceLevelInput { price_paise: 499, qty_shares: 10 }],
                asks: vec![PriceLevelInput { price_paise: 501, qty_shares: 10 }],
                last_trade: None,
            }),
            1_000,
        ).unwrap();
        oms.set_session_status(SessionStatus::Open);
        oms.set_validated_fee_policy(FeePolicyVersion::NseCashIntradayEstimate2026V1);
        let order_id = oms.submit_order_validated(
            "crash-test", "RELIANCE".into(), Side::Buy, Price(501), Qty(3),
            1_000_000_000, &normalizer, &[("fixture".into(), "RELIANCE".into())], 1_000,
        ).unwrap();
        (order_id, Price(500), Qty(2))
    } else {
        let md = md_for("RELIANCE");
        let order_id = oms.submit_order(
            "crash-test",
            "RELIANCE".to_string(),
            Side::Buy,
            Price(2500_00),
            Qty(100),
            Some(&md),
            1_000_000,
        ).unwrap();
        (order_id, Price(2500_00), Qty(100))
    };

    // Committed baseline: order persisted before any crash point.
    println!("ORDER_SUBMITTED {}", order_id);
    std::io::stdout().flush().expect("flush crash helper baseline");

    // Enable the test-barrier: pauses after all intermediate writes, before commit.
    enable_barrier();

    // Optional crash-after-commit mode: the post-commit barrier pauses after the
    // durable commit so the parent can terminate this process deterministically.
    if std::env::var("TIDE_CRASH_AFTER_COMMIT").is_ok() {
        std::env::set_var("TIDE_BARRIER_POST_COMMIT", "1");
    }

    // Drive the production fill path (process_fill -> journal barrier).
    // This executes the shared transaction body: fills, ledger_entries, orders,
    // simulation_accounts, position_lots writes, then pauses at BARRIER_READY.
    // On EOF (parent kill), the barrier rolls back; on "COMMIT\n", it commits.
    let result = oms.process_fill_for_crash_test(
        order_id,
        "RELIANCE",
        Side::Buy,
        fill_price,
        fill_qty,
        2_000_000_000,
    );

    // If we reach here without barrier pause, something is wrong.
    // The barrier should have paused at BARRIER_READY.
    match result {
        Ok(_) => {
            // Barrier was not enabled or commit was sent - should not happen in crash test
            eprintln!("process_fill returned Ok unexpectedly");
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("process_fill returned before process termination: {}", e);
            std::process::exit(1);
        }
    }
}
