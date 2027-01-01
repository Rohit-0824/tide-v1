//! V6-15 Strategy Interface & Minimal Catalog (`DR05`, `DR43`).
//!
//! Pure `std`, zero external dependencies, `#![forbid(unsafe_code)]`.
//! Provides versioned strategy descriptors, bounded parameter validation
//! (without silent clamping), immutable read-only observations, deterministic
//! decisions with explicit abstention, and strict execution isolation.
//!
//! Scope boundary:
//! - Strategies have ZERO capability to mutate financial state, place/cancel
//!   orders, alter risk/halt controls, read credentials, access filesystems,
//!   or initiate network I/O.
//! - Experiment manifests, trial counters, and sealed holdouts belong strictly
//!   to `V6-17` (`agents/experiments.py`), NOT this module.

use crate::Quote;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Current supported schema version for [`StrategyDescriptor`].
pub const DESCRIPTOR_SCHEMA_VERSION: u32 = 1;

/// Structural classification tag on every strategy output.
pub const SIMULATION_ONLY_TAG: &str = "SIMULATION_ONLY";

/// Semantic version for a strategy implementation.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SemVer {
    pub major: u16,
    pub minor: u16,
    pub patch: u16,
}

impl SemVer {
    pub const fn new(major: u16, minor: u16, patch: u16) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Validates a stable strategy identifier (separate from human display names).
/// Must be 1..=64 ASCII chars from `[a-z0-9._-]`, starting and ending with `[a-z0-9]`.
pub fn is_valid_strategy_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    let is_alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    if !is_alnum(bytes[0]) || !is_alnum(bytes[bytes.len() - 1]) {
        return false;
    }
    bytes
        .iter()
        .all(|&b| is_alnum(b) || b == b'.' || b == b'_' || b == b'-')
}

/// Market-data fidelity level carried by an observation or required by a strategy.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DataFidelity {
    Ohlcv = 0,
    L1 = 1,
    L2 = 2,
    L3 = 3,
}

/// Exchange trading-session state attached to an observation.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum SessionState {
    PreOpen,
    Continuous,
    Closing,
    Halted,
    Closed,
}

/// Observation quality marker attached before strategy evaluation.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum DataQuality {
    Clean,
    Stale,
    GapDetected,
    DuplicateDetected,
    Malformed,
}

/// Directional research intent emitted by a pure strategy evaluation.
/// Carries no order/execution authority.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum SignalDirection {
    Long,
    Flat,
}

/// Explicit, typed abstention reason when a strategy cannot emit a valid signal.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum AbstainReason {
    InsufficientWarmup,
    StaleObservation,
    MissingRequiredFeature,
    UnsupportedFidelity,
    InvalidConfiguration,
    UnavailableObservation,
    SessionClosed,
    PolicyCertaintyAbstention,
}

/// Fail-closed validation and contract errors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StrategyError {
    UnsupportedSchemaVersion { found: u32, expected: u32 },
    InvalidStrategyId(String),
    EmptyDisplayName,
    DuplicateStrategyIdentity { id: String, version: SemVer },
    ConflictingStrategyIdentity {
        id: String,
        existing_display_name: String,
        new_display_name: String,
    },
    SimulationOnlyRequired,
    InvalidDescriptor(String),
    MissingRequiredParameter(String),
    UnknownParameter(String),
    InvalidParameterType { name: String, expected: &'static str },
    NonFiniteParameter(String),
    ParameterOutOfRange { name: String },
    InvalidEnumValue { name: String, value: String },
    CrossParameterViolation(String),
    LookbackExceedsMaximum {
        name: String,
        value: i64,
        max_allowed: i64,
    },
    FutureObservationLeakage {
        event_ms: i64,
        observed_at_ms: i64,
    },
    InvalidObservation(String),
    InvalidDecision(String),
    OutOfOrderVersion {
        id: String,
        existing_version: SemVer,
        new_version: SemVer,
    },
}

impl fmt::Display for StrategyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for StrategyError {}

/// Bounded parameter domain specification (zero silent clamping).
#[derive(Clone, Debug, PartialEq)]
pub enum ParamKind {
    IntRange {
        min: i64,
        max: i64,
    },
    DecimalScaledRange {
        scale: u8,
        min_scaled: i64,
        max_scaled: i64,
    },
    FloatRange {
        min: f64,
        max: f64,
    },
    Enum {
        allowed: Vec<String>,
    },
}

/// Parameter metadata declared on a [`StrategyDescriptor`].
#[derive(Clone, Debug, PartialEq)]
pub struct ParamSpec {
    pub name: String,
    pub required: bool,
    pub kind: ParamKind,
    pub description: String,
}

/// Typed parameter value supplied by a caller prior to validation.
#[derive(Clone, Debug, PartialEq)]
pub enum ParamValue {
    Int(i64),
    DecimalScaled { scaled: i64, scale: u8 },
    Float(f64),
    Enum(String),
}

/// Cross-parameter invariant enforced after individual bounds pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CrossParamRule {
    StrictlyLess { lhs: String, rhs: String },
    MaxLookback { param: String, max_allowed: i64 },
}

/// Immutable, pre-validated parameter set passed into [`StrategyPort::evaluate`].
/// Bound to a specific `(strategy_id, strategy_version)` and constructed only
/// via [`StrategyDescriptor::validate_params`].
#[derive(Clone, Debug, PartialEq)]
pub struct ValidatedParams {
    strategy_id: String,
    strategy_version: SemVer,
    values: BTreeMap<String, ParamValue>,
}

impl ValidatedParams {
    pub fn strategy_id(&self) -> &str {
        &self.strategy_id
    }

    pub fn strategy_version(&self) -> SemVer {
        self.strategy_version
    }

    pub fn get_int(&self, name: &str) -> Option<i64> {
        match self.values.get(name) {
            Some(ParamValue::Int(v)) => Some(*v),
            _ => None,
        }
    }

    pub fn get_decimal_scaled(&self, name: &str) -> Option<(i64, u8)> {
        match self.values.get(name) {
            Some(ParamValue::DecimalScaled { scaled, scale }) => Some((*scaled, *scale)),
            _ => None,
        }
    }

    pub fn get_float(&self, name: &str) -> Option<f64> {
        match self.values.get(name) {
            Some(ParamValue::Float(v)) => Some(*v),
            _ => None,
        }
    }

