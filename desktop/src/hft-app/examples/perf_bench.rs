#![forbid(unsafe_code)]

//! Synthetic W1–W8 smoke benchmark for the serial ControlService command handler.
//! W2A measures the journal-free OMS separately. W8 reports elapsed time and
//! records RSS as unavailable pending native desktop measurement.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use core_types::{Money, Price, Qty, Side};
use hft_app::ai_provider::{GroundedContext, GroundedValue, AI_PROVIDER_SCHEMA_VERSION};
use hft_app::{
    generate_session_id, AppConfig, ControlCommand, ControlResponse, ControlService, DemoResult,
    TRADING_CLASSIFICATION_SIMULATION_ONLY,
};
use market_data::{
    InstrumentId, InstrumentMetadata, MarketDataConfig, Normalizer, PriceLevelInput,
    RawInstrumentMetadata, RawSnapshot, SourceClass, SourceEvent, StreamId,
};
use oms::{OmsError, OrderManager, OrderState};
use risk_engine::SessionStatus;
use serde::Serialize;
use serde_json::{json, Value};
use simulator::FillFixture;

const SAMPLES: usize = 1_000;
const ORDERS_PER_JOURNAL: usize = 10;
const BASE_MS: u64 = 1_000_000;
const P99_TARGET_US: u64 = 10_000;

#[derive(Serialize)]
struct WorkloadReceipt {
    workload: &'static str,
    samples: usize,
    p50_us: u64,
    p95_us: u64,
    p99_us: u64,
    max_us: u64,
    meets_10ms_p99_target: bool,
}

fn elapsed_us(start: Instant) -> u64 {
    start
        .elapsed()
        .as_micros()
        .try_into()
        .expect("benchmark duration fits in u64")
}

fn summarize(workload: &'static str, mut samples: Vec<u64>) -> WorkloadReceipt {
    samples.sort_unstable();
    let percentile = |percent| samples[(samples.len() - 1) * percent / 100];
    let p99_us = percentile(99);
    WorkloadReceipt {
        workload,
        samples: samples.len(),
        p50_us: percentile(50),
        p95_us: percentile(95),
        p99_us,
        max_us: *samples.last().expect("workload has samples"),
        meets_10ms_p99_target: p99_us <= P99_TARGET_US,
    }
}

fn receipt(workloads: &[WorkloadReceipt], elapsed_since_start_us: u64) -> Value {
    let worst_workload_p99_us = workloads
        .iter()
        .map(|workload| workload.p99_us)
        .max()
        .expect("benchmark has latency workloads");
    json!({
        "benchmark": "control_service_w1_w8_synthetic",
        "mode": TRADING_CLASSIFICATION_SIMULATION_ONLY,
        "samples": workloads[0].samples,
        "p99_target_us": P99_TARGET_US,
        "worst_workload_p99_us": worst_workload_p99_us,
        "meets_10ms_p99_target_all_workloads": worst_workload_p99_us <= P99_TARGET_US,
        "live_trading_enabled": false,
        "workloads": workloads,
        "memory": {
            "workload": "W8_RSS_MEMORY_BASELINE",
            "elapsed_since_start_us": elapsed_since_start_us,
            "rss_gate_target_mb": 400,
            "rss_status": "UNAVAILABLE",
            "peak_rss_bytes": null,
            "meets_rss_gate_target": null
        }
    })
}

struct BenchDirectory(PathBuf);

impl BenchDirectory {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("tide-perf-bench-{}", generate_session_id()));
        std::fs::create_dir(&path).expect("create isolated bench directory");
        Self(path)
    }
}

impl Drop for BenchDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn config(dir: &Path, fixture: &str) -> AppConfig {
    let config = AppConfig {
        data_dir: dir.display().to_string(),
        journal_path: dir.join(format!("{fixture}.sqlite")).display().to_string(),
        emergency_lock_path: dir.join(format!("{fixture}.lock")).display().to_string(),
        ..AppConfig::default()
    };
    assert!(!config.risk.live_trading_enabled);
    config
}

fn open(config: AppConfig) -> ControlService {
    ControlService::open(config).expect("open isolated ControlService")
}

fn start_simulation(service: &mut ControlService) {
    service
        .handle_command(ControlCommand::StartSimulation, BASE_MS)
        .expect("start synthetic simulation");
}

fn check_demo(response: ControlResponse) -> Box<DemoResult> {
    let ControlResponse::DemoScenario(result) = response else {
        panic!("expected demo scenario result");
    };
    assert_eq!(
        result.classification,
        TRADING_CLASSIFICATION_SIMULATION_ONLY
    );
    assert!(result.valid_order_id.is_some() && result.valid_order_filled);
    assert!(result.invalid_order_rejected);
    assert_eq!(result.reserved_funds, Money::ZERO);
    result
}

