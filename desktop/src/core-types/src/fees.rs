//! Versioned integer fee policies for one NSE cash-equity paper order.
//! The original legacy fee remains the default. An estimated fee policy must
//! be bound to a new simulated order explicitly.
use crate::rules::EffectiveDate;
use crate::{simulated_fee_for_qty, Money, Price, Qty, Side};
use serde::{Deserialize, Serialize};

const RATE_SCALE: i128 = 10_000_000;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum FeePolicyVersion {
    /// The accepted desktop plumbing/accounting fixture: 20 paise per share.
    #[serde(rename = "legacy-share-20-v1")]
    #[default]
    LegacyShare20V1,
    /// Estimated intraday NSE cash-equity charges reviewed against primary sources
    /// on 2026-12-22:
    /// - `SEBI/HO/MRD/TPD-1/P/CIR/2024/92` & `NSE/FA/64232` (eff. 2024-10-01):
    ///   `0.00297%` exchange transaction charge + `0.0001%` IPFT = `0.00307%` (`307` at `RATE_SCALE=10_000_000`).
    /// - Finance Act (No. 2) 2024 & Finance Act 2026: equity intraday STT `0.025%` sell-side
    ///   (and equity delivery `0.1%` both sides) remain unchanged; only F&O STT changed.
    /// No broker contract-note validation is claimed.
    #[serde(rename = "nse-cash-intraday-estimate-2026-12-v1")]
    NseCashIntradayEstimate2026V1,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct FeeBreakdown {
    pub compatibility: Money,
    pub brokerage: Money,
    pub exchange: Money,
    pub sebi: Money,
    pub stt: Money,
    pub stamp: Money,
    pub gst: Money,
}
impl FeeBreakdown {
    pub fn total(self) -> Option<Money> {
        [
            self.compatibility,
            self.brokerage,
            self.exchange,
            self.sebi,
            self.stt,
            self.stamp,
            self.gst,
        ]
        .into_iter()
        .try_fold(Money::ZERO, Money::checked_add)
    }
    fn delta(self, previous: Self) -> Option<Self> {
        let sub =
            |current: Money, prior: Money| current.checked_sub(prior).filter(|money| money.0 >= 0);
        Some(Self {
            compatibility: sub(self.compatibility, previous.compatibility)?,
            brokerage: sub(self.brokerage, previous.brokerage)?,
            exchange: sub(self.exchange, previous.exchange)?,
            sebi: sub(self.sebi, previous.sebi)?,
            stt: sub(self.stt, previous.stt)?,
            stamp: sub(self.stamp, previous.stamp)?,
            gst: sub(self.gst, previous.gst)?,
        })
    }
}

/// Authoritative order progress must be supplied from the OMS transaction;
/// this pure calculation has no account/order write authority.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct FeeProgress {
    pub executed_qty: Qty,
    pub turnover: Money,
}

impl FeePolicyVersion {
    /// Charge each component to the nearest paise, half up. The estimated
    /// brokerage cap is applied once to cumulative per-order turnover. GST is
    /// calculated on the unrounded taxable base; IPFT is included in the
    /// published exchange rate and is not added again. The original lab's
    /// round-once model remains a distinct compatibility oracle.
    pub fn cumulative_fee(self, side: Side, progress: FeeProgress) -> Option<FeeBreakdown> {
        if progress.executed_qty.0 < 0
            || progress.turnover.0 < progress.executed_qty.0
            || (progress.executed_qty.0 == 0 && progress.turnover.0 != 0)
        {
            return None;
        }
        if self == Self::LegacyShare20V1 {
            return Some(FeeBreakdown {
                compatibility: simulated_fee_for_qty(progress.executed_qty)?,
                ..Default::default()
            });
        }
        let turnover = i128::from(progress.turnover.0);
        let brokerage = (turnover * 10_000).min(2_000 * RATE_SCALE);
        let exchange = turnover * 307;
        let sebi = turnover * 10;
        let stt = if side == Side::Sell {
            turnover * 2500
        } else {
            0
        };
        let stamp = if side == Side::Buy { turnover * 300 } else { 0 };
        let gst = (brokerage + exchange) * 18;
        Some(FeeBreakdown {
            compatibility: Money::ZERO,
            brokerage: round_paise(brokerage, RATE_SCALE)?,
            exchange: round_paise(exchange, RATE_SCALE)?,
            sebi: round_paise(sebi, RATE_SCALE)?,
            stt: round_paise(stt, RATE_SCALE)?,
            stamp: round_paise(stamp, RATE_SCALE)?,
            gst: round_paise(gst, RATE_SCALE * 100)?,
        })
    }