    pub fn get_enum(&self, name: &str) -> Option<&str> {
        match self.values.get(name) {
            Some(ParamValue::Enum(s)) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
}

/// Versioned, self-describing strategy contract.
#[derive(Clone, Debug, PartialEq)]
pub struct StrategyDescriptor {
    pub schema_version: u32,
    pub id: String,
    pub version: SemVer,
    pub display_name: String,
    pub required_data: Vec<String>,
    pub required_features: Vec<String>,
    pub supported_fidelities: Vec<DataFidelity>,
    pub warmup_bars: usize,
    pub max_lookback: usize,
    pub max_staleness_ms: i64,
    pub uses_randomness: bool,
    pub simulation_only: bool,
    pub parameters: Vec<ParamSpec>,
    pub cross_param_rules: Vec<CrossParamRule>,
    pub output_contract: String,
    pub assumptions_and_limitations: Vec<String>,
}

impl StrategyDescriptor {
    /// Validates descriptor schema, identity, safety flags, and parameter specs.
    pub fn validate(&self) -> Result<(), StrategyError> {
        if self.schema_version != DESCRIPTOR_SCHEMA_VERSION {
            return Err(StrategyError::UnsupportedSchemaVersion {
                found: self.schema_version,
                expected: DESCRIPTOR_SCHEMA_VERSION,
            });
        }
        if !is_valid_strategy_id(&self.id) {
            return Err(StrategyError::InvalidStrategyId(self.id.clone()));
        }
        if self.display_name.trim().is_empty() {
            return Err(StrategyError::EmptyDisplayName);
        }
        if !self.simulation_only {
            return Err(StrategyError::SimulationOnlyRequired);
        }
        if self.supported_fidelities.is_empty() {
            return Err(StrategyError::InvalidDescriptor(
                "supported_fidelities must not be empty".to_string(),
            ));
        }
        if self.max_staleness_ms < 0 {
            return Err(StrategyError::InvalidDescriptor(
                "max_staleness_ms must be non-negative".to_string(),
            ));
        }
        if self.warmup_bars > self.max_lookback {
            return Err(StrategyError::InvalidDescriptor(
                "warmup_bars must not exceed max_lookback".to_string(),
            ));
        }
        if self.output_contract.trim().is_empty() {
            return Err(StrategyError::InvalidDescriptor(
                "output_contract must not be empty".to_string(),
            ));
        }

        let mut spec_map: BTreeMap<&str, &ParamSpec> = BTreeMap::new();
        for spec in &self.parameters {
            if spec.name.trim().is_empty() {
                return Err(StrategyError::InvalidDescriptor(
                    "parameter name must not be empty".to_string(),
                ));
            }
            if spec_map.insert(spec.name.as_str(), spec).is_some() {
                return Err(StrategyError::InvalidDescriptor(format!(
                    "duplicate parameter spec: {}",
                    spec.name
                )));
            }
            match &spec.kind {
                ParamKind::IntRange { min, max } => {
                    if min > max {
                        return Err(StrategyError::InvalidDescriptor(format!(
                            "invalid int range for {}",
                            spec.name
                        )));
                    }
                }
                ParamKind::DecimalScaledRange {
                    scale,
                    min_scaled,
                    max_scaled,
                } => {
                    if *scale > 18 || min_scaled > max_scaled {
                        return Err(StrategyError::InvalidDescriptor(format!(
                            "invalid decimal range for {}",
                            spec.name
                        )));
                    }
                }
                ParamKind::FloatRange { min, max } => {
                    if !min.is_finite() || !max.is_finite() || min > max {
                        return Err(StrategyError::InvalidDescriptor(format!(
                            "invalid float range for {}",
                            spec.name
                        )));
                    }
                }
                ParamKind::Enum { allowed } => {
                    if allowed.is_empty() {
                        return Err(StrategyError::InvalidDescriptor(format!(
                            "empty enum values for {}",
                            spec.name
                        )));
                    }
                    let mut uniq = BTreeSet::new();
                    for v in allowed {
                        if v.trim().is_empty() || !uniq.insert(v.as_str()) {
                            return Err(StrategyError::InvalidDescriptor(format!(
                                "invalid or duplicate enum value for {}",
                                spec.name
                            )));
                        }
                    }
                }
            }
        }

        for rule in &self.cross_param_rules {
            match rule {
                CrossParamRule::StrictlyLess { lhs, rhs } => {
                    if lhs == rhs {
                        return Err(StrategyError::InvalidDescriptor(format!(
                            "cross-parameter rule compares parameter to itself: {lhs}"
                        )));
                    }
                    let (Some(lspec), Some(rspec)) =
                        (spec_map.get(lhs.as_str()), spec_map.get(rhs.as_str()))
                    else {
                        return Err(StrategyError::InvalidDescriptor(format!(
                            "cross-parameter rule references unknown parameter: {lhs} < {rhs}"
                        )));
                    };
                    let compatible = match (&lspec.kind, &rspec.kind) {
                        (ParamKind::IntRange { .. }, ParamKind::IntRange { .. }) => true,
                        (
                            ParamKind::DecimalScaledRange { scale: sa, .. },
                            ParamKind::DecimalScaledRange { scale: sb, .. },
                        ) => sa == sb,
                        _ => false,
                    };
                    if !compatible {
                        return Err(StrategyError::InvalidDescriptor(format!(
                            "incompatible parameter kinds for {lhs} < {rhs}"
                        )));
                    }
                }
                CrossParamRule::MaxLookback { param, max_allowed } => {
                    let Some(spec) = spec_map.get(param.as_str()) else {
                        return Err(StrategyError::InvalidDescriptor(format!(
                            "max lookback rule references unknown parameter: {param}"
                        )));
                    };
                    match spec.kind {
                        ParamKind::IntRange { min, .. } if min >= 0 => {}
                        _ => {
                            return Err(StrategyError::InvalidDescriptor(format!(
                                "max lookback rule requires non-negative IntRange parameter: {param}"
                            )));
                        }
                    }
                    if *max_allowed < 0 || (*max_allowed as u128) > (self.max_lookback as u128) {
                        return Err(StrategyError::InvalidDescriptor(format!(
                            "max lookback rule out of bounds for {param}"
                        )));
                    }
                }
            }
        }
        Ok(())
    }

    /// Validates caller-supplied parameters strictly without silent clamping.
    pub fn validate_params(
        &self,
        raw: &BTreeMap<String, ParamValue>,
    ) -> Result<ValidatedParams, StrategyError> {
        self.validate()?;
        self.validate_params_after_descriptor(raw)
    }

    /// Parameter validation body for callers that already ran [`Self::validate`].
    fn validate_params_after_descriptor(
        &self,
        raw: &BTreeMap<String, ParamValue>,
    ) -> Result<ValidatedParams, StrategyError> {
        let spec_map: BTreeMap<&str, &ParamSpec> = self
            .parameters
            .iter()
            .map(|s| (s.name.as_str(), s))
            .collect();

        for key in raw.keys() {
            if !spec_map.contains_key(key.as_str()) {
                return Err(StrategyError::UnknownParameter(key.clone()));
            }
        }

        let mut validated = BTreeMap::new();
        for spec in &self.parameters {
            let Some(val) = raw.get(&spec.name) else {
                if spec.required {
                    return Err(StrategyError::MissingRequiredParameter(spec.name.clone()));
                }
                continue;
            };
            match (&spec.kind, val) {
                (ParamKind::IntRange { min, max }, ParamValue::Int(v)) => {
                    if v < min || v > max {
                        return Err(StrategyError::ParameterOutOfRange {
                            name: spec.name.clone(),
                        });
                    }
                    validated.insert(spec.name.clone(), val.clone());
                }
                (ParamKind::IntRange { .. }, _) => {
                    return Err(StrategyError::InvalidParameterType {
                        name: spec.name.clone(),
                        expected: "Int",
                    });
                }
                (
                    ParamKind::DecimalScaledRange {
                        scale,
                        min_scaled,
                        max_scaled,
                    },
                    ParamValue::DecimalScaled {
                        scaled,
                        scale: v_scale,
                    },
                ) => {
                    if v_scale != scale {
                        return Err(StrategyError::InvalidParameterType {
                            name: spec.name.clone(),
                            expected: "DecimalScaled(matching scale)",
                        });
                    }
                    if scaled < min_scaled || scaled > max_scaled {
                        return Err(StrategyError::ParameterOutOfRange {
                            name: spec.name.clone(),
                        });
                    }
                    validated.insert(spec.name.clone(), val.clone());
                }
                (ParamKind::DecimalScaledRange { .. }, _) => {
                    return Err(StrategyError::InvalidParameterType {
                        name: spec.name.clone(),
                        expected: "DecimalScaled",
                    });
                }
                (ParamKind::FloatRange { min, max }, ParamValue::Float(v)) => {
                    if !v.is_finite() {
                        return Err(StrategyError::NonFiniteParameter(spec.name.clone()));
                    }
                    if v < min || v > max {
                        return Err(StrategyError::ParameterOutOfRange {
                            name: spec.name.clone(),
                        });
                    }
                    validated.insert(spec.name.clone(), val.clone());
                }
                (ParamKind::FloatRange { .. }, _) => {
                    return Err(StrategyError::InvalidParameterType {
                        name: spec.name.clone(),
                        expected: "Float",
                    });
                }
                (ParamKind::Enum { allowed }, ParamValue::Enum(s)) => {
                    if !allowed.iter().any(|a| a == s) {
                        return Err(StrategyError::InvalidEnumValue {
                            name: spec.name.clone(),
                            value: s.clone(),
                        });
                    }
                    validated.insert(spec.name.clone(), val.clone());
                }
                (ParamKind::Enum { .. }, _) => {
                    return Err(StrategyError::InvalidParameterType {
                        name: spec.name.clone(),
                        expected: "Enum",
                    });
                }
            }
        }

        for rule in &self.cross_param_rules {
            match rule {
                CrossParamRule::StrictlyLess { lhs, rhs } => {
                    if let (Some(l), Some(r)) = (validated.get(lhs), validated.get(rhs)) {
                        let ok = match (l, r) {
                            (ParamValue::Int(a), ParamValue::Int(b)) => a < b,
                            (
                                ParamValue::DecimalScaled {
                                    scaled: a,
                                    scale: sa,
                                },
                                ParamValue::DecimalScaled {
                                    scaled: b,
                                    scale: sb,
                                },
                            ) if sa == sb => a < b,
                            _ => {
                                return Err(StrategyError::CrossParameterViolation(format!(
                                    "incompatible types for {lhs} < {rhs}"
                                )));
                            }
                        };
                        if !ok {
                            return Err(StrategyError::CrossParameterViolation(format!(
                                "expected {lhs} < {rhs}"
                            )));
                        }
                    }
                }
                CrossParamRule::MaxLookback { param, max_allowed } => {
                    match validated.get(param) {
                        Some(ParamValue::Int(v)) => {
                            if v > max_allowed {
                                return Err(StrategyError::LookbackExceedsMaximum {
                                    name: param.clone(),
                                    value: *v,
                                    max_allowed: *max_allowed,
                                });
                            }
                        }
                        Some(_) => {
                            return Err(StrategyError::CrossParameterViolation(format!(
                                "max lookback rule requires Int parameter: {param}"
                            )));
                        }
                        None => {}
                    }
                }
            }
        }

        Ok(ValidatedParams {
            strategy_id: self.id.clone(),
            strategy_version: self.version,
            values: validated,
        })
    }
}

/// Immutable, validated market observation delivered by read-only reference.
#[derive(Clone, Debug)]
pub struct StrategyObservation {
    instrument: String,
    source_event_ms: i64,
    observed_at_ms: i64,
    fidelity: DataFidelity,
    session_state: SessionState,
    quality: DataQuality,
    history: Vec<Quote>,
    available_features: BTreeSet<String>,
}

impl StrategyObservation {
    #[allow(clippy::too_many_arguments)]
    pub fn try_new(
        instrument: impl Into<String>,
        source_event_ms: i64,
        observed_at_ms: i64,
        fidelity: DataFidelity,
        session_state: SessionState,
        quality: DataQuality,
        history: Vec<Quote>,
        available_features: BTreeSet<String>,
    ) -> Result<Self, StrategyError> {
        let instrument = instrument.into();
        if instrument.trim().is_empty() {
            return Err(StrategyError::InvalidObservation(
                "instrument must not be empty".to_string(),
            ));
        }
        if source_event_ms < 0 || observed_at_ms < 0 {
            return Err(StrategyError::InvalidObservation(
                "timestamps must be non-negative".to_string(),
            ));
        }
        if source_event_ms > observed_at_ms {
            return Err(StrategyError::FutureObservationLeakage {
                event_ms: source_event_ms,
                observed_at_ms,
            });
        }
        let mut prev_now: Option<i64> = None;
        let mut prev_source: Option<i64> = None;
        for q in &history {
            if q.now_ms() > observed_at_ms {
                return Err(StrategyError::FutureObservationLeakage {
                    event_ms: q.now_ms(),
                    observed_at_ms,
                });
            }
            if q.source_ms() > observed_at_ms {
                return Err(StrategyError::FutureObservationLeakage {
                    event_ms: q.source_ms(),
                    observed_at_ms,
                });
            }
            if quality == DataQuality::Clean {
                if let Some(prev) = prev_now {
                    if q.now_ms() <= prev {
                        return Err(StrategyError::InvalidObservation(
                            "clean history must have strictly increasing timestamps".to_string(),
                        ));
                    }
                }
                if let Some(prev_src) = prev_source {
                    if q.source_ms() < prev_src {
                        return Err(StrategyError::InvalidObservation(
                            "clean history must have non-decreasing source timestamps".to_string(),
                        ));
                    }
                }
            }
            prev_now = Some(q.now_ms());
            prev_source = Some(q.source_ms());
        }
        Ok(Self {
            instrument,
            source_event_ms,
            observed_at_ms,
            fidelity,
            session_state,
            quality,
            history,
            available_features,
        })
    }

    pub fn instrument(&self) -> &str {
        &self.instrument
    }

    pub fn source_event_ms(&self) -> i64 {
        self.source_event_ms
    }

    pub fn observed_at_ms(&self) -> i64 {
        self.observed_at_ms
    }

    pub fn staleness_ms(&self) -> i64 {
        self.observed_at_ms - self.source_event_ms
    }

    pub fn fidelity(&self) -> DataFidelity {
        self.fidelity
    }

    pub fn session_state(&self) -> SessionState {
        self.session_state
    }

    pub fn quality(&self) -> DataQuality {
        self.quality
    }

    pub fn history(&self) -> &[Quote] {
        &self.history
    }

    pub fn available_features(&self) -> &BTreeSet<String> {
        &self.available_features
    }

    pub fn is_feature_available(&self, feature: &str) -> bool {
        self.available_features.contains(feature)
    }
}

/// Pure directional signal intent. Cannot submit or cancel orders directly.
/// Fields are private so callers cannot mutate `classification` away from `SIMULATION_ONLY`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignalIntent {
    classification: &'static str,
    strategy_id: String,
    strategy_version: SemVer,
    instrument: String,
    direction: SignalDirection,
    as_of_ms: i64,
    note: String,
}

impl SignalIntent {
    pub fn new_simulation_intent(
        strategy_id: impl Into<String>,
        strategy_version: SemVer,
        instrument: impl Into<String>,
        direction: SignalDirection,
        as_of_ms: i64,
        note: impl Into<String>,
    ) -> Self {
        Self {
            classification: SIMULATION_ONLY_TAG,
            strategy_id: strategy_id.into(),
            strategy_version,
            instrument: instrument.into(),
            direction,
            as_of_ms,
            note: note.into(),
        }
    }

