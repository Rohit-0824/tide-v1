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
    /// Bound fee model: durable, verified charge rules with provenance.
    #[serde(rename = "bound-rules-v1")]
    BoundRulesV1,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct FeeBreakdown {
    pub compatibility: Money,
    pub brokerage: Money,
    pub exchange: Money,
    pub sebi: Money,
    pub stt: Money,
    pub stamp: Money,
    pub gst: Money,
    /// Bound-rule components. Non-empty means this is a code-2 breakdown and
    /// every legacy field must be zero; mutually exclusive with the legacy
    /// component values.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rule_components: Vec<RuleFeeComponent>,
}

/// One charged rule component of a bound fee breakdown.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RuleFeeComponent {
    pub rule_id: String,
    pub charge_type: String,
    pub amount: Money,
}

impl FeeBreakdown {
    pub fn total(&self) -> Option<Money> {
        if !self.rule_components.is_empty() {
            if self.compatibility != Money::ZERO
                || self.brokerage != Money::ZERO
                || self.exchange != Money::ZERO
                || self.sebi != Money::ZERO
                || self.stt != Money::ZERO
                || self.stamp != Money::ZERO
                || self.gst != Money::ZERO
            {
                return None;
            }
            let mut seen = std::collections::HashSet::new();
            let mut sum = Money::ZERO;
            for component in &self.rule_components {
                if component.rule_id.trim().is_empty()
                    || component.amount.0 < 0
                    || !seen.insert(component.rule_id.as_str())
                {
                    return None;
                }
                sum = sum.checked_add(component.amount)?;
            }
            return Some(sum);
        }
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
    fn delta(&self, previous: &Self) -> Option<Self> {
        if !self.rule_components.is_empty() || !previous.rule_components.is_empty() {
            if self.rule_components.len() != previous.rule_components.len() {
                return None;
            }
            let mut components = Vec::with_capacity(self.rule_components.len());
            for (current, prior) in self.rule_components.iter().zip(previous.rule_components.iter()) {
                if current.rule_id != prior.rule_id || current.charge_type != prior.charge_type {
                    return None;
                }
                components.push(RuleFeeComponent {
                    rule_id: current.rule_id.clone(),
                    charge_type: current.charge_type.clone(),
                    amount: current.amount.checked_sub(prior.amount).filter(|money| money.0 >= 0)?,
                });
            }
            if self.compatibility != Money::ZERO
                || self.brokerage != Money::ZERO
                || self.exchange != Money::ZERO
                || self.sebi != Money::ZERO
                || self.stt != Money::ZERO
                || self.stamp != Money::ZERO
                || self.gst != Money::ZERO
                || previous.compatibility != Money::ZERO
                || previous.brokerage != Money::ZERO
                || previous.exchange != Money::ZERO
                || previous.sebi != Money::ZERO
                || previous.stt != Money::ZERO
                || previous.stamp != Money::ZERO
                || previous.gst != Money::ZERO
            {
                return None;
            }
            return Some(Self {
                compatibility: Money::ZERO,
                brokerage: Money::ZERO,
                exchange: Money::ZERO,
                sebi: Money::ZERO,
                stt: Money::ZERO,
                stamp: Money::ZERO,
                gst: Money::ZERO,
                rule_components: components,
            });
        }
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
            rule_components: Vec::new(),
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
    /// Database code for this fee policy version.
    pub fn db_code(self) -> i64 {
        match self {
            Self::LegacyShare20V1 => 0,
            Self::NseCashIntradayEstimate2026V1 => 1,
            Self::BoundRulesV1 => 2,
        }
    }

    /// Parse a database code into a fee policy version.
    pub fn from_db_code(code: i64) -> Option<Self> {
        match code {
            0 => Some(Self::LegacyShare20V1),
            1 => Some(Self::NseCashIntradayEstimate2026V1),
            2 => Some(Self::BoundRulesV1),
            _ => None,
        }
    }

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
        if self == Self::BoundRulesV1 {
            return None;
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
            ..Default::default()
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
        if self == Self::BoundRulesV1 {
            return None;
        }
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
        let incremental = self.cumulative_fee(side, next)?.delta(&previous)?;
        incremental.total()?;
        Some((next, incremental))
    }

    /// Entire new buy order at its worst allowable price: reserve both
    /// consideration and the cumulative charge. Never subtract spread twice.
    pub fn buy_reservation(self, cap: Price, qty: Qty) -> Option<Money> {
        if self == Self::BoundRulesV1 {
            return None;
        }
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
        if self == Self::BoundRulesV1 {
            return None;
        }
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
        remaining_turnover.checked_add(final_fee.delta(&charged)?.total()?)
    }
}

impl BoundFeeModel {
    fn canonical_without_checksum(&self) -> Option<String> {
        let mut unsigned = self.clone();
        unsigned.checksum = PayloadChecksum {
            algorithm: PayloadChecksum::ALGORITHM.to_owned(),
            value: "0000000000000000".to_owned(),
        };
        serde_json::to_string(&unsigned).ok()
    }

    pub fn validate(&self) -> Result<(), ChargeUnverifiedReason> {
        if self.payload_version != BOUND_FEE_MODEL_PAYLOAD_VERSION {
            return Err(ChargeUnverifiedReason::UnsupportedModelVersion);
        }
        if self.required_charge_types.is_empty() {
            return Err(ChargeUnverifiedReason::EmptyRequiredCharges);
        }
        {
            let mut seen = std::collections::HashSet::new();
            for charge_type in &self.required_charge_types {
                if !seen.insert(charge_type.as_str()) {
                    return Err(ChargeUnverifiedReason::DuplicateChargeType);
                }
            }
        }
        if self.required_charge_types.len() > MAX_REQUIRED_CHARGE_TYPES
            || self.rules.is_empty()
            || self.rules.len() > MAX_BOUND_FEE_RULES
            || self.instrument_groups.len() > MAX_BOUND_INSTRUMENT_GROUPS
        {
            return Err(ChargeUnverifiedReason::SizeLimitExceeded);
        }
        if !is_valid_sha256_hex(&self.source_sha256) {
            return Err(ChargeUnverifiedReason::InvalidProvenance);
        }
        if self
            .required_charge_types
            .iter()
            .any(|token| !is_valid_token(token))
            || self.instrument_groups.iter().any(|token| !is_valid_token(token))
        {
            return Err(ChargeUnverifiedReason::SizeLimitExceeded);
        }
        let mut seen_types: std::collections::HashSet<&str> = std::collections::HashSet::new();
        let mut seen_rules: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for rule in &self.rules {
            if !seen_rules.insert(rule.rule_id.as_str()) {
                return Err(ChargeUnverifiedReason::DuplicateRuleId);
            }
            if !is_valid_token(&rule.rule_id) {
                return Err(ChargeUnverifiedReason::SizeLimitExceeded);
            }
            if rule.source.len() > MAX_BOUND_SOURCE_BYTES {
                return Err(ChargeUnverifiedReason::SizeLimitExceeded);
            }
            if rule.exchange != self.exchange
                || rule.segment != self.segment
                || rule.instrument_class != self.instrument_class
            {
                return Err(ChargeUnverifiedReason::InvalidDisposition);
            }
            if rule.exclusions.len() > MAX_BOUND_EXCLUSIONS_PER_RULE
                || rule.exclusions.iter().any(|exclusion| !is_valid_token(exclusion))
            {
                return Err(ChargeUnverifiedReason::SizeLimitExceeded);
            }
            rule.validate_ready().map_err(|_| {
                if !rule.verified {
                    ChargeUnverifiedReason::RuleNotVerified
                } else {
                    ChargeUnverifiedReason::InvalidRuleDefinition
                }
            })?;
            if matches!(
                rule.assessment_unit,
                AssessmentUnit::Trade | AssessmentUnit::Leg | AssessmentUnit::ContractNote
            ) {
                return Err(ChargeUnverifiedReason::UnsupportedAssessmentUnit);
            }
            if matches!(
                rule.basis,
                ChargeBasis::OptionPremiumPaise | ChargeBasis::FlatPerUnitPaise
            ) {
                return Err(ChargeUnverifiedReason::UnsupportedBasis);
            }
            if !seen_types.insert(rule.charge_type.as_str()) {
                return Err(ChargeUnverifiedReason::DuplicateChargeType);
            }
            if !rule.is_effective_on(self.trade_date) {
                return Err(ChargeUnverifiedReason::MissingRule);
            }
            if !rule.side.applies_to(self.side) {
                return Err(ChargeUnverifiedReason::SideMismatch);
            }
        }
        for charge_type in &self.required_charge_types {
            let matches: Vec<&VersionedChargeRule> = self
                .rules
                .iter()
                .filter(|rule| rule.charge_type == *charge_type)
                .collect();
            match matches.len() {
                0 => return Err(ChargeUnverifiedReason::MissingRule),
                1 => {}
                _ => return Err(ChargeUnverifiedReason::AmbiguousOverlappingRules),
            }
        }
        if self.exclusions.iter().any(|exclusion| {
            self.rules.iter().any(|rule| {
                rule.rule_id == exclusion.rule_id && rule.charge_type == exclusion.charge_type
            })
        }) {
            return Err(ChargeUnverifiedReason::InvalidDisposition);
        }
        if !self.checksum.is_valid() {
            return Err(ChargeUnverifiedReason::PayloadChecksumMismatch);
        }
        let canonical = self
            .canonical_without_checksum()
            .ok_or(ChargeUnverifiedReason::PayloadChecksumMismatch)?;
        let expected = format!("{:016x}", fnv1a_64(canonical.as_bytes()));
        if self.checksum.value != expected {
            return Err(ChargeUnverifiedReason::PayloadChecksumMismatch);
        }
        Ok(())
    }

    pub fn is_statutory_ready(&self) -> bool {
        self.validate().is_ok()
            && self.evidence_label == FeeEvidenceLabel::PrimarySourceVerified
            && self.rules.iter().all(|rule| rule.verified)
    }

    pub fn to_bounded_json(&self) -> Option<String> {
        let canonical = self.canonical_without_checksum()?;
        if canonical.len() > MAX_BOUND_FEE_MODEL_JSON_BYTES {
            return None;
        }
        let mut unsigned = self.clone();
        unsigned.checksum = PayloadChecksum::new(format!("{:016x}", fnv1a_64(canonical.as_bytes())));
        let json = serde_json::to_string(&unsigned).ok()?;
        if json.len() > MAX_BOUND_FEE_MODEL_JSON_BYTES {
            return None;
        }
        Some(json)
    }

    pub fn from_bounded_json(json: &str) -> Option<Self> {
        if json.len() > MAX_BOUND_FEE_MODEL_JSON_BYTES {
            return None;
        }
        let model: BoundFeeModel = serde_json::from_str(json).ok()?;
        if model.checksum.algorithm != PayloadChecksum::ALGORITHM {
            return None;
        }
        let canonical = model.canonical_without_checksum()?;
        let expected = format!("{:016x}", fnv1a_64(canonical.as_bytes()));
        if model.checksum.value != expected {
            return None;
        }
        model.validate().ok()?;
        Some(model)
    }

    fn query_for<'a>(&'a self, charge_type: &'a str, side: Side, progress: FeeProgress) -> ChargeQuery {
        ChargeQuery {
            exchange: self.exchange,
            segment: self.segment,
            instrument_class: self.instrument_class,
            side,
            charge_type: charge_type.to_owned(),
            trade_date: self.trade_date,
            turnover: Some(progress.turnover),
            quantity: Some(progress.executed_qty),
            option_premium: None,
            unit_count: None,
            instrument_groups: self.instrument_groups.clone(),
        }
    }

    fn rule_for_charge(&self, charge_type: &str, side: Side) -> Option<&VersionedChargeRule> {
        self.rules
            .iter()
            .find(|rule| {
                rule.charge_type == charge_type
                    && rule.side.applies_to(side)
                    && rule.is_effective_on(self.trade_date)
            })
            .filter(|rule| {
                !self.exclusions.iter().any(|exclusion| {
                    exclusion.rule_id == rule.rule_id && exclusion.charge_type == rule.charge_type
                })
            })
    }

    pub fn cumulative_fee(
        &self,
        side: Side,
        progress: FeeProgress,
    ) -> Option<FeeBreakdown> {
        if side != self.side {
            return None;
        }
        if progress.executed_qty.0 < 0
            || progress.turnover.0 < progress.executed_qty.0
            || (progress.executed_qty.0 == 0 && progress.turnover.0 != 0)
        {
            return None;
        }
        let mut components = Vec::with_capacity(self.required_charge_types.len());
        for charge_type in &self.required_charge_types {
            let rule = self.rule_for_charge(charge_type, side)?;
            let query = self.query_for(charge_type, side, progress);
            if rule.matched_exclusion(&query).is_some() {
                return None;
            }
            let exact = rule.compute_exact(&query).ok()?;
            let rounded = round_rational_to_quantum(
                exact,
                rule.rounding_quantum_paise,
                rule.rounding_method,
            )?;
            components.push(RuleFeeComponent {
                rule_id: rule.rule_id.clone(),
                charge_type: charge_type.clone(),
                amount: rounded,
            });
        }
        let breakdown = FeeBreakdown {
            compatibility: Money::ZERO,
            brokerage: Money::ZERO,
            exchange: Money::ZERO,
            sebi: Money::ZERO,
            stt: Money::ZERO,
            stamp: Money::ZERO,
            gst: Money::ZERO,
            rule_components: components,
        };
        breakdown.total()?;
        Some(breakdown)
    }

    pub fn preview_fill(
        &self,
        side: Side,
        prior: FeeProgress,
        price: Price,
        qty: Qty,
    ) -> Option<(FeeProgress, FeeBreakdown)> {
        if qty.0 <= 0 || price.0 <= 0 {
            return None;
        }
        let prior_fee = self.cumulative_fee(side, prior)?;
        let next = FeeProgress {
            executed_qty: Qty(prior.executed_qty.0.checked_add(qty.0)?),
            turnover: prior
                .turnover
                .checked_add(price.checked_mul_qty_money(qty)?)?,
        };
        let next_fee = self.cumulative_fee(side, next)?;
        let incremental = next_fee.delta(&prior_fee)?;
        incremental.total()?;
        Some((next, incremental))
    }

    pub fn buy_reservation(&self, cap: Price, qty: Qty) -> Option<Money> {
        if qty.0 <= 0 {
            return None;
        }
        self.remaining_buy_reservation(FeeProgress::default(), cap, qty)
    }

    pub fn remaining_buy_reservation(
        &self,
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
        let final_progress = FeeProgress {
            executed_qty: Qty(progress.executed_qty.0.checked_add(remaining_qty.0)?),
            turnover: progress.turnover.checked_add(remaining_turnover)?,
        };
        let final_fee = self.cumulative_fee(Side::Buy, final_progress)?;
        remaining_turnover.checked_add(final_fee.delta(&charged)?.total()?)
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

/// Bounds for serialized bound fee models and their rule tokens.
pub const BOUND_FEE_MODEL_PAYLOAD_VERSION: u8 = 1;
pub const MAX_BOUND_FEE_MODEL_JSON_BYTES: usize = 65_536;
pub const MAX_BOUND_FEE_RULES: usize = 16;
pub const MAX_REQUIRED_CHARGE_TYPES: usize = 16;
pub const MAX_BOUND_EXCLUSIONS_PER_RULE: usize = 32;
pub const MAX_BOUND_INSTRUMENT_GROUPS: usize = 32;
pub const MAX_BOUND_TOKEN_BYTES: usize = 128;
pub const MAX_BOUND_SOURCE_BYTES: usize = 512;

/// Evidence label for a bound model. Synthetic fixtures never claim statutory
/// readiness; only primary-source verification may do so.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FeeEvidenceLabel {
    SyntheticTestOnly,
    PrimarySourceVerified,
    Unverified,
}

/// Non-cryptographic payload checksum used for tamper detection of the bound
/// JSON payload. Deliberately not labelled SHA-256.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PayloadChecksum {
    pub algorithm: String,
    pub value: String,
}

impl PayloadChecksum {
    pub const ALGORITHM: &'static str = "FNV1A_64_NON_CRYPTO";