fn seeded_service(dir: &Path, fixture: &str) -> ControlService {
    let mut service = open(config(dir, fixture));
    start_simulation(&mut service);
    let response = service
        .handle_command(ControlCommand::RunDemoScenario, BASE_MS)
        .expect("seed synthetic position and order history");
    check_demo(response);
    service
}

fn measure(sample: impl FnMut(usize) -> u64) -> Vec<u64> {
    (0..SAMPLES).map(sample).collect()
}

fn market_ingestion(dir: &Path) -> WorkloadReceipt {
    let mut service = open(config(dir, "market"));
    let stream = StreamId::new("perf-bench-synthetic").expect("valid stream");
    let instrument = InstrumentId::new("TCS").expect("valid instrument");
    service
        .handle_command(
            ControlCommand::RegisterMarketInstrument {
                metadata: RawInstrumentMetadata {
                    instrument_id: instrument.clone(),
                    source_class: SourceClass::Synthetic,
                    tick_size_paise: 1,
                    lot_size_shares: 1,
                    lower_circuit_paise: None,
                    upper_circuit_paise: None,
                    valid_from_ms: 0,
                    valid_until_ms: None,
                },
            },
            BASE_MS,
        )
        .expect("register synthetic TCS");

    let samples = measure(|i| {
        let now_ms = BASE_MS + i as u64 * 100;
        let bid = 300_000 + (i as i64 % 50);
        let event = SourceEvent::Snapshot(RawSnapshot {
            stream_id: stream.clone(),
            instrument_id: instrument.clone(),
            source_class: SourceClass::Synthetic,
            sequence: Some(i as u64 + 1),
            source_time_ms: now_ms,
            bids: vec![PriceLevelInput {
                price_paise: bid,
                qty_shares: 100,
            }],
            asks: vec![PriceLevelInput {
                price_paise: bid + 10,
                qty_shares: 100,
            }],
            last_trade: None,
        });
        let command = ControlCommand::ApplyMarketEvents {
            events: vec![event],
        };
        let start = Instant::now();
        let response = service
            .handle_command(command, now_ms)
            .expect("apply synthetic snapshot");
        let elapsed = elapsed_us(start);
        assert!(matches!(
            response,
            ControlResponse::MarketEventsApplied { applied: 1, .. }
        ));
        elapsed
    });
    summarize("W1_MARKET_DATA_INGESTION", samples)
}

fn order_processing(dir: &Path) -> WorkloadReceipt {
    let mut samples = Vec::with_capacity(SAMPLES);
    // Keep position size and rate inside the normal admission limits. The measured
    // command submits and fills a synthetic paper order and rejects an oversized order.
    // Service startup is outside the timer. Work performed by the command,
    // including writes to the durable journal, is measured.
    for batch in (0..SAMPLES).step_by(ORDERS_PER_JOURNAL) {
        let mut service = open(config(dir, &format!("orders-{batch}")));
        start_simulation(&mut service);
        for i in batch..(batch + ORDERS_PER_JOURNAL).min(SAMPLES) {
            let start = Instant::now();
            let response = service
                .handle_command(ControlCommand::RunDemoScenario, BASE_MS + i as u64 * 1_000)
                .expect("run synthetic order scenario");
            samples.push(elapsed_us(start));
            check_demo(response);
        }
    }
    summarize("W2_ORDER_PROCESSING", samples)
}

