//! Instrument metadata validation (M05 W04).
//!
//! Boundary: this module validates static per-instrument metadata
//! (tick size, lot size, optional circuit band, validity window) and
//! keeps a bounded registry of validated values. Since W11 integration
//! (M05), `contracts::Normalizer::with_registry` enforces this metadata
//! before applying any event: registration, source-class identity,
//! validity window, and tick/circuit/lot checks. The legacy
//! `Normalizer::new` mode remains available without the gate only
//! until the first successful registration, which enables it.
//!
//! Reused frozen contracts: `InstrumentId` (identifier validation),
//! `SourceClass` (`UnknownSource` never yields values), `MAX_INSTRUMENTS`
//! as the registry capacity, and checked `core_types::Price` / `Qty`.
//! All times are caller-supplied deterministic milliseconds; this module
//! never reads a clock.

use crate::contracts::{InstrumentId, SourceClass, MAX_INSTRUMENTS};
use core_types::{Price, Qty};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::HashMap;
use thiserror::Error;

/// Validation failures for instrument metadata. Returned before any state
/// change: a rejected metadata value never enters a registry.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum InstrumentError {
    #[error("unknown source provenance never yields values")]
    UnknownSource,
    #[error("non-positive tick size (paise): {tick_size_paise}")]
    NonPositiveTickSize { tick_size_paise: i64 },
    #[error("non-positive lot size (shares): {lot_size_shares}")]
    NonPositiveLotSize { lot_size_shares: i64 },
    #[error("non-positive circuit price (paise): {price_paise}")]
    NonPositiveCircuitPrice { price_paise: i64 },
    #[error("circuit band inverted or empty: lower_paise={lower_paise} upper_paise={upper_paise}")]
    CircuitBandInverted { lower_paise: i64, upper_paise: i64 },
    #[error(
        "invalid validity window: valid_from_ms={valid_from_ms} valid_until_ms={valid_until_ms}"
    )]
    InvalidValidityWindow {
        valid_from_ms: u64,
        valid_until_ms: u64,
    },
    #[error("non-positive price (paise): {price_paise}")]
    NonPositivePrice { price_paise: i64 },
    #[error("price off tick: price_paise={price_paise} tick_size_paise={tick_size_paise}")]
    PriceOffTick {
        price_paise: i64,
        tick_size_paise: i64,
    },
    #[error("price outside circuit band: price_paise={price_paise} lower_paise={lower_paise:?} upper_paise={upper_paise:?}")]
    PriceOutsideCircuitBand {
        price_paise: i64,
        lower_paise: Option<i64>,
        upper_paise: Option<i64>,
    },
    #[error("non-positive quantity (shares): {qty_shares}")]
    NonPositiveQuantity { qty_shares: i64 },
    #[error(
        "quantity not a lot multiple: qty_shares={qty_shares} lot_size_shares={lot_size_shares}"
    )]
    QuantityNotLotMultiple {
        qty_shares: i64,
        lot_size_shares: i64,
    },
    #[error("metadata not yet valid: at_ms={at_ms} valid_from_ms={valid_from_ms}")]
    NotYetValid { at_ms: u64, valid_from_ms: u64 },
    #[error("metadata validity expired: at_ms={at_ms} valid_until_ms={valid_until_ms}")]
    ValidityExpired { at_ms: u64, valid_until_ms: u64 },
    #[error("conflicting metadata for instrument: {instrument_id}")]
    ConflictingMetadata { instrument_id: String },
    #[error("instrument limit exceeded: limit={limit}")]
    InstrumentLimitExceeded { limit: usize },
}

/// Raw metadata as received from a source: bare paise/share integers and
/// millisecond bounds, not yet checked. Convert with
/// `InstrumentMetadata::new`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawInstrumentMetadata {
    pub instrument_id: InstrumentId,
    pub source_class: SourceClass,
    pub tick_size_paise: i64,
    pub lot_size_shares: i64,
    pub lower_circuit_paise: Option<i64>,
    pub upper_circuit_paise: Option<i64>,
    pub valid_from_ms: u64,
    pub valid_until_ms: Option<u64>,
}

