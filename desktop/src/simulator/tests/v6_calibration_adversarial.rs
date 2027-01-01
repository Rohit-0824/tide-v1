#![forbid(unsafe_code)]

//! QH-05A adversarial differential/oracle and conservation tests for the real
//! simulator production paths (`desktop/src/simulator/src/calibration.rs` and
//! `lib.rs`).
//!
//! Every reference oracle in this file is implemented independently with
//! integer arithmetic (`u128` / `i128`) and never calls the production
//! functions it checks. All sweeps are deterministically seeded; no wall clock,
//! no threads, no external dependencies beyond `core-types` and `simulator`.
//!
//! Notes from source review:
//! - `CalibrationError::LiveExecutionForbidden` is currently unreachable because
//!   `TradingMode::allows_live_order_submission()` is `const fn` returning
//!   `false` for every variant (`core-types/src/lib.rs:384-386`), so the mode
//!   guard at `calibration.rs:700-705` always rejects `Halted` /
//!   `LiveExecutionLocked` via `SimulationForbidden` and never a live mode.
//! - `square_root_impact_centi_bps` uses a fixed-point `1e9`-scale `isqrt`
//!   (`calibration.rs:301-315`). The oracle reproduces that documented integer
//!   algorithm independently and additionally bounds the deviation from exact
//!   rational half-up rounding to at most 1 centi-bps.

use core_types::fees::{FeePolicyVersion, FeeProgress};
use core_types::{Money, Price, Qty, Side, TradingMode};
use simulator::calibration::{
    apply_adverse_bps, apply_adverse_centi_bps, square_root_impact_centi_bps, CalibrationEngine,
    CalibrationError, CalibrationEvent, CalibrationOrder, CalibrationOrderKind, CalibrationPolicy,
    CalibrationProfile, CalibrationProfileId, CalibrationProfileResult, CalibrationScenario,
    CalibrationStatus, FidelityTier, ObservationKind, QueueModel,
};
use simulator::{EventClassification, ExecutionEvent, FillFixture, Simulator};
use std::collections::BTreeMap;

const IMPACT_SCALE_SQ: u128 = 1_000_000_000_000_000_000; // 1e18
const IMPACT_RATIO_SCALE: u128 = 1_000_000_000; // 1e9
const CENTI_BPS_DENOM: i128 = 1_000_000;

/// Deterministic SplitMix64 generator local to the test file (never shares
/// production PRNG code).
struct TestRng {
    state: u64,
}

impl TestRng {
    const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn next_in(&mut self, lo: u64, hi_inclusive: u64) -> u64 {
        debug_assert!(lo <= hi_inclusive);
        lo + self.next_u64() % (hi_inclusive - lo + 1)
    }
}

