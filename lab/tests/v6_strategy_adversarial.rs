#![forbid(unsafe_code)]

//! Adversarial contract tests for `tide_lab::strategy` (QH-10I).
//!
//! Every expectation is derived from `lab/src/strategy.rs` source, including
//! deliberate sharp edges that are pinned with a source-line comment instead of
//! being "fixed" in production.

use std::collections::{BTreeMap, BTreeSet};

use tide_lab::strategy::{
    evaluate_strategy, is_valid_strategy_id, AbstainReason, CertaintyAbstainStrategy,
    CrossParamRule, DataFidelity, DataQuality, EvalGuard, ParamKind, ParamSpec, ParamValue, SemVer,
    SessionState, SignalDirection, SignalIntent, StrategyCatalog, StrategyDecision,
    StrategyDescriptor, StrategyError, StrategyObservation, StrategyPort, ThreeBidBaselineStrategy,
    ValidatedParams, DESCRIPTOR_SCHEMA_VERSION, SIMULATION_ONLY_TAG,
};
use tide_lab::Quote;

// ---------------------------------------------------------------------------
// Shared builders
// ---------------------------------------------------------------------------

fn base_descriptor() -> StrategyDescriptor {
    CertaintyAbstainStrategy::new().descriptor().clone()
}

fn descriptor_with(id: &str, version: SemVer, display_name: &str) -> StrategyDescriptor {
    let mut descriptor = base_descriptor();
    descriptor.id = id.to_string();
    descriptor.version = version;
    descriptor.display_name = display_name.to_string();
    descriptor
}

fn expect_invalid_descriptor(error: StrategyError, expected_message: &str) {
    match error {
        StrategyError::InvalidDescriptor(message) => assert_eq!(message, expected_message),
        other => panic!("expected InvalidDescriptor({expected_message}), got {other:?}"),
    }
}

fn spec(name: &str, required: bool, kind: ParamKind) -> ParamSpec {
    ParamSpec {
        name: name.to_string(),
        required,
        kind,
        description: String::new(),
    }
}

fn int_spec(name: &str, required: bool, min: i64, max: i64) -> ParamSpec {
    spec(name, required, ParamKind::IntRange { min, max })
}

fn decimal_spec(
    name: &str,
    required: bool,
    scale: u8,
    min_scaled: i64,
    max_scaled: i64,
) -> ParamSpec {
    spec(
        name,
        required,
        ParamKind::DecimalScaledRange {
            scale,
            min_scaled,
            max_scaled,
        },
    )
}

fn float_spec(name: &str, required: bool, min: f64, max: f64) -> ParamSpec {
    spec(name, required, ParamKind::FloatRange { min, max })
}

fn enum_spec(name: &str, required: bool, allowed: &[&str]) -> ParamSpec {
    spec(
        name,
        required,
        ParamKind::Enum {
            allowed: allowed.iter().map(|value| (*value).to_string()).collect(),
        },
    )
}

fn params_of(pairs: &[(&str, ParamValue)]) -> BTreeMap<String, ParamValue> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_string(), value.clone()))
        .collect()
}

fn three_bid_params() -> BTreeMap<String, ParamValue> {
    params_of(&[
        ("tick_paise", ParamValue::Int(5)),
        ("min_rising_steps", ParamValue::Int(2)),
        ("fast_window", ParamValue::Int(3)),
        ("slow_window", ParamValue::Int(10)),
        ("policy_mode", ParamValue::Enum("paper".to_string())),
        ("confidence_weight", ParamValue::Float(0.5)),
    ])
}

fn tb_with(
    base: &BTreeMap<String, ParamValue>,
    key: &str,
    value: ParamValue,
) -> BTreeMap<String, ParamValue> {
    let mut map = base.clone();
    map.insert(key.to_string(), value);
    map
}

fn features(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).to_string()).collect()
}

#[allow(clippy::too_many_arguments)]
fn observe(
    instrument: &str,
    source_event_ms: i64,
    observed_at_ms: i64,
    fidelity: DataFidelity,
    session_state: SessionState,
    quality: DataQuality,
    history: Vec<Quote>,
    feature_names: &[&str],
) -> Result<StrategyObservation, StrategyError> {
    StrategyObservation::try_new(
        instrument,
        source_event_ms,
        observed_at_ms,
        fidelity,
        session_state,
        quality,
        history,
        features(feature_names),
    )
}

fn quote_full(
    now_ms: i64,
    source_ms: i64,
    bid_paise: i64,
    ask_paise: i64,
    bid_qty: i64,
    ask_qty: i64,
) -> Quote {
    Quote::new_validated(now_ms, source_ms, bid_paise, ask_paise, bid_qty, ask_qty)
        .expect("valid quote")
}

fn quote_ba(now_ms: i64, bid_paise: i64, ask_paise: i64, bid_qty: i64, ask_qty: i64) -> Quote {
    quote_full(
        now_ms,
        now_ms.saturating_sub(50),
        bid_paise,
        ask_paise,
        bid_qty,
        ask_qty,
    )
}

fn quote(now_ms: i64, bid_paise: i64, bid_qty: i64, ask_qty: i64) -> Quote {
    quote_ba(now_ms, bid_paise, bid_paise + 10, bid_qty, ask_qty)
}

fn rising_history(len: usize) -> Vec<Quote> {
    (0..len)
        .map(|index| {
            let step = index as i64;
            quote(1_000 * (step + 1), 10_000 + 10 * step, 500, 200)
        })
        .collect()
}

fn rising3_last_qty(bid_qty: i64, ask_qty: i64) -> Vec<Quote> {
    vec![
        quote(1_000, 10_000, 500, 200),
        quote(2_000, 10_010, 500, 200),
        quote(3_000, 10_020, bid_qty, ask_qty),
    ]
}

// ---------------------------------------------------------------------------
// Synthetic strategies for decision spoofing and catalog registration
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Behavior {
    AbstainCorrect,
    AbstainInvalidConfigurationReason,
    AbstainWrongClassification,
    AbstainWrongClassificationAndIdentity,
    AbstainWrongId,
    AbstainWrongVersion,
    IntentCorrect,
    IntentEmptyNote,
    IntentFlat,
    IntentWrongId,
    IntentWrongVersion,
    IntentWrongInstrument,
    IntentWrongAsOf,
    IntentWrongIdentityAndInstrument,
}

struct TestStrategy {
    descriptor: StrategyDescriptor,
    behavior: Behavior,
}

impl TestStrategy {
    fn new(descriptor: StrategyDescriptor, behavior: Behavior) -> Self {
        Self {
            descriptor,
            behavior,
        }
    }

    fn boxed(id: &str, version: SemVer, display_name: &str) -> Box<dyn StrategyPort> {
        Box::new(Self {
            descriptor: descriptor_with(id, version, display_name),
            behavior: Behavior::AbstainCorrect,
        })
    }
}

impl StrategyPort for TestStrategy {
    fn descriptor(&self) -> &StrategyDescriptor {
        &self.descriptor
    }

    fn evaluate(
        &self,
        _guard: EvalGuard,
        observation: &StrategyObservation,
        _params: &ValidatedParams,
    ) -> StrategyDecision {
        let id = self.descriptor.id.clone();
        let version = self.descriptor.version;
        let instrument = observation.instrument();
        let as_of = observation.observed_at_ms();
        match self.behavior {
            Behavior::AbstainCorrect => StrategyDecision::Abstain {
                classification: SIMULATION_ONLY_TAG,
                strategy_id: id,
                strategy_version: version,
                reason: AbstainReason::PolicyCertaintyAbstention,
            },
            Behavior::AbstainInvalidConfigurationReason => StrategyDecision::Abstain {
                classification: SIMULATION_ONLY_TAG,
                strategy_id: id,
                strategy_version: version,
                reason: AbstainReason::InvalidConfiguration,
            },
            Behavior::AbstainWrongClassification => StrategyDecision::Abstain {
                classification: "simulation_only",
                strategy_id: id,
                strategy_version: version,
                reason: AbstainReason::PolicyCertaintyAbstention,
            },
            Behavior::AbstainWrongClassificationAndIdentity => StrategyDecision::Abstain {
                classification: "NOT_SIMULATION_ONLY",
                strategy_id: "tide.other".to_string(),
                strategy_version: SemVer::new(9, 9, 9),
                reason: AbstainReason::PolicyCertaintyAbstention,
            },
            Behavior::AbstainWrongId => StrategyDecision::Abstain {
                classification: SIMULATION_ONLY_TAG,
                strategy_id: "tide.other".to_string(),
                strategy_version: version,
                reason: AbstainReason::PolicyCertaintyAbstention,
            },
            Behavior::AbstainWrongVersion => StrategyDecision::Abstain {
                classification: SIMULATION_ONLY_TAG,
                strategy_id: id,
                strategy_version: SemVer::new(9, 9, 9),
                reason: AbstainReason::PolicyCertaintyAbstention,
            },
            Behavior::IntentCorrect => {
                StrategyDecision::Intent(SignalIntent::new_simulation_intent(
                    id,
                    version,
                    instrument,
                    SignalDirection::Long,
                    as_of,
                    "note",
                ))
            }
            Behavior::IntentEmptyNote => {
                StrategyDecision::Intent(SignalIntent::new_simulation_intent(
                    id,
                    version,
                    instrument,
                    SignalDirection::Long,
                    as_of,
                    "",
                ))
            }
            Behavior::IntentFlat => StrategyDecision::Intent(SignalIntent::new_simulation_intent(
                id,
                version,
                instrument,
                SignalDirection::Flat,
                as_of,
                "flat",
            )),
            Behavior::IntentWrongId => {
                StrategyDecision::Intent(SignalIntent::new_simulation_intent(
                    "tide.other",
                    version,
                    instrument,
                    SignalDirection::Long,
                    as_of,
                    "note",
                ))
            }
            Behavior::IntentWrongVersion => {
                StrategyDecision::Intent(SignalIntent::new_simulation_intent(
                    id,
                    SemVer::new(9, 9, 9),
                    instrument,
                    SignalDirection::Long,
                    as_of,
                    "note",
                ))
            }
            Behavior::IntentWrongInstrument => {
                StrategyDecision::Intent(SignalIntent::new_simulation_intent(
                    id,
                    version,
                    "OTHER",
                    SignalDirection::Long,
                    as_of,
                    "note",
                ))
            }
            Behavior::IntentWrongAsOf => {
                StrategyDecision::Intent(SignalIntent::new_simulation_intent(
                    id,
                    version,
                    instrument,
                    SignalDirection::Long,
                    as_of.saturating_add(1),
                    "note",
                ))
            }
            Behavior::IntentWrongIdentityAndInstrument => {
                StrategyDecision::Intent(SignalIntent::new_simulation_intent(
                    "tide.other",
                    version,
                    "OTHER",
                    SignalDirection::Long,
                    as_of,
                    "note",
                ))
            }
        }
    }
}

// ---------------------------------------------------------------------------
// SemVer and strategy identifier
// ---------------------------------------------------------------------------

#[test]
fn semver_display_ordering_and_public_fields() {
    const CONST_VERSION: SemVer = SemVer::new(1, 2, 3);
    assert_eq!(CONST_VERSION.major, 1);
    assert_eq!(CONST_VERSION.minor, 2);
    assert_eq!(CONST_VERSION.patch, 3);
    // Fields are public plain `u16`; there is no parser, so only builder/literal
    // construction and formatting exist. Any numeric value including 0 is legal.
    assert_eq!(
        SemVer {
            major: 1,
            minor: 2,
            patch: 3
        },
        CONST_VERSION
    );
    assert_eq!(CONST_VERSION.to_string(), "1.2.3");
    assert_eq!(SemVer::new(0, 0, 0).to_string(), "0.0.0");
    assert_eq!(
        SemVer::new(u16::MAX, u16::MAX, u16::MAX).to_string(),
        "65535.65535.65535"
    );

    let copied = CONST_VERSION;
    assert_eq!(copied, CONST_VERSION);

    let mut ordered = vec![
        SemVer::new(2, 0, 0),
        SemVer::new(1, 10, 0),
        SemVer::new(1, 2, 3),
        SemVer::new(1, 2, 0),
        SemVer::new(0, u16::MAX, u16::MAX),
    ];
    ordered.sort();
    assert_eq!(
        ordered,
        vec![
            SemVer::new(0, u16::MAX, u16::MAX),
            SemVer::new(1, 2, 0),
            SemVer::new(1, 2, 3),
            SemVer::new(1, 10, 0),
            SemVer::new(2, 0, 0),
        ]
    );
    assert!(SemVer::new(1, 2, 3) < SemVer::new(1, 2, 4));
    assert!(SemVer::new(1, 10, 0) > SemVer::new(1, 2, 0));
    assert!(SemVer::new(2, 0, 0) > SemVer::new(1, u16::MAX, u16::MAX));
    assert_ne!(SemVer::new(1, 0, 0), SemVer::new(1, 0, 1));
    assert_eq!(SemVer::new(1, 0, 0), SemVer::new(1, 0, 0));

    let mut set = BTreeSet::new();
    assert!(set.insert(SemVer::new(1, 0, 0)));
    assert!(!set.insert(SemVer::new(1, 0, 0)));
    assert!(set.contains(&SemVer::new(1, 0, 0)));
    assert_eq!(set.iter().next(), Some(&SemVer::new(1, 0, 0)));
}

#[test]
fn strategy_id_boundaries_and_charset() {
    assert!(!is_valid_strategy_id(""));
    assert!(is_valid_strategy_id("a"));
    assert!(is_valid_strategy_id("0"));
    assert!(is_valid_strategy_id("a.b-c_d9"));
    assert!(is_valid_strategy_id("1.2.3"));
    // Loose structural rules pinned from lab/src/strategy.rs:51-63: consecutive
    // separators and separator-rich digit ids are accepted.
    assert!(is_valid_strategy_id("a..b"));
    assert!(is_valid_strategy_id("a--__..b"));

    assert!(!is_valid_strategy_id(".a"));
    assert!(!is_valid_strategy_id("a."));
    assert!(!is_valid_strategy_id("-a"));
    assert!(!is_valid_strategy_id("a-"));
    assert!(!is_valid_strategy_id("_a"));
    assert!(!is_valid_strategy_id("a_"));
    assert!(!is_valid_strategy_id("."));
    assert!(!is_valid_strategy_id("-"));
    assert!(!is_valid_strategy_id("A"));
    assert!(!is_valid_strategy_id("tide.Baseline"));
    assert!(!is_valid_strategy_id("a b"));
    assert!(!is_valid_strategy_id(" a"));
    assert!(!is_valid_strategy_id("a "));
    assert!(!is_valid_strategy_id("a/b"));
    assert!(!is_valid_strategy_id("a\nb"));
    assert!(!is_valid_strategy_id("a\0b"));
    // Unicode is rejected at the byte level (non-ASCII bytes are outside the charset).
    assert!(!is_valid_strategy_id("\u{e9}"));
    assert!(!is_valid_strategy_id("a\u{e9}9"));
    assert!(!is_valid_strategy_id("\u{7b56}\u{7565}"));

    let len_64 = format!("{}9", "a".repeat(63));
    assert_eq!(len_64.len(), 64);
    assert!(is_valid_strategy_id(&len_64));
    let len_64_mixed = format!("{}b9", "a.".repeat(31));
    assert_eq!(len_64_mixed.len(), 64);
    assert!(is_valid_strategy_id(&len_64_mixed));
    assert!(is_valid_strategy_id(&"a".repeat(64)));
    let len_65 = format!("{}9", "a".repeat(64));
    assert_eq!(len_65.len(), 65);
    assert!(!is_valid_strategy_id(&len_65));
    assert!(!is_valid_strategy_id(&"a".repeat(65)));
}

// ---------------------------------------------------------------------------
// StrategyDescriptor::validate
// ---------------------------------------------------------------------------