/// Validated instrument metadata. Private fields; the sole construction
/// path is `InstrumentMetadata::new` (also used by the validating
/// `Deserialize` impl), so every value satisfies all invariants:
/// yield-capable source, `tick_size > 0`, `lot_size > 0`, any present
/// circuit price `> 0` and strictly below any present upper bound, and
/// `valid_until_ms > valid_from_ms` when present. Circuit prices are
/// bounds only; they are not required to be tick-aligned here (traded
/// prices are tick-checked by `check_price`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstrumentMetadata {
    instrument_id: InstrumentId,
    source_class: SourceClass,
    tick_size: Price,
    lot_size: Qty,
    lower_circuit: Option<Price>,
    upper_circuit: Option<Price>,
    valid_from_ms: u64,
    valid_until_ms: Option<u64>,
}

impl Serialize for InstrumentMetadata {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("InstrumentMetadata", 8)?;
        state.serialize_field("instrument_id", &self.instrument_id)?;
        state.serialize_field("source_class", &self.source_class)?;
        state.serialize_field("tick_size_paise", &self.tick_size.0)?;
        state.serialize_field("lot_size_shares", &self.lot_size.0)?;
        state.serialize_field(
            "lower_circuit_paise",
            &self.lower_circuit.map(|price| price.0),
        )?;
        state.serialize_field(
            "upper_circuit_paise",
            &self.upper_circuit.map(|price| price.0),
        )?;
        state.serialize_field("valid_from_ms", &self.valid_from_ms)?;
        state.serialize_field("valid_until_ms", &self.valid_until_ms)?;
        state.end()
    }
}

impl InstrumentMetadata {
    /// Validates raw metadata. Deterministic error precedence:
    /// `UnknownSource` -> non-positive tick -> non-positive lot ->
    /// non-positive lower circuit -> non-positive upper circuit ->
    /// inverted/empty band -> invalid validity window.
    pub fn new(raw: RawInstrumentMetadata) -> Result<Self, InstrumentError> {
        if !raw.source_class.may_yield_values() {
            return Err(InstrumentError::UnknownSource);
        }
        if raw.tick_size_paise <= 0 {
            return Err(InstrumentError::NonPositiveTickSize {
                tick_size_paise: raw.tick_size_paise,
            });
        }
        if raw.lot_size_shares <= 0 {
            return Err(InstrumentError::NonPositiveLotSize {
                lot_size_shares: raw.lot_size_shares,
            });
        }
        let lower_circuit = match raw.lower_circuit_paise {
            None => None,
            Some(price_paise) if price_paise <= 0 => {
                return Err(InstrumentError::NonPositiveCircuitPrice { price_paise });
            }
            Some(price_paise) => Some(Price(price_paise)),
        };
        let upper_circuit = match raw.upper_circuit_paise {
            None => None,
            Some(price_paise) if price_paise <= 0 => {
                return Err(InstrumentError::NonPositiveCircuitPrice { price_paise });
            }
            Some(price_paise) => Some(Price(price_paise)),
        };
        if let (Some(lower), Some(upper)) = (lower_circuit, upper_circuit) {
            if lower.0 >= upper.0 {
                return Err(InstrumentError::CircuitBandInverted {
                    lower_paise: lower.0,
                    upper_paise: upper.0,
                });
            }
        }
        if let Some(valid_until_ms) = raw.valid_until_ms {
            if valid_until_ms <= raw.valid_from_ms {
                return Err(InstrumentError::InvalidValidityWindow {
                    valid_from_ms: raw.valid_from_ms,
                    valid_until_ms,
                });
            }
        }
        Ok(Self {
            instrument_id: raw.instrument_id,
            source_class: raw.source_class,
            tick_size: Price(raw.tick_size_paise),
            lot_size: Qty(raw.lot_size_shares),
            lower_circuit,
            upper_circuit,
            valid_from_ms: raw.valid_from_ms,
            valid_until_ms: raw.valid_until_ms,
        })
    }

    pub fn instrument_id(&self) -> &InstrumentId {
        &self.instrument_id
    }

    pub fn source_class(&self) -> SourceClass {
        self.source_class
    }

    pub fn tick_size(&self) -> Price {
        self.tick_size
    }

    pub fn lot_size(&self) -> Qty {
        self.lot_size
    }

