//! Deterministic, integer-arithmetic simulator calibration harness (V6-14 / DR97).
//!
//! Zero external dependencies beyond `core-types` and `serde`.
//! All monetary, quantity, impact, and queue-position calculations use checked
//! integer arithmetic (`i64` / `i128` / `u128`) — zero floating-point drift.
//! Permanently `SIMULATION_ONLY`: never routes orders, reads credentials, or
//! claims live calibration without observed market microstructure data.

use crate::EventClassification;
use core_types::fees::{FeeBreakdown, FeePolicyVersion, FeeProgress};
use core_types::{Money, PaperOnlyProof, Price, Qty, Side, TradingMode};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

const IMPACT_CENTI_BPS_PER_BP: u128 = 100;
const RATIO_SCALE_SQ: u128 = 1_000_000_000_000_000_000; // (1e9)^2
const RATIO_SCALE: u128 = 1_000_000_000;
const QUEUE_SCALE: i128 = 1_000_000;
const CENTI_BPS_DENOM: i128 = 1_000_000; // 10_000 bps * 100 centi-bps/bp

/// Deterministic error variants. All invalid inputs fail closed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CalibrationError {
    InvalidPrice(i64),
    InvalidQty(i64),
    InvalidAdv(i64),
    InvalidCash(i64),
    EmptySymbol,
    Overflow(&'static str),
    CrossedQuote {
        symbol: String,
        bid_paise: i64,
        ask_paise: i64,
        timestamp_ns: u64,
    },
    TimestampRegression {
        previous_ns: u64,
        current_ns: u64,
    },
    LookAheadViolation {
        event_ts_ns: u64,
        cutoff_ts_ns: u64,
    },
    InsufficientFidelity {
        claimed: FidelityTier,
        available: FidelityTier,
    },
    PassiveQueueRequiresL2 {
        queue_model: QueueModel,
        available: FidelityTier,
    },
    NegativeInventory {
        symbol: String,
        attempted_qty: i64,
        available_qty: i64,
    },
    InsufficientCash {
        required_paise: i64,
        available_paise: i64,
    },
    DuplicateOrderId(u64),
    LiveExecutionForbidden,
    SimulationForbidden(TradingMode),
}

impl fmt::Display for CalibrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self)
    }
}

impl std::error::Error for CalibrationError {}

/// Market-data fidelity tier available in a calibration scenario.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum FidelityTier {
    Ohlcv = 0,
    L1 = 1,
    L2 = 2,
    L3 = 3,
}

impl FidelityTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ohlcv => "OHLCV",
            Self::L1 => "L1",
            Self::L2 => "L2",
            Self::L3 => "L3",
        }
    }
}

/// Distinguishes observed market facts from modeled/estimated parameters.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ObservationKind {
    Observed,
    #[default]
    Estimated,
}

impl ObservationKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Observed => "OBSERVED",
            Self::Estimated => "ESTIMATED",
        }
    }
}

/// Calibration provenance status. Defaults strictly to `Uncalibrated`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CalibrationStatus {
    #[default]
    Uncalibrated,
    PartiallyCalibrated,
    Calibrated,
}

impl CalibrationStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Uncalibrated => "UNCALIBRATED",
            Self::PartiallyCalibrated => "PARTIALLY_CALIBRATED",
            Self::Calibrated => "CALIBRATED",
        }
    }
}

/// Passive L2 queue-depletion assumption (DR97).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum QueueModel {
    /// Passive resting orders never fill; aggressive orders cross immediately.
    NoneAggressiveOnly,
    /// Cancellations occur strictly behind our resting order first.
    RiskAdverse,
    /// Cancellations are apportioned linearly by queue position:
    /// `ahead_removed = queue_ahead * cancel_qty / (queue_ahead + resting_qty)`.
    ProbQueueLinear,
}

impl QueueModel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoneAggressiveOnly => "NONE_AGGRESSIVE_ONLY",
            Self::RiskAdverse => "RISK_ADVERSE",
            Self::ProbQueueLinear => "PROB_QUEUE_LINEAR",
        }
    }

    pub const fn requires_l2(self) -> bool {
        matches!(self, Self::RiskAdverse | Self::ProbQueueLinear)
    }
}

/// Named, reproducible calibration stress profiles.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum CalibrationProfileId {
    Baseline,
    Conservative,
    Stressed,
}

impl CalibrationProfileId {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Baseline => "BASELINE",
            Self::Conservative => "CONSERVATIVE",
            Self::Stressed => "STRESSED",
        }
    }
}

/// Immutable calibration parameter set. All assumptions are explicitly typed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalibrationProfile {
    pub id: CalibrationProfileId,
    /// Square-root market-impact constant `Y` scaled by 10 (5 = 0.5, 8 = 0.8, 15 = 1.5).
    pub impact_y_tenths: u32,
    pub queue_model: QueueModel,
    pub latency_ns: u64,
    /// Extra adverse slippage (in bps) applied strictly on overnight gap fills.
    pub gap_slippage_extra_bps: u32,
    /// Fallback half-spread (in bps) used ONLY for `FidelityTier::Ohlcv` where no
    /// bid/ask book exists. Never double-counted on `L1`/`L2`/`L3`.
    pub half_spread_fallback_bps: u32,
    pub status: CalibrationStatus,
    pub observation_kind: ObservationKind,
}

impl CalibrationProfile {
    /// Baseline reproducible profile: `Y = 0.5`, `ProbQueueLinear`, 50 ms latency.
    pub const fn baseline() -> Self {
        Self {
            id: CalibrationProfileId::Baseline,
            impact_y_tenths: 5,
            queue_model: QueueModel::ProbQueueLinear,
            latency_ns: 50_000_000,
            gap_slippage_extra_bps: 0,
            half_spread_fallback_bps: 5,
            status: CalibrationStatus::Uncalibrated,
            observation_kind: ObservationKind::Estimated,
        }
    }

    /// Conservative reproducible profile: `Y = 0.8`, `RiskAdverse`, 150 ms latency.
    pub const fn conservative() -> Self {
        Self {
            id: CalibrationProfileId::Conservative,
            impact_y_tenths: 8,
            queue_model: QueueModel::RiskAdverse,
            latency_ns: 150_000_000,
            gap_slippage_extra_bps: 10,
            half_spread_fallback_bps: 10,
            status: CalibrationStatus::Uncalibrated,
            observation_kind: ObservationKind::Estimated,
        }
    }