/// Independent integer floor square root via binary search on monotone
/// `mid <= n / mid` comparisons (no multiplication overflow, no bit-shift
/// loop copied from production).
fn oracle_isqrt(n: u128) -> u128 {
    let mut lo = 0u128;
    let mut hi = 1u128 << 64;
    while lo + 1 < hi {
        let mid = lo + (hi - lo) / 2;
        if mid <= n / mid {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OracleImpactError {
    InvalidQty(i64),
    InvalidAdv(i64),
    Overflow,
}

fn map_impact_error(err: CalibrationError) -> OracleImpactError {
    match err {
        CalibrationError::InvalidQty(v) => OracleImpactError::InvalidQty(v),
        CalibrationError::InvalidAdv(v) => OracleImpactError::InvalidAdv(v),
        CalibrationError::Overflow(_) => OracleImpactError::Overflow,
        other => panic!("unexpected square_root_impact error variant: {other:?}"),
    }
}

/// Independent implementation of the documented integer algorithm:
/// `centi_bps = Y * sigma * 100 * sqrt(qty / adv)` with `Y` scaled by 10,
/// computed at the documented `1e9` fixed-point sqrt scale and rounded half-up.
fn oracle_impact(
    impact_y_tenths: u32,
    sigma_daily_bps: u32,
    order_qty: i64,
    adv_qty: i64,
) -> Result<u64, OracleImpactError> {
    if order_qty <= 0 {
        return Err(OracleImpactError::InvalidQty(order_qty));
    }
    if adv_qty <= 0 {
        return Err(OracleImpactError::InvalidAdv(adv_qty));
    }
    let ratio_scaled_sq = (order_qty as u128)
        .checked_mul(IMPACT_SCALE_SQ)
        .ok_or(OracleImpactError::Overflow)?
        / (adv_qty as u128);
    let sqrt_ratio = oracle_isqrt(ratio_scaled_sq);
    let numerator = (impact_y_tenths as u128)
        .checked_mul(sigma_daily_bps as u128)
        .and_then(|v| v.checked_mul(100))
        .and_then(|v| v.checked_mul(sqrt_ratio))
        .ok_or(OracleImpactError::Overflow)?;
    let denom = 10u128 * IMPACT_RATIO_SCALE;
    let rounded = numerator
        .checked_add(denom / 2)
        .ok_or(OracleImpactError::Overflow)?
        / denom;
    u64::try_from(rounded).map_err(|_| OracleImpactError::Overflow)
}

/// Exact-rational half-up oracle for bounded inputs:
/// `k = floor(C * sqrt(q/ad) + 1/2)` where `C = Y * sigma * 10`, evaluated
/// without floating point via `D = 4*C^2*q`, `m = floor(sqrt(D/ad))`,
/// `k = (m + 1) / 2`. Requires bounded inputs so `D` fits in `u128` without
/// overflow (callers keep `Y <= 100`, `sigma <= 20_000`, `qty <= 1e12`).
fn exact_impact_centi_bps(
    impact_y_tenths: u32,
    sigma_daily_bps: u32,
    order_qty: i64,
    adv_qty: i64,
) -> u128 {
    let c = (impact_y_tenths as u128) * (sigma_daily_bps as u128) * 10;
    let d = 4u128 * c * c * (order_qty as u128);
    let m = oracle_isqrt(d / (adv_qty as u128));
    (m + 1) / 2
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AdverseOutcome {
    Price(i64),
    InvalidPrice(i64),
    Overflow,
}

fn oracle_adverse(reference_price: i64, side: Side, centi_bps: u64) -> AdverseOutcome {
    if reference_price <= 0 {
        return AdverseOutcome::InvalidPrice(reference_price);
    }
    let num = (reference_price as i128) * (centi_bps as i128);
    let delta = (num + CENTI_BPS_DENOM / 2) / CENTI_BPS_DENOM;
    let adjusted = match side {
        Side::Buy => reference_price as i128 + delta,
        Side::Sell => reference_price as i128 - delta,
    };
    if adjusted <= 0 {
        return match i64::try_from(adjusted) {
            Ok(v) => AdverseOutcome::InvalidPrice(v),
            Err(_) => AdverseOutcome::Overflow,
        };
    }
    match i64::try_from(adjusted) {
        Ok(v) => AdverseOutcome::Price(v),
        Err(_) => AdverseOutcome::Overflow,
    }
}

fn production_adverse(reference_price: i64, side: Side, centi_bps: u64) -> AdverseOutcome {
    match apply_adverse_centi_bps(Price(reference_price), side, centi_bps) {
        Ok(price) => AdverseOutcome::Price(price.0),
        Err(CalibrationError::InvalidPrice(v)) => AdverseOutcome::InvalidPrice(v),
        Err(CalibrationError::Overflow(_)) => AdverseOutcome::Overflow,
        Err(other) => panic!("unexpected apply_adverse_centi_bps error variant: {other:?}"),
    }
}

fn l2_scenario() -> CalibrationScenario {
    let mut initial_positions = BTreeMap::new();
    initial_positions.insert("INFY".to_string(), Qty(0));
    CalibrationScenario {
        scenario_id: "qh05a-l2-adversarial-vector".to_string(),
        available_fidelity: FidelityTier::L2,
        claimed_fidelity: FidelityTier::L2,
        fee_policy: FeePolicyVersion::NseCashIntradayEstimate2026V1,
        sigma_daily_bps: 150,
        adv_qty: Qty(1_000_000),
        initial_cash: Money(50_000_000),
        initial_positions,
        decision_cutoff_ts_ns: None,
        trading_mode: TradingMode::OfflineResearch,
        orders: vec![CalibrationOrder {
            order_id: 1,
            submit_ts_ns: 0,
            symbol: "INFY".to_string(),
            side: Side::Buy,
            qty: Qty(100),
            kind: CalibrationOrderKind::PassiveLimit {
                limit_price: Price(100_000),
                initial_queue_ahead: Qty(500),
            },
        }],
        events: vec![
            CalibrationEvent::L2CancelAtLevel {
                timestamp_ns: 1_000_000_000,
                symbol: "INFY".to_string(),
                side: Side::Buy,
                price: Price(100_000),
                cancel_qty: Qty(200),
            },
            CalibrationEvent::L2AggressorTrade {
                timestamp_ns: 2_000_000_000,
                symbol: "INFY".to_string(),
                aggressor_side: Side::Sell,
                price: Price(100_000),
                qty: Qty(400),
            },
        ],
    }
}

fn multi_symbol_scenario() -> CalibrationScenario {
    let mut initial_positions = BTreeMap::new();
    initial_positions.insert("INFY".to_string(), Qty(100));
    initial_positions.insert("RELIANCE".to_string(), Qty(50));
    CalibrationScenario {
        scenario_id: "qh05a-multi-symbol-conservation".to_string(),
        available_fidelity: FidelityTier::L2,
        claimed_fidelity: FidelityTier::L2,
        fee_policy: FeePolicyVersion::NseCashIntradayEstimate2026V1,
        sigma_daily_bps: 150,
        adv_qty: Qty(1_000_000),
        initial_cash: Money(200_000_000),
        initial_positions,
        decision_cutoff_ts_ns: None,
        trading_mode: TradingMode::HistoricalReplay,
        orders: vec![
            CalibrationOrder {
                order_id: 1,
                submit_ts_ns: 0,
                symbol: "INFY".to_string(),
                side: Side::Buy,
                qty: Qty(100),
                kind: CalibrationOrderKind::PassiveLimit {
                    limit_price: Price(100_000),
                    initial_queue_ahead: Qty(500),
                },
            },
            CalibrationOrder {
                order_id: 2,
                submit_ts_ns: 0,
                symbol: "TCS".to_string(),
                side: Side::Buy,
                qty: Qty(30),
                kind: CalibrationOrderKind::AggressiveMarket,
            },
            CalibrationOrder {
                order_id: 3,
                submit_ts_ns: 0,
                symbol: "INFY".to_string(),
                side: Side::Sell,
                qty: Qty(20),
                kind: CalibrationOrderKind::AggressiveMarket,
            },
            CalibrationOrder {
                order_id: 4,
                submit_ts_ns: 0,
                symbol: "RELIANCE".to_string(),
                side: Side::Sell,
                qty: Qty(40),
                kind: CalibrationOrderKind::PassiveLimit {
                    limit_price: Price(250_000),
                    initial_queue_ahead: Qty(100),
                },
            },
        ],
        events: vec![
            CalibrationEvent::L2CancelAtLevel {
                timestamp_ns: 1_000_000_000,
                symbol: "INFY".to_string(),
                side: Side::Buy,
                price: Price(100_000),
                cancel_qty: Qty(200),
            },
            CalibrationEvent::L2AggressorTrade {
                timestamp_ns: 2_000_000_000,
                symbol: "INFY".to_string(),
                aggressor_side: Side::Sell,
                price: Price(100_000),
                qty: Qty(400),
            },
            CalibrationEvent::L1Quote {
                timestamp_ns: 3_000_000_000,
                symbol: "TCS".to_string(),
                bid_price: Price(199_000),
                bid_qty: Qty(500),
                ask_price: Price(200_000),
                ask_qty: Qty(25),
            },
            CalibrationEvent::L1Quote {
                timestamp_ns: 4_000_000_000,
                symbol: "TCS".to_string(),
                bid_price: Price(199_000),
                bid_qty: Qty(500),
                ask_price: Price(200_500),
                ask_qty: Qty(100),
            },
            CalibrationEvent::L1Quote {
                timestamp_ns: 5_000_000_000,
                symbol: "INFY".to_string(),
                bid_price: Price(99_000),
                bid_qty: Qty(15),
                ask_price: Price(100_000),
                ask_qty: Qty(100),
            },
            CalibrationEvent::L1Quote {
                timestamp_ns: 6_000_000_000,
                symbol: "INFY".to_string(),
                bid_price: Price(98_500),
                bid_qty: Qty(100),
                ask_price: Price(99_500),
                ask_qty: Qty(100),
            },
            CalibrationEvent::L2AggressorTrade {
                timestamp_ns: 7_000_000_000,
                symbol: "RELIANCE".to_string(),
                aggressor_side: Side::Buy,
                price: Price(250_000),
                qty: Qty(130),
            },
        ],
    }
}

fn fill_fixture(
    order_id: u64,
    symbol: &str,
    side: Side,
    price: i64,
    qty: i64,
    fill_ratio: f64,
) -> FillFixture {
    FillFixture {
        order_id,
        symbol: symbol.to_string(),
        side,
        price: Price(price),
        qty: Qty(qty),
        fill_ratio,
        should_fill: true,
        should_reject: false,
    }
}

#[test]
fn square_root_impact_oracle_sweep_matches_documented_formula_and_monotonicity() {
    let mut rng = TestRng::new(0x51A7_2027_05A0_0001);
    for case in 0..20_000u32 {
        let y = rng.next_in(0, 100) as u32;
        let sigma = rng.next_in(0, 20_000) as u32;
        let qty = rng.next_in(1, 1_000_000_000_000) as i64;
        let adv = rng.next_in(1, 1_000_000_000_000) as i64;

        let production =
            square_root_impact_centi_bps(y, sigma, Qty(qty), Qty(adv)).map_err(map_impact_error);
        let oracle = oracle_impact(y, sigma, qty, adv);
        assert_eq!(
            production, oracle,
            "impact oracle mismatch case={case} y={y} sigma={sigma} qty={qty} adv={adv}"
        );

        let prod = production.expect("bounded sweep tuple must not overflow");
        let exact = exact_impact_centi_bps(y, sigma, qty, adv);
        let delta = (prod as i128 - exact as i128).abs();
        assert!(
            delta <= 1,
            "fixed-point impact drifted >1 centi-bps from exact rational half-up: case={case} \
             y={y} sigma={sigma} qty={qty} adv={adv} prod={prod} exact={exact}"
        );
    }

    // Structured sweep covering zero factors, qty == adv, exact squares and
    // fractional ratios.
    for y in [0u32, 1, 5, 8, 15, 100] {
        for sigma in [0u32, 1, 3, 150, 250, 1_000, 20_000] {
            for (qty, adv) in [
                (1i64, 1i64),
                (5, 10),
                (250, 1_000),
                (1_000, 1_000_000),
                (1_000_000, 1_000_000),
                (9, 16),
            ] {
                let production = square_root_impact_centi_bps(y, sigma, Qty(qty), Qty(adv))
                    .map_err(map_impact_error);
                let oracle = oracle_impact(y, sigma, qty, adv);
                assert_eq!(
                    production, oracle,
                    "structured impact mismatch y={y} sigma={sigma} qty={qty} adv={adv}"
                );
                let prod = production.expect("structured tuple must not overflow");
                let exact = exact_impact_centi_bps(y, sigma, qty, adv);
                assert!(
                    (prod as i128 - exact as i128).abs() <= 1,
                    "structured exact drift y={y} sigma={sigma} qty={qty} adv={adv}"
                );
            }
        }
    }

    // Monotonic non-decreasing in qty.
    let mut prev_qty = 0u64;
    for qty in [1i64, 2, 10, 100, 1_000, 10_000, 100_000, 500_000, 1_000_000] {
        let cur = square_root_impact_centi_bps(8, 250, Qty(qty), Qty(1_000_000)).unwrap();
        assert!(
            cur >= prev_qty,
            "impact must be monotonic in qty: qty={qty} cur={cur} prev={prev_qty}"
        );
        prev_qty = cur;
    }
    assert!(prev_qty > 0);

    // Monotonic non-decreasing in sigma.
    let mut prev_sigma = 0u64;
    for sigma in [0u32, 1, 10, 100, 150, 250, 500, 1_000, 5_000, 10_000] {
        let cur = square_root_impact_centi_bps(8, sigma, Qty(10_000), Qty(1_000_000)).unwrap();
        assert!(
            cur >= prev_sigma,
            "impact must be monotonic in sigma: sigma={sigma} cur={cur} prev={prev_sigma}"
        );
        prev_sigma = cur;
    }
    assert!(prev_sigma > 0);

    // Monotonic non-decreasing in Y.
    let mut prev_y = 0u64;
    for y in [0u32, 1, 5, 8, 15, 50, 100] {
        let cur = square_root_impact_centi_bps(y, 250, Qty(10_000), Qty(1_000_000)).unwrap();
        assert!(
            cur >= prev_y,
            "impact must be monotonic in Y: y={y} cur={cur} prev={prev_y}"
        );
        prev_y = cur;
    }
    assert!(prev_y > 0);
}

#[test]
fn square_root_impact_boundary_ties_and_fail_closed_errors() {
    // Half-up tie: Y=5 (0.5), sigma=1, sqrt(1/16)=1/4 -> 50 * 0.25 = 12.5 -> 13.
    assert_eq!(square_root_impact_centi_bps(5, 1, Qty(1), Qty(16)), Ok(13));
    // sqrt(9/16)=3/4 -> 37.5 -> 38.
    assert_eq!(square_root_impact_centi_bps(5, 1, Qty(9), Qty(16)), Ok(38));
    // Exact integer results: 1/25 -> 0.2 -> 10, 4/25 -> 0.4 -> 20.
    assert_eq!(square_root_impact_centi_bps(5, 1, Qty(1), Qty(25)), Ok(10));
    assert_eq!(square_root_impact_centi_bps(5, 1, Qty(4), Qty(25)), Ok(20));
    // Just below / above a half boundary.
    assert_eq!(square_root_impact_centi_bps(5, 1, Qty(1), Qty(17)), Ok(12));
    assert_eq!(square_root_impact_centi_bps(5, 1, Qty(1), Qty(15)), Ok(13));
    // qty == adv -> sqrt=1 -> Y_tenths * sigma * 10 centi-bps exactly.
    assert_eq!(
        square_root_impact_centi_bps(5, 150, Qty(1_000_000), Qty(1_000_000)),
        Ok(7_500)
    );
    assert_eq!(
        square_root_impact_centi_bps(1_000, 1_000, Qty(7), Qty(7)),
        Ok(10_000_000)
    );
    // Zero impact constants are valid and return zero.
    assert_eq!(
        square_root_impact_centi_bps(0, 150, Qty(1_000), Qty(1_000_000)),
        Ok(0)
    );
    assert_eq!(
        square_root_impact_centi_bps(5, 0, Qty(1_000), Qty(1_000_000)),
        Ok(0)
    );

    // Non-positive qty / adv fail closed with exact input echo.
    assert_eq!(
        square_root_impact_centi_bps(5, 150, Qty(0), Qty(1_000_000)),
        Err(CalibrationError::InvalidQty(0))
    );
    assert_eq!(
        square_root_impact_centi_bps(5, 150, Qty(-5), Qty(1_000_000)),
        Err(CalibrationError::InvalidQty(-5))
    );
    assert_eq!(
        square_root_impact_centi_bps(5, 150, Qty(1), Qty(0)),
        Err(CalibrationError::InvalidAdv(0))
    );
    assert_eq!(
        square_root_impact_centi_bps(5, 150, Qty(1), Qty(-7)),
        Err(CalibrationError::InvalidAdv(-7))
    );
    // qty is validated before adv.
    assert_eq!(
        square_root_impact_centi_bps(5, 150, Qty(0), Qty(0)),
        Err(CalibrationError::InvalidQty(0))
    );

    // Huge Y*sigma*sqrt numerator overflows the u128 numerator multiply.
    assert!(matches!(
        square_root_impact_centi_bps(u32::MAX, u32::MAX, Qty(i64::MAX), Qty(1)),
        Err(CalibrationError::Overflow(_))
    ));
    // Numerator fits u128 but rounded centi-bps exceeds u64::MAX.
    assert!(matches!(
        square_root_impact_centi_bps(u32::MAX, u32::MAX, Qty(1), Qty(1)),
        Err(CalibrationError::Overflow(_))
    ));
}

#[test]
fn apply_adverse_oracle_sweep_and_bps_centi_equivalence() {
    let fixed_prices = [
        0i64,
        -5,
        -1,
        1,
        2,
        3,
        100,
        99_999,
        100_000,
        2_000_000,
        i64::MAX,
    ];
    let fixed_centi = [
        0u64,
        1,
        499,
        500,
        999,
        1_000,
        10_000,
        250_000,
        500_000,
        994_999,
        995_000,
        999_999,
        1_000_000,
        2_000_000,
        10_000_000,
        u64::MAX,
    ];
    for &price in &fixed_prices {
        for &centi in &fixed_centi {
            for side in [Side::Buy, Side::Sell] {
                let production = production_adverse(price, side, centi);
                let oracle = oracle_adverse(price, side, centi);
                assert_eq!(
                    production, oracle,
                    "adverse oracle mismatch price={price} side={side:?} centi={centi}"
                );
                if let AdverseOutcome::Price(adjusted) = production {
                    match side {
                        Side::Buy => assert!(adjusted >= price),
                        Side::Sell => assert!(adjusted <= price),
                    }
                }
            }
        }
    }

    let mut rng = TestRng::new(0x05A0_AD5E_2027_0001);
    for case in 0..5_000u32 {
        let price = match rng.next_u64() % 10 {
            0 => 0,
            1 => -((rng.next_u64() % 1_000_000) as i64),
            _ => (rng.next_u64() >> 1) as i64,
        };
        let centi = match rng.next_u64() % 4 {
            0 => rng.next_u64() % 2_000_000,
            1 => rng.next_u64() % 1_000_000_000,
            _ => rng.next_u64(),
        };
        for side in [Side::Buy, Side::Sell] {
            let production = production_adverse(price, side, centi);
            let oracle = oracle_adverse(price, side, centi);
            assert_eq!(
                production, oracle,
                "adverse sweep mismatch case={case} price={price} side={side:?} centi={centi}"
            );
        }
        if price > 0 {
            if let (AdverseOutcome::Price(buy), AdverseOutcome::Price(sell)) = (
                production_adverse(price, Side::Buy, centi),
                production_adverse(price, Side::Sell, centi),
            ) {
                assert_eq!(
                    buy - price,
                    price - sell,
                    "buy/sell adverse delta must be symmetric case={case} price={price} centi={centi}"
                );
            }
        }
    }

    // apply_adverse_bps must be exactly apply_adverse_centi_bps(bps * 100).
    for &price in &[Price(1), Price(100), Price(100_000), Price(i64::MAX)] {
        for &bps in &[0u32, 1, 5, 10, 25, 50, 150, 250, 10_000, u32::MAX] {
            for side in [Side::Buy, Side::Sell] {
                assert_eq!(
                    apply_adverse_bps(price, side, bps),
                    apply_adverse_centi_bps(price, side, u64::from(bps) * 100),
                    "bps/centi mismatch price={} bps={bps} side={side:?}",
                    price.0
                );
            }
        }
    }
}

#[test]
fn apply_adverse_boundaries_ties_underflow_invalid_price_and_overflow() {
    // Exact half-up tie: 1 * 500_000 / 1e6 = 0.5 paise -> 1 paise.
    assert_eq!(
        apply_adverse_centi_bps(Price(1), Side::Buy, 500_000),
        Ok(Price(2))
    );
    // Sell 1 - 1 = 0 paise -> underflow error (never a zero/negative price).
    assert_eq!(
        apply_adverse_centi_bps(Price(1), Side::Sell, 500_000),
        Err(CalibrationError::InvalidPrice(0))
    );

    // Just below / above the rounding tie: 3 * 166_666 / 1e6 = 0.499998.
    assert_eq!(
        apply_adverse_centi_bps(Price(3), Side::Buy, 166_666),
        Ok(Price(3))
    );
    assert_eq!(
        apply_adverse_centi_bps(Price(3), Side::Buy, 166_667),
        Ok(Price(4))
    );
    assert_eq!(
        apply_adverse_centi_bps(Price(3), Side::Sell, 166_667),
        Ok(Price(2))
    );

    // 2000 * 250 / 1e6 = 0.5 paise -> 1 paise.
    assert_eq!(
        apply_adverse_centi_bps(Price(2_000), Side::Buy, 250),
        Ok(Price(2_001))
    );
    assert_eq!(
        apply_adverse_centi_bps(Price(2_000), Side::Sell, 250),
        Ok(Price(1_999))
    );

    // `apply_adverse_bps` takes whole basis points (1 bps = 100 centi-bps):
    // 10 * 500 / 10_000 = 0.5 paise -> 1 paise half-up.
    assert_eq!(apply_adverse_bps(Price(10), Side::Buy, 500), Ok(Price(11)));
    assert_eq!(apply_adverse_bps(Price(10), Side::Sell, 500), Ok(Price(9)));
    // 1_000 * 500 / 10_000 = 50 paise.
    assert_eq!(
        apply_adverse_bps(Price(1_000), Side::Buy, 500),
        Ok(Price(1_050))
    );
    assert_eq!(
        apply_adverse_bps(Price(1_000), Side::Sell, 500),
        Ok(Price(950))
    );

    // Sell underflow threshold at price=100 paise: delta 99 -> 1 paise valid,
    // delta 100 -> 0 paise is rejected.
    assert_eq!(
        apply_adverse_centi_bps(Price(100), Side::Sell, 994_999),
        Ok(Price(1))
    );
    assert_eq!(
        apply_adverse_centi_bps(Price(100), Side::Sell, 995_000),
        Err(CalibrationError::InvalidPrice(0))
    );
    assert_eq!(
        apply_adverse_centi_bps(Price(100), Side::Sell, 999_999),
        Err(CalibrationError::InvalidPrice(0))
    );
    // Overshoot below zero keeps the exact negative InvalidPrice payload.
    assert_eq!(
        apply_adverse_centi_bps(Price(1), Side::Sell, 2_000_000),
        Err(CalibrationError::InvalidPrice(-1))
    );

    // Invalid reference prices are rejected before any side arithmetic.
    for side in [Side::Buy, Side::Sell] {
        assert_eq!(
            apply_adverse_centi_bps(Price(0), side, 10_000),
            Err(CalibrationError::InvalidPrice(0))
        );
        assert_eq!(
            apply_adverse_centi_bps(Price(-5), side, 10_000),
            Err(CalibrationError::InvalidPrice(-5))
        );
        assert_eq!(
            apply_adverse_bps(Price(-5), side, 100),
            Err(CalibrationError::InvalidPrice(-5))
        );
    }

    // Extreme centi-bps/price overflow beyond i64 fails closed without panic.
    assert!(matches!(
        apply_adverse_centi_bps(Price(i64::MAX), Side::Buy, u64::MAX),
        Err(CalibrationError::Overflow(_))
    ));
    assert!(matches!(
        apply_adverse_centi_bps(Price(i64::MAX), Side::Sell, u64::MAX),
        Err(CalibrationError::Overflow(_))
    ));
    assert!(matches!(
        apply_adverse_centi_bps(Price(i64::MAX), Side::Buy, 1_000_000),
        Err(CalibrationError::Overflow(_))
    ));
    // Exact full-price delta on a Sell lands on 0 paise -> InvalidPrice(0).
    assert_eq!(
        apply_adverse_centi_bps(Price(i64::MAX), Side::Sell, 1_000_000),
        Err(CalibrationError::InvalidPrice(0))
    );
}

#[test]
fn calibration_policy_causal_admission_boundaries() {
    let zero_cutoff = CalibrationPolicy {
        admitted_at_ns: 0,
        adv_qty: Qty(1_000_000),
        sigma_daily_bps: 150,
        queue_model: QueueModel::ProbQueueLinear,
    };
    assert!(zero_cutoff.is_causally_admitted(0));
    assert!(!zero_cutoff.is_causally_admitted(1));
    assert!(!zero_cutoff.is_causally_admitted(u64::MAX));

    let max_cutoff = CalibrationPolicy {
        admitted_at_ns: u64::MAX,
        adv_qty: Qty(1_000_000),
        sigma_daily_bps: 150,
        queue_model: QueueModel::RiskAdverse,
    };
    assert!(max_cutoff.is_causally_admitted(u64::MAX));
    assert!(max_cutoff.is_causally_admitted(u64::MAX - 1));
    assert!(max_cutoff.is_causally_admitted(0));

    let cut = 1_700_000_000_000_000_000u64;
    let policy = CalibrationPolicy {
        admitted_at_ns: cut,
        adv_qty: Qty(1_000_000),
        sigma_daily_bps: 150,
        queue_model: QueueModel::NoneAggressiveOnly,
    };
    assert!(policy.is_causally_admitted(cut));
    assert!(policy.is_causally_admitted(cut - 1));
    assert!(policy.is_causally_admitted(0));
    assert!(!policy.is_causally_admitted(cut + 1));
    assert!(!policy.is_causally_admitted(u64::MAX));
    assert_eq!(policy.clone(), policy);

    // Seeded randomized oracle: exact `<=` cutoff semantics, no panics.
    let mut rng = TestRng::new(0xCA05_A00D_2027_0001);
    for _ in 0..5_000 {
        let cutoff = rng.next_u64();
        let admitted_at = rng.next_u64();
        let candidate = CalibrationPolicy {
            admitted_at_ns: cutoff,
            adv_qty: Qty(1),
            sigma_daily_bps: 0,
            queue_model: QueueModel::NoneAggressiveOnly,
        };
        assert_eq!(
            candidate.is_causally_admitted(admitted_at),
            admitted_at <= cutoff
        );
    }
}

#[test]
fn calibration_engine_forbids_live_and_non_paper_modes_fail_closed() {
    let scenario = l2_scenario();
    let profile = CalibrationProfile::baseline();
    let modes = [
        TradingMode::OfflineResearch,
        TradingMode::HistoricalReplay,
        TradingMode::LivePaper,
        TradingMode::ShadowExecution,
        TradingMode::LiveExecutionLocked,
        TradingMode::Halted,
    ];

    // Structural paper-only proof: no TradingMode can ever request live
    // submission, so `LiveExecutionForbidden` cannot be reached from `run`.
    for mode in modes {
        assert!(
            !mode.allows_live_order_submission(),
            "mode {mode:?} must never allow live order submission"
        );
        let mut candidate = scenario.clone();
        candidate.trading_mode = mode;
        match CalibrationEngine::run(&profile, &candidate, 1) {
            Ok(result) => {
                assert!(mode.allows_paper_simulation());
                assert_eq!(result.classification, EventClassification::SIMULATION_ONLY);
                assert_eq!(result.proof().classification(), "SIMULATION_ONLY");
                assert_eq!(result.total_filled_qty, Qty(66));
            }
            Err(err) => {
                assert!(!mode.allows_paper_simulation());
                assert_eq!(err, CalibrationError::SimulationForbidden(mode));
            }
        }
    }

    for mode in [TradingMode::Halted, TradingMode::LiveExecutionLocked] {
        let mut candidate = scenario.clone();
        candidate.trading_mode = mode;
        assert_eq!(
            CalibrationEngine::run(&profile, &candidate, 1),
            Err(CalibrationError::SimulationForbidden(mode))
        );
    }
}

#[test]
fn calibration_engine_input_validation_and_fidelity_fail_closed() {
    let profile = CalibrationProfile::baseline();
    let valid = l2_scenario();
    let baseline = CalibrationEngine::run(&profile, &valid, 7).expect("valid baseline run");
    assert_eq!(baseline.total_filled_qty, Qty(66));

    // Empty scenario is a strict no-op with no phantom fills or fees.
    let mut empty = valid.clone();
    empty.orders.clear();
    empty.events.clear();
    empty.initial_cash = Money(123_456);
    let empty_result = CalibrationEngine::run(&profile, &empty, 1).expect("empty scenario run");
    assert!(empty_result.fills.is_empty());
    assert_eq!(empty_result.ending_cash, Money(123_456));
    assert_eq!(empty_result.ending_positions, empty.initial_positions);
    assert_eq!(empty_result.total_filled_qty, Qty(0));
    assert_eq!(empty_result.total_fees, Money::ZERO);
    assert_eq!(empty_result.total_impact_centi_bps, 0);
    assert_eq!(empty_result.spread_fallback_count, 0);
    assert!(empty_result.remaining_by_order.is_empty());

    // Direct profile/fidelity validation contract.
    assert_eq!(
        CalibrationProfile::baseline()
            .validate_against_fidelity(FidelityTier::L2, FidelityTier::L2),
        Ok(())
    );
    assert_eq!(
        CalibrationProfile::conservative()
            .validate_against_fidelity(FidelityTier::L2, FidelityTier::L2),
        Ok(())
    );
    assert_eq!(
        CalibrationProfile::baseline()
            .validate_against_fidelity(FidelityTier::L1, FidelityTier::L1),
        Err(CalibrationError::PassiveQueueRequiresL2 {
            queue_model: QueueModel::ProbQueueLinear,
            available: FidelityTier::L1,
        })
    );
    assert_eq!(
        CalibrationProfile::conservative()
            .validate_against_fidelity(FidelityTier::L1, FidelityTier::L1),
        Err(CalibrationError::PassiveQueueRequiresL2 {
            queue_model: QueueModel::RiskAdverse,
            available: FidelityTier::L1,
        })
    );
    assert_eq!(
        CalibrationProfile::stressed()
            .validate_against_fidelity(FidelityTier::L3, FidelityTier::L2),
        Err(CalibrationError::InsufficientFidelity {
            claimed: FidelityTier::L3,
            available: FidelityTier::L2,
        })
    );
    let mut agg_only = CalibrationProfile::baseline();
    agg_only.queue_model = QueueModel::NoneAggressiveOnly;
    assert_eq!(
        agg_only.validate_against_fidelity(FidelityTier::Ohlcv, FidelityTier::Ohlcv),
        Ok(())
    );

    // Fidelity validation through run.
    let mut s = valid.clone();
    s.claimed_fidelity = FidelityTier::L3;
    assert_eq!(
        CalibrationEngine::run(&profile, &s, 1),
        Err(CalibrationError::InsufficientFidelity {
            claimed: FidelityTier::L3,
            available: FidelityTier::L2,
        })
    );
    let mut s = valid.clone();
    s.available_fidelity = FidelityTier::Ohlcv;
    s.claimed_fidelity = FidelityTier::Ohlcv;
    assert_eq!(
        CalibrationEngine::run(&profile, &s, 1),
        Err(CalibrationError::PassiveQueueRequiresL2 {
            queue_model: QueueModel::ProbQueueLinear,
            available: FidelityTier::Ohlcv,
        })
    );

    // Scenario-level scalar validation.
    let mut s = valid.clone();
    s.adv_qty = Qty(0);
    assert_eq!(
        CalibrationEngine::run(&profile, &s, 1),
        Err(CalibrationError::InvalidAdv(0))
    );
    let mut s = valid.clone();
    s.adv_qty = Qty(-10);
    assert_eq!(
        CalibrationEngine::run(&profile, &s, 1),
        Err(CalibrationError::InvalidAdv(-10))
    );
    let mut s = valid.clone();
    s.initial_cash = Money(-1);
    assert_eq!(
        CalibrationEngine::run(&profile, &s, 1),
        Err(CalibrationError::InvalidCash(-1))
    );
    let mut s = valid.clone();
    s.initial_positions.insert("INFY".to_string(), Qty(-5));
    assert_eq!(
        CalibrationEngine::run(&profile, &s, 1),
        Err(CalibrationError::InvalidQty(-5))
    );

    // Timestamp regression and causal cutoff boundaries.
    let mut s = valid.clone();
    s.events.swap(0, 1);
    assert_eq!(
        CalibrationEngine::run(&profile, &s, 1),
        Err(CalibrationError::TimestampRegression {
            previous_ns: 2_000_000_000,
            current_ns: 1_000_000_000,
        })
    );
    // Equal timestamps are allowed (non-decreasing stream).
    let mut s = valid.clone();
    if let CalibrationEvent::L2AggressorTrade { timestamp_ns, .. } = &mut s.events[1] {
        *timestamp_ns = 1_000_000_000;
    }
    let equal_ts = CalibrationEngine::run(&profile, &s, 1).expect("equal timestamps allowed");
    assert_eq!(equal_ts.fills[0].timestamp_ns, 1_000_000_000);

    // Event at cutoff is admitted; cutoff - 1 rejects with exact payload.
    let mut s = valid.clone();
    s.decision_cutoff_ts_ns = Some(2_000_000_000);
    assert!(CalibrationEngine::run(&profile, &s, 1).is_ok());
    s.decision_cutoff_ts_ns = Some(1_999_999_999);
    assert_eq!(
        CalibrationEngine::run(&profile, &s, 1),
        Err(CalibrationError::LookAheadViolation {
            event_ts_ns: 2_000_000_000,
            cutoff_ts_ns: 1_999_999_999,
        })
    );
    // Order submit timestamp beyond cutoff is a look-ahead violation too.
    let mut s = valid.clone();
    s.decision_cutoff_ts_ns = Some(2_000_000_000);
    s.orders[0].submit_ts_ns = 2_000_000_001;
    assert_eq!(
        CalibrationEngine::run(&profile, &s, 1),
        Err(CalibrationError::LookAheadViolation {
            event_ts_ns: 2_000_000_001,
            cutoff_ts_ns: 2_000_000_000,
        })
    );

    // Empty symbol on events and orders fails closed.
    let run_single_event = |event: CalibrationEvent| {
        let mut candidate = valid.clone();
        candidate.events = vec![event];
        CalibrationEngine::run(&profile, &candidate, 1)
    };
    assert_eq!(
        run_single_event(CalibrationEvent::L2CancelAtLevel {
            timestamp_ns: 1_000_000_000,
            symbol: String::new(),
            side: Side::Buy,
            price: Price(100_000),
            cancel_qty: Qty(1),
        }),
        Err(CalibrationError::EmptySymbol)
    );
    let mut s = valid.clone();
    s.orders[0].symbol = String::new();
    assert_eq!(
        CalibrationEngine::run(&profile, &s, 1),
        Err(CalibrationError::EmptySymbol)
    );

    // Event field validation (non-positive prices, negative quantities, crossed book).
    assert_eq!(
        run_single_event(CalibrationEvent::L2CancelAtLevel {
            timestamp_ns: 1_000_000_000,
            symbol: "INFY".to_string(),
            side: Side::Buy,
            price: Price(0),
            cancel_qty: Qty(1),
        }),
        Err(CalibrationError::InvalidPrice(0))
    );
    assert_eq!(
        run_single_event(CalibrationEvent::L2CancelAtLevel {
            timestamp_ns: 1_000_000_000,
            symbol: "INFY".to_string(),
            side: Side::Buy,
            price: Price(100_000),
            cancel_qty: Qty(-2),
        }),
        Err(CalibrationError::InvalidQty(-2))
    );
    assert_eq!(
        run_single_event(CalibrationEvent::L2AggressorTrade {
            timestamp_ns: 1_000_000_000,
            symbol: "INFY".to_string(),
            aggressor_side: Side::Sell,
            price: Price(0),
            qty: Qty(1),
        }),
        Err(CalibrationError::InvalidPrice(0))
    );
    assert_eq!(
        run_single_event(CalibrationEvent::L2AggressorTrade {
            timestamp_ns: 1_000_000_000,
            symbol: "INFY".to_string(),
            aggressor_side: Side::Sell,
            price: Price(100_000),
            qty: Qty(-3),
        }),
        Err(CalibrationError::InvalidQty(-3))
    );
    assert_eq!(
        run_single_event(CalibrationEvent::L1Quote {
            timestamp_ns: 1_000_000_000,
            symbol: "INFY".to_string(),
            bid_price: Price(0),
            bid_qty: Qty(1),
            ask_price: Price(100_000),
            ask_qty: Qty(1),
        }),
        Err(CalibrationError::InvalidPrice(0))
    );
    assert_eq!(
        run_single_event(CalibrationEvent::L1Quote {
            timestamp_ns: 1_000_000_000,
            symbol: "INFY".to_string(),
            bid_price: Price(99_000),
            bid_qty: Qty(1),
            ask_price: Price(100_000),
            ask_qty: Qty(-1),
        }),
        Err(CalibrationError::InvalidQty(-1))
    );
    assert_eq!(
        run_single_event(CalibrationEvent::L1Quote {
            timestamp_ns: 1_000_000_000,
            symbol: "INFY".to_string(),
            bid_price: Price(100_100),
            bid_qty: Qty(1),
            ask_price: Price(100_000),
            ask_qty: Qty(1),
        }),
        Err(CalibrationError::CrossedQuote {
            symbol: "INFY".to_string(),
            bid_paise: 100_100,
            ask_paise: 100_000,
            timestamp_ns: 1_000_000_000,
        })
    );
    assert_eq!(
        run_single_event(CalibrationEvent::OvernightGap {
            timestamp_ns: 1_000_000_000,
            symbol: "INFY".to_string(),
            post_gap_price: Price(0),
            available_qty: Qty(1),
        }),
        Err(CalibrationError::InvalidPrice(0))
    );
    assert_eq!(
        run_single_event(CalibrationEvent::OvernightGap {
            timestamp_ns: 1_000_000_000,
            symbol: "INFY".to_string(),
            post_gap_price: Price(90_000),
            available_qty: Qty(-1),
        }),
        Err(CalibrationError::InvalidQty(-1))
    );

    // OHLCV event field validation under an OHLCV-compatible profile.
    let run_single_ohlcv_event = |event: CalibrationEvent| {
        let mut candidate = valid.clone();
        candidate.available_fidelity = FidelityTier::Ohlcv;
        candidate.claimed_fidelity = FidelityTier::Ohlcv;
        candidate.events = vec![event];
        CalibrationEngine::run(&agg_only, &candidate, 1)
    };
    assert_eq!(
        run_single_ohlcv_event(CalibrationEvent::OhlcvBar {
            timestamp_ns: 1_000_000_000,
            symbol: "INFY".to_string(),
            close_price: Price(0),
            available_qty: Qty(10),
        }),
        Err(CalibrationError::InvalidPrice(0))
    );
    assert_eq!(
        run_single_ohlcv_event(CalibrationEvent::OhlcvBar {
            timestamp_ns: 1_000_000_000,
            symbol: "INFY".to_string(),
            close_price: Price(10_000),
            available_qty: Qty(-1),
        }),
        Err(CalibrationError::InvalidQty(-1))
    );

    // Order validation.
    let mut s = valid.clone();
    s.orders.push(s.orders[0].clone());
    assert_eq!(
        CalibrationEngine::run(&profile, &s, 1),
        Err(CalibrationError::DuplicateOrderId(1))
    );
    let mut s = valid.clone();
    s.orders[0].qty = Qty(0);
    assert_eq!(
        CalibrationEngine::run(&profile, &s, 1),
        Err(CalibrationError::InvalidQty(0))
    );
    let mut s = valid.clone();
    s.orders[0].qty = Qty(-5);
    assert_eq!(
        CalibrationEngine::run(&profile, &s, 1),
        Err(CalibrationError::InvalidQty(-5))
    );
    let mut s = valid.clone();
    s.orders[0].kind = CalibrationOrderKind::PassiveLimit {
        limit_price: Price(0),
        initial_queue_ahead: Qty(10),
    };
    assert_eq!(
        CalibrationEngine::run(&profile, &s, 1),
        Err(CalibrationError::InvalidPrice(0))
    );
    let mut s = valid.clone();
    s.orders[0].kind = CalibrationOrderKind::PassiveLimit {
        limit_price: Price(100_000),
        initial_queue_ahead: Qty(-1),
    };
    assert_eq!(
        CalibrationEngine::run(&profile, &s, 1),
        Err(CalibrationError::InvalidQty(-1))
    );
    let mut s = valid.clone();
    s.orders[0].kind = CalibrationOrderKind::StopLoss {
        trigger_price: Price(0),
    };
    assert_eq!(
        CalibrationEngine::run(&profile, &s, 1),
        Err(CalibrationError::InvalidPrice(0))
    );

    // Triggered stop-loss sell with zero inventory fails closed.
    let mut s = valid.clone();
    s.orders[0].side = Side::Sell;
    s.orders[0].kind = CalibrationOrderKind::StopLoss {
        trigger_price: Price(95_000),
    };
    s.events = vec![CalibrationEvent::OvernightGap {
        timestamp_ns: 1_000_000_000,
        symbol: "INFY".to_string(),
        post_gap_price: Price(90_000),
        available_qty: Qty(500),
    }];
    assert_eq!(
        CalibrationEngine::run(&profile, &s, 1),
        Err(CalibrationError::NegativeInventory {
            symbol: "INFY".to_string(),
            attempted_qty: 100,
            available_qty: 0,
        })
    );
}

#[test]
fn calibration_profiles_determinism_constants_and_compare_profiles_order() {
    let baseline = CalibrationProfile::baseline();
    let conservative = CalibrationProfile::conservative();
    let stressed = CalibrationProfile::stressed();

    // Documented profile constants (source: calibration.rs:193-233).
    assert_eq!(baseline.id, CalibrationProfileId::Baseline);
    assert_eq!(baseline.impact_y_tenths, 5);
    assert_eq!(baseline.queue_model, QueueModel::ProbQueueLinear);
    assert_eq!(baseline.latency_ns, 50_000_000);
    assert_eq!(baseline.gap_slippage_extra_bps, 0);
    assert_eq!(baseline.half_spread_fallback_bps, 5);
    assert_eq!(baseline.status, CalibrationStatus::Uncalibrated);
    assert_eq!(baseline.observation_kind, ObservationKind::Estimated);

    assert_eq!(conservative.id, CalibrationProfileId::Conservative);
    assert_eq!(conservative.impact_y_tenths, 8);
    assert_eq!(conservative.queue_model, QueueModel::RiskAdverse);
    assert_eq!(conservative.latency_ns, 150_000_000);
    assert_eq!(conservative.gap_slippage_extra_bps, 10);
    assert_eq!(conservative.half_spread_fallback_bps, 10);
    assert_eq!(conservative.status, CalibrationStatus::Uncalibrated);
    assert_eq!(conservative.observation_kind, ObservationKind::Estimated);

    assert_eq!(stressed.id, CalibrationProfileId::Stressed);
    assert_eq!(stressed.impact_y_tenths, 15);
    assert_eq!(stressed.queue_model, QueueModel::RiskAdverse);
    assert_eq!(stressed.latency_ns, 500_000_000);
    assert_eq!(stressed.gap_slippage_extra_bps, 50);
    assert_eq!(stressed.half_spread_fallback_bps, 25);
    assert_eq!(stressed.status, CalibrationStatus::Uncalibrated);
    assert_eq!(stressed.observation_kind, ObservationKind::Estimated);

    // Stressed profile must dominate every adverse parameter.
    assert!(baseline.impact_y_tenths < conservative.impact_y_tenths);
    assert!(conservative.impact_y_tenths < stressed.impact_y_tenths);
    assert!(baseline.latency_ns < conservative.latency_ns);
    assert!(conservative.latency_ns < stressed.latency_ns);
    assert!(baseline.gap_slippage_extra_bps < conservative.gap_slippage_extra_bps);
    assert!(conservative.gap_slippage_extra_bps < stressed.gap_slippage_extra_bps);
    assert!(baseline.half_spread_fallback_bps < conservative.half_spread_fallback_bps);
    assert!(conservative.half_spread_fallback_bps < stressed.half_spread_fallback_bps);
    assert_eq!(CalibrationProfileId::Baseline.as_str(), "BASELINE");
    assert_eq!(CalibrationProfileId::Conservative.as_str(), "CONSERVATIVE");
    assert_eq!(CalibrationProfileId::Stressed.as_str(), "STRESSED");

    let scenario = l2_scenario();

    // Same profile + scenario + seed run twice from scratch is bit-identical.
    let seed = 0x2027_05A;
    let r1 = CalibrationEngine::run(&baseline, &scenario, seed).expect("run 1");
    let r2 = CalibrationEngine::run(&baseline, &scenario, seed).expect("run 2");
    assert_eq!(r1, r2);
    assert_eq!(r1.digest_hex.len(), 16);
    assert_eq!(r1.total_filled_qty, Qty(66));

    // Seed changes only the provenance digest, never execution outcomes.
    let r3 = CalibrationEngine::run(&baseline, &scenario, seed + 1).expect("run seed+1");
    assert_eq!(r1.fills, r3.fills);
    assert_eq!(r1.ending_cash, r3.ending_cash);
    assert_eq!(r1.ending_positions, r3.ending_positions);
    assert_eq!(r1.total_fees, r3.total_fees);
    assert_eq!(r1.total_impact_centi_bps, r3.total_impact_centi_bps);
    assert_eq!(r1.remaining_by_order, r3.remaining_by_order);
    assert_ne!(r1.digest_hex, r3.digest_hex);

    // compare_profiles: deterministic, fixed order, equals individual runs.
    let report1 = CalibrationEngine::compare_profiles(&scenario, seed).expect("report 1");
    let report2 = CalibrationEngine::compare_profiles(&scenario, seed).expect("report 2");
    assert_eq!(report1, report2);
    assert_eq!(report1.results.len(), 3);
    assert_eq!(
        report1.results[0].profile_id,
        CalibrationProfileId::Baseline
    );
    assert_eq!(
        report1.results[1].profile_id,
        CalibrationProfileId::Conservative
    );
    assert_eq!(
        report1.results[2].profile_id,
        CalibrationProfileId::Stressed
    );
    assert_eq!(
        report1.results[0],
        CalibrationEngine::run(&baseline, &scenario, seed).unwrap()
    );
    assert_eq!(
        report1.results[1],
        CalibrationEngine::run(&conservative, &scenario, seed).unwrap()
    );
    assert_eq!(
        report1.results[2],
        CalibrationEngine::run(&stressed, &scenario, seed).unwrap()
    );

    assert_eq!(report1.schema, "tide-v6-calibration-report/1");
    assert_eq!(report1.classification, EventClassification::SIMULATION_ONLY);
    assert_eq!(report1.trading_mode, scenario.trading_mode);
    assert_eq!(report1.scenario_id, scenario.scenario_id);
    assert_eq!(report1.seed, seed);
    assert_eq!(report1.available_fidelity, scenario.available_fidelity);
    assert_eq!(report1.calibration_status, CalibrationStatus::Uncalibrated);
    assert_eq!(report1.observation_kind, ObservationKind::Estimated);
    assert_eq!(report1.fee_policy, scenario.fee_policy);
    assert_eq!(report1.proof().classification(), "SIMULATION_ONLY");

    // RiskAdverse profiles never fill the resting passive order.
    assert_eq!(report1.results[0].total_filled_qty, Qty(66));
    assert_eq!(report1.results[1].total_filled_qty, Qty(0));
    assert_eq!(report1.results[2].total_filled_qty, Qty(0));

    let json = report1.to_json_string();
    let baseline_pos = json
        .find("\"profile_id\":\"BASELINE\"")
        .expect("baseline label");
    let conservative_pos = json
        .find("\"profile_id\":\"CONSERVATIVE\"")
        .expect("conservative label");
    let stressed_pos = json
        .find("\"profile_id\":\"STRESSED\"")
        .expect("stressed label");
    assert!(baseline_pos < conservative_pos && conservative_pos < stressed_pos);
}

fn assert_conservation_matches_independent_oracle(
    scenario: &CalibrationScenario,
    result: &CalibrationProfileResult,
) {
    assert_eq!(result.classification, EventClassification::SIMULATION_ONLY);
    assert_eq!(result.proof().classification(), "SIMULATION_ONLY");

    let mut cash: i128 = i128::from(scenario.initial_cash.0);
    let mut positions: BTreeMap<String, i64> = scenario
        .initial_positions
        .iter()
        .map(|(symbol, qty)| (symbol.clone(), qty.0))
        .collect();
    let mut progress_by_order: BTreeMap<u64, FeeProgress> = BTreeMap::new();
    let order_qty: BTreeMap<u64, i64> = scenario
        .orders
        .iter()
        .map(|order| (order.order_id, order.qty.0))
        .collect();
    let mut filled_by_order: BTreeMap<u64, i64> = BTreeMap::new();

    let mut expected_fees: i128 = 0;
    let mut expected_filled_qty: i64 = 0;
    let mut expected_impact: u64 = 0;
    let mut previous_ts: Option<u64> = None;

    for fill in &result.fills {
        assert_eq!(fill.classification, EventClassification::SIMULATION_ONLY);
        assert!(fill.filled_qty.0 > 0, "fill quantity must be positive");
        assert!(fill.fill_price.0 > 0, "fill price must be positive");
        assert!(
            fill.remaining_qty.0 >= 0,
            "remaining qty must be non-negative"
        );
        assert!(fill.fee.0 >= 0, "fill fee must be non-negative");
        if let Some(prev) = previous_ts {
            assert!(
                fill.timestamp_ns >= prev,
                "fill timestamps must be non-decreasing"
            );
        }
        previous_ts = Some(fill.timestamp_ns);

        // Independent fee oracle: replay cumulative per-order progress through
        // the scenario's declared fee policy and compare each incremental fee.
        let progress = progress_by_order
            .entry(fill.order_id)
            .or_insert_with(FeeProgress::default);
        let (next_progress, breakdown) = scenario
            .fee_policy
            .preview_fill(fill.side, *progress, fill.fill_price, fill.filled_qty)
            .expect("scenario fee policy must preview every emitted fill");
        let expected_fee = breakdown.total().expect("fee breakdown total");
        assert_eq!(
            fill.fee, expected_fee,
            "fee mismatch order={} ts={}",
            fill.order_id, fill.timestamp_ns
        );
        *progress = next_progress;
        expected_fees += i128::from(fill.fee.0);

        // Independent cash/position ledger oracle from fills only.
        let notional = i128::from(fill.fill_price.0) * i128::from(fill.filled_qty.0);
        let holding = positions.entry(fill.symbol.clone()).or_insert(0);
        match fill.side {
            Side::Buy => {
                cash -= notional + i128::from(fill.fee.0);
                *holding += fill.filled_qty.0;
            }
            Side::Sell => {
                cash += notional - i128::from(fill.fee.0);
                *holding -= fill.filled_qty.0;
            }
        }
        assert!(
            *holding >= 0,
            "position went negative for {} after order {}",
            fill.symbol,
            fill.order_id
        );
        assert!(
            cash >= 0,
            "cash went negative after fill of order {}",
            fill.order_id
        );

        expected_filled_qty += fill.filled_qty.0;
        expected_impact = expected_impact
            .checked_add(fill.impact_centi_bps)
            .expect("impact total overflow");
        let filled = filled_by_order.entry(fill.order_id).or_insert(0);
        *filled += fill.filled_qty.0;
        let total_order_qty = *order_qty
            .get(&fill.order_id)
            .expect("fill must belong to a scenario order");
        assert_eq!(
            fill.remaining_qty.0,
            total_order_qty - *filled,
            "remaining_qty must equal order qty minus cumulative filled"
        );
    }

    assert!(result.ending_cash.0 >= 0);
    assert!(result.ending_positions.values().all(|qty| qty.0 >= 0));
    assert!(result.total_fees.0 >= 0);
    assert_eq!(result.total_fees, Money(expected_fees as i64));
    assert_eq!(result.total_filled_qty, Qty(expected_filled_qty));
    assert_eq!(result.ending_cash, Money(cash as i64));
    assert_eq!(result.total_impact_centi_bps, expected_impact);

    let expected_positions: BTreeMap<String, Qty> = positions
        .into_iter()
        .map(|(symbol, qty)| (symbol, Qty(qty)))
        .collect();
    assert_eq!(result.ending_positions, expected_positions);

    assert_eq!(result.remaining_by_order.len(), order_qty.len());
    for (order_id, total_qty) in &order_qty {
        let filled = filled_by_order.get(order_id).copied().unwrap_or(0);
        assert_eq!(
            result.remaining_by_order.get(order_id),
            Some(&Qty(total_qty - filled))
        );
    }
}

#[test]
fn seeded_multi_symbol_conservation_matches_independent_accounting_oracle() {
    let scenario = multi_symbol_scenario();
    let result = CalibrationEngine::run(&CalibrationProfile::baseline(), &scenario, 0xC05E_050A)
        .expect("conservation scenario must run");

    // Pin the deterministic seeded outcome for three symbols / four orders.
    assert_eq!(result.fills.len(), 6);
    assert_eq!(
        result.fills[0].order_id, 1,
        "INFY passive buy must fill first"
    );
    assert_eq!(result.fills[0].symbol, "INFY");
    assert_eq!(result.fills[0].side, Side::Buy);
    assert_eq!(result.fills[0].fill_price, Price(100_000));
    assert_eq!(result.fills[0].filled_qty, Qty(66));
    assert_eq!(result.fills[0].remaining_qty, Qty(34));
    assert_eq!(result.fills[0].fee, Money(2_804));
    assert_eq!(result.fills[0].impact_centi_bps, 0);
    assert!(!result.fills[0].spread_fallback_applied);
    assert_eq!(result.fills[0].timestamp_ns, 2_000_000_000);

    assert_eq!(result.fills[1].order_id, 2);
    assert_eq!(result.fills[1].symbol, "TCS");
    assert_eq!(result.fills[1].filled_qty, Qty(25));
    assert_eq!(result.fills[1].fill_price, Price(200_008));
    assert_eq!(result.fills[1].impact_centi_bps, 38);
    assert!(!result.fills[1].spread_fallback_applied);
    assert_eq!(result.fills[2].order_id, 2);
    assert_eq!(result.fills[2].filled_qty, Qty(5));
    assert_eq!(result.fills[2].fill_price, Price(200_503));
    assert_eq!(result.fills[2].remaining_qty, Qty(0));

    assert_eq!(result.fills[3].order_id, 3);
    assert_eq!(result.fills[3].side, Side::Sell);
    assert_eq!(result.fills[3].fill_price, Price(98_997));
    assert_eq!(result.fills[3].filled_qty, Qty(15));
    assert_eq!(result.fills[4].order_id, 3);
    assert_eq!(result.fills[4].fill_price, Price(98_498));
    assert_eq!(result.fills[4].filled_qty, Qty(5));
    assert_eq!(result.fills[4].remaining_qty, Qty(0));

    assert_eq!(result.fills[5].order_id, 4);
    assert_eq!(result.fills[5].symbol, "RELIANCE");
    assert_eq!(result.fills[5].side, Side::Sell);
    assert_eq!(result.fills[5].fill_price, Price(250_000));
    assert_eq!(result.fills[5].filled_qty, Qty(30));
    assert_eq!(result.fills[5].remaining_qty, Qty(10));
    assert_eq!(result.fills[5].fee, Money(4_514));

    assert_eq!(result.ending_cash, Money(196_861_748));
    assert_eq!(result.total_fees, Money(12_982));
    assert_eq!(result.total_filled_qty, Qty(146));
    assert_eq!(result.total_impact_centi_bps, 101);
    assert_eq!(result.spread_fallback_count, 0);
    assert_eq!(result.ending_positions.get("INFY"), Some(&Qty(146)));
    assert_eq!(result.ending_positions.get("TCS"), Some(&Qty(30)));
    assert_eq!(result.ending_positions.get("RELIANCE"), Some(&Qty(20)));
    assert_eq!(result.remaining_by_order.get(&1), Some(&Qty(34)));
    assert_eq!(result.remaining_by_order.get(&2), Some(&Qty(0)));
    assert_eq!(result.remaining_by_order.get(&3), Some(&Qty(0)));
    assert_eq!(result.remaining_by_order.get(&4), Some(&Qty(10)));

    // Full independent accounting-oracle replay from emitted fills + fee policy.
    assert_conservation_matches_independent_oracle(&scenario, &result);

    // Conservation identity derived directly from fills:
    // ending_cash = initial_cash - sum(buy notional + fee) + sum(sell notional - fee).
    let mut expected_cash = i128::from(scenario.initial_cash.0);
    for fill in &result.fills {
        let notional = i128::from(fill.fill_price.0) * i128::from(fill.filled_qty.0);
        match fill.side {
            Side::Buy => expected_cash -= notional + i128::from(fill.fee.0),
            Side::Sell => expected_cash += notional - i128::from(fill.fee.0),
        }
    }
    assert_eq!(result.ending_cash, Money(expected_cash as i64));
}

#[test]
fn fill_kernel_multi_symbol_independence_and_exact_event_sequence() {
    let mut sim = Simulator::new(5_000_000);
    let mut fx11 = fill_fixture(11, "INFY", Side::Buy, 150_000, 100, 0.5);
    let mut fx12 = fill_fixture(12, "TCS", Side::Sell, 350_000, 200, 0.25);
    let batch1 = sim.process_fixtures(&[fx11.clone(), fx12.clone()]);
    assert_eq!(
        batch1,
        vec![
            ExecutionEvent::Fill {
                classification: EventClassification::SIMULATION_ONLY,
                order_id: 11,
                symbol: "INFY".to_string(),
                side: Side::Buy,
                price: Price(150_000),
                qty: Qty(50),
                cumulative_qty: Qty(50),
                timestamp_ns: 5_000_000,
            },
            ExecutionEvent::Fill {
                classification: EventClassification::SIMULATION_ONLY,
                order_id: 12,
                symbol: "TCS".to_string(),
                side: Side::Sell,
                price: Price(350_000),
                qty: Qty(50),
                cumulative_qty: Qty(50),
                timestamp_ns: 5_000_000,
            },
        ]
    );

    sim.tick(1_000);
    // Interleaved second partials must keep per-order cumulative independent.
    fx11.fill_ratio = 0.25; // 25 more -> 75
    fx12.fill_ratio = 0.5; // 100 more -> 150
    let batch2 = sim.process_fixtures(&[fx11, fx12]);
    assert_eq!(batch2.len(), 2);
    match (&batch2[0], &batch2[1]) {
        (
            ExecutionEvent::Fill {
                order_id: o0,
                symbol: s0,
                side: sd0,
                qty: q0,
                cumulative_qty: c0,
                timestamp_ns: t0,
                ..
            },
            ExecutionEvent::Fill {
                order_id: o1,
                symbol: s1,
                side: sd1,
                qty: q1,
                cumulative_qty: c1,
                timestamp_ns: t1,
                ..
            },
        ) => {
            assert_eq!(
                (*o0, s0.as_str(), *sd0, *q0, *c0, *t0),
                (11, "INFY", Side::Buy, Qty(25), Qty(75), 5_001_000)
            );
            assert_eq!(
                (*o1, s1.as_str(), *sd1, *q1, *c1, *t1),
                (12, "TCS", Side::Sell, Qty(100), Qty(150), 5_001_000)
            );
        }
        other => panic!("expected two interleaved fills, got {other:?}"),
    }

    // New symbol/order and same symbol opposite side keep independent trackers.
    let batch3 = sim.process_fixtures(&[
        fill_fixture(13, "INFY", Side::Sell, 151_000, 40, 1.0),
        fill_fixture(12, "TCS", Side::Sell, 349_000, 200, 0.25),
    ]);
    assert_eq!(batch3.len(), 2);
    match (&batch3[0], &batch3[1]) {
        (
            ExecutionEvent::Fill {
                order_id: o0,
                symbol: s0,
                side: sd0,
                qty: q0,
                cumulative_qty: c0,
                ..
            },
            ExecutionEvent::Fill {
                order_id: o1,
                symbol: s1,
                side: sd1,
                qty: q1,
                cumulative_qty: c1,
                ..
            },
        ) => {
            assert_eq!(
                (*o0, s0.as_str(), *sd0, *q0, *c0),
                (13, "INFY", Side::Sell, Qty(40), Qty(40))
            );
            assert_eq!(
                (*o1, s1.as_str(), *sd1, *q1, *c1),
                (12, "TCS", Side::Sell, Qty(50), Qty(200))
            );
        }
        other => panic!("expected two independent fills, got {other:?}"),
    }

    // Cancel acknowledgment for order 11 must not disturb order 13's stream.
    sim.tick(500);
    let ack = sim.cancel_order(11, "INFY".to_string());
    assert_eq!(
        ack,
        ExecutionEvent::CancelAck {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: 11,
            symbol: "INFY".to_string(),
            timestamp_ns: 5_001_500,
        }
    );
    let batch4 = sim.process_fixtures(&[fill_fixture(13, "INFY", Side::Sell, 150_500, 40, 0.5)]);
    assert_eq!(batch4.len(), 1);
    match &batch4[0] {
        ExecutionEvent::Fill {
            order_id,
            symbol,
            side,
            qty,
            cumulative_qty,
            timestamp_ns,
            ..
        } => {
            assert_eq!(*order_id, 13);
            assert_eq!(symbol.as_str(), "INFY");
            assert_eq!(*side, Side::Sell);
            assert_eq!(*qty, Qty(20));
            assert_eq!(*cumulative_qty, Qty(60));
            assert_eq!(*timestamp_ns, 5_001_500);
        }
        other => panic!("expected Fill for order 13, got {other:?}"),
    }

    assert_eq!(sim.events().len(), 8);
    assert!(sim
        .events()
        .iter()
        .all(|event| event.classification() == EventClassification::SIMULATION_ONLY));
}

#[test]
fn fill_kernel_fresh_replay_determinism_and_seed_cumulative_monotonicity() {
    fn run_script() -> (Vec<ExecutionEvent>, Vec<ExecutionEvent>, u64) {
        let mut sim = Simulator::with_event_capacity(10_000, 3);
        sim.seed_cumulative_fill(21, Qty(40));
        let mut batches: Vec<ExecutionEvent> = Vec::new();

        let mut first = fill_fixture(21, "INFY", Side::Buy, 150_000, 20, 1.0);
        batches.extend(sim.process_fixtures(&[first.clone()]));
        sim.tick(100);
        first.fill_ratio = 0.25; // 5 shares
        batches.extend(sim.process_fixtures(&[first]));
        batches.push(sim.cancel_order(21, "INFY".to_string()));

        let mut reject = fill_fixture(22, "TCS", Side::Sell, 300_000, 10, 1.0);
        reject.should_reject = true;
        batches.extend(sim.process_fixtures(&[reject]));

        sim.tick(50);
        batches.extend(sim.process_fixtures(&[fill_fixture(
            23,
            "RELIANCE",
            Side::Buy,
            250_000,
            10,
            0.3,
        )]));

        (batches, sim.events().to_vec(), sim.evicted_events())
    }

    let (batches_a, retained_a, evicted_a) = run_script();
    let (batches_b, retained_b, evicted_b) = run_script();
    assert_eq!(batches_a, batches_b, "fresh replay batches must match");
    assert_eq!(retained_a, retained_b, "fresh replay history must match");
    assert_eq!(
        evicted_a, evicted_b,
        "fresh replay eviction count must match"
    );

    assert_eq!(batches_a.len(), 5);
    assert_eq!(
        batches_a[0],
        ExecutionEvent::Fill {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: 21,
            symbol: "INFY".to_string(),
            side: Side::Buy,
            price: Price(150_000),
            qty: Qty(20),
            cumulative_qty: Qty(60),
            timestamp_ns: 10_000,
        }
    );
    assert_eq!(
        batches_a[1],
        ExecutionEvent::Fill {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: 21,
            symbol: "INFY".to_string(),
            side: Side::Buy,
            price: Price(150_000),
            qty: Qty(5),
            cumulative_qty: Qty(65),
            timestamp_ns: 10_100,
        }
    );
    assert_eq!(
        batches_a[2],
        ExecutionEvent::CancelAck {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: 21,
            symbol: "INFY".to_string(),
            timestamp_ns: 10_100,
        }
    );
    assert_eq!(
        batches_a[3],
        ExecutionEvent::Rejection {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: 22,
            symbol: "TCS".to_string(),
            reason: "simulated rejection".to_string(),
            timestamp_ns: 10_100,
        }
    );
    assert_eq!(
        batches_a[4],
        ExecutionEvent::Fill {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: 23,
            symbol: "RELIANCE".to_string(),
            side: Side::Buy,
            price: Price(250_000),
            qty: Qty(3),
            cumulative_qty: Qty(3),
            timestamp_ns: 10_150,
        }
    );

    // Seeded cumulative is monotonic (40 -> 60 -> 65), never restarts at zero.
    // Capacity 3 drains oldest half once full: retained history is exact suffix.
    assert_eq!(evicted_a, 2);
    assert_eq!(retained_a.len(), 3);
    assert_eq!(retained_a, batches_a[2..].to_vec());
    assert!(retained_a
        .iter()
        .all(|event| event.classification() == EventClassification::SIMULATION_ONLY));

    // Seed sets/overwrites recovery state; zero/negative/tiny fixtures leave it intact.
    let mut sim = Simulator::new(0);
    sim.seed_cumulative_fill(5, Qty(100));
    sim.seed_cumulative_fill(5, Qty(30));
    let out = sim.process_fixtures(&[fill_fixture(5, "INFY", Side::Buy, 100_000, 10, 1.0)]);
    assert_eq!(out.len(), 1);
    match &out[0] {
        ExecutionEvent::Fill {
            order_id,
            qty,
            cumulative_qty,
            ..
        } => {
            assert_eq!(*order_id, 5);
            assert_eq!(*qty, Qty(10));
            assert_eq!(*cumulative_qty, Qty(40));
        }
        other => panic!("expected seeded Fill, got {other:?}"),
    }
    assert!(sim
        .process_fixtures(&[fill_fixture(5, "INFY", Side::Buy, 100_000, 0, 1.0)])
        .is_empty());
    assert!(sim
        .process_fixtures(&[fill_fixture(5, "INFY", Side::Buy, 100_000, -5, 1.0)])
        .is_empty());
    assert!(sim
        .process_fixtures(&[fill_fixture(5, "INFY", Side::Buy, 100_000, 1, 0.1)])
        .is_empty());
    let next = sim.process_fixtures(&[fill_fixture(5, "INFY", Side::Buy, 100_000, 10, 1.0)]);
    assert_eq!(next.len(), 1);
    match &next[0] {
        ExecutionEvent::Fill { cumulative_qty, .. } => assert_eq!(*cumulative_qty, Qty(50)),
        other => panic!("expected Fill after ignored fixtures, got {other:?}"),
    }

    // Seeded overflow guard: overflowing fixture is dropped without panic and
    // without corrupting the exact cumulative boundary.
    let mut overflow_sim = Simulator::new(0);
    overflow_sim.seed_cumulative_fill(6, Qty(i64::MAX - 2));
    assert!(overflow_sim
        .process_fixtures(&[fill_fixture(6, "INFY", Side::Buy, 100_000, 3, 1.0)])
        .is_empty());
    let boundary =
        overflow_sim.process_fixtures(&[fill_fixture(6, "INFY", Side::Buy, 100_000, 2, 1.0)]);
    assert_eq!(boundary.len(), 1);
    match &boundary[0] {
        ExecutionEvent::Fill { cumulative_qty, .. } => {
            assert_eq!(*cumulative_qty, Qty(i64::MAX));
        }
        other => panic!("expected exact i64::MAX cumulative Fill, got {other:?}"),
    }
}

#[test]
fn fill_kernel_cancel_ack_is_advisory_and_late_fixture_still_reaches_oms() {
    // Architectural boundary: `Simulator` is a raw fixture kernel and does not
    // own order terminality. `cancel_order` only emits a `CancelAck`
    // (`src/lib.rs:248-258`) and `process_fixtures` (`src/lib.rs:185-245`) keeps
    // the per-order cumulative tracker. A late fixture after cancel therefore
    // still yields a Fill event; the authoritative OMS rejects it fail-closed
    // with `OmsError::TerminalOrder` (`oms/src/lib.rs` `process_fill`, terminal
    // guard before any ledger mutation). This test pins that kernel contract so
    // the rejection responsibility cannot silently drift into the simulator.
    let mut sim = Simulator::new(1_000);
    let first = sim.process_fixtures(&[fill_fixture(77, "INFY", Side::Buy, 150_000, 100, 0.25)]);
    assert_eq!(first.len(), 1);
    match &first[0] {
        ExecutionEvent::Fill {
            qty,
            cumulative_qty,
            ..
        } => {
            assert_eq!(*qty, Qty(25));
            assert_eq!(*cumulative_qty, Qty(25));
        }
        other => panic!("expected initial partial Fill, got {other:?}"),
    }

    sim.tick(100);
    let ack = sim.cancel_order(77, "INFY".to_string());
    assert_eq!(
        ack,
        ExecutionEvent::CancelAck {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: 77,
            symbol: "INFY".to_string(),
            timestamp_ns: 1_100,
        }
    );

    sim.tick(100);
    let late_events =
        sim.process_fixtures(&[fill_fixture(77, "INFY", Side::Buy, 150_000, 100, 0.25)]);
    assert_eq!(
        late_events.len(),
        1,
        "fixture kernel emits the scripted late fill; OMS owns terminal rejection"
    );
    match &late_events[0] {
        ExecutionEvent::Fill {
            classification,
            order_id,
            qty,
            cumulative_qty,
            timestamp_ns,
            ..
        } => {
            assert_eq!(*classification, EventClassification::SIMULATION_ONLY);
            assert_eq!(*order_id, 77);
            assert_eq!(*qty, Qty(25));
            assert_eq!(*cumulative_qty, Qty(50));
            assert_eq!(*timestamp_ns, 1_200);
        }
        other => panic!("expected late fixture Fill, got {other:?}"),
    }
    assert_eq!(
        sim.events().len(),
        3,
        "event history holds initial Fill, CancelAck, and the scripted late Fill"
    );
}