    pub const fn classification(&self) -> &'static str {
        self.classification
    }

    pub fn strategy_id(&self) -> &str {
        &self.strategy_id
    }

    pub const fn strategy_version(&self) -> SemVer {
        self.strategy_version
    }

    pub fn instrument(&self) -> &str {
        &self.instrument
    }

    pub const fn direction(&self) -> SignalDirection {
        self.direction
    }

    pub const fn as_of_ms(&self) -> i64 {
        self.as_of_ms
    }

    pub fn note(&self) -> &str {
        &self.note
    }
}

/// Sealed capability token proving evaluation entered through [`evaluate_strategy`].
/// Has no public constructor, preventing callers from bypassing gate checks.
#[derive(Copy, Clone, Debug)]
pub struct EvalGuard(());

/// Deterministic decision returned by [`StrategyPort::evaluate`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StrategyDecision {
    Intent(SignalIntent),
    Abstain {
        classification: &'static str,
        strategy_id: String,
        strategy_version: SemVer,
        reason: AbstainReason,
    },
}

impl StrategyDecision {
    pub const fn classification(&self) -> &'static str {
        match self {
            Self::Intent(i) => i.classification(),
            Self::Abstain { classification, .. } => classification,
        }
    }

    pub fn strategy_id(&self) -> &str {
        match self {
            Self::Intent(i) => i.strategy_id(),
            Self::Abstain { strategy_id, .. } => strategy_id.as_str(),
        }
    }

    pub const fn strategy_version(&self) -> SemVer {
        match self {
            Self::Intent(i) => i.strategy_version(),
            Self::Abstain {
                strategy_version, ..
            } => *strategy_version,
        }
    }

    pub const fn is_abstain(&self) -> bool {
        matches!(self, Self::Abstain { .. })
    }

    pub const fn abstain_reason(&self) -> Option<AbstainReason> {
        match self {
            Self::Abstain { reason, .. } => Some(*reason),
            Self::Intent(_) => None,
        }
    }
}