    /// Stressed reproducible profile: `Y = 1.5`, `RiskAdverse`, 500 ms latency.
    pub const fn stressed() -> Self {
        Self {
            id: CalibrationProfileId::Stressed,
            impact_y_tenths: 15,
            queue_model: QueueModel::RiskAdverse,
            latency_ns: 500_000_000,
            gap_slippage_extra_bps: 50,
            half_spread_fallback_bps: 25,
            status: CalibrationStatus::Uncalibrated,
            observation_kind: ObservationKind::Estimated,
        }
    }

    pub fn validate_against_fidelity(
        &self,
        claimed_fidelity: FidelityTier,
        available_fidelity: FidelityTier,
    ) -> Result<(), CalibrationError> {
        if claimed_fidelity > available_fidelity {
            return Err(CalibrationError::InsufficientFidelity {
                claimed: claimed_fidelity,
                available: available_fidelity,
            });
        }
        if self.queue_model.requires_l2() && available_fidelity < FidelityTier::L2 {
            return Err(CalibrationError::PassiveQueueRequiresL2 {
                queue_model: self.queue_model,
                available: available_fidelity,
            });
        }
        Ok(())
    }
}

/// Immutable, causal calibration policy applied at the OMS planner boundary.
///
/// Zero look-ahead: only facts known at or before `admitted_at_ns` may
/// constrain order eligibility. All fields are immutable once constructed and
/// the policy carries no clock or mutable state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalibrationPolicy {
    /// Latest admitted-at timestamp (nanoseconds). Orders admitted strictly
    /// after this timestamp are ineligible — this is the causal,
    /// zero-look-ahead cutoff enforced by the OMS planner.
    pub admitted_at_ns: u64,
    /// Average daily volume in the symbol's trading unit (qty), used for causal
    /// liquidity sizing assumptions.
    pub adv_qty: Qty,
    /// Daily volatility in bps, used for causal impact/slippage assumptions.
    pub sigma_daily_bps: u32,
    /// Passive queue-depletion assumption, reused from the simulator kernel.
    pub queue_model: QueueModel,
}

impl CalibrationPolicy {
    /// Returns true when an order admitted at `admitted_at_ns` is causally
    /// admissible under this policy: it was admitted at or before the
    /// policy's `admitted_at_ns` cutoff (zero look-ahead).
    pub fn is_causally_admitted(&self, admitted_at_ns: u64) -> bool {
        admitted_at_ns <= self.admitted_at_ns
    }
}

/// Deterministic square-root market impact model:
/// `I_bps = Y * sigma_daily_bps * sqrt(order_qty / adv_qty)`
///
/// Returns integer centi-bps (`100` = `1.00 bp`), rounded half-up via `isqrt_u128`.
pub fn square_root_impact_centi_bps(
    impact_y_tenths: u32,
    sigma_daily_bps: u32,
    order_qty: Qty,
    adv_qty: Qty,
) -> Result<u64, CalibrationError> {
    if order_qty.0 <= 0 {
        return Err(CalibrationError::InvalidQty(order_qty.0));
    }
    if adv_qty.0 <= 0 {
        return Err(CalibrationError::InvalidAdv(adv_qty.0));
    }
    let ratio_scaled_sq = (order_qty.0 as u128)
        .checked_mul(RATIO_SCALE_SQ)
        .ok_or(CalibrationError::Overflow("impact ratio multiply"))?
        / (adv_qty.0 as u128);
    let sqrt_ratio = isqrt_u128(ratio_scaled_sq);
    let numerator = (impact_y_tenths as u128)
        .checked_mul(sigma_daily_bps as u128)
        .and_then(|v| v.checked_mul(IMPACT_CENTI_BPS_PER_BP))
        .and_then(|v| v.checked_mul(sqrt_ratio))
        .ok_or(CalibrationError::Overflow("impact numerator"))?;
    let denom = 10u128 * RATIO_SCALE;
    let rounded = numerator
        .checked_add(denom / 2)
        .ok_or(CalibrationError::Overflow("impact rounding"))?
        / denom;
    u64::try_from(rounded).map_err(|_| CalibrationError::Overflow("impact u64 cast"))
}

/// Converts a centi-bps impact into an adverse integer price delta in paise (rounded half-up).
pub fn apply_adverse_centi_bps(
    reference_price: Price,
    side: Side,
    centi_bps: u64,
) -> Result<Price, CalibrationError> {
    if reference_price.0 <= 0 {
        return Err(CalibrationError::InvalidPrice(reference_price.0));
    }
    let num = (reference_price.0 as i128)
        .checked_mul(centi_bps as i128)
        .ok_or(CalibrationError::Overflow("slippage multiply"))?;
    let delta = num
        .checked_add(CENTI_BPS_DENOM / 2)
        .ok_or(CalibrationError::Overflow("slippage round"))?
        / CENTI_BPS_DENOM;
    let adjusted = match side {
        Side::Buy => (reference_price.0 as i128)
            .checked_add(delta)
            .ok_or(CalibrationError::Overflow("buy slippage add"))?,
        Side::Sell => (reference_price.0 as i128)
            .checked_sub(delta)
            .ok_or(CalibrationError::Overflow("sell slippage sub"))?,
    };
    if adjusted <= 0 {
        let paise = i64::try_from(adjusted)
            .map_err(|_| CalibrationError::Overflow("sell slippage underflow"))?;
        return Err(CalibrationError::InvalidPrice(paise));
    }
    let paise = i64::try_from(adjusted).map_err(|_| CalibrationError::Overflow("price i64 cast"))?;
    Ok(Price(paise))
}

/// Converts a bps value into an adverse integer price delta in paise (rounded half-up).
pub fn apply_adverse_bps(
    reference_price: Price,
    side: Side,
    bps: u32,
) -> Result<Price, CalibrationError> {
    apply_adverse_centi_bps(reference_price, side, (bps as u64) * 100)
}

/// Exact integer floor square root via binary bit-shift method.
pub const fn isqrt_u128(n: u128) -> u128 {
    if n < 2 {
        return n;
    }
    let mut bit: u128 = 1u128 << 126;
    while bit > n {
        bit >>= 2;
    }
    let mut rem = n;
    let mut res = 0u128;
    while bit != 0 {
        if rem >= res + bit {
            rem -= res + bit;
            res = (res >> 1) + bit;
        } else {
            res >>= 1;
        }
        bit >>= 2;
    }
    res
}