#[test]
fn descriptor_validation_order_is_fail_closed() {
    let base = base_descriptor();
    assert_eq!(base.validate(), Ok(()));

    let mut schema = base.clone();
    schema.schema_version = 0;
    assert_eq!(
        schema.validate(),
        Err(StrategyError::UnsupportedSchemaVersion {
            found: 0,
            expected: DESCRIPTOR_SCHEMA_VERSION
        })
    );

    let mut schema = base.clone();
    schema.schema_version = 2;
    assert_eq!(
        schema.validate(),
        Err(StrategyError::UnsupportedSchemaVersion {
            found: 2,
            expected: DESCRIPTOR_SCHEMA_VERSION
        })
    );

    // Schema version is checked before id, display name, and safety flags.
    let mut desc = base.clone();
    desc.schema_version = 7;
    desc.id = String::new();
    desc.display_name = String::new();
    desc.simulation_only = false;
    assert_eq!(
        desc.validate(),
        Err(StrategyError::UnsupportedSchemaVersion {
            found: 7,
            expected: DESCRIPTOR_SCHEMA_VERSION
        })
    );

    // Strategy id precedes display name and simulation-only checks.
    let mut desc = base.clone();
    desc.id = "BAD ID".to_string();
    desc.display_name = String::new();
    desc.simulation_only = false;
    assert_eq!(
        desc.validate(),
        Err(StrategyError::InvalidStrategyId("BAD ID".to_string()))
    );

    let mut desc = base.clone();
    desc.id = "bad!".to_string();
    assert_eq!(
        desc.validate(),
        Err(StrategyError::InvalidStrategyId("bad!".to_string()))
    );

    let long_id = format!("{}x", "a".repeat(65));
    let mut desc = base.clone();
    desc.id = long_id.clone();
    assert_eq!(
        desc.validate(),
        Err(StrategyError::InvalidStrategyId(long_id))
    );

    // Display name precedes simulation-only enforcement.
    let mut desc = base.clone();
    desc.display_name = "   \t".to_string();
    desc.simulation_only = false;
    assert_eq!(desc.validate(), Err(StrategyError::EmptyDisplayName));

    let mut desc = base.clone();
    desc.simulation_only = false;
    assert_eq!(desc.validate(), Err(StrategyError::SimulationOnlyRequired));

    // Fidelity list check precedes staleness and warm-up checks.
    let mut desc = base.clone();
    desc.supported_fidelities.clear();
    desc.max_staleness_ms = -1;
    expect_invalid_descriptor(
        desc.validate().unwrap_err(),
        "supported_fidelities must not be empty",
    );

    // Staleness precedes warm-up.
    let mut desc = base.clone();
    desc.max_staleness_ms = -1;
    desc.warmup_bars = 11;
    desc.max_lookback = 10;
    expect_invalid_descriptor(
        desc.validate().unwrap_err(),
        "max_staleness_ms must be non-negative",
    );

    // Warm-up precedes output contract.
    let mut desc = base.clone();
    desc.max_staleness_ms = 0;
    desc.warmup_bars = 11;
    desc.max_lookback = 10;
    desc.output_contract = "   ".to_string();
    expect_invalid_descriptor(
        desc.validate().unwrap_err(),
        "warmup_bars must not exceed max_lookback",
    );

    // Output contract precedes parameter spec validation.
    let mut desc = base.clone();
    desc.output_contract = " ".to_string();
    desc.parameters = vec![int_spec("x", true, 1, 10), int_spec("x", true, 1, 10)];
    desc.cross_param_rules = vec![CrossParamRule::StrictlyLess {
        lhs: "x".to_string(),
        rhs: "x".to_string(),
    }];
    expect_invalid_descriptor(
        desc.validate().unwrap_err(),
        "output_contract must not be empty",
    );

    // Duplicate parameter check precedes kind validation of the duplicate spec.
    let mut desc = base.clone();
    desc.parameters = vec![int_spec("x", true, 1, 10), int_spec("x", true, 9, 1)];
    expect_invalid_descriptor(desc.validate().unwrap_err(), "duplicate parameter spec: x");

    // Parameter specs are validated before cross-parameter rules.
    let mut desc = base.clone();
    desc.parameters = vec![int_spec("x", true, 9, 1)];
    desc.cross_param_rules = vec![CrossParamRule::MaxLookback {
        param: "ghost".to_string(),
        max_allowed: 0,
    }];
    expect_invalid_descriptor(desc.validate().unwrap_err(), "invalid int range for x");
}

#[test]
fn descriptor_field_bounds_and_unvalidated_fields() {
    let base = base_descriptor();

    let mut desc = base.clone();
    desc.max_staleness_ms = 0;
    assert_eq!(desc.validate(), Ok(()));
    let mut desc = base.clone();
    desc.max_staleness_ms = i64::MAX;
    assert_eq!(desc.validate(), Ok(()));
    let mut desc = base.clone();
    desc.max_staleness_ms = -1;
    expect_invalid_descriptor(
        desc.validate().unwrap_err(),
        "max_staleness_ms must be non-negative",
    );

    let mut desc = base.clone();
    desc.warmup_bars = 0;
    desc.max_lookback = 0;
    assert_eq!(desc.validate(), Ok(()));

    let mut desc = base.clone();
    desc.warmup_bars = 10;
    desc.max_lookback = 10;
    assert_eq!(desc.validate(), Ok(()));

    let mut desc = base.clone();
    desc.warmup_bars = 11;
    desc.max_lookback = 10;
    expect_invalid_descriptor(
        desc.validate().unwrap_err(),
        "warmup_bars must not exceed max_lookback",
    );

    // No upper cap exists for warmup_bars/max_lookback beyond usize itself.
    let mut desc = base.clone();
    desc.warmup_bars = usize::MAX;
    desc.max_lookback = usize::MAX;
    assert_eq!(desc.validate(), Ok(()));

    // `uses_randomness`, `required_data`, `required_features`, and
    // `assumptions_and_limitations` are not validated by `validate`
    // (lab/src/strategy.rs:287-438).
    let mut desc = base.clone();
    desc.uses_randomness = true;
    desc.required_data = vec![String::new(), "anything".to_string()];
    desc.required_features = vec![String::new(), " \t".to_string()];
    desc.assumptions_and_limitations.clear();
    assert_eq!(desc.validate(), Ok(()));

    let mut desc = base.clone();
    desc.display_name = " x ".to_string();
    assert_eq!(desc.validate(), Ok(()));

    let mut desc = base.clone();
    desc.output_contract = " ".to_string();
    expect_invalid_descriptor(
        desc.validate().unwrap_err(),
        "output_contract must not be empty",
    );

    let mut desc = base.clone();
    desc.supported_fidelities = vec![DataFidelity::Ohlcv, DataFidelity::L3];
    assert_eq!(desc.validate(), Ok(()));

    let mut desc = base.clone();
    desc.id = "a".repeat(64);
    assert_eq!(desc.validate(), Ok(()));
    let mut desc = base.clone();
    desc.id = "a".repeat(65);
    assert_eq!(
        desc.validate(),
        Err(StrategyError::InvalidStrategyId("a".repeat(65)))
    );
}

#[test]
fn descriptor_parameter_spec_validation() {
    let base = base_descriptor();

    let mut desc = base.clone();
    desc.parameters = vec![spec("", true, ParamKind::IntRange { min: 1, max: 2 })];
    expect_invalid_descriptor(
        desc.validate().unwrap_err(),
        "parameter name must not be empty",
    );

    // Name validation precedes kind validation for the same spec.
    let mut desc = base.clone();
    desc.parameters = vec![spec(
        "   ",
        true,
        ParamKind::FloatRange { min: 9.0, max: 1.0 },
    )];
    expect_invalid_descriptor(
        desc.validate().unwrap_err(),
        "parameter name must not be empty",
    );

    // Names are compared exactly (no trim) and descriptions are not validated.
    let mut desc = base.clone();
    desc.parameters = vec![
        spec("a", true, ParamKind::IntRange { min: 1, max: 2 }),
        spec(" a", false, ParamKind::IntRange { min: 1, max: 2 }),
        spec("a b", false, ParamKind::IntRange { min: 1, max: 2 }),
        ParamSpec {
            name: "empty_desc".to_string(),
            required: false,
            kind: ParamKind::Enum {
                allowed: vec!["v".to_string()],
            },
            description: String::new(),
        },
    ];
    assert_eq!(desc.validate(), Ok(()));

    let mut desc = base.clone();
    desc.parameters = vec![
        spec("x", true, ParamKind::IntRange { min: 1, max: 2 }),
        spec("x", false, ParamKind::IntRange { min: 1, max: 2 }),
    ];
    expect_invalid_descriptor(desc.validate().unwrap_err(), "duplicate parameter spec: x");

    // IntRange: min > max rejected, equal and full i64 extremes accepted.
    let mut desc = base.clone();
    desc.parameters = vec![int_spec("x", true, 5, 4)];
    expect_invalid_descriptor(desc.validate().unwrap_err(), "invalid int range for x");

    let mut desc = base.clone();
    desc.parameters = vec![
        int_spec("eq", true, 5, 5),
        int_spec("extreme", true, i64::MIN, i64::MAX),
        int_spec("neg", false, -10, -5),
    ];
    assert_eq!(desc.validate(), Ok(()));

    // DecimalScaledRange: scale > 18 rejected; 18 and 0 accepted; inverted range rejected.
    let mut desc = base.clone();
    desc.parameters = vec![decimal_spec("d", true, 19, 0, 10)];
    expect_invalid_descriptor(desc.validate().unwrap_err(), "invalid decimal range for d");

    let mut desc = base.clone();
    desc.parameters = vec![decimal_spec("d", true, 2, 5, 4)];
    expect_invalid_descriptor(desc.validate().unwrap_err(), "invalid decimal range for d");

    let mut desc = base.clone();
    desc.parameters = vec![
        decimal_spec("d18", true, 18, i64::MIN, i64::MAX),
        decimal_spec("d0", false, 0, 5, 5),
    ];
    assert_eq!(desc.validate(), Ok(()));

    // FloatRange: non-finite bounds and inverted ranges rejected; equal/negative/zero bounds accepted.
    for bad in [
        (f64::NAN, 1.0),
        (0.0, f64::NAN),
        (f64::NEG_INFINITY, 1.0),
        (0.0, f64::INFINITY),
        (f64::INFINITY, f64::INFINITY),
        (2.0, 1.0),
    ] {
        let mut desc = base.clone();
        desc.parameters = vec![float_spec("f", true, bad.0, bad.1)];
        expect_invalid_descriptor(desc.validate().unwrap_err(), "invalid float range for f");
    }
    let mut desc = base.clone();
    desc.parameters = vec![
        float_spec("f_eq", true, 1.5, 1.5),
        float_spec("f_neg", false, -1.0, -0.5),
        float_spec("f_zero", false, -0.0, 0.0),
    ];
    assert_eq!(desc.validate(), Ok(()));

    // Enum: empty list, blank values and exact duplicates rejected.
    let mut desc = base.clone();
    desc.parameters = vec![enum_spec("e", true, &[])];
    expect_invalid_descriptor(desc.validate().unwrap_err(), "empty enum values for e");

    let blank_or_duplicate_cases: [Vec<&str>; 4] =
        [vec![""], vec!["  "], vec!["paper", "paper"], vec!["a", ""]];
    for allowed in blank_or_duplicate_cases {
        let mut desc = base.clone();
        desc.parameters = vec![enum_spec("e", true, &allowed)];
        expect_invalid_descriptor(
            desc.validate().unwrap_err(),
            "invalid or duplicate enum value for e",
        );
    }

    // Enum matching is exact and case-sensitive; " paper" is a distinct value.
    let mut desc = base.clone();
    desc.parameters = vec![
        enum_spec("e", true, &["paper", "Paper"]),
        enum_spec("spaced", false, &[" paper", "paper"]),
    ];
    assert_eq!(desc.validate(), Ok(()));
}

#[test]
fn descriptor_cross_parameter_rule_validation() {
    let base = base_descriptor();

    // Self-comparison is checked before parameter existence.
    let mut desc = base.clone();
    desc.cross_param_rules = vec![CrossParamRule::StrictlyLess {
        lhs: "ghost".to_string(),
        rhs: "ghost".to_string(),
    }];
    expect_invalid_descriptor(
        desc.validate().unwrap_err(),
        "cross-parameter rule compares parameter to itself: ghost",
    );

    let mut desc = base.clone();
    desc.parameters = vec![int_spec("a", true, 1, 10)];
    desc.cross_param_rules = vec![CrossParamRule::StrictlyLess {
        lhs: "a".to_string(),
        rhs: "missing".to_string(),
    }];
    expect_invalid_descriptor(
        desc.validate().unwrap_err(),
        "cross-parameter rule references unknown parameter: a < missing",
    );

    let mut desc = base.clone();
    desc.parameters = vec![int_spec("a", true, 1, 10)];
    desc.cross_param_rules = vec![CrossParamRule::StrictlyLess {
        lhs: "missing".to_string(),
        rhs: "a".to_string(),
    }];
    expect_invalid_descriptor(
        desc.validate().unwrap_err(),
        "cross-parameter rule references unknown parameter: missing < a",
    );

    // Int < Int is compatible.
    let mut desc = base.clone();
    desc.parameters = vec![int_spec("a", true, 0, 10), int_spec("b", true, 0, 10)];
    desc.cross_param_rules = vec![CrossParamRule::StrictlyLess {
        lhs: "a".to_string(),
        rhs: "b".to_string(),
    }];
    assert_eq!(desc.validate(), Ok(()));

    // Duplicate identical strict-less rules are accepted (rules are not de-duplicated).
    desc.cross_param_rules = vec![
        CrossParamRule::StrictlyLess {
            lhs: "a".to_string(),
            rhs: "b".to_string(),
        },
        CrossParamRule::StrictlyLess {
            lhs: "a".to_string(),
            rhs: "b".to_string(),
        },
    ];
    assert_eq!(desc.validate(), Ok(()));

    // Decimal < Decimal requires identical scales.
    let mut desc = base.clone();
    desc.parameters = vec![
        decimal_spec("d1", true, 2, 0, 100),
        decimal_spec("d2", true, 2, 0, 100),
    ];
    desc.cross_param_rules = vec![CrossParamRule::StrictlyLess {
        lhs: "d1".to_string(),
        rhs: "d2".to_string(),
    }];
    assert_eq!(desc.validate(), Ok(()));

    let mut desc = base.clone();
    desc.parameters = vec![
        decimal_spec("d1", true, 2, 0, 100),
        decimal_spec("d2", true, 3, 0, 100),
    ];
    desc.cross_param_rules = vec![CrossParamRule::StrictlyLess {
        lhs: "d1".to_string(),
        rhs: "d2".to_string(),
    }];
    expect_invalid_descriptor(
        desc.validate().unwrap_err(),
        "incompatible parameter kinds for d1 < d2",
    );

    // Float+Float, Enum+Enum, and mixed Int/Decimal pairs are all incompatible.
    let incompatible_cases: Vec<(Vec<ParamSpec>, &str, &str)> = vec![
        (
            vec![
                float_spec("f1", true, 0.0, 1.0),
                float_spec("f2", true, 0.0, 1.0),
            ],
            "f1",
            "f2",
        ),
        (
            vec![enum_spec("e1", true, &["x"]), enum_spec("e2", true, &["x"])],
            "e1",
            "e2",
        ),
        (
            vec![
                int_spec("a", true, 0, 10),
                decimal_spec("d2", true, 2, 0, 100),
            ],
            "a",
            "d2",
        ),
        (
            vec![
                decimal_spec("d1", true, 2, 0, 100),
                int_spec("b", true, 0, 10),
            ],
            "d1",
            "b",
        ),
    ];
    for (parameters, lhs, rhs) in incompatible_cases {
        let mut desc = base.clone();
        desc.parameters = parameters;
        desc.cross_param_rules = vec![CrossParamRule::StrictlyLess {
            lhs: lhs.to_string(),
            rhs: rhs.to_string(),
        }];
        expect_invalid_descriptor(
            desc.validate().unwrap_err(),
            &format!("incompatible parameter kinds for {lhs} < {rhs}"),
        );
    }

    // MaxLookback requires an existing IntRange parameter with a non-negative min.
    let mut desc = base.clone();
    desc.cross_param_rules = vec![CrossParamRule::MaxLookback {
        param: "w".to_string(),
        max_allowed: 0,
    }];
    expect_invalid_descriptor(
        desc.validate().unwrap_err(),
        "max lookback rule references unknown parameter: w",
    );

    let mut desc = base.clone();
    desc.parameters = vec![int_spec("w", true, -1, 5)];
    desc.cross_param_rules = vec![CrossParamRule::MaxLookback {
        param: "w".to_string(),
        max_allowed: 0,
    }];
    expect_invalid_descriptor(
        desc.validate().unwrap_err(),
        "max lookback rule requires non-negative IntRange parameter: w",
    );

    for kind in [
        ParamKind::FloatRange {
            min: 0.0,
            max: 10.0,
        },
        ParamKind::Enum {
            allowed: vec!["a".to_string()],
        },
        ParamKind::DecimalScaledRange {
            scale: 2,
            min_scaled: 0,
            max_scaled: 100,
        },
    ] {
        let mut desc = base.clone();
        desc.parameters = vec![spec("w", true, kind)];
        desc.cross_param_rules = vec![CrossParamRule::MaxLookback {
            param: "w".to_string(),
            max_allowed: 0,
        }];
        expect_invalid_descriptor(
            desc.validate().unwrap_err(),
            "max lookback rule requires non-negative IntRange parameter: w",
        );
    }

    // max_allowed must be non-negative and <= descriptor.max_lookback (inclusive).
    let mut desc = base.clone();
    desc.max_lookback = 60;
    desc.parameters = vec![int_spec("w", true, 1, 120)];
    desc.cross_param_rules = vec![CrossParamRule::MaxLookback {
        param: "w".to_string(),
        max_allowed: -1,
    }];
    expect_invalid_descriptor(
        desc.validate().unwrap_err(),
        "max lookback rule out of bounds for w",
    );

    desc.cross_param_rules = vec![CrossParamRule::MaxLookback {
        param: "w".to_string(),
        max_allowed: 61,
    }];
    expect_invalid_descriptor(
        desc.validate().unwrap_err(),
        "max lookback rule out of bounds for w",
    );

    desc.cross_param_rules = vec![CrossParamRule::MaxLookback {
        param: "w".to_string(),
        max_allowed: i64::MAX,
    }];
    expect_invalid_descriptor(
        desc.validate().unwrap_err(),
        "max lookback rule out of bounds for w",
    );

    desc.cross_param_rules = vec![CrossParamRule::MaxLookback {
        param: "w".to_string(),
        max_allowed: 60,
    }];
    assert_eq!(desc.validate(), Ok(()));

    // Exact upper boundary with a zero max_lookback descriptor.
    let mut desc = base.clone();
    desc.max_lookback = 0;
    desc.warmup_bars = 0;
    desc.parameters = vec![int_spec("w", true, 0, 5)];
    desc.cross_param_rules = vec![CrossParamRule::MaxLookback {
        param: "w".to_string(),
        max_allowed: 0,
    }];
    assert_eq!(desc.validate(), Ok(()));
    desc.cross_param_rules = vec![CrossParamRule::MaxLookback {
        param: "w".to_string(),
        max_allowed: 1,
    }];
    expect_invalid_descriptor(
        desc.validate().unwrap_err(),
        "max lookback rule out of bounds for w",
    );

    // Cross rules are validated in declaration order.
    let mut desc = base.clone();
    desc.parameters = vec![int_spec("a", true, 0, 10)];
    desc.cross_param_rules = vec![
        CrossParamRule::MaxLookback {
            param: "ghost".to_string(),
            max_allowed: 0,
        },
        CrossParamRule::StrictlyLess {
            lhs: "a".to_string(),
            rhs: "a".to_string(),
        },
    ];
    expect_invalid_descriptor(
        desc.validate().unwrap_err(),
        "max lookback rule references unknown parameter: ghost",
    );
}