/// Pure, read-only strategy contract (`V6-15`).
/// Implementations MUST have no filesystem, network, clock, credential,
/// ledger, OMS, or risk-mutation side effects.
pub trait StrategyPort {
    fn descriptor(&self) -> &StrategyDescriptor;

    fn evaluate(
        &self,
        guard: EvalGuard,
        observation: &StrategyObservation,
        params: &ValidatedParams,
    ) -> StrategyDecision;
}

/// Shared observation gates: look-ahead, quality, session, fidelity, staleness,
/// warm-up, and required-feature checks. Returns `Ok(Some(abstain))` when the
/// observation must be rejected without evaluating the strategy.
fn check_observation_gates(
    desc: &StrategyDescriptor,
    observation: &StrategyObservation,
) -> Result<Option<StrategyDecision>, StrategyError> {
    // Defense-in-depth look-ahead guard.
    if observation.source_event_ms() > observation.observed_at_ms() {
        return Err(StrategyError::FutureObservationLeakage {
            event_ms: observation.source_event_ms(),
            observed_at_ms: observation.observed_at_ms(),
        });
    }

    let abstain = |reason: AbstainReason| StrategyDecision::Abstain {
        classification: SIMULATION_ONLY_TAG,
        strategy_id: desc.id.clone(),
        strategy_version: desc.version,
        reason,
    };

    match observation.quality() {
        DataQuality::Clean => {}
        DataQuality::Stale => return Ok(Some(abstain(AbstainReason::StaleObservation))),
        DataQuality::GapDetected | DataQuality::DuplicateDetected | DataQuality::Malformed => {
            return Ok(Some(abstain(AbstainReason::UnavailableObservation)));
        }
    }

    if observation.session_state() != SessionState::Continuous {
        return Ok(Some(abstain(AbstainReason::SessionClosed)));
    }

    if !desc.supported_fidelities.contains(&observation.fidelity()) {
        return Ok(Some(abstain(AbstainReason::UnsupportedFidelity)));
    }

    if observation.staleness_ms() > desc.max_staleness_ms {
        return Ok(Some(abstain(AbstainReason::StaleObservation)));
    }

    if observation.history().len() < desc.warmup_bars {
        return Ok(Some(abstain(AbstainReason::InsufficientWarmup)));
    }

    for feat in &desc.required_features {
        if !observation.is_feature_available(feat) {
            return Ok(Some(abstain(AbstainReason::MissingRequiredFeature)));
        }
    }

    Ok(None)
}

/// Shared decision envelope checks: `SIMULATION_ONLY` classification, identity
/// binding to the descriptor, and intent instrument/timestamp alignment.
fn validate_decision_envelope(
    desc: &StrategyDescriptor,
    observation: &StrategyObservation,
    decision: StrategyDecision,
) -> Result<StrategyDecision, StrategyError> {
    if decision.classification() != SIMULATION_ONLY_TAG {
        return Err(StrategyError::SimulationOnlyRequired);
    }
    if decision.strategy_id() != desc.id || decision.strategy_version() != desc.version {
        return Err(StrategyError::InvalidDecision(format!(
            "decision identity mismatch: expected {}@{}, got {}@{}",
            desc.id,
            desc.version,
            decision.strategy_id(),
            decision.strategy_version()
        )));
    }
    if let StrategyDecision::Intent(ref intent) = decision {
        if intent.instrument() != observation.instrument()
            || intent.as_of_ms() != observation.observed_at_ms()
        {
            return Err(StrategyError::InvalidDecision(
                "intent instrument or timestamp does not match observation".to_string(),
            ));
        }
    }
    Ok(decision)
}

/// Canonical evaluation gate enforcing descriptor, parameter, look-ahead,
/// quality, session, fidelity, freshness, warm-up, feature, and output-metadata
/// invariants before returning a [`StrategyDecision`].
pub fn evaluate_strategy(
    strategy: &dyn StrategyPort,
    observation: &StrategyObservation,
    raw_params: &BTreeMap<String, ParamValue>,
) -> Result<StrategyDecision, StrategyError> {
    let desc = strategy.descriptor();
    desc.validate()?;
    let validated = desc.validate_params_after_descriptor(raw_params)?;
    if let Some(abstain) = check_observation_gates(desc, observation)? {
        return Ok(abstain);
    }
    let decision = strategy.evaluate(EvalGuard(()), observation, &validated);
    validate_decision_envelope(desc, observation, decision)
}