    pub fn new(value: String) -> Self {
        Self {
            algorithm: Self::ALGORITHM.to_owned(),
            value,
        }
    }

    fn is_valid(&self) -> bool {
        self.algorithm == Self::ALGORITHM
            && self.value.len() == 16
            && self
                .value
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }
}

/// A rule frozen into a bound model. Alias of the validated versioned rule so
/// the exact same fields, identity pair, and provenance semantics apply.
pub type BoundChargeRule = VersionedChargeRule;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BoundExcludedRule {
    pub rule_id: String,
    pub charge_type: String,
    pub matched_exclusion: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BoundChargeDisposition {
    pub rule_id: String,
    pub charge_type: String,
    pub assessment_unit: AssessmentUnit,
    pub rounded_paise: Money,
    pub source: String,
    pub source_sha256: String,
}

/// An order's immutable, verified fee model as persisted in the journal.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BoundFeeModel {
    pub payload_version: u8,
    pub trade_date: EffectiveDate,
    pub exchange: ChargeExchange,
    pub segment: ChargeSegment,
    pub instrument_class: InstrumentClass,
    pub side: Side,
    pub instrument_groups: Vec<String>,
    pub source_sha256: String,
    pub evidence_label: FeeEvidenceLabel,
    pub required_charge_types: Vec<String>,
    pub rules: Vec<BoundChargeRule>,
    pub exclusions: Vec<BoundExcludedRule>,
    pub checksum: PayloadChecksum,
}

/// Authoritative inputs used to resolve a prospective bound model.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct FeeResolutionContext {
    pub exchange: ChargeExchange,
    pub segment: ChargeSegment,
    pub instrument_class: InstrumentClass,
    pub side: Side,
    pub trade_date: EffectiveDate,
    pub instrument_groups: Vec<String>,
    pub required_charge_types: Vec<String>,
    pub source_sha256: String,
    pub evidence_label: FeeEvidenceLabel,
}