// ---------------------------------------------------------------------------
// StrategyDescriptor::validate_params
// ---------------------------------------------------------------------------

#[test]
fn validate_params_missing_unknown_and_ordering() {
    let strategy = ThreeBidBaselineStrategy::new();
    let desc = strategy.descriptor();
    let valid = three_bid_params();

    let validated = desc.validate_params(&valid).expect("valid params");
    assert_eq!(validated.len(), 6);
    assert!(!validated.is_empty());

    let mut omitted = valid.clone();
    omitted.remove("confidence_weight");
    let validated = desc.validate_params(&omitted).expect("optional omitted");
    assert_eq!(validated.len(), 5);
    assert_eq!(validated.get_float("confidence_weight"), None);

    for required in [
        "tick_paise",
        "min_rising_steps",
        "fast_window",
        "slow_window",
        "policy_mode",
    ] {
        let mut missing = valid.clone();
        missing.remove(required);
        assert_eq!(
            desc.validate_params(&missing),
            Err(StrategyError::MissingRequiredParameter(
                required.to_string()
            ))
        );
    }

    // Missing required parameters are reported in declaration order:
    // tick_paise, min_rising_steps, fast_window, slow_window, policy_mode, confidence_weight.
    let mut missing_two = valid.clone();
    missing_two.remove("tick_paise");
    missing_two.remove("policy_mode");
    assert_eq!(
        desc.validate_params(&missing_two),
        Err(StrategyError::MissingRequiredParameter(
            "tick_paise".to_string()
        ))
    );

    let mut missing_later = valid.clone();
    missing_later.remove("policy_mode");
    missing_later.remove("slow_window");
    assert_eq!(
        desc.validate_params(&missing_later),
        Err(StrategyError::MissingRequiredParameter(
            "slow_window".to_string()
        ))
    );

    // Unknown keys are reported before missing-required errors and in BTreeMap key order.
    let unknown_only = params_of(&[("zzz", ParamValue::Int(1))]);
    assert_eq!(
        desc.validate_params(&unknown_only),
        Err(StrategyError::UnknownParameter("zzz".to_string()))
    );

    let mut two_unknown = valid.clone();
    two_unknown.insert("zzz".to_string(), ParamValue::Int(1));
    two_unknown.insert("aaa".to_string(), ParamValue::Int(1));
    assert_eq!(
        desc.validate_params(&two_unknown),
        Err(StrategyError::UnknownParameter("aaa".to_string()))
    );

    // Unknown key short-circuits before type mismatch of a known parameter.
    let mut unknown_and_bad_type = valid.clone();
    unknown_and_bad_type.insert("tick_paise".to_string(), ParamValue::Float(5.0));
    unknown_and_bad_type.insert("aaa".to_string(), ParamValue::Int(1));
    assert_eq!(
        desc.validate_params(&unknown_and_bad_type),
        Err(StrategyError::UnknownParameter("aaa".to_string()))
    );

    // A descriptor with no declared parameters accepts an empty map only.
    let certainty = CertaintyAbstainStrategy::new();
    let validated = certainty
        .descriptor()
        .validate_params(&BTreeMap::new())
        .expect("empty params");
    assert_eq!(validated.len(), 0);
    assert!(validated.is_empty());
    assert_eq!(validated.strategy_id(), "tide.certainty.abstain");
    assert_eq!(validated.strategy_version(), SemVer::new(1, 0, 0));
    let stray = params_of(&[("anything", ParamValue::Int(1))]);
    assert_eq!(
        certainty.descriptor().validate_params(&stray),
        Err(StrategyError::UnknownParameter("anything".to_string()))
    );
}

#[test]
fn validate_params_type_mismatches() {
    let owner = ThreeBidBaselineStrategy::new();
    let desc = owner.descriptor();
    let valid = three_bid_params();

    for bad in [
        ParamValue::Float(5.0),
        ParamValue::Enum("5".to_string()),
        ParamValue::DecimalScaled {
            scaled: 5,
            scale: 2,
        },
    ] {
        let map = tb_with(&valid, "tick_paise", bad);
        assert_eq!(
            desc.validate_params(&map),
            Err(StrategyError::InvalidParameterType {
                name: "tick_paise".to_string(),
                expected: "Int"
            })
        );
    }

    let map = tb_with(&valid, "min_rising_steps", ParamValue::Float(2.0));
    assert_eq!(
        desc.validate_params(&map),
        Err(StrategyError::InvalidParameterType {
            name: "min_rising_steps".to_string(),
            expected: "Int"
        })
    );

    for bad in [
        ParamValue::Int(0),
        ParamValue::Float(0.5),
        ParamValue::DecimalScaled {
            scaled: 0,
            scale: 2,
        },
    ] {
        let map = tb_with(&valid, "policy_mode", bad);
        assert_eq!(
            desc.validate_params(&map),
            Err(StrategyError::InvalidParameterType {
                name: "policy_mode".to_string(),
                expected: "Enum"
            })
        );
    }

    for bad in [
        ParamValue::Int(0),
        ParamValue::Enum("0.5".to_string()),
        ParamValue::DecimalScaled {
            scaled: 50,
            scale: 2,
        },
    ] {
        let map = tb_with(&valid, "confidence_weight", bad);
        assert_eq!(
            desc.validate_params(&map),
            Err(StrategyError::InvalidParameterType {
                name: "confidence_weight".to_string(),
                expected: "Float"
            })
        );
    }

    // DecimalScaledRange type contract.
    let mut decimal_desc = base_descriptor();
    decimal_desc.id = "tide.test.decimal_types".to_string();
    decimal_desc.parameters = vec![decimal_spec("threshold", true, 2, 10, 500)];
    for bad in [
        ParamValue::Int(100),
        ParamValue::Float(100.0),
        ParamValue::Enum("100".to_string()),
    ] {
        let map = params_of(&[("threshold", bad)]);
        assert_eq!(
            decimal_desc.validate_params(&map),
            Err(StrategyError::InvalidParameterType {
                name: "threshold".to_string(),
                expected: "DecimalScaled"
            })
        );
    }

    // Scale mismatch is checked before range validation: scaled is also out of range.
    let map = params_of(&[(
        "threshold",
        ParamValue::DecimalScaled {
            scaled: 99_999,
            scale: 3,
        },
    )]);
    assert_eq!(
        decimal_desc.validate_params(&map),
        Err(StrategyError::InvalidParameterType {
            name: "threshold".to_string(),
            expected: "DecimalScaled(matching scale)"
        })
    );

    // Scale zero is distinct from scale two even when the raw scaled value fits.
    let mut zero_scale_desc = base_descriptor();
    zero_scale_desc.id = "tide.test.zero_scale".to_string();
    zero_scale_desc.parameters = vec![decimal_spec("threshold", true, 0, 10, 500)];
    let wrong_scale = params_of(&[(
        "threshold",
        ParamValue::DecimalScaled {
            scaled: 100,
            scale: 2,
        },
    )]);
    assert_eq!(
        zero_scale_desc.validate_params(&wrong_scale),
        Err(StrategyError::InvalidParameterType {
            name: "threshold".to_string(),
            expected: "DecimalScaled(matching scale)"
        })
    );
    let right_scale = params_of(&[(
        "threshold",
        ParamValue::DecimalScaled {
            scaled: 100,
            scale: 0,
        },
    )]);
    let validated = zero_scale_desc
        .validate_params(&right_scale)
        .expect("matching scale zero");
    assert_eq!(validated.get_decimal_scaled("threshold"), Some((100, 0)));
}

#[test]
fn validate_params_int_float_enum_boundaries() {
    let owner = ThreeBidBaselineStrategy::new();
    let desc = owner.descriptor();
    let valid = three_bid_params();

    // tick_paise bounds 1..=10_000 inclusive.
    let low = desc
        .validate_params(&tb_with(&valid, "tick_paise", ParamValue::Int(1)))
        .expect("tick min");
    assert_eq!(low.get_int("tick_paise"), Some(1));
    let high = desc
        .validate_params(&tb_with(&valid, "tick_paise", ParamValue::Int(10_000)))
        .expect("tick max");
    assert_eq!(high.get_int("tick_paise"), Some(10_000));
    for value in [0i64, 10_001, i64::MIN, i64::MAX] {
        assert_eq!(
            desc.validate_params(&tb_with(&valid, "tick_paise", ParamValue::Int(value))),
            Err(StrategyError::ParameterOutOfRange {
                name: "tick_paise".to_string()
            })
        );
    }

    // min_rising_steps bounds 2..=10 inclusive.
    let low = desc
        .validate_params(&tb_with(&valid, "min_rising_steps", ParamValue::Int(2)))
        .expect("steps min");
    assert_eq!(low.get_int("min_rising_steps"), Some(2));
    let high = desc
        .validate_params(&tb_with(&valid, "min_rising_steps", ParamValue::Int(10)))
        .expect("steps max");
    assert_eq!(high.get_int("min_rising_steps"), Some(10));
    for value in [1i64, 11, i64::MIN, i64::MAX] {
        assert_eq!(
            desc.validate_params(&tb_with(&valid, "min_rising_steps", ParamValue::Int(value))),
            Err(StrategyError::ParameterOutOfRange {
                name: "min_rising_steps".to_string()
            })
        );
    }

    // fast_window 1..=20, slow_window 2..=60, cross rule fast < slow.
    let fast_slow = |fast: i64, slow: i64| {
        let mut map = valid.clone();
        map.insert("fast_window".to_string(), ParamValue::Int(fast));
        map.insert("slow_window".to_string(), ParamValue::Int(slow));
        map
    };
    for (fast, slow) in [(1, 2), (3, 10), (10, 11), (19, 20), (20, 21), (3, 60)] {
        let validated = desc
            .validate_params(&fast_slow(fast, slow))
            .unwrap_or_else(|error| panic!("expected valid ({fast}, {slow}), got {error:?}"));
        assert_eq!(validated.get_int("fast_window"), Some(fast));
        assert_eq!(validated.get_int("slow_window"), Some(slow));
    }
    assert_eq!(
        desc.validate_params(&fast_slow(0, 10)),
        Err(StrategyError::ParameterOutOfRange {
            name: "fast_window".to_string()
        })
    );
    assert_eq!(
        desc.validate_params(&fast_slow(21, 30)),
        Err(StrategyError::ParameterOutOfRange {
            name: "fast_window".to_string()
        })
    );
    assert_eq!(
        desc.validate_params(&fast_slow(3, 1)),
        Err(StrategyError::ParameterOutOfRange {
            name: "slow_window".to_string()
        })
    );
    // slow_window=61 is rejected by the spec range, not by the MaxLookback rule.
    assert_eq!(
        desc.validate_params(&fast_slow(3, 61)),
        Err(StrategyError::ParameterOutOfRange {
            name: "slow_window".to_string()
        })
    );
    for (fast, slow) in [(20, 20), (10, 10), (19, 18), (15, 3)] {
        assert_eq!(
            desc.validate_params(&fast_slow(fast, slow)),
            Err(StrategyError::CrossParameterViolation(
                "expected fast_window < slow_window".to_string()
            ))
        );
    }

    // confidence_weight is an inclusive [0.0, 1.0] finite range.
    for value in [0.0, 1.0, 0.5, -0.0, 1e-12, f64::MIN_POSITIVE] {
        let validated = desc
            .validate_params(&tb_with(
                &valid,
                "confidence_weight",
                ParamValue::Float(value),
            ))
            .expect("in-range confidence");
        assert_eq!(validated.get_float("confidence_weight"), Some(value));
    }
    for value in [-0.0001, 1.0001, f64::MAX, f64::MIN] {
        assert_eq!(
            desc.validate_params(&tb_with(
                &valid,
                "confidence_weight",
                ParamValue::Float(value)
            )),
            Err(StrategyError::ParameterOutOfRange {
                name: "confidence_weight".to_string()
            })
        );
    }
    // Non-finite values are rejected before range checks.
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            desc.validate_params(&tb_with(
                &valid,
                "confidence_weight",
                ParamValue::Float(value)
            )),
            Err(StrategyError::NonFiniteParameter(
                "confidence_weight".to_string()
            ))
        );
    }

    // Enum matching is exact and case-sensitive.
    for value in ["paper", "certainty"] {
        let validated = desc
            .validate_params(&tb_with(
                &valid,
                "policy_mode",
                ParamValue::Enum(value.to_string()),
            ))
            .expect("allowed enum");
        assert_eq!(validated.get_enum("policy_mode"), Some(value));
    }
    for value in ["Paper", "PAPER", " paper", "paper ", "", "live", "paper\n"] {
        assert_eq!(
            desc.validate_params(&tb_with(
                &valid,
                "policy_mode",
                ParamValue::Enum(value.to_string())
            )),
            Err(StrategyError::InvalidEnumValue {
                name: "policy_mode".to_string(),
                value: value.to_string()
            })
        );
    }

    // Negative int ranges are inclusive on both ends.
    let mut negative_desc = base_descriptor();
    negative_desc.id = "tide.test.negative".to_string();
    negative_desc.parameters = vec![int_spec("delta", true, -10, -5)];
    for value in [-10, -5, -7] {
        let validated = negative_desc
            .validate_params(&params_of(&[("delta", ParamValue::Int(value))]))
            .expect("in negative range");
        assert_eq!(validated.get_int("delta"), Some(value));
    }
    for value in [-11, -4, 0, i64::MIN, i64::MAX] {
        assert_eq!(
            negative_desc.validate_params(&params_of(&[("delta", ParamValue::Int(value))])),
            Err(StrategyError::ParameterOutOfRange {
                name: "delta".to_string()
            })
        );
    }

    // Equal min/max accepts only the exact value.
    let mut equal_desc = base_descriptor();
    equal_desc.id = "tide.test.equal".to_string();
    equal_desc.parameters = vec![int_spec("only", true, 5, 5)];
    let validated = equal_desc
        .validate_params(&params_of(&[("only", ParamValue::Int(5))]))
        .expect("exact value");
    assert_eq!(validated.get_int("only"), Some(5));
    for value in [4, 6] {
        assert_eq!(
            equal_desc.validate_params(&params_of(&[("only", ParamValue::Int(value))])),
            Err(StrategyError::ParameterOutOfRange {
                name: "only".to_string()
            })
        );
    }

    // Full i64 range accepts extremes without overflow.
    let mut extreme_desc = base_descriptor();
    extreme_desc.id = "tide.test.extreme".to_string();
    extreme_desc.parameters = vec![int_spec("value", true, i64::MIN, i64::MAX)];
    let low = extreme_desc
        .validate_params(&params_of(&[("value", ParamValue::Int(i64::MIN))]))
        .expect("i64 min");
    assert_eq!(low.get_int("value"), Some(i64::MIN));
    let high = extreme_desc
        .validate_params(&params_of(&[("value", ParamValue::Int(i64::MAX))]))
        .expect("i64 max");
    assert_eq!(high.get_int("value"), Some(i64::MAX));
}

#[test]
fn validate_params_decimal_scaled_contract() {
    let mut desc = base_descriptor();
    desc.id = "tide.test.decimal".to_string();
    desc.parameters = vec![
        decimal_spec("threshold", true, 2, 10, 500),
        decimal_spec("ratio", false, 0, 0, 100),
    ];

    let map = params_of(&[
        (
            "threshold",
            ParamValue::DecimalScaled {
                scaled: 10,
                scale: 2,
            },
        ),
        (
            "ratio",
            ParamValue::DecimalScaled {
                scaled: 0,
                scale: 0,
            },
        ),
    ]);
    let validated = desc.validate_params(&map).expect("bounds accepted");
    assert_eq!(validated.get_decimal_scaled("threshold"), Some((10, 2)));
    assert_eq!(validated.get_decimal_scaled("ratio"), Some((0, 0)));
    assert_eq!(validated.len(), 2);
    assert_eq!(validated.get_int("threshold"), None);
    assert_eq!(validated.get_float("threshold"), None);
    assert_eq!(validated.get_enum("threshold"), None);

    let upper = params_of(&[(
        "threshold",
        ParamValue::DecimalScaled {
            scaled: 500,
            scale: 2,
        },
    )]);
    let validated = desc.validate_params(&upper).expect("upper bound");
    assert_eq!(validated.get_decimal_scaled("threshold"), Some((500, 2)));
    assert_eq!(validated.len(), 1);
    assert_eq!(validated.get_decimal_scaled("ratio"), None);

    for scaled in [9, 501, i64::MIN, i64::MAX] {
        let map = params_of(&[("threshold", ParamValue::DecimalScaled { scaled, scale: 2 })]);
        assert_eq!(
            desc.validate_params(&map),
            Err(StrategyError::ParameterOutOfRange {
                name: "threshold".to_string()
            })
        );
    }

    let zero_upper = params_of(&[
        (
            "threshold",
            ParamValue::DecimalScaled {
                scaled: 10,
                scale: 2,
            },
        ),
        (
            "ratio",
            ParamValue::DecimalScaled {
                scaled: 100,
                scale: 0,
            },
        ),
    ]);
    let validated = desc.validate_params(&zero_upper).expect("ratio max");
    assert_eq!(validated.get_decimal_scaled("ratio"), Some((100, 0)));
    let zero_oob = params_of(&[
        (
            "threshold",
            ParamValue::DecimalScaled {
                scaled: 10,
                scale: 2,
            },
        ),
        (
            "ratio",
            ParamValue::DecimalScaled {
                scaled: 101,
                scale: 0,
            },
        ),
    ]);
    assert_eq!(
        desc.validate_params(&zero_oob),
        Err(StrategyError::ParameterOutOfRange {
            name: "ratio".to_string()
        })
    );

    // Scale 18 with full i64 bounds remains accepted without overflow.
    let mut wide = base_descriptor();
    wide.id = "tide.test.decimal_wide".to_string();
    wide.parameters = vec![decimal_spec("wide", true, 18, i64::MIN, i64::MAX)];
    let low = params_of(&[(
        "wide",
        ParamValue::DecimalScaled {
            scaled: i64::MIN,
            scale: 18,
        },
    )]);
    assert_eq!(
        wide.validate_params(&low)
            .expect("decimal min")
            .get_decimal_scaled("wide"),
        Some((i64::MIN, 18))
    );
    let high = params_of(&[(
        "wide",
        ParamValue::DecimalScaled {
            scaled: i64::MAX,
            scale: 18,
        },
    )]);
    assert_eq!(
        wide.validate_params(&high)
            .expect("decimal max")
            .get_decimal_scaled("wide"),
        Some((i64::MAX, 18))
    );

    // Negative scaled ranges are bounded inclusively.
    let mut neg = base_descriptor();
    neg.id = "tide.test.decimal_neg".to_string();
    neg.parameters = vec![decimal_spec("neg", true, 2, -100, -50)];
    for scaled in [-100, -75, -50] {
        let map = params_of(&[("neg", ParamValue::DecimalScaled { scaled, scale: 2 })]);
        let validated = neg.validate_params(&map).expect("in range");
        assert_eq!(validated.get_decimal_scaled("neg"), Some((scaled, 2)));
    }
    for scaled in [-101, -49, 0] {
        let map = params_of(&[("neg", ParamValue::DecimalScaled { scaled, scale: 2 })]);
        assert_eq!(
            neg.validate_params(&map),
            Err(StrategyError::ParameterOutOfRange {
                name: "neg".to_string()
            })
        );
    }
}