    pub fn lower_circuit(&self) -> Option<Price> {
        self.lower_circuit
    }

    pub fn upper_circuit(&self) -> Option<Price> {
        self.upper_circuit
    }

    pub fn valid_from_ms(&self) -> u64 {
        self.valid_from_ms
    }

    pub fn valid_until_ms(&self) -> Option<u64> {
        self.valid_until_ms
    }

    /// Checks a traded price against this metadata: must be positive,
    /// tick-aligned, and inside the circuit band (bounds inclusive).
    /// Deterministic precedence: non-positive -> off-tick -> outside band.
    pub fn check_price(&self, price: Price) -> Result<(), InstrumentError> {
        if price.0 <= 0 {
            return Err(InstrumentError::NonPositivePrice {
                price_paise: price.0,
            });
        }
        if price.0 % self.tick_size.0 != 0 {
            return Err(InstrumentError::PriceOffTick {
                price_paise: price.0,
                tick_size_paise: self.tick_size.0,
            });
        }
        let below = matches!(self.lower_circuit, Some(lower) if price.0 < lower.0);
        let above = matches!(self.upper_circuit, Some(upper) if price.0 > upper.0);
        if below || above {
            return Err(InstrumentError::PriceOutsideCircuitBand {
                price_paise: price.0,
                lower_paise: self.lower_circuit.map(|lower| lower.0),
                upper_paise: self.upper_circuit.map(|upper| upper.0),
            });
        }
        Ok(())
    }

    /// Checks a trade quantity: must be positive and a whole number of
    /// lots (`qty % lot_size == 0`; a lot size of 1 accepts any positive
    /// quantity). Zero is not a trade (frozen contract D6).
    pub fn check_quantity(&self, qty: Qty) -> Result<(), InstrumentError> {
        if qty.0 <= 0 {
            return Err(InstrumentError::NonPositiveQuantity { qty_shares: qty.0 });
        }
        if qty.0 % self.lot_size.0 != 0 {
            return Err(InstrumentError::QuantityNotLotMultiple {
                qty_shares: qty.0,
                lot_size_shares: self.lot_size.0,
            });
        }
        Ok(())
    }

    /// Checks the validity window at a caller-supplied deterministic
    /// time: valid from `valid_from_ms` (inclusive) until
    /// `valid_until_ms` (exclusive, if present).
    pub fn validate_at(&self, at_ms: u64) -> Result<(), InstrumentError> {
        if at_ms < self.valid_from_ms {
            return Err(InstrumentError::NotYetValid {
                at_ms,
                valid_from_ms: self.valid_from_ms,
            });
        }
        if let Some(valid_until_ms) = self.valid_until_ms {
            if at_ms >= valid_until_ms {
                return Err(InstrumentError::ValidityExpired {
                    at_ms,
                    valid_until_ms,
                });
            }
        }
        Ok(())
    }

    pub fn is_valid_at(&self, at_ms: u64) -> bool {
        self.validate_at(at_ms).is_ok()
    }
}

impl<'de> Deserialize<'de> for InstrumentMetadata {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = RawInstrumentMetadata::deserialize(deserializer)?;
        Self::new(raw).map_err(serde::de::Error::custom)
    }
}

/// Bounded registry of validated metadata, keyed by `InstrumentId`.
/// Capacity is the frozen `MAX_INSTRUMENTS` (64). Re-registering
/// identical metadata is an idempotent no-op; different metadata for an
/// existing id is rejected and the original value is retained.
/// No iteration order is exposed.
#[derive(Clone, Debug, Default)]
pub struct InstrumentRegistry {
    entries: HashMap<InstrumentId, InstrumentMetadata>,
}