/// Pre-bound evaluation path for [`ThreeBidBaselineStrategy`]. Shares the exact
/// same look-ahead, quality, session, fidelity, staleness, warm-up, feature, and
/// `SIMULATION_ONLY` checks as [`evaluate_strategy`] (single source of truth).
pub fn evaluate_three_bid_bound(
    strategy: &ThreeBidBaselineStrategy,
    observation: &StrategyObservation,
    params: BoundThreeBidParams,
) -> Result<StrategyDecision, StrategyError> {
    let desc = strategy.descriptor();
    desc.validate()?;
    if params.strategy_version != desc.version {
        return Err(StrategyError::InvalidDescriptor(format!(
            "bound params version mismatch: expected {}@{}, got version {}",
            desc.id, desc.version, params.strategy_version
        )));
    }
    if let Some(abstain) = check_observation_gates(desc, observation)? {
        return Ok(abstain);
    }
    let decision = strategy.evaluate_bound(EvalGuard(()), observation, params);
    validate_decision_envelope(desc, observation, decision)
}

/// Built-in reference strategy #1: always abstains under the certainty policy.
pub struct CertaintyAbstainStrategy {
    descriptor: StrategyDescriptor,
}

impl CertaintyAbstainStrategy {
    pub fn new() -> Self {
        Self {
            descriptor: StrategyDescriptor {
                schema_version: DESCRIPTOR_SCHEMA_VERSION,
                id: "tide.certainty.abstain".to_string(),
                version: SemVer::new(1, 0, 0),
                display_name: "Certainty Abstain Baseline".to_string(),
                required_data: vec!["l1_quotes".to_string()],
                required_features: Vec::new(),
                supported_fidelities: vec![DataFidelity::L1, DataFidelity::L2],
                warmup_bars: 1,
                max_lookback: 10,
                max_staleness_ms: 500,
                uses_randomness: false,
                simulation_only: true,
                parameters: Vec::new(),
                cross_param_rules: Vec::new(),
                output_contract: "StrategyDecision::Abstain(PolicyCertaintyAbstention)"
                    .to_string(),
                assumptions_and_limitations: vec![
                    "SIMULATION_ONLY: never places orders.".to_string(),
                    "No randomness used; deterministic abstention.".to_string(),
                ],
            },
        }
    }
}

impl Default for CertaintyAbstainStrategy {
    fn default() -> Self {
        Self::new()
    }
}

impl StrategyPort for CertaintyAbstainStrategy {
    fn descriptor(&self) -> &StrategyDescriptor {
        &self.descriptor
    }

    fn evaluate(
        &self,
        _guard: EvalGuard,
        _observation: &StrategyObservation,
        _params: &ValidatedParams,
    ) -> StrategyDecision {
        StrategyDecision::Abstain {
            classification: SIMULATION_ONLY_TAG,
            strategy_id: self.descriptor.id.clone(),
            strategy_version: self.descriptor.version,
            reason: AbstainReason::PolicyCertaintyAbstention,
        }
    }
}

/// Policy branch resolved once when parameters are bound.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ThreeBidPolicyMode {
    Paper,
    Certainty,
}

/// `Copy` immutable token holding validated hot-path parameters bound to a
/// specific [`ThreeBidBaselineStrategy`] `(id, version)`. It cannot be built
/// without passing validation ([`BoundThreeBidParams::bind`] rejects forged or
/// mismatched [`ValidatedParams`]) and cannot bypass [`EvalGuard`] gates.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct BoundThreeBidParams {
    strategy_version: SemVer,
    policy_mode: ThreeBidPolicyMode,
    min_rising_steps: usize,
}

impl BoundThreeBidParams {
    pub fn bind(
        strategy: &ThreeBidBaselineStrategy,
        params: &ValidatedParams,
    ) -> Result<Self, StrategyError> {
        let desc = strategy.descriptor();
        desc.validate()?;
        if params.strategy_id() != desc.id || params.strategy_version() != desc.version {
            return Err(StrategyError::InvalidDescriptor(format!(
                "validated params identity mismatch: expected {}@{}, got {}@{}",
                desc.id,
                desc.version,
                params.strategy_id(),
                params.strategy_version()
            )));
        }
        let policy_mode = match params.get_enum("policy_mode") {
            Some("paper") => ThreeBidPolicyMode::Paper,
            Some("certainty") => ThreeBidPolicyMode::Certainty,
            Some(other) => {
                return Err(StrategyError::InvalidEnumValue {
                    name: "policy_mode".to_string(),
                    value: other.to_string(),
                });
            }
            None => {
                return Err(StrategyError::MissingRequiredParameter(
                    "policy_mode".to_string(),
                ));
            }
        };
        let min_steps = params.get_int("min_rising_steps").ok_or_else(|| {
            StrategyError::MissingRequiredParameter("min_rising_steps".to_string())
        })?;
        let min_rising_steps = usize::try_from(min_steps).map_err(|_| {
            StrategyError::ParameterOutOfRange {
                name: "min_rising_steps".to_string(),
            }
        })?;
        if min_rising_steps < 1 {
            return Err(StrategyError::ParameterOutOfRange {
                name: "min_rising_steps".to_string(),
            });
        }
        Ok(Self {
            strategy_version: desc.version,
            policy_mode,
            min_rising_steps,
        })
    }

    pub const fn policy_mode(self) -> ThreeBidPolicyMode {
        self.policy_mode
    }

    pub const fn min_rising_steps(self) -> usize {
        self.min_rising_steps
    }
}

/// Built-in reference strategy #2: pure deterministic three-bid baseline rule
/// exercising versioned descriptors, bounded parameters, warm-up, freshness,
/// and strict read-only observation handling.
pub struct ThreeBidBaselineStrategy {
    descriptor: StrategyDescriptor,
}