    /// Pure split-fill preview. Only the incremental cumulative difference is
    /// charged; callers must commit both progress and finance effects atomically
    /// and independently deduplicate fill identity before this calculation.
    pub fn preview_fill(
        self,
        side: Side,
        prior: FeeProgress,
        price: Price,
        qty: Qty,
    ) -> Option<(FeeProgress, FeeBreakdown)> {
        if qty.0 <= 0 || price.0 <= 0 {
            return None;
        }
        let previous = self.cumulative_fee(side, prior)?;
        let next = FeeProgress {
            executed_qty: Qty(prior.executed_qty.0.checked_add(qty.0)?),
            turnover: prior
                .turnover
                .checked_add(price.checked_mul_qty_money(qty)?)?,
        };
        let incremental = self.cumulative_fee(side, next)?.delta(previous)?;
        incremental.total()?;
        Some((next, incremental))
    }

    /// Entire new buy order at its worst allowable price: reserve both
    /// consideration and the cumulative charge. Never subtract spread twice.
    pub fn buy_reservation(self, cap: Price, qty: Qty) -> Option<Money> {
        if qty.0 <= 0 {
            return None;
        }
        self.remaining_buy_reservation(FeeProgress::default(), cap, qty)
    }

    /// Remaining buy exposure at the order's limit after actual fills, allowing
    /// only the uncharged portion of the cumulative fee. Completed orders hold
    /// zero reserve. This requires all executed prices to be at or below `cap`.
    pub fn remaining_buy_reservation(
        self,
        progress: FeeProgress,
        cap: Price,
        remaining_qty: Qty,
    ) -> Option<Money> {
        if cap.0 <= 0 || remaining_qty.0 < 0 {
            return None;
        }
        let executed_at_cap = i128::from(cap.0) * i128::from(progress.executed_qty.0);
        if i128::from(progress.turnover.0) > executed_at_cap {
            return None;
        }
        let charged = self.cumulative_fee(Side::Buy, progress)?;
        let remaining_turnover = cap.checked_mul_qty_money(remaining_qty)?;
        let final_fee = self
            .cumulative_fee(
                Side::Buy,
                FeeProgress {
                    executed_qty: Qty(progress.executed_qty.0.checked_add(remaining_qty.0)?),
                    turnover: progress.turnover.checked_add(remaining_turnover)?,
                },
            )?;
        remaining_turnover.checked_add(final_fee.delta(charged)?.total()?)
    }
}

fn round_paise(numerator: i128, denominator: i128) -> Option<Money> {
    if numerator < 0 || denominator <= 0 {
        return None;
    }
    i64::try_from(numerator.checked_add(denominator / 2)? / denominator)
        .ok()
        .map(Money)
}

/// Fail-closed status code returned whenever a charge rule is absent,
/// unverified, malformed, ambiguous, or lacks valid source provenance.
pub const FEE_MODEL_UNVERIFIED: &str = "FEE_MODEL_UNVERIFIED";

/// Exchange venue identifier for versioned statutory/exchange charge rules.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ChargeExchange {
    Nse,
    Bse,
}

/// Market segment identifier for versioned charge rules.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ChargeSegment {
    EquityCash,
    EquityDerivatives,
    CurrencyDerivatives,
    CommodityDerivatives,
}

/// Instrument classification for versioned charge rules.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum InstrumentClass {
    EquityIntraday,
    EquityDelivery,
    Futures,
    Options,
    ExchangeTradedFund,
    Other,
}