/// W2A times risk admission, fill processing and cash reservation rejection in
/// the OMS without a journal. Synthetic market setup and checks are untimed.
fn order_processing_cpu() -> WorkloadReceipt {
    let config = AppConfig::default();
    assert!(!config.risk.live_trading_enabled);
    let session_id =
        u64::try_from(config.risk.session_id).expect("benchmark session ID fits in u64");

    let stream = StreamId::new("perf-bench-orders").expect("valid stream");
    let instrument = InstrumentId::new("RELIANCE").expect("valid instrument");
    let symbol = instrument.as_str();
    let bindings = [(stream.as_str().to_string(), symbol.to_string())];
    let metadata = InstrumentMetadata::new(RawInstrumentMetadata {
        instrument_id: instrument.clone(),
        source_class: SourceClass::Synthetic,
        tick_size_paise: 1,
        lot_size_shares: 1,
        lower_circuit_paise: None,
        upper_circuit_paise: None,
        valid_from_ms: 0,
        valid_until_ms: None,
    })
    .expect("valid synthetic instrument");

    let mut samples = Vec::with_capacity(SAMPLES);
    for batch in (0..SAMPLES).step_by(ORDERS_PER_JOURNAL) {
        let batch_start_ms = BASE_MS + batch as u64 * 1_000;
        let mut oms = OrderManager::new(
            config.risk.clone(),
            None,
            session_id,
            batch_start_ms * 1_000_000,
        )
        .expect("open journal-free benchmark OMS");
        oms.set_session_status(SessionStatus::Open);
        oms.set_validated_fee_policy(config.paper_fee_policy);

        let mut normalizer = Normalizer::new(MarketDataConfig::default());
        normalizer
            .register_instrument(metadata.clone())
            .expect("register synthetic benchmark instrument");
        for i in batch..(batch + ORDERS_PER_JOURNAL).min(SAMPLES) {
            let now_ms = BASE_MS + i as u64 * 1_000;
            normalizer
                .normalize(
                    SourceEvent::Snapshot(RawSnapshot {
                        stream_id: stream.clone(),
                        instrument_id: instrument.clone(),
                        source_class: SourceClass::Synthetic,
                        sequence: None,
                        source_time_ms: now_ms,
                        bids: vec![PriceLevelInput {
                            price_paise: 2499_99,
                            qty_shares: 100,
                        }],
                        asks: vec![PriceLevelInput {
                            price_paise: 2500_01,
                            qty_shares: 100,
                        }],
                        last_trade: None,
                    }),
                    now_ms,
                )
                .expect("apply synthetic benchmark quote");

            let valid_key = format!("perf-bench-valid-{i}");
            let invalid_key = format!("perf-bench-invalid-{i}");
            let mut fill = FillFixture {
                order_id: 0,
                symbol: symbol.to_string(),
                side: Side::Buy,
                price: Price(2500_00),
                qty: Qty(100),
                fill_ratio: 1.0,
                should_fill: true,
                should_reject: false,
            };
            let valid_symbol = symbol.to_string();
            let invalid_symbol = symbol.to_string();
            let start = Instant::now();
            let order_id = oms
                .submit_order_validated(
                    &valid_key,
                    valid_symbol,
                    fill.side,
                    fill.price,
                    fill.qty,
                    oms.simulator_clock(),
                    &normalizer,
                    &bindings,
                    now_ms,
                )
                .expect("admit benchmark paper order");
            fill.order_id = order_id;
            oms.tick_simulator(100_000_000, &[fill])
                .expect("fill benchmark paper order");
            let rejected = oms.submit_order_validated(
                &invalid_key,
                invalid_symbol,
                Side::Buy,
                Price(2500_00),
                Qty(10_000),
                oms.simulator_clock(),
                &normalizer,
                &bindings,
                now_ms,
            );
            samples.push(elapsed_us(start));

            assert_eq!(
                oms.get_order(order_id).expect("paper order exists").state,
                OrderState::Filled
            );
            let Err(OmsError::InsufficientAvailableFunds(rejected_id, _, _)) = rejected else {
                panic!("expected oversized benchmark order to exceed available funds");
            };
            assert_eq!(
                oms.get_order(rejected_id)
                    .expect("rejected paper order exists")
                    .state,
                OrderState::Rejected
            );
            assert_eq!(oms.total_reserved(), Money::ZERO);
        }
    }
    summarize("W2A_ORDER_PROCESSING_CPU", samples)
}

fn risk_read(dir: &Path) -> WorkloadReceipt {
    let mut service = open(config(dir, "risk"));
    let samples = measure(|_| {
        let start = Instant::now();
        let response = service
            .handle_command(ControlCommand::ReadRiskState, BASE_MS)
            .expect("read risk state");
        let elapsed = elapsed_us(start);
        let ControlResponse::RiskState(risk) = response else {
            panic!("expected risk state")
        };
        assert!(!risk.live_trading_enabled);
        elapsed
    });
    summarize("W3_RISK_CHECK", samples)
}

fn valuation_read(dir: &Path) -> WorkloadReceipt {
    let mut service = seeded_service(dir, "valuation");
    let samples = measure(|_| {
        let start = Instant::now();
        let account = service
            .handle_command(ControlCommand::ReadAccountSnapshot, BASE_MS)
            .expect("read account snapshot");
        let generation = service
            .handle_command(ControlCommand::ReadGenerationSnapshot, BASE_MS)
            .expect("read generation snapshot");
        let elapsed = elapsed_us(start);
        let ControlResponse::Snapshot(account) = account else {
            panic!("expected account snapshot")
        };
        let ControlResponse::GenerationSnapshot(generation) = generation else {
            panic!("expected generation snapshot");
        };
        assert!(generation.complete && !generation.position_valuations.is_empty());
        assert_eq!(account.account_equity, generation.account.account_equity);
        elapsed
    });
    summarize("W4_VALUATION_MTM_READ", samples)
}