/// Minimal deterministic SplitMix64 PRNG for seeded tie-breaking without external crates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
}

/// Order kinds supported by the calibration harness.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CalibrationOrderKind {
    /// Aggressive market-crossing order priced off observed bid/ask (or OHLCV fallback).
    AggressiveMarket,
    /// Passive resting limit order tracked against L2 queue depth.
    PassiveLimit {
        limit_price: Price,
        initial_queue_ahead: Qty,
    },
    /// Stop-loss order; on an overnight gap it executes strictly at the post-gap price.
    StopLoss { trigger_price: Price },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalibrationOrder {
    pub order_id: u64,
    pub submit_ts_ns: u64,
    pub symbol: String,
    pub side: Side,
    pub qty: Qty,
    pub kind: CalibrationOrderKind,
}

/// Chronological market event stream fed into the calibration engine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CalibrationEvent {
    OhlcvBar {
        timestamp_ns: u64,
        symbol: String,
        close_price: Price,
        available_qty: Qty,
    },
    L1Quote {
        timestamp_ns: u64,
        symbol: String,
        bid_price: Price,
        bid_qty: Qty,
        ask_price: Price,
        ask_qty: Qty,
    },
    L2CancelAtLevel {
        timestamp_ns: u64,
        symbol: String,
        side: Side,
        price: Price,
        cancel_qty: Qty,
    },
    L2AggressorTrade {
        timestamp_ns: u64,
        symbol: String,
        aggressor_side: Side,
        price: Price,
        qty: Qty,
    },
    OvernightGap {
        timestamp_ns: u64,
        symbol: String,
        post_gap_price: Price,
        available_qty: Qty,
    },
}

impl CalibrationEvent {
    pub fn timestamp_ns(&self) -> u64 {
        match self {
            Self::OhlcvBar { timestamp_ns, .. }
            | Self::L1Quote { timestamp_ns, .. }
            | Self::L2CancelAtLevel { timestamp_ns, .. }
            | Self::L2AggressorTrade { timestamp_ns, .. }
            | Self::OvernightGap { timestamp_ns, .. } => *timestamp_ns,
        }
    }

