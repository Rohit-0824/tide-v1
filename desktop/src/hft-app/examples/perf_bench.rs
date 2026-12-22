#![forbid(unsafe_code)]

//! Synthetic-only local decision & valuation latency benchmark (T12 / R15).
//! Measures 1,000 sequential `ApplyMarketEvents` calls through the single
//! authoritative `ControlService` on an isolated temporary SQLite journal.
//! Never touches live data, credentials, or broker paths.

use hft_app::{
    generate_session_id, AppConfig, ControlCommand, ControlResponse, ControlService,
};
use market_data::{
    InstrumentId, PriceLevelInput, RawInstrumentMetadata, RawSnapshot, SourceClass, SourceEvent,
    StreamId,
};
use std::time::Instant;

const SAMPLES: usize = 1_000;
const P99_TARGET_US: u128 = 10_000;

fn percentile(sorted: &[u128], num: usize, den: usize) -> u128 {
    let idx = ((sorted.len() - 1) * num) / den;
    sorted[idx]
}

fn main() {
    let dir = std::env::temp_dir().join(format!("tide-perf-bench-{}", generate_session_id()));
    std::fs::create_dir_all(&dir).expect("create temp bench dir");
    let config = AppConfig {
        data_dir: dir.display().to_string(),
        journal_path: dir.join("journal.sqlite").display().to_string(),
        emergency_lock_path: dir.join("emergency.lock").display().to_string(),
        ..AppConfig::default()
    };
    let live_trading_enabled = config.risk.live_trading_enabled;
    assert!(!live_trading_enabled, "live trading must remain disabled");

    let mut svc = ControlService::open(config).expect("open isolated ControlService");
    let base_ms: u64 = 1_000_000;

    svc.handle_command(
        ControlCommand::RegisterMarketInstrument {
            metadata: RawInstrumentMetadata {
                instrument_id: InstrumentId::new("TCS").expect("valid instrument"),
                source_class: SourceClass::Synthetic,
                tick_size_paise: 1,
                lot_size_shares: 1,
                lower_circuit_paise: None,
                upper_circuit_paise: None,
                valid_from_ms: 0,
                valid_until_ms: None,
            },
        },
        base_ms,
    )
    .expect("register synthetic TCS");

    let stream = StreamId::new("perf-bench-synthetic").expect("valid stream");
    let instrument = InstrumentId::new("TCS").expect("valid instrument");
    let mut latencies_us = Vec::with_capacity(SAMPLES);

    for i in 0..SAMPLES {
        let now_ms = base_ms + (i as u64) * 100;
        let bid = 300_000 + (i as i64 % 50);
        let ask = bid + 10;
        let event = SourceEvent::Snapshot(RawSnapshot {
            stream_id: stream.clone(),
            instrument_id: instrument.clone(),
            source_class: SourceClass::Synthetic,
            sequence: None,
            source_time_ms: now_ms,
            bids: vec![PriceLevelInput {
                price_paise: bid,
                qty_shares: 100,
            }],
            asks: vec![PriceLevelInput {
                price_paise: ask,
                qty_shares: 100,
            }],
            last_trade: None,
        });
        let start = Instant::now();
        svc.handle_command(ControlCommand::ApplyMarketEvents { events: vec![event] }, now_ms)
            .expect("apply synthetic market event");
        latencies_us.push(start.elapsed().as_micros());
    }

    assert_eq!(latencies_us.len(), SAMPLES);
    latencies_us.sort_unstable();
    let p50_us = percentile(&latencies_us, 50, 100);
    let p95_us = percentile(&latencies_us, 95, 100);
    let p99_us = percentile(&latencies_us, 99, 100);
    let max_us = *latencies_us.last().unwrap();

    let risk_ok = match svc
        .handle_command(ControlCommand::ReadRiskState, base_ms + (SAMPLES as u64) * 100)
        .expect("read risk state")
    {
        ControlResponse::RiskState(r) => !r.live_trading_enabled,
        _ => false,
    };
    assert!(risk_ok, "risk state must confirm live trading disabled");

    drop(svc);
    let _ = std::fs::remove_dir_all(&dir);

    let report = serde_json::json!({
        "benchmark": "control_service_apply_market_events_synthetic",
        "mode": "SIMULATION_ONLY",
        "samples": SAMPLES,
        "p50_us": p50_us,
        "p95_us": p95_us,
        "p99_us": p99_us,
        "max_us": max_us,
        "target_p99_us": P99_TARGET_US,
        "meets_10ms_p99_target": p99_us <= P99_TARGET_US,
        "live_trading_enabled": live_trading_enabled,
    });
    println!("{}", serde_json::to_string_pretty(&report).unwrap());
}