/// Side applicability declared by a verified charge rule.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ChargeSideScope {
    BuyOnly,
    SellOnly,
    BothSides,
}

impl ChargeSideScope {
    pub const fn applies_to(self, side: Side) -> bool {
        match (self, side) {
            (Self::BothSides, _) => true,
            (Self::BuyOnly, Side::Buy) => true,
            (Self::SellOnly, Side::Sell) => true,
            _ => false,
        }
    }
}

/// Calculation base to which a rule's exact rational rate is applied.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ChargeBasis {
    TurnoverPaise,
    QuantityShares,
    OptionPremiumPaise,
    FlatPerUnitPaise,
}

/// Aggregation boundary at which exact rational accruals are rounded once.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AssessmentUnit {
    Trade,
    Order,
    Leg,
    ContractNote,
}

/// Explicit rounding rule bound per charge rule (no universal rounding policy).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RoundingMethod {
    HalfUp,
    HalfEven,
    Floor,
    Ceiling,
}

mod serde_i128_str {
    use serde::{de::Error, Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(value: &i128, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&value.to_string())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i128, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse::<i128>().map_err(D::Error::custom)
    }
}

/// Exact non-negative rational multiplier (`numerator / denominator`) in paise per base unit.
/// Serialized as decimal strings so JSON transports (`serde_json`, JS, Python) preserve full `i128` precision.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExactRate {
    #[serde(with = "serde_i128_str")]
    pub numerator: i128,
    #[serde(with = "serde_i128_str")]
    pub denominator: i128,
}

impl ExactRate {
    pub const fn is_valid(self) -> bool {
        self.numerator >= 0 && self.denominator > 0
    }
}

/// Exact rational paise value (`numerator / denominator`).
/// Always reduced to lowest terms with `denominator > 0` when constructed via `new`;
/// derived `PartialEq`/`Eq` compares raw `(numerator, denominator)` fields.
/// Serialized as decimal strings so JSON transports preserve full `i128` precision.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExactRationalPaise {
    #[serde(with = "serde_i128_str")]
    pub numerator: i128,
    #[serde(with = "serde_i128_str")]
    pub denominator: i128,
}

impl ExactRationalPaise {
    pub const ZERO: Self = Self {
        numerator: 0,
        denominator: 1,
    };

    pub fn new(numerator: i128, denominator: i128) -> Option<Self> {
        if denominator <= 0 {
            return None;
        }
        if numerator == 0 {
            return Some(Self::ZERO);
        }
        let g = gcd_u128(numerator.unsigned_abs(), denominator.unsigned_abs());
        let g_i128 = i128::try_from(g).ok()?;
        Some(Self {
            numerator: numerator / g_i128,
            denominator: denominator / g_i128,
        })
    }

    pub fn checked_add(self, rhs: Self) -> Option<Self> {
        if self.denominator <= 0 || rhs.denominator <= 0 {
            return None;
        }
        let g = gcd_u128(self.denominator as u128, rhs.denominator as u128);
        let scale_self = i128::try_from((rhs.denominator as u128) / g).ok()?;
        let scale_rhs = i128::try_from((self.denominator as u128) / g).ok()?;
        let num = self
            .numerator
            .checked_mul(scale_self)?
            .checked_add(rhs.numerator.checked_mul(scale_rhs)?)?;
        let den = self.denominator.checked_mul(scale_self)?;
        Self::new(num, den)
    }
}

fn gcd_u128(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        let rem = a % b;
        a = b;
        b = rem;
    }
    a
}