fn audit_read(dir: &Path) -> WorkloadReceipt {
    let mut service = seeded_service(dir, "audit");
    let samples = measure(|_| {
        let start = Instant::now();
        let session = service
            .handle_command(ControlCommand::ReadCurrentSession, BASE_MS)
            .expect("read session");
        let history = service
            .handle_command(ControlCommand::ReadFinancialHistory { limit: 100 }, BASE_MS)
            .expect("read financial history");
        let elapsed = elapsed_us(start);
        let ControlResponse::Session(session) = session else {
            panic!("expected session")
        };
        let ControlResponse::FinancialHistory(history) = history else {
            panic!("expected history")
        };
        assert_eq!(session.session_id, history.session_id);
        assert!(!history.entries.is_empty());
        elapsed
    });
    summarize("W5_READ_AUDIT_PATH", samples)
}

fn service_lifecycle(dir: &Path) -> WorkloadReceipt {
    let config = config(dir, "lifecycle");
    drop(open(config.clone())); // Measure reopening an initialized journal.
    let samples = measure(|_| {
        let config = config.clone();
        let start = Instant::now();
        drop(open(config));
        elapsed_us(start)
    });
    summarize("W6_SERVICE_LIFECYCLE", samples)
}

fn explanation(dir: &Path) -> WorkloadReceipt {
    let mut service = open(config(dir, "explanation"));
    let context = GroundedContext {
        schema_version: AI_PROVIDER_SCHEMA_VERSION,
        topic: "V6-30 performance workload".into(),
        simulation_only: true,
        snapshot_sha256: None,
        facts: BTreeMap::from([
            ("net_pnl_p".into(), GroundedValue::IntPaise(12_550)),
            ("trade_count".into(), GroundedValue::Count(4)),
            ("sharpe_ratio".into(), GroundedValue::Float(0.42)),
        ]),
    };
    service
        .handle_command(
            ControlCommand::Explain {
                context: context.clone(),
            },
            BASE_MS,
        )
        .expect("warm up offline explanation");
    let samples = measure(|_| {
        let command = ControlCommand::Explain {
            context: context.clone(),
        };
        let start = Instant::now();
        let response = service
            .handle_command(command, BASE_MS)
            .expect("explain offline");
        let elapsed = elapsed_us(start);
        let ControlResponse::Explanation(explanation) = response else {
            panic!("expected explanation");
        };
        assert!(explanation.simulation_only);
        assert!(!explanation.authorizes_live_trading && !explanation.mutates_oms_or_risk);
        assert!(!explanation.summary.trim().is_empty());
        elapsed
    });
    summarize("W7_TIER0_AI_EXPLANATION", samples)
}

fn main() {
    let start = Instant::now();
    let directory = BenchDirectory::new();
    let dir = &directory.0;
    let workloads = [
        market_ingestion(dir),
        order_processing(dir),
        order_processing_cpu(),
        risk_read(dir),
        valuation_read(dir),
        audit_read(dir),
        service_lifecycle(dir),
        explanation(dir),
    ];
    assert!(workloads.iter().all(|workload| workload.samples == SAMPLES));
    println!("{}", receipt(&workloads, elapsed_us(start)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_sort_each_distribution_and_highest_p99_controls_the_gate() {
        let fast = summarize("W1", (0..=100).rev().collect());
        let slow = summarize("W2", (0..=100).rev().map(|value| value * 102).collect());
        assert_eq!(
            (fast.p50_us, fast.p95_us, fast.p99_us, fast.max_us),
            (50, 95, 99, 100)
        );
        assert_eq!(
            (slow.p50_us, slow.p95_us, slow.p99_us, slow.max_us),
            (5_100, 9_690, 10_098, 10_200)
        );

        let encoded = receipt(&[fast, slow], 42_000).to_string();
        let decoded: Value = serde_json::from_str(&encoded).expect("parse one receipt");
        assert_eq!(decoded["worst_workload_p99_us"], 10_098);
        assert_eq!(decoded["meets_10ms_p99_target_all_workloads"], false);
        assert_eq!(decoded["workloads"][0]["meets_10ms_p99_target"], true);
        assert_eq!(decoded["workloads"][1]["meets_10ms_p99_target"], false);
        assert_eq!(decoded["live_trading_enabled"], false);
        assert_eq!(decoded["memory"]["elapsed_since_start_us"], 42_000);
        assert_eq!(decoded["memory"]["rss_status"], "UNAVAILABLE");
        assert!(decoded["memory"]["peak_rss_bytes"].is_null());
        assert!(decoded["memory"]["meets_rss_gate_target"].is_null());
    }

    #[test]
    fn target_boundary_is_inclusive() {
        let boundary = summarize("W1", vec![P99_TARGET_US]);
        assert!(boundary.meets_10ms_p99_target);
        assert_eq!(
            receipt(&[boundary], 1)["meets_10ms_p99_target_all_workloads"],
            true
        );
    }
}