impl InstrumentRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Registers validated metadata. Deterministic precedence: identical
    /// re-registration succeeds (even at capacity), then conflicting
    /// metadata for an existing id, then the capacity limit for a new id.
    pub fn register(&mut self, metadata: InstrumentMetadata) -> Result<(), InstrumentError> {
        match self.entries.get(metadata.instrument_id()) {
            Some(existing) if existing == &metadata => Ok(()),
            Some(_) => Err(InstrumentError::ConflictingMetadata {
                instrument_id: metadata.instrument_id().to_string(),
            }),
            None => {
                if self.entries.len() >= MAX_INSTRUMENTS {
                    return Err(InstrumentError::InstrumentLimitExceeded {
                        limit: MAX_INSTRUMENTS,
                    });
                }
                self.entries
                    .insert(metadata.instrument_id().clone(), metadata);
                Ok(())
            }
        }
    }

    pub fn get(&self, instrument_id: &InstrumentId) -> Option<&InstrumentMetadata> {
        self.entries.get(instrument_id)
    }

    /// Lookup by identifier text; an invalid identifier yields `None`
    /// (validation is reused from `InstrumentId::new`).
    pub fn get_by_str(&self, instrument_id: &str) -> Option<&InstrumentMetadata> {
        InstrumentId::new(instrument_id)
            .ok()
            .and_then(|id| self.get(&id))
    }

    pub fn contains(&self, instrument_id: &InstrumentId) -> bool {
        self.entries.contains_key(instrument_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(instrument: &str) -> RawInstrumentMetadata {
        RawInstrumentMetadata {
            instrument_id: InstrumentId::new(instrument).unwrap(),
            source_class: SourceClass::Synthetic,
            tick_size_paise: 5,
            lot_size_shares: 1,
            lower_circuit_paise: Some(9_000),
            upper_circuit_paise: Some(11_000),
            valid_from_ms: 1_000,
            valid_until_ms: Some(2_000),
        }
    }

    fn valid(instrument: &str) -> InstrumentMetadata {
        InstrumentMetadata::new(raw(instrument)).unwrap()
    }

    #[test]
    fn valid_metadata_constructs_with_typed_getters() {
        let meta = valid("RELIANCE");
        assert_eq!(meta.instrument_id().as_str(), "RELIANCE");
        assert_eq!(meta.source_class(), SourceClass::Synthetic);
        assert_eq!(meta.tick_size(), Price(5));
        assert_eq!(meta.lot_size(), Qty(1));
        assert_eq!(meta.lower_circuit(), Some(Price(9_000)));
        assert_eq!(meta.upper_circuit(), Some(Price(11_000)));
        assert_eq!(meta.valid_from_ms(), 1_000);
        assert_eq!(meta.valid_until_ms(), Some(2_000));
    }

    #[test]
    fn construction_is_deterministic() {
        assert_eq!(valid("AAA"), valid("AAA"));
        assert_ne!(valid("AAA"), valid("BBB"));
    }

    #[test]
    fn unknown_source_rejected() {
        let mut input = raw("AAA");
        input.source_class = SourceClass::UnknownSource;
        assert_eq!(
            InstrumentMetadata::new(input),
            Err(InstrumentError::UnknownSource)
        );
    }

    #[test]
    fn non_positive_tick_and_lot_rejected() {
        for bad_tick in [0, -5] {
            let mut input = raw("AAA");
            input.tick_size_paise = bad_tick;
            assert_eq!(
                InstrumentMetadata::new(input),
                Err(InstrumentError::NonPositiveTickSize {
                    tick_size_paise: bad_tick
                })
            );
        }
        for bad_lot in [0, -25] {
            let mut input = raw("AAA");
            input.lot_size_shares = bad_lot;
            assert_eq!(
                InstrumentMetadata::new(input),
                Err(InstrumentError::NonPositiveLotSize {
                    lot_size_shares: bad_lot
                })
            );
        }
    }

    #[test]
    fn tick_error_precedes_lot_error() {
        let mut input = raw("AAA");
        input.tick_size_paise = 0;
        input.lot_size_shares = 0;
        assert_eq!(
            InstrumentMetadata::new(input),
            Err(InstrumentError::NonPositiveTickSize { tick_size_paise: 0 })
        );
    }

    #[test]
    fn circuit_prices_must_be_positive() {
        let mut input = raw("AAA");
        input.lower_circuit_paise = Some(0);
        assert_eq!(
            InstrumentMetadata::new(input),
            Err(InstrumentError::NonPositiveCircuitPrice { price_paise: 0 })
        );
        let mut input = raw("AAA");
        input.upper_circuit_paise = Some(-1);
        assert_eq!(
            InstrumentMetadata::new(input),
            Err(InstrumentError::NonPositiveCircuitPrice { price_paise: -1 })
        );
    }

    #[test]
    fn circuit_band_must_be_strictly_increasing() {
        for (lower, upper) in [(11_000, 9_000), (10_000, 10_000)] {
            let mut input = raw("AAA");
            input.lower_circuit_paise = Some(lower);
            input.upper_circuit_paise = Some(upper);
            assert_eq!(
                InstrumentMetadata::new(input),
                Err(InstrumentError::CircuitBandInverted {
                    lower_paise: lower,
                    upper_paise: upper
                })
            );
        }
        let mut input = raw("AAA");
        input.lower_circuit_paise = None;
        assert!(InstrumentMetadata::new(input).is_ok());
        let mut input = raw("AAA");
        input.upper_circuit_paise = None;
        assert!(InstrumentMetadata::new(input).is_ok());
    }

    #[test]
    fn validity_window_must_be_forward() {
        for bad_until in [999, 1_000] {
            let mut input = raw("AAA");
            input.valid_until_ms = Some(bad_until);
            assert_eq!(
                InstrumentMetadata::new(input),
                Err(InstrumentError::InvalidValidityWindow {
                    valid_from_ms: 1_000,
                    valid_until_ms: bad_until
                })
            );
        }
        let mut input = raw("AAA");
        input.valid_from_ms = 0;
        input.valid_until_ms = None;
        assert!(InstrumentMetadata::new(input).is_ok());
    }

    #[test]
    fn check_price_tick_and_band() {
        let meta = valid("AAA");
        assert_eq!(meta.check_price(Price(10_000)), Ok(()));
        assert_eq!(meta.check_price(Price(9_000)), Ok(()));
        assert_eq!(meta.check_price(Price(11_000)), Ok(()));
        assert_eq!(
            meta.check_price(Price(10_001)),
            Err(InstrumentError::PriceOffTick {
                price_paise: 10_001,
                tick_size_paise: 5
            })
        );
        assert_eq!(
            meta.check_price(Price(8_000)),
            Err(InstrumentError::PriceOutsideCircuitBand {
                price_paise: 8_000,
                lower_paise: Some(9_000),
                upper_paise: Some(11_000)
            })
        );
        assert_eq!(
            meta.check_price(Price(12_000)),
            Err(InstrumentError::PriceOutsideCircuitBand {
                price_paise: 12_000,
                lower_paise: Some(9_000),
                upper_paise: Some(11_000)
            })
        );
        assert_eq!(
            meta.check_price(Price(0)),
            Err(InstrumentError::NonPositivePrice { price_paise: 0 })
        );
    }

    #[test]
    fn check_price_without_band_still_enforces_tick() {
        let mut input = raw("AAA");
        input.lower_circuit_paise = None;
        input.upper_circuit_paise = None;
        let meta = InstrumentMetadata::new(input).unwrap();
        assert_eq!(meta.check_price(Price(50_000)), Ok(()));
        assert!(matches!(
            meta.check_price(Price(50_001)),
            Err(InstrumentError::PriceOffTick { .. })
        ));
    }

    #[test]
    fn check_quantity_lot_multiple() {
        let mut input = raw("AAA");
        input.lot_size_shares = 25;
        let meta = InstrumentMetadata::new(input).unwrap();
        assert_eq!(meta.check_quantity(Qty(50)), Ok(()));
        assert_eq!(
            meta.check_quantity(Qty(30)),
            Err(InstrumentError::QuantityNotLotMultiple {
                qty_shares: 30,
                lot_size_shares: 25
            })
        );
        assert_eq!(
            meta.check_quantity(Qty(0)),
            Err(InstrumentError::NonPositiveQuantity { qty_shares: 0 })
        );
        assert_eq!(
            meta.check_quantity(Qty(-3)),
            Err(InstrumentError::NonPositiveQuantity { qty_shares: -3 })
        );
        assert_eq!(valid("AAA").check_quantity(Qty(7)), Ok(()));
    }

    #[test]
    fn validate_at_window_boundaries() {
        let meta = valid("AAA");
        assert_eq!(
            meta.validate_at(999),
            Err(InstrumentError::NotYetValid {
                at_ms: 999,
                valid_from_ms: 1_000
            })
        );
        assert_eq!(meta.validate_at(1_000), Ok(()));
        assert_eq!(meta.validate_at(1_999), Ok(()));
        assert_eq!(
            meta.validate_at(2_000),
            Err(InstrumentError::ValidityExpired {
                at_ms: 2_000,
                valid_until_ms: 2_000
            })
        );
        assert!(!meta.is_valid_at(2_500));
        let mut input = raw("AAA");
        input.valid_until_ms = None;
        let open = InstrumentMetadata::new(input).unwrap();
        assert!(open.is_valid_at(u64::MAX));
    }

    #[test]
    fn registry_register_get_and_idempotent_duplicate() {
        let mut registry = InstrumentRegistry::new();
        assert!(registry.is_empty());
        registry.register(valid("AAA")).unwrap();
        assert_eq!(registry.len(), 1);
        assert_eq!(registry.get_by_str("AAA"), Some(&valid("AAA")));
        assert!(registry.contains(&InstrumentId::new("AAA").unwrap()));
        assert!(registry.get_by_str("MISSING").is_none());
        assert!(registry.get_by_str("").is_none());
        registry.register(valid("AAA")).unwrap();
        assert_eq!(registry.len(), 1);
    }

    #[test]
    fn registry_conflict_retains_original() {
        let mut registry = InstrumentRegistry::new();
        registry.register(valid("AAA")).unwrap();
        let mut conflicting = raw("AAA");
        conflicting.tick_size_paise = 10;
        let conflicting = InstrumentMetadata::new(conflicting).unwrap();
        assert_eq!(
            registry.register(conflicting),
            Err(InstrumentError::ConflictingMetadata {
                instrument_id: "AAA".to_owned()
            })
        );
        assert_eq!(registry.get_by_str("AAA"), Some(&valid("AAA")));
    }

    #[test]
    fn registry_capacity_is_max_instruments() {
        let mut registry = InstrumentRegistry::new();
        for i in 0..MAX_INSTRUMENTS {
            registry.register(valid(&format!("I{i:02}"))).unwrap();
        }
        assert_eq!(registry.len(), MAX_INSTRUMENTS);
        assert_eq!(
            registry.register(valid("EXTRA")),
            Err(InstrumentError::InstrumentLimitExceeded {
                limit: MAX_INSTRUMENTS
            })
        );
        registry.register(valid("I00")).unwrap();
        assert_eq!(registry.len(), MAX_INSTRUMENTS);
    }

    #[test]
    fn serde_round_trip_and_invalid_rejected() {
        let meta = valid("RELIANCE");
        let json = serde_json::to_string(&meta).unwrap();
        assert!(json.contains("\"tick_size_paise\":5"), "{json}");
        assert!(json.contains("\"lot_size_shares\":1"), "{json}");
        assert!(json.contains("\"lower_circuit_paise\":9000"), "{json}");
        assert!(json.contains("\"upper_circuit_paise\":11000"), "{json}");
        assert!(!json.contains("\"tick_size\":"), "{json}");
        let back: InstrumentMetadata = serde_json::from_str(&json).unwrap();
        assert_eq!(back, meta);
        let old_shape = r#"{"instrument_id":"AAA","source_class":"Synthetic","tick_size":5,"lot_size":1,"lower_circuit":null,"upper_circuit":null,"valid_from_ms":0,"valid_until_ms":null}"#;
        assert!(serde_json::from_str::<InstrumentMetadata>(old_shape).is_err());
        let bad_tick = r#"{"instrument_id":"AAA","source_class":"Synthetic","tick_size_paise":0,"lot_size_shares":1,"lower_circuit_paise":null,"upper_circuit_paise":null,"valid_from_ms":0,"valid_until_ms":null}"#;
        assert!(serde_json::from_str::<InstrumentMetadata>(bad_tick).is_err());
        let unknown = r#"{"instrument_id":"AAA","source_class":"UnknownSource","tick_size_paise":5,"lot_size_shares":1,"lower_circuit_paise":null,"upper_circuit_paise":null,"valid_from_ms":0,"valid_until_ms":null}"#;
        assert!(serde_json::from_str::<InstrumentMetadata>(unknown).is_err());
    }
}