impl ThreeBidBaselineStrategy {
    pub fn new() -> Self {
        Self {
            descriptor: StrategyDescriptor {
                schema_version: DESCRIPTOR_SCHEMA_VERSION,
                id: "tide.baseline.three-bid".to_string(),
                version: SemVer::new(1, 0, 0),
                display_name: "Three-Bid L1 Baseline".to_string(),
                required_data: vec!["l1_quotes".to_string()],
                required_features: vec!["bid_ask_depth".to_string()],
                supported_fidelities: vec![DataFidelity::L1, DataFidelity::L2],
                warmup_bars: 3,
                max_lookback: 60,
                max_staleness_ms: 500,
                uses_randomness: false,
                simulation_only: true,
                parameters: vec![
                    ParamSpec {
                        name: "tick_paise".to_string(),
                        required: true,
                        kind: ParamKind::IntRange {
                            min: 1,
                            max: 10_000,
                        },
                        description: "Minimum instrument tick size in INR paise.".to_string(),
                    },
                    ParamSpec {
                        name: "min_rising_steps".to_string(),
                        required: true,
                        kind: ParamKind::IntRange { min: 2, max: 10 },
                        description: "Consecutive rising bid/ask observations required."
                            .to_string(),
                    },
                    ParamSpec {
                        name: "fast_window".to_string(),
                        required: true,
                        kind: ParamKind::IntRange { min: 1, max: 20 },
                        description: "Short lookback window in bars.".to_string(),
                    },
                    ParamSpec {
                        name: "slow_window".to_string(),
                        required: true,
                        kind: ParamKind::IntRange { min: 2, max: 60 },
                        description: "Long lookback window in bars.".to_string(),
                    },
                    ParamSpec {
                        name: "policy_mode".to_string(),
                        required: true,
                        kind: ParamKind::Enum {
                            allowed: vec!["paper".to_string(), "certainty".to_string()],
                        },
                        description: "Paper research intent vs certainty abstention.".to_string(),
                    },
                    ParamSpec {
                        name: "confidence_weight".to_string(),
                        required: false,
                        kind: ParamKind::FloatRange { min: 0.0, max: 1.0 },
                        description: "Optional bounded advisory weight (rejects NaN/Inf)."
                            .to_string(),
                    },
                ],
                cross_param_rules: vec![
                    CrossParamRule::StrictlyLess {
                        lhs: "fast_window".to_string(),
                        rhs: "slow_window".to_string(),
                    },
                    CrossParamRule::MaxLookback {
                        param: "slow_window".to_string(),
                        max_allowed: 60,
                    },
                ],
                output_contract: "StrategyDecision::{Intent(Long|Flat), Abstain}".to_string(),
                assumptions_and_limitations: vec![
                    "SIMULATION_ONLY / UNQUALIFIED: research contract fixture, not investment advice.".to_string(),
                    "Uses no randomness; identical inputs and params produce identical decisions.".to_string(),
                    "tick_paise, fast_window, slow_window, and confidence_weight are validated schema-contract fixture params not used for trade sizing.".to_string(),
                ],
            },
        }
    }
}

impl ThreeBidBaselineStrategy {
    /// Validates raw params against this strategy's descriptor and freezes the
    /// hot-path policy fields into a pre-bound, copyable token.
    pub fn bind_params(
        &self,
        raw: &BTreeMap<String, ParamValue>,
    ) -> Result<BoundThreeBidParams, StrategyError> {
        self.descriptor.validate()?;
        let validated = self.descriptor.validate_params_after_descriptor(raw)?;
        BoundThreeBidParams::bind(self, &validated)
    }

    /// Evaluates using pre-bound validated parameters instead of re-scanning
    /// parameter strings and maps per bar. The sealed [`EvalGuard`] keeps the
    /// gate ordering identical to [`evaluate_strategy`].
    pub fn evaluate_bound(
        &self,
        _guard: EvalGuard,
        observation: &StrategyObservation,
        params: BoundThreeBidParams,
    ) -> StrategyDecision {
        match params.policy_mode() {
            ThreeBidPolicyMode::Certainty => self.abstain(AbstainReason::PolicyCertaintyAbstention),
            ThreeBidPolicyMode::Paper => self.evaluate_paper(observation, params.min_rising_steps()),
        }
    }

    fn abstain(&self, reason: AbstainReason) -> StrategyDecision {
        StrategyDecision::Abstain {
            classification: SIMULATION_ONLY_TAG,
            strategy_id: self.descriptor.id.clone(),
            strategy_version: self.descriptor.version,
            reason,
        }
    }

    fn evaluate_paper(
        &self,
        observation: &StrategyObservation,
        min_steps_usize: usize,
    ) -> StrategyDecision {
        let hist_all = observation.history();
        let hist = if hist_all.len() > self.descriptor.max_lookback {
            &hist_all[hist_all.len() - self.descriptor.max_lookback..]
        } else {
            hist_all
        };
        let needed = min_steps_usize.saturating_add(1);
        if hist.len() < needed {
            return self.abstain(AbstainReason::InsufficientWarmup);
        }
        let tail = &hist[hist.len() - needed..];
        let rising = tail
            .windows(2)
            .all(|w| w[1].bid_paise() > w[0].bid_paise() && w[1].ask_paise() > w[0].ask_paise());
        let last = &tail[tail.len() - 1];
        let bq = last.bid_qty() as i128;
        let aq = last.ask_qty() as i128;
        let has_pressure = 10 * (bq - aq) >= 3 * (bq + aq);

        let direction = if rising && has_pressure {
            SignalDirection::Long
        } else {
            SignalDirection::Flat
        };

        StrategyDecision::Intent(SignalIntent::new_simulation_intent(
            self.descriptor.id.clone(),
            self.descriptor.version,
            observation.instrument(),
            direction,
            observation.observed_at_ms(),
            if direction == SignalDirection::Long {
                "rising_quotes_with_bid_pressure"
            } else {
                "conditions_not_met_stay_flat"
            },
        ))
    }
}

impl Default for ThreeBidBaselineStrategy {
    fn default() -> Self {
        Self::new()
    }
}

impl StrategyPort for ThreeBidBaselineStrategy {
    fn descriptor(&self) -> &StrategyDescriptor {
        &self.descriptor
    }

    fn evaluate(
        &self,
        _guard: EvalGuard,
        observation: &StrategyObservation,
        params: &ValidatedParams,
    ) -> StrategyDecision {
        if params.strategy_id() != self.descriptor.id
            || params.strategy_version() != self.descriptor.version
        {
            return self.abstain(AbstainReason::InvalidConfiguration);
        }
        let Some(mode) = params.get_enum("policy_mode") else {
            return self.abstain(AbstainReason::InvalidConfiguration);
        };
        if mode == "certainty" {
            return self.abstain(AbstainReason::PolicyCertaintyAbstention);
        }
        let Some(min_steps) = params.get_int("min_rising_steps") else {
            return self.abstain(AbstainReason::InvalidConfiguration);
        };
        let Ok(min_steps_usize) = usize::try_from(min_steps) else {
            return self.abstain(AbstainReason::InvalidConfiguration);
        };
        if min_steps_usize < 1 {
            return self.abstain(AbstainReason::InvalidConfiguration);
        }
        self.evaluate_paper(observation, min_steps_usize)
    }
}

/// Minimal descriptor lookup catalog for `V6-15`.
/// Does NOT implement `V6-17` experiment manifests, trial counters, or holdout locks.
pub struct StrategyCatalog {
    entries: BTreeMap<(String, SemVer), Box<dyn StrategyPort>>,
    display_names: BTreeMap<String, String>,
}