#[test]
fn validate_params_cross_rule_boundaries_and_optional_skip() {
    // Decimal strictly-less compares scaled values (descriptor validation guarantees equal scales).
    let mut decimal_desc = base_descriptor();
    decimal_desc.id = "tide.test.decimal_cross".to_string();
    decimal_desc.parameters = vec![
        decimal_spec("a", true, 2, 0, 1000),
        decimal_spec("b", true, 2, 0, 1000),
    ];
    decimal_desc.cross_param_rules = vec![CrossParamRule::StrictlyLess {
        lhs: "a".to_string(),
        rhs: "b".to_string(),
    }];
    let dec = |a: i64, b: i64| {
        params_of(&[
            (
                "a",
                ParamValue::DecimalScaled {
                    scaled: a,
                    scale: 2,
                },
            ),
            (
                "b",
                ParamValue::DecimalScaled {
                    scaled: b,
                    scale: 2,
                },
            ),
        ])
    };
    let validated = decimal_desc
        .validate_params(&dec(0, 1))
        .expect("strictly less");
    assert_eq!(validated.get_decimal_scaled("a"), Some((0, 2)));
    assert_eq!(validated.get_decimal_scaled("b"), Some((1, 2)));
    assert_eq!(
        decimal_desc
            .validate_params(&dec(999, 1000))
            .expect("boundary less")
            .len(),
        2
    );
    for (a, b) in [(100, 100), (200, 100), (0, 0), (1000, 1000)] {
        assert_eq!(
            decimal_desc.validate_params(&dec(a, b)),
            Err(StrategyError::CrossParameterViolation(
                "expected a < b".to_string()
            ))
        );
    }

    // Optional parameters: strict-less is skipped entirely when either operand is absent.
    let mut optional_desc = base_descriptor();
    optional_desc.id = "tide.test.optional_cross".to_string();
    optional_desc.parameters = vec![
        int_spec("low", false, 0, 10),
        int_spec("high", false, 0, 10),
    ];
    optional_desc.cross_param_rules = vec![CrossParamRule::StrictlyLess {
        lhs: "low".to_string(),
        rhs: "high".to_string(),
    }];
    let empty = optional_desc
        .validate_params(&BTreeMap::new())
        .expect("no operands");
    assert!(empty.is_empty());
    let only_low = optional_desc
        .validate_params(&params_of(&[("low", ParamValue::Int(10))]))
        .expect("single operand");
    assert_eq!(only_low.get_int("low"), Some(10));
    assert_eq!(only_low.len(), 1);
    let only_high = optional_desc
        .validate_params(&params_of(&[("high", ParamValue::Int(0))]))
        .expect("other operand");
    assert_eq!(only_high.get_int("high"), Some(0));
    let ordered = optional_desc
        .validate_params(&params_of(&[
            ("low", ParamValue::Int(1)),
            ("high", ParamValue::Int(2)),
        ]))
        .expect("ordered");
    assert_eq!(ordered.get_int("low"), Some(1));
    assert_eq!(ordered.get_int("high"), Some(2));
    assert_eq!(
        optional_desc.validate_params(&params_of(&[
            ("low", ParamValue::Int(2)),
            ("high", ParamValue::Int(2)),
        ])),
        Err(StrategyError::CrossParameterViolation(
            "expected low < high".to_string()
        ))
    );
    // Optional parameters are still range-checked when present.
    assert_eq!(
        optional_desc.validate_params(&params_of(&[("low", ParamValue::Int(-1))])),
        Err(StrategyError::ParameterOutOfRange {
            name: "low".to_string()
        })
    );

    // Signed strict-less uses plain integer comparison.
    let mut signed_desc = base_descriptor();
    signed_desc.id = "tide.test.signed_cross".to_string();
    signed_desc.parameters = vec![int_spec("a", true, -5, 5), int_spec("b", true, -5, 5)];
    signed_desc.cross_param_rules = vec![CrossParamRule::StrictlyLess {
        lhs: "a".to_string(),
        rhs: "b".to_string(),
    }];
    let validated = signed_desc
        .validate_params(&params_of(&[
            ("a", ParamValue::Int(-1)),
            ("b", ParamValue::Int(0)),
        ]))
        .expect("negative less than zero");
    assert_eq!(validated.get_int("a"), Some(-1));
    assert_eq!(
        signed_desc.validate_params(&params_of(&[
            ("a", ParamValue::Int(-1)),
            ("b", ParamValue::Int(-1)),
        ])),
        Err(StrategyError::CrossParameterViolation(
            "expected a < b".to_string()
        ))
    );

    // MaxLookback boundary is inclusive at max_allowed.
    let mut lookback_desc = base_descriptor();
    lookback_desc.id = "tide.test.lookback".to_string();
    lookback_desc.max_lookback = 60;
    lookback_desc.parameters = vec![int_spec("window", true, 1, 120)];
    lookback_desc.cross_param_rules = vec![CrossParamRule::MaxLookback {
        param: "window".to_string(),
        max_allowed: 60,
    }];
    let at_max = lookback_desc
        .validate_params(&params_of(&[("window", ParamValue::Int(60))]))
        .expect("inclusive max");
    assert_eq!(at_max.get_int("window"), Some(60));
    for value in [61, 120] {
        assert_eq!(
            lookback_desc.validate_params(&params_of(&[("window", ParamValue::Int(value))])),
            Err(StrategyError::LookbackExceedsMaximum {
                name: "window".to_string(),
                value,
                max_allowed: 60
            })
        );
    }

    // Optional MaxLookback parameter absent is skipped.
    let mut optional_lb = base_descriptor();
    optional_lb.id = "tide.test.lookback_optional".to_string();
    optional_lb.max_lookback = 60;
    optional_lb.parameters = vec![int_spec("window", false, 1, 120)];
    optional_lb.cross_param_rules = vec![CrossParamRule::MaxLookback {
        param: "window".to_string(),
        max_allowed: 60,
    }];
    let absent = optional_lb
        .validate_params(&BTreeMap::new())
        .expect("absent optional");
    assert!(absent.is_empty());
    assert_eq!(
        optional_lb.validate_params(&params_of(&[("window", ParamValue::Int(61))])),
        Err(StrategyError::LookbackExceedsMaximum {
            name: "window".to_string(),
            value: 61,
            max_allowed: 60
        })
    );

    // Cross rules run in declaration order after all specs.
    let mut order_desc = base_descriptor();
    order_desc.id = "tide.test.rule_order".to_string();
    order_desc.max_lookback = 60;
    order_desc.parameters = vec![
        int_spec("a", true, 0, 10),
        int_spec("b", true, 0, 10),
        int_spec("window", true, 1, 120),
    ];
    order_desc.cross_param_rules = vec![
        CrossParamRule::MaxLookback {
            param: "window".to_string(),
            max_allowed: 60,
        },
        CrossParamRule::StrictlyLess {
            lhs: "a".to_string(),
            rhs: "b".to_string(),
        },
    ];
    let violating = params_of(&[
        ("a", ParamValue::Int(5)),
        ("b", ParamValue::Int(5)),
        ("window", ParamValue::Int(80)),
    ]);
    assert_eq!(
        order_desc.validate_params(&violating),
        Err(StrategyError::LookbackExceedsMaximum {
            name: "window".to_string(),
            value: 80,
            max_allowed: 60
        })
    );
    order_desc.cross_param_rules = vec![
        CrossParamRule::StrictlyLess {
            lhs: "a".to_string(),
            rhs: "b".to_string(),
        },
        CrossParamRule::MaxLookback {
            param: "window".to_string(),
            max_allowed: 60,
        },
    ];
    assert_eq!(
        order_desc.validate_params(&violating),
        Err(StrategyError::CrossParameterViolation(
            "expected a < b".to_string()
        ))
    );
    // Out-of-range spec values fail before any cross rule.
    let bad_spec = params_of(&[
        ("a", ParamValue::Int(11)),
        ("b", ParamValue::Int(5)),
        ("window", ParamValue::Int(80)),
    ]);
    assert_eq!(
        order_desc.validate_params(&bad_spec),
        Err(StrategyError::ParameterOutOfRange {
            name: "a".to_string()
        })
    );
}

#[test]
fn validate_params_rejects_invalid_descriptor_first() {
    let unknown = params_of(&[("mystery", ParamValue::Int(1))]);

    let mut schema = base_descriptor();
    schema.schema_version = 2;
    assert_eq!(
        schema.validate_params(&unknown),
        Err(StrategyError::UnsupportedSchemaVersion {
            found: 2,
            expected: DESCRIPTOR_SCHEMA_VERSION
        })
    );

    let mut bad_id = base_descriptor();
    bad_id.id = "Bad".to_string();
    bad_id.parameters = vec![int_spec("required_param", true, 1, 2)];
    assert_eq!(
        bad_id.validate_params(&BTreeMap::new()),
        Err(StrategyError::InvalidStrategyId("Bad".to_string()))
    );

    let mut bad_warmup = base_descriptor();
    bad_warmup.warmup_bars = 11;
    bad_warmup.max_lookback = 10;
    bad_warmup.parameters = vec![int_spec("required_param", true, 1, 2)];
    expect_invalid_descriptor(
        bad_warmup.validate_params(&BTreeMap::new()).unwrap_err(),
        "warmup_bars must not exceed max_lookback",
    );

    let mut bad_rule = base_descriptor();
    bad_rule.cross_param_rules = vec![CrossParamRule::StrictlyLess {
        lhs: "ghost".to_string(),
        rhs: "ghost".to_string(),
    }];
    expect_invalid_descriptor(
        bad_rule.validate_params(&BTreeMap::new()).unwrap_err(),
        "cross-parameter rule compares parameter to itself: ghost",
    );

    let mut bad_enum = base_descriptor();
    bad_enum.parameters = vec![spec(
        "mode",
        true,
        ParamKind::Enum {
            allowed: Vec::new(),
        },
    )];
    expect_invalid_descriptor(
        bad_enum.validate_params(&unknown).unwrap_err(),
        "empty enum values for mode",
    );

    let mut not_sim = base_descriptor();
    not_sim.simulation_only = false;
    assert_eq!(
        not_sim.validate_params(&BTreeMap::new()),
        Err(StrategyError::SimulationOnlyRequired)
    );
}

#[test]
fn validated_params_accessors_and_determinism() {
    let strategy = ThreeBidBaselineStrategy::new();
    let desc = strategy.descriptor();
    let raw = three_bid_params();
    let first = desc.validate_params(&raw).expect("valid");
    let second = desc.validate_params(&raw).expect("valid again");
    assert_eq!(first, second);
    assert_eq!(first.strategy_id(), "tide.baseline.three-bid");
    assert_eq!(first.strategy_version(), SemVer::new(1, 0, 0));
    assert_eq!(first.len(), 6);
    assert!(!first.is_empty());

    assert_eq!(first.get_int("tick_paise"), Some(5));
    assert_eq!(first.get_int("min_rising_steps"), Some(2));
    assert_eq!(first.get_int("fast_window"), Some(3));
    assert_eq!(first.get_int("slow_window"), Some(10));
    assert_eq!(first.get_float("confidence_weight"), Some(0.5));
    assert_eq!(first.get_enum("policy_mode"), Some("paper"));

    // Wrong-type and unknown-name lookups return None deterministically.
    assert_eq!(first.get_int("policy_mode"), None);
    assert_eq!(first.get_int("confidence_weight"), None);
    assert_eq!(first.get_float("tick_paise"), None);
    assert_eq!(first.get_float("policy_mode"), None);
    assert_eq!(first.get_enum("tick_paise"), None);
    assert_eq!(first.get_enum("confidence_weight"), None);
    assert_eq!(first.get_decimal_scaled("tick_paise"), None);
    assert_eq!(first.get_decimal_scaled("policy_mode"), None);
    assert_eq!(first.get_decimal_scaled("missing"), None);
    assert_eq!(first.get_int("missing"), None);
    assert_eq!(first.get_float("missing"), None);
    assert_eq!(first.get_enum("missing"), None);

    let mut omitted = raw.clone();
    omitted.remove("confidence_weight");
    let partial = desc.validate_params(&omitted).expect("optional omitted");
    assert_ne!(first, partial);
    assert_eq!(partial.len(), 5);
    assert_eq!(partial.get_float("confidence_weight"), None);

    // Bound identity comes from the descriptor, including custom versions.
    let mut custom = base_descriptor();
    custom.id = "tide.test.version".to_string();
    custom.version = SemVer::new(3, 2, 1);
    custom.parameters = vec![int_spec("value", true, 0, 10)];
    let validated = custom
        .validate_params(&params_of(&[("value", ParamValue::Int(7))]))
        .expect("valid");
    assert_eq!(validated.strategy_id(), "tide.test.version");
    assert_eq!(validated.strategy_version(), SemVer::new(3, 2, 1));
    assert_eq!(validated.get_int("value"), Some(7));
    assert_eq!(validated.len(), 1);
}

// ---------------------------------------------------------------------------
// StrategyObservation
// ---------------------------------------------------------------------------

#[test]
fn observation_construction_errors_and_precedence() {
    // Instrument is checked before timestamps.
    let empty_instrument = observe(
        "",
        -5,
        -5,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        Vec::new(),
        &[],
    );
    assert_eq!(
        empty_instrument.unwrap_err(),
        StrategyError::InvalidObservation("instrument must not be empty".to_string())
    );
    let blank_instrument = observe(
        " \t\n",
        0,
        0,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        Vec::new(),
        &[],
    );
    assert_eq!(
        blank_instrument.unwrap_err(),
        StrategyError::InvalidObservation("instrument must not be empty".to_string())
    );

    // Instrument is preserved verbatim (not trimmed).
    let padded = observe(
        " INFY ",
        0,
        0,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        Vec::new(),
        &[],
    )
    .expect("padded instrument");
    assert_eq!(padded.instrument(), " INFY ");

    // Negative timestamps rejected before source/observed ordering.
    for (source, observed) in [(-1, 10), (10, -1), (-1, -1), (i64::MIN, 0), (0, i64::MIN)] {
        assert_eq!(
            observe(
                "INFY",
                source,
                observed,
                DataFidelity::L1,
                SessionState::Continuous,
                DataQuality::Clean,
                Vec::new(),
                &[],
            )
            .unwrap_err(),
            StrategyError::InvalidObservation("timestamps must be non-negative".to_string())
        );
    }

    // Future source relative to observed timestamp.
    assert_eq!(
        observe(
            "INFY",
            11,
            10,
            DataFidelity::L1,
            SessionState::Continuous,
            DataQuality::Clean,
            Vec::new(),
            &[],
        )
        .unwrap_err(),
        StrategyError::FutureObservationLeakage {
            event_ms: 11,
            observed_at_ms: 10
        }
    );
    // Boundary: source_event_ms == observed_at_ms is accepted with zero staleness.
    let boundary = observe(
        "INFY",
        10,
        10,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        Vec::new(),
        &[],
    )
    .expect("equal timestamps");
    assert_eq!(boundary.staleness_ms(), 0);

    // History quote future `now_ms` is rejected for every quality.
    let future_quote = quote_full(3_500, 3_400, 10_000, 10_010, 100, 100);
    for quality in [
        DataQuality::Clean,
        DataQuality::Stale,
        DataQuality::GapDetected,
        DataQuality::DuplicateDetected,
        DataQuality::Malformed,
    ] {
        assert_eq!(
            observe(
                "INFY",
                3_000,
                3_100,
                DataFidelity::L1,
                SessionState::Continuous,
                quality,
                vec![future_quote],
                &[],
            )
            .unwrap_err(),
            StrategyError::FutureObservationLeakage {
                event_ms: 3_500,
                observed_at_ms: 3_100
            }
        );
    }

    // Quote invariant `source_ms <= now_ms` makes the source-only future branch
    // (lab/src/strategy.rs:657-662) unreachable; the reported event is always now_ms.
    let future_source_quote = quote_full(4_000, 4_000, 10_000, 10_010, 100, 100);
    assert_eq!(
        observe(
            "INFY",
            3_000,
            3_100,
            DataFidelity::L1,
            SessionState::Continuous,
            DataQuality::GapDetected,
            vec![future_source_quote],
            &[],
        )
        .unwrap_err(),
        StrategyError::FutureObservationLeakage {
            event_ms: 4_000,
            observed_at_ms: 3_100
        }
    );

    // History timestamp equal to observed_at_ms is allowed.
    let at_boundary = quote_full(3_100, 3_000, 10_000, 10_010, 100, 100);
    let obs = observe(
        "INFY",
        3_000,
        3_100,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        vec![at_boundary],
        &[],
    )
    .expect("boundary quote");
    assert_eq!(obs.history().len(), 1);

    // History may be newer than source_event_ms as long as it is not newer than observed_at_ms.
    let newer_history = quote_full(2_500, 2_400, 10_000, 10_010, 100, 100);
    let obs = observe(
        "INFY",
        1_000,
        3_000,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        vec![newer_history],
        &[],
    )
    .expect("history newer than source_event");
    assert_eq!(obs.source_event_ms(), 1_000);
    assert_eq!(obs.observed_at_ms(), 3_000);
    assert_eq!(obs.staleness_ms(), 2_000);
    assert_eq!(obs.history()[0].now_ms(), 2_500);

    // Every fidelity/session/quality combination is accepted at construction; policy
    // is enforced later by evaluate_strategy.
    for fidelity in [
        DataFidelity::Ohlcv,
        DataFidelity::L1,
        DataFidelity::L2,
        DataFidelity::L3,
    ] {
        for session in [
            SessionState::PreOpen,
            SessionState::Continuous,
            SessionState::Closing,
            SessionState::Halted,
            SessionState::Closed,
        ] {
            for quality in [
                DataQuality::Clean,
                DataQuality::Stale,
                DataQuality::GapDetected,
                DataQuality::DuplicateDetected,
                DataQuality::Malformed,
            ] {
                let obs = observe("INFY", 0, 0, fidelity, session, quality, Vec::new(), &[])
                    .expect("construction accepts combination");
                assert_eq!(obs.fidelity(), fidelity);
                assert_eq!(obs.session_state(), session);
                assert_eq!(obs.quality(), quality);
            }
        }
    }
}