    pub fn symbol(&self) -> &str {
        match self {
            Self::OhlcvBar { symbol, .. }
            | Self::L1Quote { symbol, .. }
            | Self::L2CancelAtLevel { symbol, .. }
            | Self::L2AggressorTrade { symbol, .. }
            | Self::OvernightGap { symbol, .. } => symbol.as_str(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalibrationScenario {
    pub scenario_id: String,
    pub available_fidelity: FidelityTier,
    pub claimed_fidelity: FidelityTier,
    pub fee_policy: FeePolicyVersion,
    pub sigma_daily_bps: u32,
    pub adv_qty: Qty,
    pub initial_cash: Money,
    pub initial_positions: BTreeMap<String, Qty>,
    pub decision_cutoff_ts_ns: Option<u64>,
    pub trading_mode: TradingMode,
    pub orders: Vec<CalibrationOrder>,
    pub events: Vec<CalibrationEvent>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalibrationFill {
    pub classification: EventClassification,
    pub order_id: u64,
    pub symbol: String,
    pub side: Side,
    pub fill_price: Price,
    pub filled_qty: Qty,
    pub remaining_qty: Qty,
    pub fee: Money,
    pub impact_centi_bps: u64,
    pub spread_fallback_applied: bool,
    pub timestamp_ns: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalibrationProfileResult {
    pub classification: EventClassification,
    pub profile_id: CalibrationProfileId,
    pub seed: u64,
    pub available_fidelity: FidelityTier,
    pub calibration_status: CalibrationStatus,
    pub observation_kind: ObservationKind,
    pub fee_policy: FeePolicyVersion,
    pub queue_model: QueueModel,
    pub fills: Vec<CalibrationFill>,
    pub remaining_by_order: BTreeMap<u64, Qty>,
    pub ending_cash: Money,
    pub ending_positions: BTreeMap<String, Qty>,
    pub total_filled_qty: Qty,
    pub total_fees: Money,
    pub total_impact_centi_bps: u64,
    pub spread_fallback_count: u64,
    pub digest_hex: String,
}

impl CalibrationProfileResult {
    pub const fn proof(&self) -> PaperOnlyProof {
        self.classification.proof()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalibrationComparisonReport {
    pub schema: String,
    pub classification: EventClassification,
    pub trading_mode: TradingMode,
    pub scenario_id: String,
    pub seed: u64,
    pub available_fidelity: FidelityTier,
    pub calibration_status: CalibrationStatus,
    pub observation_kind: ObservationKind,
    pub fee_policy: FeePolicyVersion,
    pub disclaimer: String,
    pub results: Vec<CalibrationProfileResult>,
}

impl CalibrationComparisonReport {
    pub const fn proof(&self) -> PaperOnlyProof {
        self.classification.proof()
    }

    /// Deterministic JSON serializer (avoids adding `serde_json` to `simulator`).
    pub fn to_json_string(&self) -> String {
        let mut out = String::with_capacity(2048);
        out.push('{');
        push_kv_str(&mut out, "schema", &self.schema, true);
        push_kv_str(&mut out, "classification", "SIMULATION_ONLY", false);
        push_kv_str(&mut out, "trading_mode", self.trading_mode.as_str(), false);
        push_kv_str(&mut out, "scenario_id", &self.scenario_id, false);
        push_kv_num(&mut out, "seed", self.seed, false);
        push_kv_str(
            &mut out,
            "available_fidelity",
            self.available_fidelity.as_str(),
            false,
        );
        push_kv_str(
            &mut out,
            "calibration_status",
            self.calibration_status.as_str(),
            false,
        );
        push_kv_str(
            &mut out,
            "observation_kind",
            self.observation_kind.as_str(),
            false,
        );
        push_kv_str(
            &mut out,
            "fee_policy",
            match self.fee_policy {
                FeePolicyVersion::LegacyShare20V1 => "legacy-share-20-v1",
FeePolicyVersion::BoundRulesV1 => "bound-rules-v1",
                FeePolicyVersion::NseCashIntradayEstimate2026V1 => {
                    "nse-cash-intraday-estimate-2026-12-v1"
                }
            },
            false,
        );
        push_kv_str(&mut out, "disclaimer", &self.disclaimer, false);
        out.push_str(",\"results\":[");
        for (i, r) in self.results.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push('{');
            push_kv_str(&mut out, "profile_id", r.profile_id.as_str(), true);
            push_kv_str(&mut out, "queue_model", r.queue_model.as_str(), false);
            push_kv_str(
                &mut out,
                "calibration_status",
                r.calibration_status.as_str(),
                false,
            );
            push_kv_num(&mut out, "fill_count", r.fills.len(), false);
            push_kv_num(&mut out, "total_filled_qty", r.total_filled_qty.0, false);
            push_kv_num(&mut out, "total_fees_paise", r.total_fees.0, false);
            push_kv_num(
                &mut out,
                "total_impact_centi_bps",
                r.total_impact_centi_bps,
                false,
            );
            push_kv_num(
                &mut out,
                "spread_fallback_count",
                r.spread_fallback_count,
                false,
            );
            push_kv_num(&mut out, "ending_cash_paise", r.ending_cash.0, false);
            push_kv_str(&mut out, "digest_hex", &r.digest_hex, false);
            out.push_str(",\"ending_positions\":{");
            for (k_idx, (sym, qty)) in r.ending_positions.iter().enumerate() {
                push_kv_num(&mut out, sym, qty.0, k_idx == 0);
            }
            out.push_str("},\"remaining_by_order\":{");
            for (k_idx, (oid, qty)) in r.remaining_by_order.iter().enumerate() {
                push_kv_num(&mut out, &oid.to_string(), qty.0, k_idx == 0);
            }
            out.push_str("},\"fills\":[");
            for (j, f) in r.fills.iter().enumerate() {
                if j > 0 {
                    out.push(',');
                }
                out.push('{');
                push_kv_num(&mut out, "order_id", f.order_id, true);
                push_kv_str(&mut out, "symbol", &f.symbol, false);
                push_kv_str(
                    &mut out,
                    "side",
                    match f.side {
                        Side::Buy => "BUY",
                        Side::Sell => "SELL",
                    },
                    false,
                );
                push_kv_num(&mut out, "fill_price_paise", f.fill_price.0, false);
                push_kv_num(&mut out, "filled_qty", f.filled_qty.0, false);
                push_kv_num(&mut out, "remaining_qty", f.remaining_qty.0, false);
                push_kv_num(&mut out, "fee_paise", f.fee.0, false);
                push_kv_num(&mut out, "impact_centi_bps", f.impact_centi_bps, false);
                out.push_str(",\"spread_fallback_applied\":");
                out.push_str(if f.spread_fallback_applied {
                    "true"
                } else {
                    "false"
                });
                push_kv_num(&mut out, "timestamp_ns", f.timestamp_ns, false);
                out.push('}');
            }
            out.push_str("]}");
        }
        out.push_str("]}");
        out
    }
}

struct ActiveOrderState {
    order: CalibrationOrder,
    remaining_qty: i64,
    queue_ahead_scaled: i128,
    fee_progress: FeeProgress,
}

/// Deterministic, stateless calibration execution engine.
pub struct CalibrationEngine;

impl CalibrationEngine {
    pub fn run(
        profile: &CalibrationProfile,
        scenario: &CalibrationScenario,
        seed: u64,
    ) -> Result<CalibrationProfileResult, CalibrationError> {
        if scenario.trading_mode.allows_live_order_submission() {
            return Err(CalibrationError::LiveExecutionForbidden);
        }
        if !scenario.trading_mode.allows_paper_simulation() {
            return Err(CalibrationError::SimulationForbidden(scenario.trading_mode));
        }
        profile.validate_against_fidelity(
            scenario.claimed_fidelity,
            scenario.available_fidelity,
        )?;
        if scenario.adv_qty.0 <= 0 {
            return Err(CalibrationError::InvalidAdv(scenario.adv_qty.0));
        }
        if scenario.initial_cash.0 < 0 {
            return Err(CalibrationError::InvalidCash(scenario.initial_cash.0));
        }
        for qty in scenario.initial_positions.values() {
            if qty.0 < 0 {
                return Err(CalibrationError::InvalidQty(qty.0));
            }
        }

        // Validate events fail-closed before processing.
        let mut prev_ts: Option<u64> = None;
        for ev in &scenario.events {
            if ev.symbol().is_empty() {
                return Err(CalibrationError::EmptySymbol);
            }
            let ts = ev.timestamp_ns();
            if let Some(prev) = prev_ts {
                if ts < prev {
                    return Err(CalibrationError::TimestampRegression {
                        previous_ns: prev,
                        current_ns: ts,
                    });
                }
            }
            prev_ts = Some(ts);
            if let Some(cutoff) = scenario.decision_cutoff_ts_ns {
                if ts > cutoff {
                    return Err(CalibrationError::LookAheadViolation {
                        event_ts_ns: ts,
                        cutoff_ts_ns: cutoff,
                    });
                }
            }
            match ev {
                CalibrationEvent::OhlcvBar {
                    close_price,
                    available_qty,
                    ..
                } => {
                    if close_price.0 <= 0 {
                        return Err(CalibrationError::InvalidPrice(close_price.0));
                    }
                    if available_qty.0 < 0 {
                        return Err(CalibrationError::InvalidQty(available_qty.0));
                    }
                }
                CalibrationEvent::L1Quote {
                    symbol,
                    bid_price,
                    bid_qty,
                    ask_price,
                    ask_qty,
                    timestamp_ns,
                } => {
                    if scenario.available_fidelity < FidelityTier::L1 {
                        return Err(CalibrationError::InsufficientFidelity {
                            claimed: FidelityTier::L1,
                            available: scenario.available_fidelity,
                        });
                    }
                    if bid_price.0 <= 0 {
                        return Err(CalibrationError::InvalidPrice(bid_price.0));
                    }
                    if ask_price.0 <= 0 {
                        return Err(CalibrationError::InvalidPrice(ask_price.0));
                    }
                    if bid_qty.0 < 0 {
                        return Err(CalibrationError::InvalidQty(bid_qty.0));
                    }
                    if ask_qty.0 < 0 {
                        return Err(CalibrationError::InvalidQty(ask_qty.0));
                    }
                    if bid_price.0 > ask_price.0 {
                        return Err(CalibrationError::CrossedQuote {
                            symbol: symbol.clone(),
                            bid_paise: bid_price.0,
                            ask_paise: ask_price.0,
                            timestamp_ns: *timestamp_ns,
                        });
                    }
                }
                CalibrationEvent::L2CancelAtLevel {
                    price, cancel_qty, ..
                } => {
                    if scenario.available_fidelity < FidelityTier::L2 {
                        return Err(CalibrationError::InsufficientFidelity {
                            claimed: FidelityTier::L2,
                            available: scenario.available_fidelity,
                        });
                    }
                    if price.0 <= 0 {
                        return Err(CalibrationError::InvalidPrice(price.0));
                    }
                    if cancel_qty.0 < 0 {
                        return Err(CalibrationError::InvalidQty(cancel_qty.0));
                    }
                }
                CalibrationEvent::L2AggressorTrade { price, qty, .. } => {
                    if scenario.available_fidelity < FidelityTier::L2 {
                        return Err(CalibrationError::InsufficientFidelity {
                            claimed: FidelityTier::L2,
                            available: scenario.available_fidelity,
                        });
                    }
                    if price.0 <= 0 {
                        return Err(CalibrationError::InvalidPrice(price.0));
                    }
                    if qty.0 < 0 {
                        return Err(CalibrationError::InvalidQty(qty.0));
                    }
                }
                CalibrationEvent::OvernightGap {
                    post_gap_price,
                    available_qty,
                    ..
                } => {
                    if post_gap_price.0 <= 0 {
                        return Err(CalibrationError::InvalidPrice(post_gap_price.0));
                    }
                    if available_qty.0 < 0 {
                        return Err(CalibrationError::InvalidQty(available_qty.0));
                    }
                }
            }
        }

        // Validate orders and initialize active state.
        let mut seen_ids = std::collections::BTreeSet::new();
        let mut active: Vec<ActiveOrderState> = Vec::with_capacity(scenario.orders.len());
        for order in &scenario.orders {
            if !seen_ids.insert(order.order_id) {
                return Err(CalibrationError::DuplicateOrderId(order.order_id));
            }
            if order.symbol.is_empty() {
                return Err(CalibrationError::EmptySymbol);
            }
            if order.qty.0 <= 0 {
                return Err(CalibrationError::InvalidQty(order.qty.0));
            }
            if let Some(cutoff) = scenario.decision_cutoff_ts_ns {
                if order.submit_ts_ns > cutoff {
                    return Err(CalibrationError::LookAheadViolation {
                        event_ts_ns: order.submit_ts_ns,
                        cutoff_ts_ns: cutoff,
                    });
                }
            }
            let queue_ahead_scaled = match &order.kind {
                CalibrationOrderKind::PassiveLimit {
                    limit_price,
                    initial_queue_ahead,
                } => {
                    if limit_price.0 <= 0 {
                        return Err(CalibrationError::InvalidPrice(limit_price.0));
                    }
                    if initial_queue_ahead.0 < 0 {
                        return Err(CalibrationError::InvalidQty(initial_queue_ahead.0));
                    }
                    (initial_queue_ahead.0 as i128)
                        .checked_mul(QUEUE_SCALE)
                        .ok_or(CalibrationError::Overflow("queue ahead scale"))?
                }
                CalibrationOrderKind::StopLoss { trigger_price } => {
                    if trigger_price.0 <= 0 {
                        return Err(CalibrationError::InvalidPrice(trigger_price.0));
                    }
                    0
                }
                CalibrationOrderKind::AggressiveMarket => 0,
            };
            active.push(ActiveOrderState {
                order: order.clone(),
                remaining_qty: order.qty.0,
                queue_ahead_scaled,
                fee_progress: FeeProgress::default(),
            });
        }

        // Deterministic priority order: submit timestamp, initial queue position, order_id.
        active.sort_by_key(|st| {
            (
                st.order.submit_ts_ns,
                st.queue_ahead_scaled,
                st.order.order_id,
            )
        });

        let mut cash = scenario.initial_cash;
        let mut positions = scenario.initial_positions.clone();
        let mut fills: Vec<CalibrationFill> = Vec::new();
        let mut total_fees = Money::ZERO;
        let mut total_filled_qty: i64 = 0;
        let mut total_impact_centi_bps: u64 = 0;
        let mut spread_fallback_count: u64 = 0;

        for ev in &scenario.events {
            let ev_ts = ev.timestamp_ns();
            let ev_sym = ev.symbol();

            match ev {
                CalibrationEvent::OhlcvBar {
                    close_price,
                    available_qty,
                    ..
                } => {
                    let mut depth_left = available_qty.0;
                    for st in &mut active {
                        if st.remaining_qty <= 0
                            || st.order.symbol != ev_sym
                            || ev_ts < st.order.submit_ts_ns.saturating_add(profile.latency_ns)
                            || depth_left <= 0
                        {
                            continue;
                        }
                        if matches!(st.order.kind, CalibrationOrderKind::AggressiveMarket) {
                            let fill_qty = st.remaining_qty.min(depth_left);
                            // OHLCV has no bid/ask book -> apply fallback half-spread ONCE.
                            let with_spread = apply_adverse_bps(
                                *close_price,
                                st.order.side,
                                profile.half_spread_fallback_bps,
                            )?;
                            let impact = square_root_impact_centi_bps(
                                profile.impact_y_tenths,
                                scenario.sigma_daily_bps,
                                Qty(fill_qty),
                                scenario.adv_qty,
                            )?;
                            let fill_price =
                                apply_adverse_centi_bps(with_spread, st.order.side, impact)?;
                            let (next_cash, _, fee_paid) = apply_fill_accounting(
                                cash,
                                &mut positions,
                                scenario.fee_policy,
                                st.order.side,
                                &st.order.symbol,
                                fill_price,
                                Qty(fill_qty),
                                &mut st.fee_progress,
                            )?;
                            cash = next_cash;
                            st.remaining_qty -= fill_qty;
                            depth_left -= fill_qty;
                            total_fees = total_fees
                                .checked_add(fee_paid)
                                .ok_or(CalibrationError::Overflow("total fees"))?;
                            total_filled_qty = total_filled_qty
                                .checked_add(fill_qty)
                                .ok_or(CalibrationError::Overflow("total filled qty"))?;
                            total_impact_centi_bps = total_impact_centi_bps
                                .checked_add(impact)
                                .ok_or(CalibrationError::Overflow("total impact"))?;
                            spread_fallback_count = spread_fallback_count.saturating_add(1);
                            fills.push(CalibrationFill {
                                classification: EventClassification::SIMULATION_ONLY,
                                order_id: st.order.order_id,
                                symbol: st.order.symbol.clone(),
                                side: st.order.side,
                                fill_price,
                                filled_qty: Qty(fill_qty),
                                remaining_qty: Qty(st.remaining_qty),
                                fee: fee_paid,
                                impact_centi_bps: impact,
                                spread_fallback_applied: true,
                                timestamp_ns: ev_ts,
                            });
                        }
                    }
                }
                CalibrationEvent::L1Quote {
                    bid_price,
                    bid_qty,
                    ask_price,
                    ask_qty,
                    ..
                } => {
                    let mut ask_left = ask_qty.0;
                    let mut bid_left = bid_qty.0;
                    for st in &mut active {
                        if st.remaining_qty <= 0
                            || st.order.symbol != ev_sym
                            || ev_ts < st.order.submit_ts_ns.saturating_add(profile.latency_ns)
                        {
                            continue;
                        }
                        if matches!(st.order.kind, CalibrationOrderKind::AggressiveMarket) {
                            let (touch_price, avail) = match st.order.side {
                                Side::Buy => (*ask_price, &mut ask_left),
                                Side::Sell => (*bid_price, &mut bid_left),
                            };
                            if *avail <= 0 {
                                continue;
                            }
                            let fill_qty = st.remaining_qty.min(*avail);
                            // L1/L2 already provides bid/ask: NEVER add fallback spread (no double-counting).
                            let impact = square_root_impact_centi_bps(
                                profile.impact_y_tenths,
                                scenario.sigma_daily_bps,
                                Qty(fill_qty),
                                scenario.adv_qty,
                            )?;
                            let fill_price =
                                apply_adverse_centi_bps(touch_price, st.order.side, impact)?;
                            let (next_cash, _, fee_paid) = apply_fill_accounting(
                                cash,
                                &mut positions,
                                scenario.fee_policy,
                                st.order.side,
                                &st.order.symbol,
                                fill_price,
                                Qty(fill_qty),
                                &mut st.fee_progress,
                            )?;
                            cash = next_cash;
                            st.remaining_qty -= fill_qty;
                            *avail -= fill_qty;
                            total_fees = total_fees
                                .checked_add(fee_paid)
                                .ok_or(CalibrationError::Overflow("total fees"))?;
                            total_filled_qty = total_filled_qty
                                .checked_add(fill_qty)
                                .ok_or(CalibrationError::Overflow("total filled qty"))?;
                            total_impact_centi_bps = total_impact_centi_bps
                                .checked_add(impact)
                                .ok_or(CalibrationError::Overflow("total impact"))?;
                            fills.push(CalibrationFill {
                                classification: EventClassification::SIMULATION_ONLY,
                                order_id: st.order.order_id,
                                symbol: st.order.symbol.clone(),
                                side: st.order.side,
                                fill_price,
                                filled_qty: Qty(fill_qty),
                                remaining_qty: Qty(st.remaining_qty),
                                fee: fee_paid,
                                impact_centi_bps: impact,
                                spread_fallback_applied: false,
                                timestamp_ns: ev_ts,
                            });
                        }
                    }
                }
                // Resting-order acknowledgment semantics: `submit_ts_ns` is when the
                // passive order is already resting on the book; `profile.latency_ns`
                // applies to newly submitted aggressive market-crossing orders.
                CalibrationEvent::L2CancelAtLevel {
                    side,
                    price,
                    cancel_qty,
                    ..
                } => {
                    for st in &mut active {
                        if st.remaining_qty <= 0
                            || st.order.symbol != ev_sym
                            || st.order.side != *side
                            || ev_ts < st.order.submit_ts_ns
                        {
                            continue;
                        }
                        if let CalibrationOrderKind::PassiveLimit { limit_price, .. } =
                            &st.order.kind
                        {
                            if limit_price != price {
                                continue;
                            }
                            match profile.queue_model {
                                QueueModel::NoneAggressiveOnly | QueueModel::RiskAdverse => {
                                    // Pessimistically assume cancellations happen behind us first.
                                }
                                QueueModel::ProbQueueLinear => {
                                    let self_scaled = (st.remaining_qty as i128) * QUEUE_SCALE;
                                    let total_virtual = st
                                        .queue_ahead_scaled
                                        .checked_add(self_scaled)
                                        .ok_or(CalibrationError::Overflow("virtual queue size"))?;
                                    if total_virtual > 0 && st.queue_ahead_scaled > 0 {
                                        let cancel_scaled = (cancel_qty.0 as i128) * QUEUE_SCALE;
                                        let effective_cancel = cancel_scaled.min(total_virtual);
                                        let ahead_removed = st
                                            .queue_ahead_scaled
                                            .checked_mul(effective_cancel)
                                            .ok_or(CalibrationError::Overflow("cancel apportion"))?
                                            / total_virtual;
                                        st.queue_ahead_scaled =
                                            (st.queue_ahead_scaled - ahead_removed).max(0);
                                    }
                                }
                            }
                        }
                    }
                }
                // Resting-order acknowledgment semantics: `submit_ts_ns` is when the
                // passive order is already resting on the book; `profile.latency_ns`
                // applies to newly submitted aggressive market-crossing orders.
                CalibrationEvent::L2AggressorTrade {
                    aggressor_side,
                    price,
                    qty,
                    ..
                } => {
                    let mut aggr_scaled = (qty.0 as i128) * QUEUE_SCALE;
                    for st in &mut active {
                        if st.remaining_qty <= 0
                            || st.order.symbol != ev_sym
                            || aggr_scaled <= 0
                            || ev_ts < st.order.submit_ts_ns
                        {
                            continue;
                        }
                        // A passive Buy fills against a Sell aggressor; a passive Sell against a Buy aggressor.
                        let matches_side = matches!(
                            (st.order.side, *aggressor_side),
                            (Side::Buy, Side::Sell) | (Side::Sell, Side::Buy)
                        );
                        if !matches_side {
                            continue;
                        }
                        if let CalibrationOrderKind::PassiveLimit { limit_price, .. } =
                            &st.order.kind
                        {
                            if limit_price != price {
                                continue;
                            }
                            if profile.queue_model == QueueModel::NoneAggressiveOnly {
                                continue;
                            }
                            if st.queue_ahead_scaled >= aggr_scaled {
                                st.queue_ahead_scaled -= aggr_scaled;
                                aggr_scaled = 0;
                            } else {
                                let surplus = aggr_scaled - st.queue_ahead_scaled;
                                st.queue_ahead_scaled = 0;
                                let max_fill_whole = (surplus / QUEUE_SCALE) as i64;
                                if max_fill_whole > 0 {
                                    let fill_qty = st.remaining_qty.min(max_fill_whole);
                                    let (next_cash, _, fee_paid) = apply_fill_accounting(
                                        cash,
                                        &mut positions,
                                        scenario.fee_policy,
                                        st.order.side,
                                        &st.order.symbol,
                                        *limit_price,
                                        Qty(fill_qty),
                                        &mut st.fee_progress,
                                    )?;
                                    cash = next_cash;
                                    st.remaining_qty -= fill_qty;
                                    aggr_scaled = surplus - (fill_qty as i128) * QUEUE_SCALE;
                                    total_fees = total_fees
                                        .checked_add(fee_paid)
                                        .ok_or(CalibrationError::Overflow("total fees"))?;
                                    total_filled_qty = total_filled_qty
                                        .checked_add(fill_qty)
                                        .ok_or(CalibrationError::Overflow("total filled qty"))?;
                                    fills.push(CalibrationFill {
                                        classification: EventClassification::SIMULATION_ONLY,
                                        order_id: st.order.order_id,
                                        symbol: st.order.symbol.clone(),
                                        side: st.order.side,
                                        fill_price: *limit_price,
                                        filled_qty: Qty(fill_qty),
                                        remaining_qty: Qty(st.remaining_qty),
                                        fee: fee_paid,
                                        impact_centi_bps: 0,
                                        spread_fallback_applied: false,
                                        timestamp_ns: ev_ts,
                                    });
                                } else {
                                    aggr_scaled = surplus;
                                }
                            }
                        }
                    }
                }
                // Resting-order acknowledgment semantics: stop-loss orders submitted
                // prior to the overnight gap (`submit_ts_ns <= ev_ts`) trigger and
                // execute strictly at the post-gap equilibrium price (or worse).
                CalibrationEvent::OvernightGap {
                    post_gap_price,
                    available_qty,
                    ..
                } => {
                    let mut depth_left = available_qty.0;
                    for st in &mut active {
                        if st.remaining_qty <= 0
                            || st.order.symbol != ev_sym
                            || depth_left <= 0
                            || ev_ts < st.order.submit_ts_ns
                        {
                            continue;
                        }
                        if let CalibrationOrderKind::StopLoss { trigger_price } = &st.order.kind {
                            let triggered = match st.order.side {
                                Side::Sell => post_gap_price.0 <= trigger_price.0,
                                Side::Buy => post_gap_price.0 >= trigger_price.0,
                            };
                            if triggered {
                                let fill_qty = st.remaining_qty.min(depth_left);
                                // Fill strictly at post-gap equilibrium price (or worse), NEVER trigger_price.
                                let fill_price = apply_adverse_bps(
                                    *post_gap_price,
                                    st.order.side,
                                    profile.gap_slippage_extra_bps,
                                )?;
                                let (next_cash, _, fee_paid) = apply_fill_accounting(
                                    cash,
                                    &mut positions,
                                    scenario.fee_policy,
                                    st.order.side,
                                    &st.order.symbol,
                                    fill_price,
                                    Qty(fill_qty),
                                    &mut st.fee_progress,
                                )?;
                                cash = next_cash;
                                st.remaining_qty -= fill_qty;
                                depth_left -= fill_qty;
                                total_fees = total_fees
                                    .checked_add(fee_paid)
                                    .ok_or(CalibrationError::Overflow("total fees"))?;
                                total_filled_qty = total_filled_qty
                                    .checked_add(fill_qty)
                                    .ok_or(CalibrationError::Overflow("total filled qty"))?;
                                fills.push(CalibrationFill {
                                    classification: EventClassification::SIMULATION_ONLY,
                                    order_id: st.order.order_id,
                                    symbol: st.order.symbol.clone(),
                                    side: st.order.side,
                                    fill_price,
                                    filled_qty: Qty(fill_qty),
                                    remaining_qty: Qty(st.remaining_qty),
                                    fee: fee_paid,
                                    impact_centi_bps: (profile.gap_slippage_extra_bps as u64) * 100,
                                    spread_fallback_applied: false,
                                    timestamp_ns: ev_ts,
                                });
                            }
                        }
                    }
                }
            }
        }

        let mut remaining_by_order = BTreeMap::new();
        for st in &active {
            remaining_by_order.insert(st.order.order_id, Qty(st.remaining_qty));
        }

        let digest_hex = compute_result_digest(
            profile,
            seed,
            scenario.available_fidelity,
            scenario.fee_policy,
            &fills,
            cash,
            &positions,
            total_fees,
            total_impact_centi_bps,
        );

        Ok(CalibrationProfileResult {
            classification: EventClassification::SIMULATION_ONLY,
            profile_id: profile.id,
            seed,
            available_fidelity: scenario.available_fidelity,
            calibration_status: profile.status,
            observation_kind: profile.observation_kind,
            fee_policy: scenario.fee_policy,
            queue_model: profile.queue_model,
            fills,
            remaining_by_order,
            ending_cash: cash,
            ending_positions: positions,
            total_filled_qty: Qty(total_filled_qty),
            total_fees,
            total_impact_centi_bps,
            spread_fallback_count,
            digest_hex,
        })
    }

    /// Runs the three standard reproducible profiles (`Baseline`, `Conservative`,
    /// `Stressed`) on the same scenario and seed.
    pub fn compare_profiles(
        scenario: &CalibrationScenario,
        seed: u64,
    ) -> Result<CalibrationComparisonReport, CalibrationError> {
        let profiles = [
            CalibrationProfile::baseline(),
            CalibrationProfile::conservative(),
            CalibrationProfile::stressed(),
        ];
        let mut results = Vec::with_capacity(profiles.len());
        for p in &profiles {
            results.push(Self::run(p, scenario, seed)?);
        }
        Ok(CalibrationComparisonReport {
            schema: "tide-v6-calibration-report/1".to_string(),
            classification: EventClassification::SIMULATION_ONLY,
            trading_mode: scenario.trading_mode,
            scenario_id: scenario.scenario_id.clone(),
            seed,
            available_fidelity: scenario.available_fidelity,
            calibration_status: CalibrationStatus::Uncalibrated,
            observation_kind: ObservationKind::Estimated,
            fee_policy: scenario.fee_policy,
            disclaimer: "SIMULATION_ONLY / UNCALIBRATED: Synthetic stress profiles are for sensitivity testing, not live execution guarantees or profitability claims.".to_string(),
            results,
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_fill_accounting(
    cash: Money,
    positions: &mut BTreeMap<String, Qty>,
    fee_policy: FeePolicyVersion,
    side: Side,
    symbol: &str,
    price: Price,
    qty: Qty,
    progress: &mut FeeProgress,
) -> Result<(Money, Qty, Money), CalibrationError> {
    let (next_progress, fee_breakdown): (FeeProgress, FeeBreakdown) = fee_policy
        .preview_fill(side, *progress, price, qty)
        .ok_or(CalibrationError::Overflow("fee preview"))?;
    let fee_paid = fee_breakdown
        .total()
        .ok_or(CalibrationError::Overflow("fee total"))?;
    let notional = price
        .checked_mul_qty_money(qty)
        .ok_or(CalibrationError::Overflow("notional multiply"))?;

    let (next_cash, next_pos) = match side {
        Side::Buy => {
            let total_debit = notional
                .checked_add(fee_paid)
                .ok_or(CalibrationError::Overflow("buy total debit"))?;
            if cash.0 < total_debit.0 {
                return Err(CalibrationError::InsufficientCash {
                    required_paise: total_debit.0,
                    available_paise: cash.0,
                });
            }
            let updated_cash = cash
                .checked_sub(total_debit)
                .ok_or(CalibrationError::Overflow("cash sub"))?;
            let cur = positions.get(symbol).copied().unwrap_or(Qty::ZERO);
            let updated_pos = cur
                .checked_add(qty)
                .ok_or(CalibrationError::Overflow("position add"))?;
            positions.insert(symbol.to_string(), updated_pos);
            (updated_cash, updated_pos)
        }
        Side::Sell => {
            let cur = positions.get(symbol).copied().unwrap_or(Qty::ZERO);
            if cur.0 < qty.0 {
                return Err(CalibrationError::NegativeInventory {
                    symbol: symbol.to_string(),
                    attempted_qty: qty.0,
                    available_qty: cur.0,
                });
            }
            let net_credit = notional
                .checked_sub(fee_paid)
                .ok_or(CalibrationError::Overflow("sell net credit"))?;
            let updated_cash = cash
                .checked_add(net_credit)
                .ok_or(CalibrationError::Overflow("cash add"))?;
            if updated_cash.0 < 0 {
                return Err(CalibrationError::InsufficientCash {
                    required_paise: fee_paid.0.saturating_sub(notional.0),
                    available_paise: cash.0,
                });
            }
            let updated_pos = cur
                .checked_sub(qty)
                .ok_or(CalibrationError::Overflow("position sub"))?;
            positions.insert(symbol.to_string(), updated_pos);
            (updated_cash, updated_pos)
        }
    };
    *progress = next_progress;
    Ok((next_cash, next_pos, fee_paid))
}

#[allow(clippy::too_many_arguments)]
fn compute_result_digest(
    profile: &CalibrationProfile,
    seed: u64,
    fidelity: FidelityTier,
    fee_policy: FeePolicyVersion,
    fills: &[CalibrationFill],
    ending_cash: Money,
    ending_positions: &BTreeMap<String, Qty>,
    total_fees: Money,
    total_impact_centi_bps: u64,
) -> String {
    let mut h = Fnv1a64::new();
    h.write_str(profile.id.as_str());
    h.write_u64(seed);
    h.write_str(fidelity.as_str());
    h.write_str(profile.status.as_str());
    h.write_str(profile.queue_model.as_str());
    h.write_str(match fee_policy {
        FeePolicyVersion::LegacyShare20V1 => "legacy",
FeePolicyVersion::BoundRulesV1 => "bound_v1",
        FeePolicyVersion::NseCashIntradayEstimate2026V1 => "nse2026",
    });
    h.write_u64(fills.len() as u64);
    for f in fills {
        h.write_u64(f.order_id);
        h.write_str(&f.symbol);
        h.write_u64(match f.side {
            Side::Buy => 1,
            Side::Sell => 2,
        });
        h.write_u64(f.fill_price.0 as u64);
        h.write_u64(f.filled_qty.0 as u64);
        h.write_u64(f.remaining_qty.0 as u64);
        h.write_u64(f.fee.0 as u64);
        h.write_u64(f.impact_centi_bps);
        h.write_u64(if f.spread_fallback_applied { 1 } else { 0 });
        h.write_u64(f.timestamp_ns);
    }
    h.write_u64(ending_cash.0 as u64);
    for (sym, qty) in ending_positions {
        h.write_str(sym);
        h.write_u64(qty.0 as u64);
    }
    h.write_u64(total_fees.0 as u64);
    h.write_u64(total_impact_centi_bps);
    format!("{:016x}", h.finish())
}

struct Fnv1a64(u64);

impl Fnv1a64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;

    const fn new() -> Self {
        Self(Self::OFFSET_BASIS)
    }

    fn write_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(Self::PRIME);
        }
    }

    fn write_str(&mut self, s: &str) {
        self.write_bytes(s.as_bytes());
        self.write_bytes(&[0xff]);
    }

    fn write_u64(&mut self, v: u64) {
        self.write_bytes(&v.to_le_bytes());
    }

    const fn finish(&self) -> u64 {
        self.0
    }
}

fn push_escaped_json_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn push_kv_str(out: &mut String, key: &str, val: &str, first: bool) {
    if !first {
        out.push(',');
    }
    push_escaped_json_str(out, key);
    out.push(':');
    push_escaped_json_str(out, val);
}

fn push_kv_num(out: &mut String, key: &str, val: impl fmt::Display, first: bool) {
    if !first {
        out.push(',');
    }
    push_escaped_json_str(out, key);
    out.push(':');
    out.push_str(&val.to_string());
}