fn is_valid_token(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= MAX_BOUND_TOKEN_BYTES
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}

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
    MissingTradeDate,
    CalendarDateClosed,
    UnsupportedBasis,
    UnsupportedAssessmentUnit,
    UnsupportedModelVersion,
    SizeLimitExceeded,
    PayloadChecksumMismatch,
    InvalidDisposition,
    SideMismatch,
    EmptyRequiredCharges,
    DuplicateChargeType,
    DuplicateRuleId,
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

    pub fn rule_for_query(
        &self,
        query: &ChargeQuery,
    ) -> Result<&VersionedChargeRule, ChargeUnverifiedReason> {
        self.resolve_rule(query)
    }

    pub fn resolve_ready_rule(
        &self,
        query: &ChargeQuery,
    ) -> Result<VersionedChargeRule, ChargeUnverifiedReason> {
        self.resolve_rule(query).cloned()
    }

    pub fn resolve_bound_fee_model(
        &self,
        context: &FeeResolutionContext,
    ) -> Result<BoundFeeModel, ChargeUnverifiedReason> {
        if context.required_charge_types.is_empty() {
            return Err(ChargeUnverifiedReason::EmptyRequiredCharges);
        }
        if context.required_charge_types.len() > MAX_REQUIRED_CHARGE_TYPES
            || context.instrument_groups.len() > MAX_BOUND_INSTRUMENT_GROUPS
        {
            return Err(ChargeUnverifiedReason::SizeLimitExceeded);
        }
        if !is_valid_sha256_hex(&context.source_sha256) {
            return Err(ChargeUnverifiedReason::InvalidProvenance);
        }
        if context
            .instrument_groups
            .iter()
            .any(|group| !is_valid_token(group))
        {
            return Err(ChargeUnverifiedReason::SizeLimitExceeded);
        }
        let mut rules = Vec::with_capacity(context.required_charge_types.len());
        let mut seen_types: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for charge_type in &context.required_charge_types {
            if !is_valid_token(charge_type) {
                return Err(ChargeUnverifiedReason::SizeLimitExceeded);
            }
            if !seen_types.insert(charge_type.as_str()) {
                return Err(ChargeUnverifiedReason::DuplicateChargeType);
            }
            let mut matched: Option<&VersionedChargeRule> = None;
            for rule in &self.rules {
                if rule.charge_type != *charge_type
                    || rule.exchange != context.exchange
                    || rule.segment != context.segment
                    || rule.instrument_class != context.instrument_class
                    || !rule.side.applies_to(context.side)
                    || !rule.is_effective_on(context.trade_date)
                {
                    continue;
                }
                if matched.is_some() {
                    return Err(ChargeUnverifiedReason::AmbiguousOverlappingRules);
                }
                matched = Some(rule);
            }
            let rule = matched.ok_or(ChargeUnverifiedReason::MissingRule)?;
            rule.validate_ready()?;
            if matches!(
                rule.assessment_unit,
                AssessmentUnit::Trade | AssessmentUnit::Leg | AssessmentUnit::ContractNote
            ) {
                return Err(ChargeUnverifiedReason::UnsupportedAssessmentUnit);
            }
            if matches!(
                rule.basis,
                ChargeBasis::OptionPremiumPaise | ChargeBasis::FlatPerUnitPaise
            ) {
                return Err(ChargeUnverifiedReason::UnsupportedBasis);
            }
            let probe = ChargeQuery {
                exchange: context.exchange,
                segment: context.segment,
                instrument_class: context.instrument_class,
                side: context.side,
                charge_type: charge_type.clone(),
                trade_date: context.trade_date,
                turnover: None,
                quantity: None,
                option_premium: None,
                unit_count: None,
                instrument_groups: context.instrument_groups.clone(),
            };
            if rule.matched_exclusion(&probe).is_some() {
                return Err(ChargeUnverifiedReason::InvalidDisposition);
            }
            rules.push(rule.clone());
        }
        let model = BoundFeeModel {
            payload_version: BOUND_FEE_MODEL_PAYLOAD_VERSION,
            trade_date: context.trade_date,
            exchange: context.exchange,
            segment: context.segment,
            instrument_class: context.instrument_class,
            side: context.side,
            instrument_groups: context.instrument_groups.clone(),
            source_sha256: context.source_sha256.clone(),
            evidence_label: context.evidence_label,
            required_charge_types: context.required_charge_types.clone(),
            rules,
            exclusions: Vec::new(),
            checksum: PayloadChecksum::new("0000000000000000".to_owned()),
        };
        let json = model
            .to_bounded_json()
            .ok_or(ChargeUnverifiedReason::SizeLimitExceeded)?;
        let resolved = BoundFeeModel::from_bounded_json(&json)
            .ok_or(ChargeUnverifiedReason::PayloadChecksumMismatch)?;
        Ok(resolved)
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

#[cfg(test)]
mod bound_model_tests {
    use super::*;

    fn date() -> EffectiveDate {
        EffectiveDate::new(2026, 1, 1).expect("valid test date")
    }

    fn rule(
        id: &str,
        charge: &str,
        unit: AssessmentUnit,
        basis: ChargeBasis,
        rate: ExactRate,
    ) -> VersionedChargeRule {
        VersionedChargeRule {
            rule_id: id.to_owned(),
            charge_type: charge.to_owned(),
            exchange: ChargeExchange::Nse,
            segment: ChargeSegment::EquityCash,
            instrument_class: InstrumentClass::EquityIntraday,
            side: ChargeSideScope::BothSides,
            effective_from: date(),
            effective_to: None,
            basis,
            exact_rate: rate,
            exclusions: Vec::new(),
            assessment_unit: unit,
            rounding_quantum_paise: 1,
            rounding_method: RoundingMethod::HalfUp,
            source: "test-source".to_owned(),
            source_sha256: "a".repeat(64),
            verified: true,
        }
    }

    fn registry() -> ChargeRuleRegistry {
        let mut registry = ChargeRuleRegistry::new();
        registry.register(rule(
            "brokerage",
            "BROKERAGE",
            AssessmentUnit::Order,
            ChargeBasis::TurnoverPaise,
            ExactRate {
                numerator: 10,
                denominator: 1_000_000,
            },
        ));
        registry.register(rule(
            "exchange",
            "EXCHANGE",
            AssessmentUnit::Order,
            ChargeBasis::TurnoverPaise,
            ExactRate {
                numerator: 3,
                denominator: 1_000_000,
            },
        ));
        registry
    }

    fn context() -> FeeResolutionContext {
        FeeResolutionContext {
            exchange: ChargeExchange::Nse,
            segment: ChargeSegment::EquityCash,
            instrument_class: InstrumentClass::EquityIntraday,
            side: Side::Buy,
            trade_date: date(),
            instrument_groups: Vec::new(),
            required_charge_types: vec!["BROKERAGE".to_owned(), "EXCHANGE".to_owned()],
            source_sha256: "b".repeat(64),
            evidence_label: FeeEvidenceLabel::SyntheticTestOnly,
        }
    }

    #[test]
    fn bound_model_round_trips_and_sums_components() {
        let model = registry().resolve_bound_fee_model(&context()).unwrap();
        let json = model.to_bounded_json().unwrap();
        let reparsed = BoundFeeModel::from_bounded_json(&json).unwrap();
        assert_eq!(model, reparsed);
        assert!(!model.is_statutory_ready());
        let fee = model
            .cumulative_fee(
                Side::Buy,
                FeeProgress {
                    executed_qty: Qty(1_000),
                    turnover: Money(1_000_000),
                },
            )
            .unwrap();
        assert_eq!(fee.total().unwrap(), Money(13));
        assert_eq!(fee.rule_components.len(), 2);
        assert_eq!(fee.compatibility, Money::ZERO);
        assert_eq!(fee.brokerage, Money::ZERO);
    }

    #[test]
    fn bound_preview_fill_is_incremental_and_partitioned() {
        let model = registry().resolve_bound_fee_model(&context()).unwrap();
        let (next, increment) = model
            .preview_fill(
                Side::Buy,
                FeeProgress::default(),
                Price(100),
                Qty(1_000),
            )
            .unwrap();
        assert_eq!(next.turnover, Money(100_000));
        assert_eq!(next.executed_qty, Qty(1_000));
        assert_eq!(increment.total().unwrap(), Money(1));
        assert_eq!(increment.rule_components.len(), 2);

        let (second, second_increment) = model
            .preview_fill(
                Side::Buy,
                next,
                Price(100),
                Qty(1_000),
            )
            .unwrap();
        assert_eq!(second.turnover, Money(200_000));
        assert_eq!(second_increment.total().unwrap(), Money(2));
        assert_eq!(
            model
                .cumulative_fee(
                    Side::Buy,
                    FeeProgress {
                        executed_qty: Qty(2_000),
                        turnover: Money(200_000),
                    },
                )
                .unwrap()
                .total()
                .unwrap(),
            Money(3)
        );
    }

    #[test]
    fn bound_model_rejects_tampering() {
        let model = registry().resolve_bound_fee_model(&context()).unwrap();
        let json = model.to_bounded_json().unwrap();
        let tampered = json.replacen("brokerage", "brokeragx", 1);
        assert!(BoundFeeModel::from_bounded_json(&tampered).is_none());
        let truncated = &json[..json.len() - 4];
        assert!(BoundFeeModel::from_bounded_json(truncated).is_none());
    }

    #[test]
    fn bound_model_rejects_unsupported_assessment_unit() {
        let mut registry = ChargeRuleRegistry::new();
        registry.register(rule(
            "brokerage",
            "BROKERAGE",
            AssessmentUnit::Trade,
            ChargeBasis::TurnoverPaise,
            ExactRate {
                numerator: 10,
                denominator: 1_000_000,
            },
        ));
        let error = registry
            .resolve_bound_fee_model(&context())
            .unwrap_err();
        assert_eq!(error, ChargeUnverifiedReason::UnsupportedAssessmentUnit);
    }

    #[test]
    fn bound_model_rejects_missing_and_duplicate_charge_types() {
        let mut missing = context();
        missing.required_charge_types.push("STT".to_owned());
        assert_eq!(
            registry().resolve_bound_fee_model(&missing).unwrap_err(),
            ChargeUnverifiedReason::MissingRule
        );

        let mut duplicate = ChargeRuleRegistry::new();
        duplicate.register(rule(
            "brokerage",
            "BROKERAGE",
            AssessmentUnit::Order,
            ChargeBasis::TurnoverPaise,
            ExactRate {
                numerator: 1,
                denominator: 1_000_000,
            },
        ));
        duplicate.register(rule(
            "exchange-a",
            "EXCHANGE",
            AssessmentUnit::Order,
            ChargeBasis::TurnoverPaise,
            ExactRate {
                numerator: 3,
                denominator: 1_000_000,
            },
        ));
        duplicate.register(rule(
            "exchange-b",
            "EXCHANGE",
            AssessmentUnit::Order,
            ChargeBasis::TurnoverPaise,
            ExactRate {
                numerator: 4,
                denominator: 1_000_000,
            },
        ));
        assert_eq!(
            duplicate
                .resolve_bound_fee_model(&context())
                .unwrap_err(),
            ChargeUnverifiedReason::AmbiguousOverlappingRules
        );
    }
}