fn is_valid_sha256_hex(text: &str) -> bool {
    // Canonical lowercase 64-character SHA-256 hex digest only (fail closed on uppercase).
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Round a non-negative exact rational paise amount to a multiple of `rounding_quantum_paise`
/// using the rule's explicit `RoundingMethod`, avoiding intermediate overflow on half-way checks.
pub fn round_rational_to_quantum(
    exact: ExactRationalPaise,
    rounding_quantum_paise: i64,
    method: RoundingMethod,
) -> Option<Money> {
    if exact.numerator < 0 || exact.denominator <= 0 || rounding_quantum_paise <= 0 {
        return None;
    }
    let quantum = i128::from(rounding_quantum_paise);
    let den = exact.denominator.checked_mul(quantum)?;
    let quot = exact.numerator / den;
    let rem = exact.numerator % den;
    let half = den / 2;
    let cmp_half = if den % 2 == 0 {
        rem.cmp(&half)
    } else if rem <= half {
        std::cmp::Ordering::Less
    } else {
        std::cmp::Ordering::Greater
    };
    let rounded_units = match method {
        RoundingMethod::Floor => quot,
        RoundingMethod::Ceiling => {
            if rem > 0 {
                quot.checked_add(1)?
            } else {
                quot
            }
        }
        RoundingMethod::HalfUp => match cmp_half {
            std::cmp::Ordering::Greater | std::cmp::Ordering::Equal => quot.checked_add(1)?,
            std::cmp::Ordering::Less => quot,
        },
        RoundingMethod::HalfEven => match cmp_half {
            std::cmp::Ordering::Greater => quot.checked_add(1)?,
            std::cmp::Ordering::Less => quot,
            std::cmp::Ordering::Equal => {
                if quot % 2 != 0 {
                    quot.checked_add(1)?
                } else {
                    quot
                }
            }
        },
    };
    let paise = rounded_units.checked_mul(quantum)?;
    i64::try_from(paise).ok().map(Money)
}

/// Versioned, provenance-backed charge rule definition.
/// Production exchange rates must NOT be registered with `verified: true`
/// unless backed by archived primary-source PDFs and matching SHA-256 digests.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct VersionedChargeRule {
    pub rule_id: String,
    pub charge_type: String,
    pub exchange: ChargeExchange,
    pub segment: ChargeSegment,
    pub instrument_class: InstrumentClass,
    pub side: ChargeSideScope,
    pub effective_from: EffectiveDate,
    pub effective_to: Option<EffectiveDate>,
    pub basis: ChargeBasis,
    pub exact_rate: ExactRate,
    pub exclusions: Vec<String>,
    pub assessment_unit: AssessmentUnit,
    pub rounding_quantum_paise: i64,
    pub rounding_method: RoundingMethod,
    pub source: String,
    pub source_sha256: String,
    pub verified: bool,
}

impl VersionedChargeRule {
    fn is_effective_on(&self, date: EffectiveDate) -> bool {
        if date < self.effective_from {
            return false;
        }
        match self.effective_to {
            Some(end) => date <= end,
            None => true,
        }
    }

    fn validate_ready(&self) -> Result<(), ChargeUnverifiedReason> {
        if self.rule_id.trim().is_empty()
            || self.charge_type.trim().is_empty()
            || !self.exact_rate.is_valid()
            || self.rounding_quantum_paise <= 0
        {
            return Err(ChargeUnverifiedReason::InvalidRuleDefinition);
        }
        if let Some(end) = self.effective_to {
            if end < self.effective_from {
                return Err(ChargeUnverifiedReason::InvalidRuleDefinition);
            }
        }
        if !self.verified {
            return Err(ChargeUnverifiedReason::RuleNotVerified);
        }
        if self.source.trim().is_empty() || !is_valid_sha256_hex(&self.source_sha256) {
            return Err(ChargeUnverifiedReason::InvalidProvenance);
        }
        Ok(())
    }

    fn matched_exclusion(&self, query: &ChargeQuery) -> Option<String> {
        for group in &query.instrument_groups {
            if self.exclusions.iter().any(|ex| ex == group) {
                return Some(group.clone());
            }
        }
        if !self.side.applies_to(query.side) {
            return Some("side_excluded".to_owned());
        }
        None
    }