#[test]
fn observation_clean_history_ordering_rules() {
    let dup_now = vec![
        quote_full(1_000, 900, 10_000, 10_010, 100, 100),
        quote_full(1_000, 900, 10_000, 10_010, 100, 100),
    ];
    assert_eq!(
        observe(
            "INFY",
            2_000,
            2_100,
            DataFidelity::L1,
            SessionState::Continuous,
            DataQuality::Clean,
            dup_now,
            &[],
        )
        .unwrap_err(),
        StrategyError::InvalidObservation(
            "clean history must have strictly increasing timestamps".to_string()
        )
    );

    let decreasing_now = vec![
        quote_full(2_000, 1_900, 10_000, 10_010, 100, 100),
        quote_full(1_000, 900, 10_000, 10_010, 100, 100),
    ];
    assert_eq!(
        observe(
            "INFY",
            2_000,
            2_100,
            DataFidelity::L1,
            SessionState::Continuous,
            DataQuality::Clean,
            decreasing_now,
            &[],
        )
        .unwrap_err(),
        StrategyError::InvalidObservation(
            "clean history must have strictly increasing timestamps".to_string()
        )
    );

    // Equal source timestamps are allowed for clean history (non-decreasing only).
    let equal_source = vec![
        quote_full(1_000, 900, 10_000, 10_010, 100, 100),
        quote_full(2_000, 900, 10_010, 10_020, 100, 100),
    ];
    let obs = observe(
        "INFY",
        2_000,
        2_100,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        equal_source,
        &[],
    )
    .expect("equal source allowed");
    assert_eq!(obs.history().len(), 2);
    assert_eq!(obs.history()[0].source_ms(), 900);
    assert_eq!(obs.history()[1].source_ms(), 900);

    let source_regression = vec![
        quote_full(1_000, 900, 10_000, 10_010, 100, 100),
        quote_full(2_000, 800, 10_010, 10_020, 100, 100),
    ];
    assert_eq!(
        observe(
            "INFY",
            2_000,
            2_100,
            DataFidelity::L1,
            SessionState::Continuous,
            DataQuality::Clean,
            source_regression,
            &[],
        )
        .unwrap_err(),
        StrategyError::InvalidObservation(
            "clean history must have non-decreasing source timestamps".to_string()
        )
    );

    // When both timestamp and source regress, the `now_ms` rule is reported first.
    let both_regress = vec![
        quote_full(2_000, 1_900, 10_000, 10_010, 100, 100),
        quote_full(1_500, 800, 10_000, 10_010, 100, 100),
    ];
    assert_eq!(
        observe(
            "INFY",
            2_000,
            2_100,
            DataFidelity::L1,
            SessionState::Continuous,
            DataQuality::Clean,
            both_regress,
            &[],
        )
        .unwrap_err(),
        StrategyError::InvalidObservation(
            "clean history must have strictly increasing timestamps".to_string()
        )
    );
}

#[test]
fn observation_non_clean_quality_skips_ordering_checks() {
    for quality in [
        DataQuality::Stale,
        DataQuality::GapDetected,
        DataQuality::DuplicateDetected,
        DataQuality::Malformed,
    ] {
        let duplicate = vec![
            quote_full(1_000, 900, 10_000, 10_010, 100, 100),
            quote_full(1_000, 900, 10_000, 10_010, 100, 100),
        ];
        let obs = observe(
            "INFY",
            2_000,
            2_100,
            DataFidelity::L1,
            SessionState::Continuous,
            quality,
            duplicate,
            &[],
        )
        .expect("duplicate accepted for non-clean quality");
        assert_eq!(obs.history().len(), 2);
        assert_eq!(obs.quality(), quality);

        let decreasing = vec![
            quote_full(2_000, 1_900, 10_000, 10_010, 100, 100),
            quote_full(1_000, 900, 10_000, 10_010, 100, 100),
        ];
        let obs = observe(
            "INFY",
            2_000,
            2_100,
            DataFidelity::L1,
            SessionState::Continuous,
            quality,
            decreasing,
            &[],
        )
        .expect("time regression accepted for non-clean quality");
        assert_eq!(obs.history()[1].now_ms(), 1_000);

        let source_regression = vec![
            quote_full(1_000, 900, 10_000, 10_010, 100, 100),
            quote_full(2_000, 800, 10_010, 10_020, 100, 100),
        ];
        let obs = observe(
            "INFY",
            2_000,
            2_100,
            DataFidelity::L1,
            SessionState::Continuous,
            quality,
            source_regression,
            &[],
        )
        .expect("source regression accepted for non-clean quality");
        assert_eq!(obs.history()[1].source_ms(), 800);

        // Look-ahead is still enforced for non-clean qualities.
        let future = vec![quote_full(4_000, 3_000, 10_000, 10_010, 100, 100)];
        assert_eq!(
            observe(
                "INFY",
                2_000,
                2_100,
                DataFidelity::L1,
                SessionState::Continuous,
                quality,
                future,
                &[],
            )
            .unwrap_err(),
            StrategyError::FutureObservationLeakage {
                event_ms: 4_000,
                observed_at_ms: 2_100
            }
        );
    }
}

#[test]
fn observation_accessors_feature_set_and_extreme_timestamps() {
    let history = rising_history(3);
    let obs = observe(
        "INFY",
        3_000,
        3_100,
        DataFidelity::L2,
        SessionState::Continuous,
        DataQuality::Clean,
        history,
        &["bid_ask_depth", "extra_feature"],
    )
    .expect("valid observation");
    assert_eq!(obs.instrument(), "INFY");
    assert_eq!(obs.source_event_ms(), 3_000);
    assert_eq!(obs.observed_at_ms(), 3_100);
    assert_eq!(obs.staleness_ms(), 100);
    assert_eq!(obs.fidelity(), DataFidelity::L2);
    assert_eq!(obs.session_state(), SessionState::Continuous);
    assert_eq!(obs.quality(), DataQuality::Clean);
    assert_eq!(obs.history().len(), 3);
    assert_eq!(obs.history()[0].now_ms(), 1_000);
    assert_eq!(obs.history()[0].bid_paise(), 10_000);
    assert_eq!(obs.history()[2].now_ms(), 3_000);
    assert_eq!(obs.history()[2].ask_paise(), 10_030);
    assert_eq!(obs.history()[2].source_ms(), 2_950);
    assert_eq!(obs.available_features().len(), 2);
    assert_eq!(
        obs.available_features(),
        &features(&["bid_ask_depth", "extra_feature"])
    );
    assert!(obs.is_feature_available("bid_ask_depth"));
    assert!(obs.is_feature_available("extra_feature"));
    assert!(!obs.is_feature_available("BID_ASK_DEPTH"));
    assert!(!obs.is_feature_available("bid_ask_depth "));
    assert!(!obs.is_feature_available(""));
    assert!(!obs.is_feature_available("missing"));

    let no_features = observe(
        "INFY",
        0,
        0,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        Vec::new(),
        &[],
    )
    .expect("empty features");
    assert!(no_features.available_features().is_empty());
    assert!(!no_features.is_feature_available("bid_ask_depth"));

    // Extreme non-negative timestamps never overflow staleness; negatives were rejected earlier.
    let max_obs = observe(
        "INFY",
        0,
        i64::MAX,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        Vec::new(),
        &[],
    )
    .expect("max observed");
    assert_eq!(max_obs.staleness_ms(), i64::MAX);
    assert_eq!(max_obs.source_event_ms(), 0);
    let equal_max = observe(
        "INFY",
        i64::MAX,
        i64::MAX,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        Vec::new(),
        &[],
    )
    .expect("equal max timestamps");
    assert_eq!(equal_max.staleness_ms(), 0);

    // Quote timestamps are capped at 4_000_000_000_000 by Quote::new_validated.
    assert_eq!(
        Quote::new_validated(4_000_000_000_001, 0, 1, 2, 1, 1).unwrap_err(),
        "invalid book or future timestamp"
    );
    let max_quote = quote_full(4_000_000_000_000, 4_000_000_000_000, 1, 2, 1, 1);
    let extreme_history = observe(
        "INFY",
        0,
        i64::MAX,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        vec![max_quote],
        &[],
    )
    .expect("max quote inside max observation");
    assert_eq!(extreme_history.history().len(), 1);
    assert_eq!(extreme_history.history()[0].now_ms(), 4_000_000_000_000);
    assert_eq!(
        observe(
            "INFY",
            0,
            3_999_999_999_999,
            DataFidelity::L1,
            SessionState::Continuous,
            DataQuality::Clean,
            vec![max_quote],
            &[],
        )
        .unwrap_err(),
        StrategyError::FutureObservationLeakage {
            event_ms: 4_000_000_000_000,
            observed_at_ms: 3_999_999_999_999
        }
    );

    // Evaluation on extreme timestamps stays overflow-safe and fail-closed.
    let certainty = CertaintyAbstainStrategy::new();
    let stale_max = evaluate_strategy(&certainty, &max_obs, &BTreeMap::new())
        .expect("no overflow in staleness guard");
    assert_eq!(
        stale_max.abstain_reason(),
        Some(AbstainReason::StaleObservation)
    );
    let warmup_max = evaluate_strategy(&certainty, &equal_max, &BTreeMap::new())
        .expect("no overflow in warm-up guard");
    assert_eq!(
        warmup_max.abstain_reason(),
        Some(AbstainReason::InsufficientWarmup)
    );
}

// ---------------------------------------------------------------------------
// SignalIntent
// ---------------------------------------------------------------------------

#[test]
fn signal_intent_is_always_simulation_only_and_unvalidated() {
    let intent = SignalIntent::new_simulation_intent(
        "tide.baseline.three-bid",
        SemVer::new(1, 0, 0),
        "INFY",
        SignalDirection::Long,
        3_100,
        "rising_quotes_with_bid_pressure",
    );
    assert_eq!(intent.classification(), SIMULATION_ONLY_TAG);
    assert_eq!(intent.classification(), "SIMULATION_ONLY");
    assert_eq!(intent.strategy_id(), "tide.baseline.three-bid");
    assert_eq!(intent.strategy_version(), SemVer::new(1, 0, 0));
    assert_eq!(intent.instrument(), "INFY");
    assert_eq!(intent.direction(), SignalDirection::Long);
    assert_eq!(intent.as_of_ms(), 3_100);
    assert_eq!(intent.note(), "rising_quotes_with_bid_pressure");

    // The constructor performs no validation (lab/src/strategy.rs:749-766): empty
    // identifiers, blank instruments and negative timestamps are accepted, but the
    // structural classification tag stays pinned to SIMULATION_ONLY.
    let unvalidated = SignalIntent::new_simulation_intent(
        "",
        SemVer::new(0, 0, 0),
        "   ",
        SignalDirection::Flat,
        -1,
        "",
    );
    assert_eq!(unvalidated.classification(), SIMULATION_ONLY_TAG);
    assert_eq!(unvalidated.strategy_id(), "");
    assert_eq!(unvalidated.strategy_version(), SemVer::new(0, 0, 0));
    assert_eq!(unvalidated.instrument(), "   ");
    assert_eq!(unvalidated.direction(), SignalDirection::Flat);
    assert_eq!(unvalidated.as_of_ms(), -1);
    assert_eq!(unvalidated.note(), "");

    let extreme_low = SignalIntent::new_simulation_intent(
        "s",
        SemVer::new(u16::MAX, 0, 0),
        "I",
        SignalDirection::Long,
        i64::MIN,
        "n",
    );
    assert_eq!(extreme_low.as_of_ms(), i64::MIN);
    assert_eq!(extreme_low.strategy_version(), SemVer::new(u16::MAX, 0, 0));
    let extreme_high = SignalIntent::new_simulation_intent(
        "s",
        SemVer::new(0, u16::MAX, 0),
        "I",
        SignalDirection::Long,
        i64::MAX,
        "n",
    );
    assert_eq!(extreme_high.as_of_ms(), i64::MAX);

    // Equality covers every field; classification is always identical.
    let same = SignalIntent::new_simulation_intent(
        "tide.baseline.three-bid",
        SemVer::new(1, 0, 0),
        "INFY",
        SignalDirection::Long,
        3_100,
        "rising_quotes_with_bid_pressure",
    );
    assert_eq!(intent, same);
    assert_ne!(
        intent,
        SignalIntent::new_simulation_intent(
            "tide.baseline.three-bid",
            SemVer::new(1, 0, 0),
            "INFY",
            SignalDirection::Flat,
            3_100,
            "rising_quotes_with_bid_pressure",
        )
    );
    assert_ne!(
        intent,
        SignalIntent::new_simulation_intent(
            "tide.baseline.three-bid",
            SemVer::new(1, 0, 0),
            "INFY",
            SignalDirection::Long,
            3_101,
            "rising_quotes_with_bid_pressure",
        )
    );
    assert_ne!(
        intent,
        SignalIntent::new_simulation_intent(
            "tide.baseline.three-bid",
            SemVer::new(1, 0, 1),
            "INFY",
            SignalDirection::Long,
            3_100,
            "rising_quotes_with_bid_pressure",
        )
    );
    assert_ne!(
        intent,
        SignalIntent::new_simulation_intent(
            "tide.baseline.three-bid",
            SemVer::new(1, 0, 0),
            "TCS",
            SignalDirection::Long,
            3_100,
            "rising_quotes_with_bid_pressure",
        )
    );
    assert_ne!(
        intent,
        SignalIntent::new_simulation_intent(
            "tide.baseline.three-bid",
            SemVer::new(1, 0, 0),
            "INFY",
            SignalDirection::Long,
            3_100,
            "other",
        )
    );
    assert_ne!(
        intent,
        SignalIntent::new_simulation_intent(
            "other.id",
            SemVer::new(1, 0, 0),
            "INFY",
            SignalDirection::Long,
            3_100,
            "rising_quotes_with_bid_pressure",
        )
    );
    assert_eq!(intent.clone(), intent);
}

// ---------------------------------------------------------------------------
// StrategyDecision and StrategyError
// ---------------------------------------------------------------------------

#[test]
fn decision_accessors_equality_and_debug() {
    let intent = SignalIntent::new_simulation_intent(
        "tide.example",
        SemVer::new(1, 2, 3),
        "INFY",
        SignalDirection::Flat,
        42,
        "note",
    );
    let decision = StrategyDecision::Intent(intent.clone());
    assert_eq!(decision.classification(), SIMULATION_ONLY_TAG);
    assert_eq!(decision.strategy_id(), "tide.example");
    assert_eq!(decision.strategy_version(), SemVer::new(1, 2, 3));
    assert!(!decision.is_abstain());
    assert_eq!(decision.abstain_reason(), None);
    let intent_debug = format!("{decision:?}");
    assert!(intent_debug.contains("Intent"));
    assert!(intent_debug.contains(SIMULATION_ONLY_TAG));

    for reason in [
        AbstainReason::InsufficientWarmup,
        AbstainReason::StaleObservation,
        AbstainReason::MissingRequiredFeature,
        AbstainReason::UnsupportedFidelity,
        AbstainReason::InvalidConfiguration,
        AbstainReason::UnavailableObservation,
        AbstainReason::SessionClosed,
        AbstainReason::PolicyCertaintyAbstention,
    ] {
        let abstain = StrategyDecision::Abstain {
            classification: SIMULATION_ONLY_TAG,
            strategy_id: "tide.example".to_string(),
            strategy_version: SemVer::new(1, 2, 3),
            reason,
        };
        assert!(abstain.is_abstain());
        assert_eq!(abstain.classification(), SIMULATION_ONLY_TAG);
        assert_eq!(abstain.strategy_id(), "tide.example");
        assert_eq!(abstain.strategy_version(), SemVer::new(1, 2, 3));
        assert_eq!(abstain.abstain_reason(), Some(reason));
        assert_ne!(abstain, decision);
        let debug = format!("{abstain:?}");
        assert!(debug.contains("Abstain"));
        assert!(debug.contains(SIMULATION_ONLY_TAG));
    }

    let first = StrategyDecision::Abstain {
        classification: SIMULATION_ONLY_TAG,
        strategy_id: "tide.example".to_string(),
        strategy_version: SemVer::new(1, 2, 3),
        reason: AbstainReason::SessionClosed,
    };
    let second = StrategyDecision::Abstain {
        classification: SIMULATION_ONLY_TAG,
        strategy_id: "tide.example".to_string(),
        strategy_version: SemVer::new(1, 2, 3),
        reason: AbstainReason::SessionClosed,
    };
    assert_eq!(first, second);
    let different_reason = StrategyDecision::Abstain {
        classification: SIMULATION_ONLY_TAG,
        strategy_id: "tide.example".to_string(),
        strategy_version: SemVer::new(1, 2, 3),
        reason: AbstainReason::StaleObservation,
    };
    assert_ne!(first, different_reason);
    let different_classification = StrategyDecision::Abstain {
        classification: "OTHER",
        strategy_id: "tide.example".to_string(),
        strategy_version: SemVer::new(1, 2, 3),
        reason: AbstainReason::SessionClosed,
    };
    assert_ne!(first, different_classification);
    assert_eq!(different_classification.classification(), "OTHER");
}