impl StrategyCatalog {
    pub fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
            display_names: BTreeMap::new(),
        }
    }

    pub fn with_builtin_defaults() -> Result<Self, StrategyError> {
        let mut catalog = Self::new();
        catalog.register(Box::new(CertaintyAbstainStrategy::new()))?;
        catalog.register(Box::new(ThreeBidBaselineStrategy::new()))?;
        Ok(catalog)
    }

    pub fn register(&mut self, strategy: Box<dyn StrategyPort>) -> Result<(), StrategyError> {
        let desc = strategy.descriptor();
        desc.validate()?;
        let key = (desc.id.clone(), desc.version);
        if self.entries.contains_key(&key) {
            return Err(StrategyError::DuplicateStrategyIdentity {
                id: desc.id.clone(),
                version: desc.version,
            });
        }
        if let Some(existing_name) = self.display_names.get(&desc.id) {
            if existing_name != &desc.display_name {
                return Err(StrategyError::ConflictingStrategyIdentity {
                    id: desc.id.clone(),
                    existing_display_name: existing_name.clone(),
                    new_display_name: desc.display_name.clone(),
                });
            }
            if let Some((_, existing_ver)) = self
                .entries
                .keys()
                .filter(|(entry_id, _)| entry_id == &desc.id)
                .max_by_key(|(_, ver)| *ver)
            {
                if *existing_ver > desc.version {
                    return Err(StrategyError::OutOfOrderVersion {
                        id: desc.id.clone(),
                        existing_version: *existing_ver,
                        new_version: desc.version,
                    });
                }
            }
        } else {
            self.display_names
                .insert(desc.id.clone(), desc.display_name.clone());
        }
        self.entries.insert(key, strategy);
        Ok(())
    }

    pub fn get(&self, id: &str, version: SemVer) -> Option<&dyn StrategyPort> {
        self.entries
            .get(&(id.to_string(), version))
            .map(AsRef::as_ref)
    }

    pub fn get_latest(&self, id: &str) -> Option<&dyn StrategyPort> {
        self.entries
            .iter()
            .filter(|((entry_id, _), _)| entry_id == id)
            .max_by_key(|((_, ver), _)| *ver)
            .map(|(_, s)| s.as_ref())
    }

    pub fn list_descriptors(&self) -> Vec<&StrategyDescriptor> {
        self.entries.values().map(|s| s.descriptor()).collect()
    }
}

impl Default for StrategyCatalog {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn baseline_raw_params(policy_mode: &str) -> BTreeMap<String, ParamValue> {
        let mut m = BTreeMap::new();
        m.insert("tick_paise".to_string(), ParamValue::Int(5));
        m.insert("min_rising_steps".to_string(), ParamValue::Int(2));
        m.insert("fast_window".to_string(), ParamValue::Int(3));
        m.insert("slow_window".to_string(), ParamValue::Int(10));
        m.insert(
            "policy_mode".to_string(),
            ParamValue::Enum(policy_mode.to_string()),
        );
        m.insert("confidence_weight".to_string(), ParamValue::Float(0.5));
        m
    }

    fn rising_quotes() -> Vec<Quote> {
        vec![
            Quote::new_validated(1_000, 950, 10_000, 10_010, 1_000, 100).expect("quote"),
            Quote::new_validated(2_000, 1_950, 10_010, 10_020, 1_000, 100).expect("quote"),
            Quote::new_validated(3_000, 2_950, 10_020, 10_030, 1_000, 100).expect("quote"),
        ]
    }

    fn features(with_depth: bool) -> BTreeSet<String> {
        let mut f = BTreeSet::new();
        if with_depth {
            f.insert("bid_ask_depth".to_string());
        }
        f
    }

    #[allow(clippy::too_many_arguments)]
    fn observation(
        history: Vec<Quote>,
        observed_at_ms: i64,
        source_event_ms: i64,
        fidelity: DataFidelity,
        session_state: SessionState,
        quality: DataQuality,
        available: BTreeSet<String>,
    ) -> StrategyObservation {
        StrategyObservation::try_new(
            "INFY",
            source_event_ms,
            observed_at_ms,
            fidelity,
            session_state,
            quality,
            history,
            available,
        )
        .expect("valid observation")
    }

    fn clean_obs(history: Vec<Quote>) -> StrategyObservation {
        observation(
            history,
            3_100,
            3_000,
            DataFidelity::L1,
            SessionState::Continuous,
            DataQuality::Clean,
            features(true),
        )
    }

    /// Oracle parity: the gated path and the pre-bound path must agree exactly,
    /// including identical error variants.
    fn parity(
        strategy: &ThreeBidBaselineStrategy,
        raw: &BTreeMap<String, ParamValue>,
        obs: &StrategyObservation,
    ) -> Result<StrategyDecision, StrategyError> {
        let direct = evaluate_strategy(strategy, obs, raw);
        let bound = strategy
            .bind_params(raw)
            .and_then(|params| evaluate_three_bid_bound(strategy, obs, params));
        assert_eq!(
            direct, bound,
            "evaluate_strategy and evaluate_three_bid_bound diverged"
        );
        direct
    }

    fn forged_params(
        id: &str,
        version: SemVer,
        policy_mode: Option<&str>,
        min_rising_steps: Option<i64>,
    ) -> ValidatedParams {
        let mut values = BTreeMap::new();
        values.insert("tick_paise".to_string(), ParamValue::Int(5));
        values.insert("fast_window".to_string(), ParamValue::Int(3));
        values.insert("slow_window".to_string(), ParamValue::Int(10));
        if let Some(mode) = policy_mode {
            values.insert(
                "policy_mode".to_string(),
                ParamValue::Enum(mode.to_string()),
            );
        }
        if let Some(steps) = min_rising_steps {
            values.insert("min_rising_steps".to_string(), ParamValue::Int(steps));
        }
        ValidatedParams {
            strategy_id: id.to_string(),
            strategy_version: version,
            values,
        }
    }

    #[test]
    fn bound_params_are_copy_and_small() {
        fn assert_copy<T: Copy>() {}
        assert_copy::<BoundThreeBidParams>();
        assert_copy::<ThreeBidPolicyMode>();
        assert!(std::mem::size_of::<BoundThreeBidParams>() <= 32);
    }

    #[test]
    fn bounded_evaluation_matches_evaluate_strategy_paper_long_and_flat() {
        let strategy = ThreeBidBaselineStrategy::new();
        let raw = baseline_raw_params("paper");

        let long = parity(&strategy, &raw, &clean_obs(rising_quotes())).expect("evaluated");
        let StrategyDecision::Intent(intent) = long else {
            panic!("expected Long intent");
        };
        assert_eq!(intent.direction(), SignalDirection::Long);

        let mut flat_quotes = rising_quotes();
        flat_quotes[2] =
            Quote::new_validated(3_000, 2_950, 10_020, 10_030, 100, 1_000).expect("quote");
        let flat = parity(&strategy, &raw, &clean_obs(flat_quotes)).expect("evaluated");
        let StrategyDecision::Intent(intent) = flat else {
            panic!("expected Flat intent");
        };
        assert_eq!(intent.direction(), SignalDirection::Flat);
    }

    #[test]
    fn bounded_evaluation_matches_evaluate_strategy_certainty() {
        let strategy = ThreeBidBaselineStrategy::new();
        let raw = baseline_raw_params("certainty");
        let decision = parity(&strategy, &raw, &clean_obs(rising_quotes())).expect("evaluated");
        assert_eq!(
            decision.abstain_reason(),
            Some(AbstainReason::PolicyCertaintyAbstention)
        );
        let bound = strategy.bind_params(&raw).expect("binds");
        assert_eq!(bound.policy_mode(), ThreeBidPolicyMode::Certainty);
        assert_eq!(bound.min_rising_steps(), 2);
        assert_eq!(bound.strategy_version, strategy.descriptor().version);
    }