    fn compute_exact(&self, query: &ChargeQuery) -> Result<ExactRationalPaise, ChargeUnverifiedReason> {
        let base: i128 = match self.basis {
            ChargeBasis::TurnoverPaise => {
                let value = query.turnover.ok_or(ChargeUnverifiedReason::InvalidInput)?;
                if value.0 < 0 {
                    return Err(ChargeUnverifiedReason::InvalidInput);
                }
                i128::from(value.0)
            }
            ChargeBasis::QuantityShares => {
                let value = query.quantity.ok_or(ChargeUnverifiedReason::InvalidInput)?;
                if value.0 < 0 {
                    return Err(ChargeUnverifiedReason::InvalidInput);
                }
                i128::from(value.0)
            }
            ChargeBasis::OptionPremiumPaise => {
                let value = query
                    .option_premium
                    .ok_or(ChargeUnverifiedReason::InvalidInput)?;
                if value.0 < 0 {
                    return Err(ChargeUnverifiedReason::InvalidInput);
                }
                i128::from(value.0)
            }
            ChargeBasis::FlatPerUnitPaise => {
                let value = query
                    .unit_count
                    .ok_or(ChargeUnverifiedReason::InvalidInput)?;
                if value < 0 {
                    return Err(ChargeUnverifiedReason::InvalidInput);
                }
                i128::from(value)
            }
        };
        let numerator = base
            .checked_mul(self.exact_rate.numerator)
            .ok_or(ChargeUnverifiedReason::ArithmeticOverflow)?;
        ExactRationalPaise::new(numerator, self.exact_rate.denominator)
            .ok_or(ChargeUnverifiedReason::ArithmeticOverflow)
    }
}

/// Input observation for evaluating a single trade/order/leg/contract-note charge.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ChargeQuery {
    pub exchange: ChargeExchange,
    pub segment: ChargeSegment,
    pub instrument_class: InstrumentClass,
    pub side: Side,
    pub charge_type: String,
    pub trade_date: EffectiveDate,
    pub turnover: Option<Money>,
    pub quantity: Option<Qty>,
    pub option_premium: Option<Money>,
    pub unit_count: Option<i64>,
    pub instrument_groups: Vec<String>,
}

/// Specific fail-closed reason code accompanying `FEE_MODEL_UNVERIFIED`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ChargeUnverifiedReason {
    MissingRule,
    RuleNotVerified,
    InvalidProvenance,
    AmbiguousOverlappingRules,
    InvalidRuleDefinition,
    InvalidInput,
    ArithmeticOverflow,
}

/// Result of evaluating a charge rule query or accrual batch.
/// Missing or unverified rules NEVER return `Money::ZERO`; they fail closed
/// with `Unverified { code: FEE_MODEL_UNVERIFIED, reason }`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ChargeEvaluationResult {
    Evaluated {
        rule_id: String,
        charge_type: String,
        assessment_unit: AssessmentUnit,
        exact_unrounded: ExactRationalPaise,
        rounded_paise: Money,
        rounding_quantum_paise: i64,
        rounding_method: RoundingMethod,
        source: String,
        source_sha256: String,
    },
    Excluded {
        rule_id: String,
        matched_exclusion: String,
    },
    Unverified {
        code: String,
        reason: ChargeUnverifiedReason,
    },
}

impl ChargeEvaluationResult {
    pub fn unverified(reason: ChargeUnverifiedReason) -> Self {
        Self::Unverified {
            code: FEE_MODEL_UNVERIFIED.to_owned(),
            reason,
        }
    }
}

/// Pure, empty-by-default registry of versioned charge rules.
/// Does NOT bundle unverified NSE/BSE production rates.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ChargeRuleRegistry {
    rules: Vec<VersionedChargeRule>,
}