#[test]
fn strategy_error_display_clone_and_error_trait() {
    assert_eq!(
        StrategyError::EmptyDisplayName.to_string(),
        "EmptyDisplayName"
    );
    assert_eq!(
        StrategyError::SimulationOnlyRequired.to_string(),
        "SimulationOnlyRequired"
    );

    let schema = StrategyError::UnsupportedSchemaVersion {
        found: 2,
        expected: 1,
    };
    assert_eq!(
        schema.to_string(),
        "UnsupportedSchemaVersion { found: 2, expected: 1 }"
    );
    let tuple = StrategyError::InvalidStrategyId("bad id".to_string());
    assert_eq!(tuple.to_string(), "InvalidStrategyId(\"bad id\")");
    let type_error = StrategyError::InvalidParameterType {
        name: "p".to_string(),
        expected: "Int",
    };
    assert_eq!(
        type_error.to_string(),
        "InvalidParameterType { name: \"p\", expected: \"Int\" }"
    );
    let leakage = StrategyError::FutureObservationLeakage {
        event_ms: 5,
        observed_at_ms: 3,
    };
    assert_eq!(
        leakage.to_string(),
        "FutureObservationLeakage { event_ms: 5, observed_at_ms: 3 }"
    );

    // Display delegates exactly to Debug for every variant shape (lab/src/strategy.rs:154-158).
    let samples = vec![
        schema,
        StrategyError::InvalidStrategyId("x".to_string()),
        StrategyError::EmptyDisplayName,
        StrategyError::DuplicateStrategyIdentity {
            id: "i".to_string(),
            version: SemVer::new(1, 0, 0),
        },
        StrategyError::ConflictingStrategyIdentity {
            id: "i".to_string(),
            existing_display_name: "a".to_string(),
            new_display_name: "b".to_string(),
        },
        StrategyError::SimulationOnlyRequired,
        StrategyError::InvalidDescriptor("d".to_string()),
        StrategyError::MissingRequiredParameter("p".to_string()),
        StrategyError::UnknownParameter("p".to_string()),
        StrategyError::InvalidParameterType {
            name: "p".to_string(),
            expected: "Enum",
        },
        StrategyError::NonFiniteParameter("p".to_string()),
        StrategyError::ParameterOutOfRange {
            name: "p".to_string(),
        },
        StrategyError::InvalidEnumValue {
            name: "p".to_string(),
            value: "v".to_string(),
        },
        StrategyError::CrossParameterViolation("c".to_string()),
        StrategyError::LookbackExceedsMaximum {
            name: "p".to_string(),
            value: 2,
            max_allowed: 1,
        },
        StrategyError::FutureObservationLeakage {
            event_ms: 1,
            observed_at_ms: 0,
        },
        StrategyError::InvalidObservation("o".to_string()),
        StrategyError::InvalidDecision("d".to_string()),
        StrategyError::OutOfOrderVersion {
            id: "i".to_string(),
            existing_version: SemVer::new(2, 0, 0),
            new_version: SemVer::new(1, 0, 0),
        },
    ];
    for error in samples {
        let expected = format!("{error:?}");
        assert_eq!(error.to_string(), expected);
        assert_eq!(error.clone(), error);
        let boxed: Box<dyn std::error::Error> = Box::new(error);
        let as_error: &dyn std::error::Error = boxed.as_ref();
        assert_eq!(as_error.to_string(), expected);
        assert!(as_error.source().is_none());
    }
}

// ---------------------------------------------------------------------------
// evaluate_strategy gates
// ---------------------------------------------------------------------------

#[test]
fn evaluate_strategy_validates_descriptor_and_params_before_observation_guards() {
    let certainty_obs = observe(
        "INFY",
        3_000,
        3_100,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        vec![quote(3_000, 10_000, 500, 200)],
        &[],
    )
    .expect("clean observation");
    let stale_obs = observe(
        "INFY",
        3_000,
        4_000,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        rising_history(3),
        &["bid_ask_depth"],
    )
    .expect("stale but structurally valid");

    let mut schema_bad = base_descriptor();
    schema_bad.schema_version = 2;
    let schema_strategy = TestStrategy::new(schema_bad, Behavior::AbstainCorrect);
    assert_eq!(
        evaluate_strategy(&schema_strategy, &certainty_obs, &BTreeMap::new()),
        Err(StrategyError::UnsupportedSchemaVersion {
            found: 2,
            expected: DESCRIPTOR_SCHEMA_VERSION
        })
    );

    let mut id_bad = base_descriptor();
    id_bad.id = "Bad".to_string();
    let id_strategy = TestStrategy::new(id_bad, Behavior::AbstainCorrect);
    assert_eq!(
        evaluate_strategy(&id_strategy, &certainty_obs, &BTreeMap::new()),
        Err(StrategyError::InvalidStrategyId("Bad".to_string()))
    );

    // Parameter validation precedes observation quality/staleness gates.
    let baseline = ThreeBidBaselineStrategy::new();
    assert_eq!(
        evaluate_strategy(&baseline, &stale_obs, &BTreeMap::new()),
        Err(StrategyError::MissingRequiredParameter(
            "tick_paise".to_string()
        ))
    );
    let unknown_params = params_of(&[("secret_mode", ParamValue::Int(1))]);
    assert_eq!(
        evaluate_strategy(&baseline, &stale_obs, &unknown_params),
        Err(StrategyError::UnknownParameter("secret_mode".to_string()))
    );
    let mut cross_bad = three_bid_params();
    cross_bad.insert("fast_window".to_string(), ParamValue::Int(10));
    cross_bad.insert("slow_window".to_string(), ParamValue::Int(10));
    assert_eq!(
        evaluate_strategy(&baseline, &stale_obs, &cross_bad),
        Err(StrategyError::CrossParameterViolation(
            "expected fast_window < slow_window".to_string()
        ))
    );

    // With valid params the stale observation becomes a deterministic abstention, not an error.
    let stale_decision =
        evaluate_strategy(&baseline, &stale_obs, &three_bid_params()).expect("stale abstention");
    assert_eq!(
        stale_decision.abstain_reason(),
        Some(AbstainReason::StaleObservation)
    );
    assert_eq!(stale_decision.classification(), SIMULATION_ONLY_TAG);
    assert_eq!(stale_decision.strategy_id(), "tide.baseline.three-bid");

    let mut not_sim = base_descriptor();
    not_sim.simulation_only = false;
    let not_sim_strategy = TestStrategy::new(not_sim, Behavior::AbstainCorrect);
    assert_eq!(
        evaluate_strategy(&not_sim_strategy, &certainty_obs, &BTreeMap::new()),
        Err(StrategyError::SimulationOnlyRequired)
    );
}

#[test]
fn evaluate_strategy_gate_order_and_abstain_reasons() {
    let certainty = CertaintyAbstainStrategy::new();
    let no_params: BTreeMap<String, ParamValue> = BTreeMap::new();

    // Quality is checked before session, fidelity, staleness, warm-up, and features.
    let obs = observe(
        "INFY",
        0,
        10_000,
        DataFidelity::Ohlcv,
        SessionState::Halted,
        DataQuality::Stale,
        Vec::new(),
        &[],
    )
    .expect("valid");
    let decision = evaluate_strategy(&certainty, &obs, &no_params).expect("evaluated");
    assert_eq!(decision.classification(), SIMULATION_ONLY_TAG);
    assert_eq!(decision.strategy_id(), certainty.descriptor().id.as_str());
    assert_eq!(decision.strategy_version(), certainty.descriptor().version);
    assert!(decision.is_abstain());
    assert_eq!(
        decision.abstain_reason(),
        Some(AbstainReason::StaleObservation)
    );

    for quality in [
        DataQuality::GapDetected,
        DataQuality::DuplicateDetected,
        DataQuality::Malformed,
    ] {
        let obs = observe(
            "INFY",
            0,
            10_000,
            DataFidelity::Ohlcv,
            SessionState::Halted,
            quality,
            Vec::new(),
            &[],
        )
        .expect("valid");
        assert_eq!(
            evaluate_strategy(&certainty, &obs, &no_params)
                .expect("evaluated")
                .abstain_reason(),
            Some(AbstainReason::UnavailableObservation)
        );
    }

    // Session precedes fidelity, staleness, and warm-up.
    for session in [
        SessionState::PreOpen,
        SessionState::Closing,
        SessionState::Halted,
        SessionState::Closed,
    ] {
        let obs = observe(
            "INFY",
            0,
            10_000,
            DataFidelity::Ohlcv,
            session,
            DataQuality::Clean,
            Vec::new(),
            &[],
        )
        .expect("valid");
        assert_eq!(
            evaluate_strategy(&certainty, &obs, &no_params)
                .expect("evaluated")
                .abstain_reason(),
            Some(AbstainReason::SessionClosed)
        );
    }

    // Fidelity precedes staleness and warm-up.
    let obs = observe(
        "INFY",
        0,
        10_000,
        DataFidelity::Ohlcv,
        SessionState::Continuous,
        DataQuality::Clean,
        Vec::new(),
        &[],
    )
    .expect("valid");
    assert_eq!(
        evaluate_strategy(&certainty, &obs, &no_params)
            .expect("evaluated")
            .abstain_reason(),
        Some(AbstainReason::UnsupportedFidelity)
    );

    // Staleness precedes warm-up; 501ms abstains, 500ms passes to the warm-up gate.
    let obs = observe(
        "INFY",
        0,
        501,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        Vec::new(),
        &[],
    )
    .expect("valid");
    assert_eq!(
        evaluate_strategy(&certainty, &obs, &no_params)
            .expect("evaluated")
            .abstain_reason(),
        Some(AbstainReason::StaleObservation)
    );
    let obs = observe(
        "INFY",
        0,
        500,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        Vec::new(),
        &[],
    )
    .expect("valid");
    assert_eq!(
        evaluate_strategy(&certainty, &obs, &no_params)
            .expect("evaluated")
            .abstain_reason(),
        Some(AbstainReason::InsufficientWarmup)
    );

    // Warm-up is inclusive (history length == warmup_bars); one quote is required here.
    let quote_at_400 = quote_full(400, 300, 10_000, 10_010, 100, 100);
    for fidelity in [DataFidelity::L1, DataFidelity::L2] {
        let obs = observe(
            "INFY",
            0,
            500,
            fidelity,
            SessionState::Continuous,
            DataQuality::Clean,
            vec![quote_at_400],
            &[],
        )
        .expect("valid");
        assert_eq!(
            evaluate_strategy(&certainty, &obs, &no_params)
                .expect("evaluated")
                .abstain_reason(),
            Some(AbstainReason::PolicyCertaintyAbstention)
        );
    }

    // Staleness only compares source_event_ms/observed_at_ms, not history quote ages.
    let old_history = vec![quote_full(400, 300, 10_000, 10_010, 100, 100)];
    let obs = observe(
        "INFY",
        3_000,
        3_100,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        old_history,
        &[],
    )
    .expect("valid");
    assert_eq!(
        evaluate_strategy(&certainty, &obs, &no_params)
            .expect("evaluated")
            .abstain_reason(),
        Some(AbstainReason::PolicyCertaintyAbstention)
    );

    // Three-bid baseline gates: warmup_bars = 3, feature bid_ask_depth, L1/L2 only.
    let baseline = ThreeBidBaselineStrategy::new();
    let params = three_bid_params();

    let short_without_feature = observe(
        "INFY",
        2_000,
        2_100,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        rising_history(2),
        &[],
    )
    .expect("valid");
    assert_eq!(
        evaluate_strategy(&baseline, &short_without_feature, &params)
            .expect("evaluated")
            .abstain_reason(),
        Some(AbstainReason::InsufficientWarmup)
    );

    let full_without_feature = observe(
        "INFY",
        3_000,
        3_100,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        rising_history(3),
        &[],
    )
    .expect("valid");
    assert_eq!(
        evaluate_strategy(&baseline, &full_without_feature, &params)
            .expect("evaluated")
            .abstain_reason(),
        Some(AbstainReason::MissingRequiredFeature)
    );

    let unsupported_fidelity_short = observe(
        "INFY",
        2_000,
        2_100,
        DataFidelity::L3,
        SessionState::Continuous,
        DataQuality::Clean,
        rising_history(2),
        &[],
    )
    .expect("valid");
    assert_eq!(
        evaluate_strategy(&baseline, &unsupported_fidelity_short, &params)
            .expect("evaluated")
            .abstain_reason(),
        Some(AbstainReason::UnsupportedFidelity)
    );

    let closed_short = observe(
        "INFY",
        2_000,
        2_100,
        DataFidelity::L1,
        SessionState::Closed,
        DataQuality::Clean,
        rising_history(2),
        &[],
    )
    .expect("valid");
    assert_eq!(
        evaluate_strategy(&baseline, &closed_short, &params)
            .expect("evaluated")
            .abstain_reason(),
        Some(AbstainReason::SessionClosed)
    );

    let malformed_short = observe(
        "INFY",
        2_000,
        2_100,
        DataFidelity::L1,
        SessionState::Halted,
        DataQuality::Malformed,
        rising_history(2),
        &[],
    )
    .expect("valid");
    assert_eq!(
        evaluate_strategy(&baseline, &malformed_short, &params)
            .expect("evaluated")
            .abstain_reason(),
        Some(AbstainReason::UnavailableObservation)
    );

    let stale_quality_full = observe(
        "INFY",
        3_000,
        3_100,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Stale,
        rising_history(3),
        &["bid_ask_depth"],
    )
    .expect("valid");
    assert_eq!(
        evaluate_strategy(&baseline, &stale_quality_full, &params)
            .expect("evaluated")
            .abstain_reason(),
        Some(AbstainReason::StaleObservation)
    );
}