    #[test]
    fn bounded_evaluation_matches_evaluate_strategy_stale_closed_warmup_feature() {
        let strategy = ThreeBidBaselineStrategy::new();
        let raw = baseline_raw_params("paper");

        let stale = observation(
            rising_quotes(),
            3_100,
            3_000,
            DataFidelity::L1,
            SessionState::Continuous,
            DataQuality::Stale,
            features(true),
        );
        assert_eq!(
            parity(&strategy, &raw, &stale)
                .expect("evaluated")
                .abstain_reason(),
            Some(AbstainReason::StaleObservation)
        );

        let closed = observation(
            rising_quotes(),
            3_100,
            3_000,
            DataFidelity::L1,
            SessionState::Closed,
            DataQuality::Clean,
            features(true),
        );
        assert_eq!(
            parity(&strategy, &raw, &closed)
                .expect("evaluated")
                .abstain_reason(),
            Some(AbstainReason::SessionClosed)
        );

        let warmup = clean_obs(vec![
            Quote::new_validated(1_000, 950, 10_000, 10_010, 1_000, 100).expect("quote"),
            Quote::new_validated(2_000, 1_950, 10_010, 10_020, 1_000, 100).expect("quote"),
        ]);
        assert_eq!(
            parity(&strategy, &raw, &warmup)
                .expect("evaluated")
                .abstain_reason(),
            Some(AbstainReason::InsufficientWarmup)
        );

        let missing_feature = observation(
            rising_quotes(),
            3_100,
            3_000,
            DataFidelity::L1,
            SessionState::Continuous,
            DataQuality::Clean,
            features(false),
        );
        assert_eq!(
            parity(&strategy, &raw, &missing_feature)
                .expect("evaluated")
                .abstain_reason(),
            Some(AbstainReason::MissingRequiredFeature)
        );
    }

    #[test]
    fn bounded_evaluation_matches_evaluate_strategy_future_leakage() {
        let strategy = ThreeBidBaselineStrategy::new();
        let raw = baseline_raw_params("paper");
        let leaked = StrategyObservation {
            instrument: "INFY".to_string(),
            source_event_ms: 4_000,
            observed_at_ms: 3_000,
            fidelity: DataFidelity::L1,
            session_state: SessionState::Continuous,
            quality: DataQuality::Clean,
            history: rising_quotes(),
            available_features: features(true),
        };
        let expected = Err(StrategyError::FutureObservationLeakage {
            event_ms: 4_000,
            observed_at_ms: 3_000,
        });
        assert_eq!(evaluate_strategy(&strategy, &leaked, &raw), expected);
        let bound = strategy.bind_params(&raw).expect("binds");
        assert_eq!(
            evaluate_three_bid_bound(&strategy, &leaked, bound),
            expected
        );
    }

    #[test]
    fn invalid_raw_params_error_parity() {
        let strategy = ThreeBidBaselineStrategy::new();
        let obs = clean_obs(rising_quotes());

        let mut missing_mode = baseline_raw_params("paper");
        missing_mode.remove("policy_mode");
        let direct = parity(&strategy, &missing_mode, &obs);
        assert_eq!(
            direct,
            Err(StrategyError::MissingRequiredParameter(
                "policy_mode".to_string()
            ))
        );

        let mut out_of_range = baseline_raw_params("paper");
        out_of_range.insert("tick_paise".to_string(), ParamValue::Int(99_999));
        let direct = parity(&strategy, &out_of_range, &obs);
        assert_eq!(
            direct,
            Err(StrategyError::ParameterOutOfRange {
                name: "tick_paise".to_string()
            })
        );
    }

    #[test]
    fn bound_params_reject_forged_or_mismatched_validated_params() {
        let strategy = ThreeBidBaselineStrategy::new();
        let desc = strategy.descriptor();

        // Forged strategy id / version must be rejected, never silently re-bound.
        let wrong_id = forged_params("tide.fake.strategy", desc.version, Some("paper"), Some(2));
        assert!(matches!(
            BoundThreeBidParams::bind(&strategy, &wrong_id),
            Err(StrategyError::InvalidDescriptor(_))
        ));
        let wrong_version =
            forged_params(&desc.id, SemVer::new(9, 9, 9), Some("paper"), Some(2));
        assert!(matches!(
            BoundThreeBidParams::bind(&strategy, &wrong_version),
            Err(StrategyError::InvalidDescriptor(_))
        ));

        // Forged values that validate_params would never emit.
        let bad_enum = forged_params(&desc.id, desc.version, Some("leveraged"), Some(2));
        assert_eq!(
            BoundThreeBidParams::bind(&strategy, &bad_enum),
            Err(StrategyError::InvalidEnumValue {
                name: "policy_mode".to_string(),
                value: "leveraged".to_string(),
            })
        );
        let missing_mode = forged_params(&desc.id, desc.version, None, Some(2));
        assert_eq!(
            BoundThreeBidParams::bind(&strategy, &missing_mode),
            Err(StrategyError::MissingRequiredParameter(
                "policy_mode".to_string()
            ))
        );
        let missing_steps = forged_params(&desc.id, desc.version, Some("paper"), None);
        assert_eq!(
            BoundThreeBidParams::bind(&strategy, &missing_steps),
            Err(StrategyError::MissingRequiredParameter(
                "min_rising_steps".to_string()
            ))
        );
        let zero_steps = forged_params(&desc.id, desc.version, Some("paper"), Some(0));
        assert_eq!(
            BoundThreeBidParams::bind(&strategy, &zero_steps),
            Err(StrategyError::ParameterOutOfRange {
                name: "min_rising_steps".to_string()
            })
        );
        let negative_steps = forged_params(&desc.id, desc.version, Some("paper"), Some(-3));
        assert_eq!(
            BoundThreeBidParams::bind(&strategy, &negative_steps),
            Err(StrategyError::ParameterOutOfRange {
                name: "min_rising_steps".to_string()
            })
        );

        // Genuine validated params bind and freeze the hot-path fields.
        let valid = desc
            .validate_params(&baseline_raw_params("paper"))
            .expect("valid params");
        let bound = BoundThreeBidParams::bind(&strategy, &valid).expect("binds");
        assert_eq!(bound.policy_mode(), ThreeBidPolicyMode::Paper);
        assert_eq!(bound.min_rising_steps(), 2);
        assert_eq!(bound.strategy_version, desc.version);
    }

    #[test]
    fn validate_params_still_validates_descriptor_first() {
        let mut desc = CertaintyAbstainStrategy::new().descriptor().clone();
        desc.simulation_only = false;
        let raw: BTreeMap<String, ParamValue> = BTreeMap::new();
        assert_eq!(
            desc.validate_params(&raw),
            Err(StrategyError::SimulationOnlyRequired)
        );
    }
}