impl ChargeRuleRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn rules(&self) -> &[VersionedChargeRule] {
        &self.rules
    }

    pub fn register(&mut self, rule: VersionedChargeRule) {
        self.rules.push(rule);
    }

    /// Returns the charge rule matching the query, if any, without checking verification.
    /// Used by OMS for fail-closed admission: if a rule matches but `!rule.verified`,
    /// the order must be rejected with FEE_MODEL_UNVERIFIED.
    pub fn rule_for_query(&self, query: &ChargeQuery) -> Option<&VersionedChargeRule> {
        let mut matched: Option<&VersionedChargeRule> = None;
        for rule in &self.rules {
            if rule.exchange == query.exchange
                && rule.segment == query.segment
                && rule.instrument_class == query.instrument_class
                && rule.charge_type == query.charge_type
            {
                if let Some(end) = rule.effective_to {
                    if end < rule.effective_from {
                        continue;
                    }
                }
                if rule.is_effective_on(query.trade_date) {
                    if matched.is_some() {
                        return None;
                    }
                    matched = Some(rule);
                }
            }
        }
        matched
    }

    /// Resolve the charge rule for a query, failing closed on any issue:
    /// missing rule, ambiguous overlap, invalid definition, unverified rule,
    /// or bad source SHA-256.
    pub fn resolve_ready_rule(
        &self,
        query: &ChargeQuery,
    ) -> Result<&VersionedChargeRule, ChargeUnverifiedReason> {
        self.resolve_rule(query)
    }

    fn resolve_rule<'a>(
        &'a self,
        query: &ChargeQuery,
    ) -> Result<&'a VersionedChargeRule, ChargeUnverifiedReason> {
        let mut matched: Option<&'a VersionedChargeRule> = None;
        for rule in &self.rules {
            if rule.exchange == query.exchange
                && rule.segment == query.segment
                && rule.instrument_class == query.instrument_class
                && rule.charge_type == query.charge_type
            {
                if let Some(end) = rule.effective_to {
                    if end < rule.effective_from {
                        return Err(ChargeUnverifiedReason::InvalidRuleDefinition);
                    }
                }
                if rule.is_effective_on(query.trade_date) {
                    if matched.is_some() {
                        return Err(ChargeUnverifiedReason::AmbiguousOverlappingRules);
                    }
                    matched = Some(rule);
                }
            }
        }
        let rule = matched.ok_or(ChargeUnverifiedReason::MissingRule)?;
        rule.validate_ready()?;
        Ok(rule)
    }

    fn validate_query_non_negative(query: &ChargeQuery) -> Result<(), ChargeUnverifiedReason> {
        if query.turnover.is_some_and(|v| v.0 < 0)
            || query.quantity.is_some_and(|v| v.0 < 0)
            || query.option_premium.is_some_and(|v| v.0 < 0)
            || query.unit_count.is_some_and(|v| v < 0)
        {
            return Err(ChargeUnverifiedReason::InvalidInput);
        }
        Ok(())
    }

    pub fn evaluate_single(&self, query: &ChargeQuery) -> ChargeEvaluationResult {
        self.evaluate_accrual(std::slice::from_ref(query))
    }

    /// Accrue exact unrounded rational charges across all queries belonging to the
    /// same verified rule instance, trade date, and `AssessmentUnit`, then round once.
    pub fn evaluate_accrual(&self, queries: &[ChargeQuery]) -> ChargeEvaluationResult {
        if queries.is_empty() {
            return ChargeEvaluationResult::unverified(ChargeUnverifiedReason::InvalidInput);
        }
        let first_rule = match self.resolve_rule(&queries[0]) {
            Ok(rule) => rule,
            Err(reason) => return ChargeEvaluationResult::unverified(reason),
        };
        if queries.len() > 1 && first_rule.assessment_unit == AssessmentUnit::Trade {
            return ChargeEvaluationResult::unverified(ChargeUnverifiedReason::InvalidInput);
        }
        let mut exact_total = ExactRationalPaise::ZERO;
        let mut any_included = false;
        let mut first_exclusion: Option<String> = None;

        for query in queries {
            if let Err(reason) = Self::validate_query_non_negative(query) {
                return ChargeEvaluationResult::unverified(reason);
            }
            let rule = match self.resolve_rule(query) {
                Ok(rule) => rule,
                Err(reason) => return ChargeEvaluationResult::unverified(reason),
            };
            if !std::ptr::eq(rule, first_rule) || query.trade_date != queries[0].trade_date {
                return ChargeEvaluationResult::unverified(ChargeUnverifiedReason::InvalidInput);
            }
            if let Some(reason) = rule.matched_exclusion(query) {
                if first_exclusion.is_none() {
                    first_exclusion = Some(reason);
                }
                continue;
            }
            let contribution = match rule.compute_exact(query) {
                Ok(value) => value,
                Err(reason) => return ChargeEvaluationResult::unverified(reason),
            };
            exact_total = match exact_total.checked_add(contribution) {
                Some(sum) => sum,
                None => {
                    return ChargeEvaluationResult::unverified(
                        ChargeUnverifiedReason::ArithmeticOverflow,
                    )
                }
            };
            any_included = true;
        }

        if !any_included {
            return ChargeEvaluationResult::Excluded {
                rule_id: first_rule.rule_id.clone(),
                matched_exclusion: first_exclusion.unwrap_or_else(|| "excluded".to_owned()),
            };
        }

        let rounded_paise = match round_rational_to_quantum(
            exact_total,
            first_rule.rounding_quantum_paise,
            first_rule.rounding_method,
        ) {
            Some(value) => value,
            None => {
                return ChargeEvaluationResult::unverified(
                    ChargeUnverifiedReason::ArithmeticOverflow,
                )
            }
        };

        ChargeEvaluationResult::Evaluated {
            rule_id: first_rule.rule_id.clone(),
            charge_type: first_rule.charge_type.clone(),
            assessment_unit: first_rule.assessment_unit,
            exact_unrounded: exact_total,
            rounded_paise,
            rounding_quantum_paise: first_rule.rounding_quantum_paise,
            rounding_method: first_rule.rounding_method,
            source: first_rule.source.clone(),
            source_sha256: first_rule.source_sha256.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fees_for(
        policy: FeePolicyVersion,
        side: Side,
        price: Price,
        splits: &[i64],
    ) -> (FeeProgress, Money) {
        let mut progress = FeeProgress::default();
        let mut fees = Money::ZERO;
        for qty in splits {
            let (next, increment) = policy
                .preview_fill(side, progress, price, Qty(*qty))
                .unwrap();
            progress = next;
            fees = fees.checked_add(increment.total().unwrap()).unwrap();
        }
        (progress, fees)
    }

    #[test]
    fn legacy_split_compatibility_roundtrip_is_exact() {
        let policy = FeePolicyVersion::LegacyShare20V1;
        let (buy, buy_fee) = fees_for(policy, Side::Buy, Price(10_000), &[4, 6]);
        let (sell, sell_fee) = fees_for(policy, Side::Sell, Price(10_100), &[2, 8]);
        assert_eq!(
            policy.buy_reservation(Price(10_000), Qty(10)),
            Some(Money(100_200))
        );
        assert_eq!((buy_fee, sell_fee), (Money(200), Money(200)));
        let closing = Money(5_000_000)
            .checked_sub(buy.turnover)
            .unwrap()
            .checked_sub(buy_fee)
            .unwrap()
            .checked_add(sell.turnover)
            .unwrap()
            .checked_sub(sell_fee)
            .unwrap();
        assert_eq!(closing, Money(5_000_600));
    }

    #[test]
    fn remaining_buy_reservation_reuses_rounding_and_cap() {
        let policy = FeePolicyVersion::NseCashIntradayEstimate2026V1;
        for (limit, qty, fill_price, fill_qty, full, consumed, remaining) in [
            (501, 3, 499, 1, 1_505, 499, 1_004),
            (800_000, 4, 700_000, 2, 3_202_575, 1_401_746, 1_600_816),
        ] {
            let (progress, fee) = policy
                .preview_fill(Side::Buy, FeeProgress::default(), Price(fill_price), Qty(fill_qty))
                .unwrap();
            assert_eq!(policy.buy_reservation(Price(limit), Qty(qty)), Some(Money(full)));
            assert_eq!(progress.turnover.checked_add(fee.total().unwrap()), Some(Money(consumed)));
            assert_eq!(
                policy.remaining_buy_reservation(progress, Price(limit), Qty(qty - fill_qty)),
                Some(Money(remaining))
            );
            assert_eq!(
                policy.remaining_buy_reservation(progress, Price(limit), Qty(0)),
                Some(Money::ZERO)
            );
            assert!(consumed + remaining <= full);
        }
        let invalid = FeeProgress { executed_qty: Qty(1), turnover: Money(502) };
        assert_eq!(policy.remaining_buy_reservation(invalid, Price(501), Qty(1)), None);
    }

    #[test]
    fn estimated_components_and_partial_rounding_are_cumulative() {
        let policy = FeePolicyVersion::NseCashIntradayEstimate2026V1;
        let buy = policy
            .cumulative_fee(
                Side::Buy,
                FeeProgress {
                    executed_qty: Qty(100),
                    turnover: Money(1_000_000),
                },
            )
            .unwrap();
        assert_eq!(
            (
                buy.brokerage,
                buy.exchange,
                buy.sebi,
                buy.stt,
                buy.stamp,
                buy.gst
            ),
            (
                Money(1000),
                Money(31),
                Money(1),
                Money(0),
                Money(30),
                Money(186)
            )
        );
        assert_eq!(buy.total(), Some(Money(1248)));
        let sell = policy
            .cumulative_fee(
                Side::Sell,
                FeeProgress {
                    executed_qty: Qty(100),
                    turnover: Money(1_003_800),
                },
            )
            .unwrap();
        assert_eq!(
            (
                sell.brokerage,
                sell.exchange,
                sell.sebi,
                sell.stt,
                sell.stamp,
                sell.gst
            ),
            (
                Money(1004),
                Money(31),
                Money(1),
                Money(251),
                Money(0),
                Money(186)
            )
        );
        assert_eq!(sell.total(), Some(Money(1473)));
        assert_eq!(
            fees_for(policy, Side::Buy, Price(10_000), &[1, 39, 60]).1,
            Money(1248)
        );
        assert_eq!(
            fees_for(policy, Side::Sell, Price(10_038), &[25, 75]).1,
            Money(1473)
        );
        let capped = policy
            .cumulative_fee(
                Side::Buy,
                FeeProgress {
                    executed_qty: Qty(1000),
                    turnover: Money(10_000_000),
                },
            )
            .unwrap();
        assert_eq!(capped.brokerage, Money(2000));
    }

    #[test]
    fn fee_inputs_and_reservation_overflow_fail_closed() {
        let policy = FeePolicyVersion::NseCashIntradayEstimate2026V1;
        assert!(policy
            .preview_fill(Side::Buy, FeeProgress::default(), Price(0), Qty(1))
            .is_none());
        assert!(policy
            .preview_fill(Side::Buy, FeeProgress::default(), Price(1), Qty(0))
            .is_none());
        assert!(policy
            .preview_fill(
                Side::Sell,
                FeeProgress {
                    executed_qty: Qty(-1),
                    turnover: Money(0)
                },
                Price(1),
                Qty(1)
            )
            .is_none());
        assert!(policy.buy_reservation(Price(i64::MAX), Qty(2)).is_none());
    }

    #[test]
    fn brokerage_cap_boundary_and_split_partition_invariance() {
        let policy = FeePolicyVersion::NseCashIntradayEstimate2026V1;
        // Exact ₹20,000 turnover (2_000_000 paise) hits the ₹20 (2_000 paise) cap exactly
        // at 0.1% (10_000 / 10_000_000).
        let at_cap_base = policy
            .cumulative_fee(
                Side::Buy,
                FeeProgress {
                    executed_qty: Qty(200),
                    turnover: Money(2_000_000),
                },
            )
            .unwrap();
        assert_eq!(at_cap_base.brokerage, Money(2000));
        let above_cap = policy
            .cumulative_fee(
                Side::Buy,
                FeeProgress {
                    executed_qty: Qty(2_000),
                    turnover: Money(20_000_000),
                },
            )
            .unwrap();
        assert_eq!(above_cap.brokerage, Money(2000));
        // Arbitrary split-fill partitions of the same price/qty yield identical cumulative fees.
        let single = fees_for(policy, Side::Sell, Price(12_345), &[100]).1;
        for split in [&[1, 2, 3, 4, 90][..], &[33, 33, 34][..], &[50, 50][..]] {
            assert_eq!(fees_for(policy, Side::Sell, Price(12_345), split).1, single);
        }
    }
}