#[test]
fn evaluate_strategy_sealed_decision_validation_matrix() {
    let descriptor = base_descriptor();
    let obs = observe(
        "INFY",
        3_000,
        3_100,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        vec![quote(3_000, 10_000, 500, 200)],
        &[],
    )
    .expect("valid observation");
    let raw: BTreeMap<String, ParamValue> = BTreeMap::new();

    let run = |behavior: Behavior| -> Result<StrategyDecision, StrategyError> {
        let strategy = TestStrategy::new(descriptor.clone(), behavior);
        evaluate_strategy(&strategy, &obs, &raw)
    };

    let ok_abstain = run(Behavior::AbstainCorrect).expect("valid abstention");
    assert_eq!(
        ok_abstain.abstain_reason(),
        Some(AbstainReason::PolicyCertaintyAbstention)
    );
    assert_eq!(ok_abstain.classification(), SIMULATION_ONLY_TAG);

    // A custom strategy may surface InvalidConfiguration as a decision payload; the
    // canonical gate does not restrict abstain reasons.
    let invalid_config_payload =
        run(Behavior::AbstainInvalidConfigurationReason).expect("reason payload accepted");
    assert_eq!(
        invalid_config_payload.abstain_reason(),
        Some(AbstainReason::InvalidConfiguration)
    );

    // Classification must match the SIMULATION_ONLY tag exactly (case-sensitive).
    assert_eq!(
        run(Behavior::AbstainWrongClassification),
        Err(StrategyError::SimulationOnlyRequired)
    );
    // Classification guard precedes identity validation.
    assert_eq!(
        run(Behavior::AbstainWrongClassificationAndIdentity),
        Err(StrategyError::SimulationOnlyRequired)
    );

    // Identity is validated for abstentions as well as intents.
    assert_eq!(
        run(Behavior::AbstainWrongId),
        Err(StrategyError::InvalidDecision(
            "decision identity mismatch: expected tide.certainty.abstain@1.0.0, got tide.other@1.0.0"
                .to_string()
        ))
    );
    assert_eq!(
        run(Behavior::AbstainWrongVersion),
        Err(StrategyError::InvalidDecision(
            "decision identity mismatch: expected tide.certainty.abstain@1.0.0, got tide.certainty.abstain@9.9.9"
                .to_string()
        ))
    );

    match run(Behavior::IntentCorrect).expect("valid intent") {
        StrategyDecision::Intent(intent) => {
            assert_eq!(intent.classification(), SIMULATION_ONLY_TAG);
            assert_eq!(intent.instrument(), "INFY");
            assert_eq!(intent.as_of_ms(), 3_100);
            assert_eq!(intent.note(), "note");
            assert_eq!(intent.direction(), SignalDirection::Long);
        }
        other => panic!("expected intent, got {other:?}"),
    }
    match run(Behavior::IntentEmptyNote).expect("empty note accepted") {
        StrategyDecision::Intent(intent) => {
            assert_eq!(intent.note(), "");
            assert_eq!(intent.direction(), SignalDirection::Long);
        }
        other => panic!("expected intent, got {other:?}"),
    }
    match run(Behavior::IntentFlat).expect("flat intent accepted") {
        StrategyDecision::Intent(intent) => assert_eq!(intent.direction(), SignalDirection::Flat),
        other => panic!("expected flat intent, got {other:?}"),
    }

    assert_eq!(
        run(Behavior::IntentWrongId),
        Err(StrategyError::InvalidDecision(
            "decision identity mismatch: expected tide.certainty.abstain@1.0.0, got tide.other@1.0.0"
                .to_string()
        ))
    );
    assert_eq!(
        run(Behavior::IntentWrongVersion),
        Err(StrategyError::InvalidDecision(
            "decision identity mismatch: expected tide.certainty.abstain@1.0.0, got tide.certainty.abstain@9.9.9"
                .to_string()
        ))
    );
    assert_eq!(
        run(Behavior::IntentWrongInstrument),
        Err(StrategyError::InvalidDecision(
            "intent instrument or timestamp does not match observation".to_string()
        ))
    );
    assert_eq!(
        run(Behavior::IntentWrongAsOf),
        Err(StrategyError::InvalidDecision(
            "intent instrument or timestamp does not match observation".to_string()
        ))
    );
    // Identity mismatch precedes intent instrument/timestamp mismatch.
    assert_eq!(
        run(Behavior::IntentWrongIdentityAndInstrument),
        Err(StrategyError::InvalidDecision(
            "decision identity mismatch: expected tide.certainty.abstain@1.0.0, got tide.other@1.0.0"
                .to_string()
        ))
    );

    // Decision version is compared dynamically against the descriptor, not hardcoded.
    let custom_descriptor = descriptor_with(
        "tide.certainty.abstain",
        SemVer::new(2, 1, 3),
        "Certainty Abstain Baseline",
    );
    let custom_strategy = TestStrategy::new(custom_descriptor, Behavior::IntentCorrect);
    match evaluate_strategy(&custom_strategy, &obs, &raw).expect("valid versioned intent") {
        StrategyDecision::Intent(intent) => {
            assert_eq!(intent.strategy_version(), SemVer::new(2, 1, 3));
            assert_eq!(intent.instrument(), "INFY");
        }
        other => panic!("expected intent, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Built-in strategies
// ---------------------------------------------------------------------------

#[test]
fn certainty_abstain_descriptor_and_default_equivalence() {
    let strategy = CertaintyAbstainStrategy::new();
    let desc = strategy.descriptor();
    assert_eq!(desc.validate(), Ok(()));
    assert_eq!(desc.schema_version, DESCRIPTOR_SCHEMA_VERSION);
    assert_eq!(desc.id, "tide.certainty.abstain");
    assert_eq!(desc.version, SemVer::new(1, 0, 0));
    assert_eq!(desc.display_name, "Certainty Abstain Baseline");
    assert!(desc.simulation_only);
    assert!(!desc.uses_randomness);
    assert_eq!(desc.warmup_bars, 1);
    assert_eq!(desc.max_lookback, 10);
    assert_eq!(desc.max_staleness_ms, 500);
    assert_eq!(
        desc.supported_fidelities,
        vec![DataFidelity::L1, DataFidelity::L2]
    );
    assert!(desc.required_features.is_empty());
    assert!(desc.parameters.is_empty());
    assert!(desc.cross_param_rules.is_empty());
    assert_eq!(CertaintyAbstainStrategy::default().descriptor(), desc);
    assert_eq!(
        ThreeBidBaselineStrategy::default().descriptor(),
        ThreeBidBaselineStrategy::new().descriptor()
    );

    // No parameters accepted at all.
    let stray = params_of(&[("unexpected", ParamValue::Int(1))]);
    assert_eq!(
        desc.validate_params(&stray),
        Err(StrategyError::UnknownParameter("unexpected".to_string()))
    );
}

#[test]
fn three_bid_descriptor_contract_and_parameter_contract() {
    let strategy = ThreeBidBaselineStrategy::new();
    let desc = strategy.descriptor();
    assert_eq!(desc.validate(), Ok(()));
    assert_eq!(desc.schema_version, DESCRIPTOR_SCHEMA_VERSION);
    assert_eq!(desc.id, "tide.baseline.three-bid");
    assert_eq!(desc.version, SemVer::new(1, 0, 0));
    assert_eq!(desc.display_name, "Three-Bid L1 Baseline");
    assert!(desc.simulation_only);
    assert!(!desc.uses_randomness);
    assert_eq!(desc.warmup_bars, 3);
    assert_eq!(desc.max_lookback, 60);
    assert_eq!(desc.max_staleness_ms, 500);
    assert_eq!(desc.required_features, vec!["bid_ask_depth".to_string()]);
    assert_eq!(
        desc.supported_fidelities,
        vec![DataFidelity::L1, DataFidelity::L2]
    );
    assert_eq!(desc.parameters.len(), 6);
    let names: Vec<&str> = desc.parameters.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "tick_paise",
            "min_rising_steps",
            "fast_window",
            "slow_window",
            "policy_mode",
            "confidence_weight"
        ]
    );
    let required: Vec<bool> = desc.parameters.iter().map(|p| p.required).collect();
    assert_eq!(required, vec![true, true, true, true, true, false]);
    assert_eq!(
        desc.parameters[0].kind,
        ParamKind::IntRange {
            min: 1,
            max: 10_000
        }
    );
    assert_eq!(
        desc.parameters[1].kind,
        ParamKind::IntRange { min: 2, max: 10 }
    );
    assert_eq!(
        desc.parameters[2].kind,
        ParamKind::IntRange { min: 1, max: 20 }
    );
    assert_eq!(
        desc.parameters[3].kind,
        ParamKind::IntRange { min: 2, max: 60 }
    );
    assert_eq!(
        desc.parameters[4].kind,
        ParamKind::Enum {
            allowed: vec!["paper".to_string(), "certainty".to_string()]
        }
    );
    assert_eq!(
        desc.parameters[5].kind,
        ParamKind::FloatRange { min: 0.0, max: 1.0 }
    );
    assert_eq!(
        desc.cross_param_rules,
        vec![
            CrossParamRule::StrictlyLess {
                lhs: "fast_window".to_string(),
                rhs: "slow_window".to_string()
            },
            CrossParamRule::MaxLookback {
                param: "slow_window".to_string(),
                max_allowed: 60
            }
        ]
    );

    // slow_window=61 is rejected by the spec range, so the builtin MaxLookback rule
    // (max_allowed = 60) cannot be the error source through public inputs
    // (lab/src/strategy.rs:576-594).
    let over = tb_with(&three_bid_params(), "slow_window", ParamValue::Int(61));
    assert_eq!(
        desc.validate_params(&over),
        Err(StrategyError::ParameterOutOfRange {
            name: "slow_window".to_string()
        })
    );
    let equal = {
        let mut map = three_bid_params();
        map.insert("fast_window".to_string(), ParamValue::Int(10));
        map.insert("slow_window".to_string(), ParamValue::Int(10));
        map
    };
    assert_eq!(
        desc.validate_params(&equal),
        Err(StrategyError::CrossParameterViolation(
            "expected fast_window < slow_window".to_string()
        ))
    );
    let max_slow = {
        let mut map = three_bid_params();
        map.insert("slow_window".to_string(), ParamValue::Int(60));
        map
    };
    let validated = desc.validate_params(&max_slow).expect("slow at max");
    assert_eq!(validated.get_int("slow_window"), Some(60));
}

#[test]
fn three_bid_pressure_boundary_and_direction_notes() {
    let strategy = ThreeBidBaselineStrategy::new();
    let params = three_bid_params();
    let feature_names = ["bid_ask_depth"];

    let eval_direction = |history: Vec<Quote>, observed: i64, source: i64| -> StrategyDecision {
        let obs = observe(
            "INFY",
            source,
            observed,
            DataFidelity::L1,
            SessionState::Continuous,
            DataQuality::Clean,
            history,
            &feature_names,
        )
        .expect("valid observation");
        evaluate_strategy(&strategy, &obs, &params).expect("evaluated")
    };

    // Exact bid-pressure threshold: 10*(bq-aq) >= 3*(bq+aq) holds iff 7*bq >= 13*aq.
    match eval_direction(rising3_last_qty(13, 7), 3_100, 3_000) {
        StrategyDecision::Intent(intent) => {
            assert_eq!(intent.classification(), SIMULATION_ONLY_TAG);
            assert_eq!(intent.strategy_id(), "tide.baseline.three-bid");
            assert_eq!(intent.strategy_version(), SemVer::new(1, 0, 0));
            assert_eq!(intent.instrument(), "INFY");
            assert_eq!(intent.direction(), SignalDirection::Long);
            assert_eq!(intent.as_of_ms(), 3_100);
            assert_eq!(intent.note(), "rising_quotes_with_bid_pressure");
        }
        other => panic!("expected long intent, got {other:?}"),
    }
    for (bq, aq) in [(26, 14), (1300, 700), (500, 200), (1_000_000_000, 1)] {
        match eval_direction(rising3_last_qty(bq, aq), 3_100, 3_000) {
            StrategyDecision::Intent(intent) => {
                assert_eq!(intent.direction(), SignalDirection::Long, "bq={bq} aq={aq}");
            }
            other => panic!("expected long intent for bq={bq} aq={aq}, got {other:?}"),
        }
    }
    for (bq, aq) in [(12, 7), (25, 14), (1299, 700), (200, 500), (1, 1)] {
        match eval_direction(rising3_last_qty(bq, aq), 3_100, 3_000) {
            StrategyDecision::Intent(intent) => {
                assert_eq!(intent.direction(), SignalDirection::Flat, "bq={bq} aq={aq}");
                assert_eq!(intent.note(), "conditions_not_met_stay_flat");
                assert_eq!(intent.as_of_ms(), 3_100);
                assert_eq!(intent.instrument(), "INFY");
                assert_eq!(intent.classification(), SIMULATION_ONLY_TAG);
            }
            other => panic!("expected flat intent for bq={bq} aq={aq}, got {other:?}"),
        }
    }

    // Non-rising quote shapes always emit Intent(Flat) with the same deterministic note.
    let flat = vec![
        quote(1_000, 10_000, 500, 200),
        quote(2_000, 10_000, 500, 200),
        quote(3_000, 10_000, 500, 200),
    ];
    let falling = vec![
        quote(1_000, 10_020, 500, 200),
        quote(2_000, 10_010, 500, 200),
        quote(3_000, 10_000, 500, 200),
    ];
    let ask_flat = vec![
        quote_ba(1_000, 10_000, 10_030, 500, 200),
        quote_ba(2_000, 10_010, 10_030, 500, 200),
        quote_ba(3_000, 10_020, 10_030, 500, 200),
    ];
    let bid_flat = vec![
        quote_ba(1_000, 10_000, 10_010, 500, 200),
        quote_ba(2_000, 10_000, 10_020, 500, 200),
        quote_ba(3_000, 10_000, 10_030, 500, 200),
    ];
    for history in [flat, falling, ask_flat, bid_flat] {
        match eval_direction(history, 3_100, 3_000) {
            StrategyDecision::Intent(intent) => {
                assert_eq!(intent.direction(), SignalDirection::Flat);
                assert_eq!(intent.note(), "conditions_not_met_stay_flat");
            }
            other => panic!("expected flat intent, got {other:?}"),
        }
    }
}

#[test]
fn three_bid_tail_window_and_long_history_semantics() {
    let strategy = ThreeBidBaselineStrategy::new();
    let params = three_bid_params();
    let feature_names = ["bid_ask_depth"];

    // Only the last `min_rising_steps + 1` quotes determine `rising`.
    let tail_rising = vec![
        quote(1_000, 10_050, 500, 200),
        quote(2_000, 10_000, 500, 200),
        quote(3_000, 10_010, 500, 200),
        quote(4_000, 10_020, 500, 200),
    ];
    let obs = observe(
        "INFY",
        4_000,
        4_100,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        tail_rising,
        &feature_names,
    )
    .expect("valid");
    match evaluate_strategy(&strategy, &obs, &params).expect("evaluated") {
        StrategyDecision::Intent(intent) => {
            assert_eq!(intent.direction(), SignalDirection::Long);
            assert_eq!(intent.as_of_ms(), 4_100);
        }
        other => panic!("expected long intent, got {other:?}"),
    }

    // Histories longer than max_lookback are truncated to the last 60 bars; the
    // strategy then checks only the last `min_rising_steps + 1` of that window.
    let mut long_history = Vec::new();
    for index in 0..89usize {
        long_history.push(quote(1_000 * (index as i64 + 1), 10_000, 500, 200));
    }
    for offset in 0..11usize {
        let index = 89 + offset;
        long_history.push(quote(
            1_000 * (index as i64 + 1),
            10_010 + 10 * offset as i64,
            500,
            200,
        ));
    }
    assert_eq!(long_history.len(), 100);
    let mut long_params = three_bid_params();
    long_params.insert("min_rising_steps".to_string(), ParamValue::Int(10));
    let obs = observe(
        "INFY",
        100_000,
        100_100,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        long_history,
        &feature_names,
    )
    .expect("valid long history");
    match evaluate_strategy(&strategy, &obs, &long_params).expect("evaluated") {
        StrategyDecision::Intent(intent) => {
            assert_eq!(intent.direction(), SignalDirection::Long);
            assert_eq!(intent.as_of_ms(), 100_100);
            assert_eq!(intent.instrument(), "INFY");
        }
        other => panic!("expected long intent, got {other:?}"),
    }
}

#[test]
fn three_bid_strategy_warmup_and_policy_mode_semantics() {
    let strategy = ThreeBidBaselineStrategy::new();
    let feature_names = ["bid_ask_depth"];

    // Descriptor gate passes at 3 bars, but min_rising_steps=10 needs 11 bars
    // (strategy-level check at lab/src/strategy.rs:1168-1176).
    let mut ten_step_params = three_bid_params();
    ten_step_params.insert("min_rising_steps".to_string(), ParamValue::Int(10));
    let obs = observe(
        "INFY",
        10_000,
        10_100,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        rising_history(10),
        &feature_names,
    )
    .expect("valid");
    let decision = evaluate_strategy(&strategy, &obs, &ten_step_params).expect("evaluated");
    assert_eq!(decision.classification(), SIMULATION_ONLY_TAG);
    assert_eq!(
        decision.abstain_reason(),
        Some(AbstainReason::InsufficientWarmup)
    );
    assert_eq!(decision.strategy_id(), "tide.baseline.three-bid");

    // Same min_rising_steps with 11 rising quotes produces an Intent.
    let obs = observe(
        "INFY",
        11_000,
        11_100,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        rising_history(11),
        &feature_names,
    )
    .expect("valid");
    match evaluate_strategy(&strategy, &obs, &ten_step_params).expect("evaluated") {
        StrategyDecision::Intent(intent) => assert_eq!(intent.direction(), SignalDirection::Long),
        other => panic!("expected long intent, got {other:?}"),
    }

    // min_rising_steps=3 needs 4 bars, so 3 bars is strategy-level InsufficientWarmup.
    let mut three_step_params = three_bid_params();
    three_step_params.insert("min_rising_steps".to_string(), ParamValue::Int(3));
    let obs = observe(
        "INFY",
        3_000,
        3_100,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        rising_history(3),
        &feature_names,
    )
    .expect("valid");
    assert_eq!(
        evaluate_strategy(&strategy, &obs, &three_step_params)
            .expect("evaluated")
            .abstain_reason(),
        Some(AbstainReason::InsufficientWarmup)
    );

    // Under certainty mode all gates still run before PolicyCertaintyAbstention.
    let mut certainty_params = three_bid_params();
    certainty_params.insert(
        "policy_mode".to_string(),
        ParamValue::Enum("certainty".to_string()),
    );
    let obs = observe(
        "INFY",
        3_000,
        3_100,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        rising_history(3),
        &feature_names,
    )
    .expect("valid");
    let decision = evaluate_strategy(&strategy, &obs, &certainty_params).expect("evaluated");
    assert_eq!(
        decision.abstain_reason(),
        Some(AbstainReason::PolicyCertaintyAbstention)
    );
    assert_eq!(decision.classification(), SIMULATION_ONLY_TAG);
    assert!(decision.is_abstain());

    // Even a non-rising history abstains under certainty once gates pass.
    let falling = vec![
        quote(1_000, 10_020, 500, 200),
        quote(2_000, 10_010, 500, 200),
        quote(3_000, 10_000, 500, 200),
    ];
    let obs = observe(
        "INFY",
        3_000,
        3_100,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        falling,
        &feature_names,
    )
    .expect("valid");
    assert_eq!(
        evaluate_strategy(&strategy, &obs, &certainty_params)
            .expect("evaluated")
            .abstain_reason(),
        Some(AbstainReason::PolicyCertaintyAbstention)
    );

    // Certainty mode does not bypass earlier gates: stale observation still wins.
    let obs = observe(
        "INFY",
        3_000,
        3_800,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        rising_history(3),
        &feature_names,
    )
    .expect("valid");
    assert_eq!(
        evaluate_strategy(&strategy, &obs, &certainty_params)
            .expect("evaluated")
            .abstain_reason(),
        Some(AbstainReason::StaleObservation)
    );

    // Short history under certainty mode also fails warm-up first.
    let obs = observe(
        "INFY",
        2_000,
        2_100,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        rising_history(2),
        &feature_names,
    )
    .expect("valid");
    assert_eq!(
        evaluate_strategy(&strategy, &obs, &certainty_params)
            .expect("evaluated")
            .abstain_reason(),
        Some(AbstainReason::InsufficientWarmup)
    );
}

#[test]
fn three_bid_staleness_boundary_and_source_only_freshness() {
    let strategy = ThreeBidBaselineStrategy::new();
    let params = three_bid_params();
    let feature_names = ["bid_ask_depth"];
    let history = rising_history(3); // last quote now_ms = 3_000

    let at_zero = observe(
        "INFY",
        3_000,
        3_000,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        history.clone(),
        &feature_names,
    )
    .expect("valid");
    let decision = evaluate_strategy(&strategy, &at_zero, &params).expect("evaluated");
    assert_eq!(decision.classification(), SIMULATION_ONLY_TAG);
    assert!(!decision.is_abstain());
    assert_eq!(decision.abstain_reason(), None);

    let at_500 = observe(
        "INFY",
        3_000,
        3_500,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        history.clone(),
        &feature_names,
    )
    .expect("valid");
    let decision = evaluate_strategy(&strategy, &at_500, &params).expect("evaluated");
    assert!(!decision.is_abstain());
    assert_eq!(decision.abstain_reason(), None);

    let at_501 = observe(
        "INFY",
        3_000,
        3_501,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        history,
        &feature_names,
    )
    .expect("valid");
    assert_eq!(
        evaluate_strategy(&strategy, &at_501, &params)
            .expect("evaluated")
            .abstain_reason(),
        Some(AbstainReason::StaleObservation)
    );

    // Fresh source_event with old history quotes still passes the staleness gate:
    // staleness only compares source_event_ms and observed_at_ms.
    let old_history = vec![
        quote_full(1_000, 900, 10_000, 10_010, 500, 200),
        quote_full(2_000, 1_900, 10_010, 10_020, 500, 200),
        quote_full(3_000, 2_900, 10_020, 10_030, 500, 200),
    ];
    let obs = observe(
        "INFY",
        10_000,
        10_100,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        old_history,
        &feature_names,
    )
    .expect("valid");
    match evaluate_strategy(&strategy, &obs, &params).expect("evaluated") {
        StrategyDecision::Intent(intent) => {
            assert_eq!(intent.direction(), SignalDirection::Long);
            assert_eq!(intent.as_of_ms(), 10_100);
            assert_eq!(intent.instrument(), "INFY");
        }
        other => panic!("expected long intent, got {other:?}"),
    }
}

#[test]
fn three_bid_unused_schema_params_do_not_affect_decision_and_determinism() {
    let strategy = ThreeBidBaselineStrategy::new();
    let feature_names = ["bid_ask_depth"];
    let obs = observe(
        "INFY",
        3_000,
        3_100,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        rising_history(3),
        &feature_names,
    )
    .expect("valid");

    // tick_paise, fast_window, slow_window, and confidence_weight are schema-contract
    // parameters only; they do not influence evaluate() for the builtin strategy
    // (lab/src/strategy.rs:1106-1204 reads only policy_mode and min_rising_steps).
    let min_params = params_of(&[
        ("tick_paise", ParamValue::Int(1)),
        ("min_rising_steps", ParamValue::Int(2)),
        ("fast_window", ParamValue::Int(1)),
        ("slow_window", ParamValue::Int(2)),
        ("policy_mode", ParamValue::Enum("paper".to_string())),
        ("confidence_weight", ParamValue::Float(0.0)),
    ]);
    let max_params = params_of(&[
        ("tick_paise", ParamValue::Int(10_000)),
        ("min_rising_steps", ParamValue::Int(2)),
        ("fast_window", ParamValue::Int(19)),
        ("slow_window", ParamValue::Int(20)),
        ("policy_mode", ParamValue::Enum("paper".to_string())),
        ("confidence_weight", ParamValue::Float(1.0)),
    ]);
    let without_optional = params_of(&[
        ("tick_paise", ParamValue::Int(5)),
        ("min_rising_steps", ParamValue::Int(2)),
        ("fast_window", ParamValue::Int(3)),
        ("slow_window", ParamValue::Int(10)),
        ("policy_mode", ParamValue::Enum("paper".to_string())),
    ]);

    let d_min = evaluate_strategy(&strategy, &obs, &min_params).expect("evaluated");
    let d_max = evaluate_strategy(&strategy, &obs, &max_params).expect("evaluated");
    let d_without = evaluate_strategy(&strategy, &obs, &without_optional).expect("evaluated");
    assert_eq!(d_min, d_max);
    assert_eq!(d_min, d_without);
    assert_eq!(
        d_min,
        evaluate_strategy(&strategy, &obs, &min_params).expect("repeat")
    );

    match d_min {
        StrategyDecision::Intent(intent) => {
            assert_eq!(intent.direction(), SignalDirection::Long);
            assert_eq!(intent.note(), "rising_quotes_with_bid_pressure");
            assert_eq!(intent.as_of_ms(), 3_100);
            assert_eq!(intent.instrument(), "INFY");
            assert_eq!(intent.strategy_id(), "tide.baseline.three-bid");
            assert_eq!(intent.strategy_version(), SemVer::new(1, 0, 0));
            assert_eq!(intent.classification(), SIMULATION_ONLY_TAG);
        }
        other => panic!("expected long intent, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// StrategyCatalog
// ---------------------------------------------------------------------------

#[test]
fn catalog_builtin_defaults_and_exact_lookup() {
    let empty = StrategyCatalog::new();
    assert!(empty.list_descriptors().is_empty());
    assert!(empty.get_latest("tide.certainty.abstain").is_none());
    assert!(empty
        .get("tide.certainty.abstain", SemVer::new(1, 0, 0))
        .is_none());
    let default_empty = StrategyCatalog::default();
    assert!(default_empty.list_descriptors().is_empty());

    let catalog = StrategyCatalog::with_builtin_defaults().expect("builtin defaults");
    let descriptors = catalog.list_descriptors();
    assert_eq!(descriptors.len(), 2);
    assert_eq!(descriptors[0].id, "tide.baseline.three-bid");
    assert_eq!(descriptors[0].version, SemVer::new(1, 0, 0));
    assert_eq!(descriptors[1].id, "tide.certainty.abstain");
    assert_eq!(descriptors[1].version, SemVer::new(1, 0, 0));
    for descriptor in &descriptors {
        assert_eq!(descriptor.validate(), Ok(()));
    }

    let baseline = catalog
        .get("tide.baseline.three-bid", SemVer::new(1, 0, 0))
        .expect("baseline exact");
    assert_eq!(baseline.descriptor().id, "tide.baseline.three-bid");
    assert_eq!(baseline.descriptor().version, SemVer::new(1, 0, 0));
    let certainty = catalog
        .get("tide.certainty.abstain", SemVer::new(1, 0, 0))
        .expect("certainty exact");
    assert_eq!(certainty.descriptor().id, "tide.certainty.abstain");

    // Exact version lookup only; unknown ids and versions return None.
    assert!(catalog
        .get("tide.baseline.three-bid", SemVer::new(1, 0, 1))
        .is_none());
    assert!(catalog
        .get("tide.baseline.three-bid", SemVer::new(2, 0, 0))
        .is_none());
    assert!(catalog
        .get("unknown.strategy", SemVer::new(1, 0, 0))
        .is_none());

    let latest_baseline = catalog
        .get_latest("tide.baseline.three-bid")
        .expect("baseline latest");
    assert_eq!(latest_baseline.descriptor().id, "tide.baseline.three-bid");
    assert_eq!(latest_baseline.descriptor().version, SemVer::new(1, 0, 0));
    let latest_certainty = catalog
        .get_latest("tide.certainty.abstain")
        .expect("certainty latest");
    assert_eq!(latest_certainty.descriptor().id, "tide.certainty.abstain");
    assert_eq!(latest_certainty.descriptor().version, SemVer::new(1, 0, 0));
    assert!(catalog.get_latest("unknown.strategy").is_none());
}

#[test]
fn catalog_identity_collisions_and_version_ordering() {
    let mut catalog = StrategyCatalog::new();
    let id = "tide.certainty.abstain";
    catalog
        .register(Box::new(CertaintyAbstainStrategy::new()))
        .expect("first registration");

    assert_eq!(
        catalog.register(TestStrategy::boxed(
            id,
            SemVer::new(1, 0, 0),
            "Certainty Abstain Baseline"
        )),
        Err(StrategyError::DuplicateStrategyIdentity {
            id: id.to_string(),
            version: SemVer::new(1, 0, 0)
        })
    );

    // Duplicate identity is reported before display-name conflict
    // (lab/src/strategy.rs:1233-1246).
    assert_eq!(
        catalog.register(TestStrategy::boxed(
            id,
            SemVer::new(1, 0, 0),
            "Different Display"
        )),
        Err(StrategyError::DuplicateStrategyIdentity {
            id: id.to_string(),
            version: SemVer::new(1, 0, 0)
        })
    );

    // Same id, new version, different display name conflicts.
    assert_eq!(
        catalog.register(TestStrategy::boxed(
            id,
            SemVer::new(1, 1, 0),
            "Different Display"
        )),
        Err(StrategyError::ConflictingStrategyIdentity {
            id: id.to_string(),
            existing_display_name: "Certainty Abstain Baseline".to_string(),
            new_display_name: "Different Display".to_string()
        })
    );
    assert_eq!(catalog.list_descriptors().len(), 1);
    assert!(catalog.get(id, SemVer::new(1, 1, 0)).is_none());

    let mut order = StrategyCatalog::new();
    order
        .register(TestStrategy::boxed(
            "tide.order",
            SemVer::new(2, 0, 0),
            "Order Display",
        ))
        .expect("v2 first");

    // Display-name conflict precedes out-of-order version validation.
    assert_eq!(
        order.register(TestStrategy::boxed(
            "tide.order",
            SemVer::new(1, 0, 0),
            "Other Display"
        )),
        Err(StrategyError::ConflictingStrategyIdentity {
            id: "tide.order".to_string(),
            existing_display_name: "Order Display".to_string(),
            new_display_name: "Other Display".to_string()
        })
    );

    // Out-of-order version is rejected when the display name matches.
    assert_eq!(
        order.register(TestStrategy::boxed(
            "tide.order",
            SemVer::new(1, 0, 0),
            "Order Display"
        )),
        Err(StrategyError::OutOfOrderVersion {
            id: "tide.order".to_string(),
            existing_version: SemVer::new(2, 0, 0),
            new_version: SemVer::new(1, 0, 0)
        })
    );

    // Higher versions are accepted; latest resolution uses SemVer numeric ordering.
    order
        .register(TestStrategy::boxed(
            "tide.order",
            SemVer::new(2, 1, 0),
            "Order Display",
        ))
        .expect("v2.1 accepted after v2.0");
    assert_eq!(
        order
            .get_latest("tide.order")
            .expect("latest")
            .descriptor()
            .version,
        SemVer::new(2, 1, 0)
    );
    assert_eq!(
        order.register(TestStrategy::boxed(
            "tide.order",
            SemVer::new(2, 0, 5),
            "Order Display"
        )),
        Err(StrategyError::OutOfOrderVersion {
            id: "tide.order".to_string(),
            existing_version: SemVer::new(2, 1, 0),
            new_version: SemVer::new(2, 0, 5)
        })
    );
    assert!(order.get("tide.order", SemVer::new(1, 0, 0)).is_none());
    assert_eq!(order.list_descriptors().len(), 2);

    // Display name uniqueness is scoped per strategy id.
    order
        .register(TestStrategy::boxed(
            "tide.other_id",
            SemVer::new(1, 0, 0),
            "Order Display",
        ))
        .expect("different id may reuse display name");
    assert_eq!(order.list_descriptors().len(), 3);

    // SemVer components compare numerically, not lexicographically.
    let mut numeric = StrategyCatalog::new();
    for version in [
        SemVer::new(1, 0, 0),
        SemVer::new(1, 2, 0),
        SemVer::new(1, 10, 0),
    ] {
        numeric
            .register(TestStrategy::boxed("tide.numeric", version, "Numeric"))
            .expect("ascending version");
    }
    assert_eq!(
        numeric
            .get_latest("tide.numeric")
            .expect("latest")
            .descriptor()
            .version,
        SemVer::new(1, 10, 0)
    );
    assert_eq!(
        numeric.register(TestStrategy::boxed(
            "tide.numeric",
            SemVer::new(1, 9, 9),
            "Numeric"
        )),
        Err(StrategyError::OutOfOrderVersion {
            id: "tide.numeric".to_string(),
            existing_version: SemVer::new(1, 10, 0),
            new_version: SemVer::new(1, 9, 9)
        })
    );
    assert!(numeric.get("tide.numeric", SemVer::new(1, 9, 9)).is_none());
}

#[test]
fn catalog_list_descriptors_is_sorted_and_deterministic() {
    let mut catalog = StrategyCatalog::new();
    catalog
        .register(TestStrategy::boxed(
            "tide.beta",
            SemVer::new(1, 0, 0),
            "Beta",
        ))
        .expect("beta");
    catalog
        .register(TestStrategy::boxed(
            "tide.alpha",
            SemVer::new(1, 0, 0),
            "Alpha",
        ))
        .expect("alpha v1.0.0");
    catalog
        .register(TestStrategy::boxed(
            "tide.alpha",
            SemVer::new(1, 2, 0),
            "Alpha",
        ))
        .expect("alpha v1.2.0");
    catalog
        .register(TestStrategy::boxed(
            "tide.alpha",
            SemVer::new(1, 10, 0),
            "Alpha",
        ))
        .expect("alpha v1.10.0");

    let first: Vec<(String, SemVer)> = catalog
        .list_descriptors()
        .into_iter()
        .map(|descriptor| (descriptor.id.clone(), descriptor.version))
        .collect();
    let second: Vec<(String, SemVer)> = catalog
        .list_descriptors()
        .into_iter()
        .map(|descriptor| (descriptor.id.clone(), descriptor.version))
        .collect();
    assert_eq!(first, second);
    assert_eq!(
        first,
        vec![
            ("tide.alpha".to_string(), SemVer::new(1, 0, 0)),
            ("tide.alpha".to_string(), SemVer::new(1, 2, 0)),
            ("tide.alpha".to_string(), SemVer::new(1, 10, 0)),
            ("tide.beta".to_string(), SemVer::new(1, 0, 0)),
        ]
    );

    assert_eq!(
        catalog
            .get_latest("tide.alpha")
            .expect("alpha latest")
            .descriptor()
            .version,
        SemVer::new(1, 10, 0)
    );
    assert_eq!(
        catalog
            .get("tide.alpha", SemVer::new(1, 2, 0))
            .expect("exact v1.2.0")
            .descriptor()
            .version,
        SemVer::new(1, 2, 0)
    );
    assert!(catalog.get("tide.alpha", SemVer::new(1, 9, 9)).is_none());
    assert_eq!(
        catalog.register(TestStrategy::boxed(
            "tide.alpha",
            SemVer::new(1, 9, 9),
            "Alpha"
        )),
        Err(StrategyError::OutOfOrderVersion {
            id: "tide.alpha".to_string(),
            existing_version: SemVer::new(1, 10, 0),
            new_version: SemVer::new(1, 9, 9)
        })
    );
    assert_eq!(catalog.list_descriptors().len(), 4);
}

#[test]
fn catalog_failed_registration_rolls_back_and_preserves_state() {
    let mut catalog = StrategyCatalog::new();

    // Descriptor validation failure leaves the catalog empty and does not reserve id/display name.
    let mut invalid_schema = base_descriptor();
    invalid_schema.id = "tide.new_strategy".to_string();
    invalid_schema.schema_version = 2;
    assert_eq!(
        catalog.register(Box::new(TestStrategy::new(
            invalid_schema,
            Behavior::AbstainCorrect
        ))),
        Err(StrategyError::UnsupportedSchemaVersion {
            found: 2,
            expected: DESCRIPTOR_SCHEMA_VERSION
        })
    );
    assert!(catalog.list_descriptors().is_empty());
    assert!(catalog.get_latest("tide.new_strategy").is_none());

    let mut invalid_sim = base_descriptor();
    invalid_sim.id = "tide.new_strategy".to_string();
    invalid_sim.simulation_only = false;
    assert_eq!(
        catalog.register(Box::new(TestStrategy::new(
            invalid_sim,
            Behavior::AbstainCorrect
        ))),
        Err(StrategyError::SimulationOnlyRequired)
    );
    assert!(catalog.list_descriptors().is_empty());

    // The same id can still be registered afterwards with any display name, proving
    // failed attempts did not mutate `display_names` or `entries`.
    catalog
        .register(TestStrategy::boxed(
            "tide.new_strategy",
            SemVer::new(1, 0, 0),
            "Fresh Display",
        ))
        .expect("valid registration after failures");
    assert_eq!(catalog.list_descriptors().len(), 1);
    assert!(catalog
        .get("tide.new_strategy", SemVer::new(1, 0, 0))
        .is_some());

    // Failed conflicting registration does not add the new version.
    assert_eq!(
        catalog.register(TestStrategy::boxed(
            "tide.new_strategy",
            SemVer::new(1, 1, 0),
            "Other Display"
        )),
        Err(StrategyError::ConflictingStrategyIdentity {
            id: "tide.new_strategy".to_string(),
            existing_display_name: "Fresh Display".to_string(),
            new_display_name: "Other Display".to_string()
        })
    );
    assert!(catalog
        .get("tide.new_strategy", SemVer::new(1, 1, 0))
        .is_none());
    assert_eq!(catalog.list_descriptors().len(), 1);

    // Failed out-of-order registration does not add the lower version.
    assert_eq!(
        catalog.register(TestStrategy::boxed(
            "tide.new_strategy",
            SemVer::new(0, 9, 0),
            "Fresh Display"
        )),
        Err(StrategyError::OutOfOrderVersion {
            id: "tide.new_strategy".to_string(),
            existing_version: SemVer::new(1, 0, 0),
            new_version: SemVer::new(0, 9, 0)
        })
    );
    assert!(catalog
        .get("tide.new_strategy", SemVer::new(0, 9, 0))
        .is_none());
    assert_eq!(catalog.list_descriptors().len(), 1);
    assert_eq!(
        catalog
            .get_latest("tide.new_strategy")
            .expect("original intact")
            .descriptor()
            .version,
        SemVer::new(1, 0, 0)
    );
}
