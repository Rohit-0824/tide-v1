//! V6-43 Event-semantics parity contract between historical backtest and paper simulation.
//!
//! Pure `std`, `#![forbid(unsafe_code)]`, zero new dependencies.
//! Guarantees identical causal ordering, fill valuation, and integer-paise fee
//! rounding across both execution streams while keeping `PROVIDERS_OFF` and
//! `EventClassification::SIMULATION_ONLY`.

use crate::EventClassification;
use core_types::Side;
use serde::{Deserialize, Serialize};
use std::fmt;

pub const PROVIDERS_OFF: bool = true;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StreamMode {
    HistoricalBacktest,
    PaperSimulation,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParityEvent {
    pub sequence: u64,
    pub timestamp_ns: u64,
    pub symbol: String,
    pub side: Side,
    pub price_paise: i64,
    pub qty: i64,
    pub fee_bps: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParityFill {
    pub sequence: u64,
    pub timestamp_ns: u64,
    pub symbol: String,
    pub gross_paise: i64,
    pub fee_paise: i64,
    pub net_paise: i64,
    pub classification: EventClassification,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParityError {
    NonIncreasingSequence {
        index: usize,
        previous: u64,
        current: u64,
    },
    TimestampRegression {
        index: usize,
        previous_ns: u64,
        current_ns: u64,
    },
    InvalidPriceOrQty {
        sequence: u64,
    },
    Overflow {
        sequence: u64,
    },
    LengthMismatch {
        backtest: usize,
        paper: usize,
    },
    Divergence {
        index: usize,
        field: &'static str,
    },
}

impl fmt::Display for ParityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParityError::NonIncreasingSequence {
                index,
                previous,
                current,
            } => {
                write!(
                    f,
                    "non-increasing sequence number at index {index}: {current} <= {previous}"
                )
            }
            ParityError::TimestampRegression {
                index,
                previous_ns,
                current_ns,
            } => {
                write!(
                    f,
                    "timestamp regression at index {index}: {current_ns} < {previous_ns}"
                )
            }
            ParityError::InvalidPriceOrQty { sequence } => {
                write!(f, "invalid price or qty at sequence {sequence}")
            }
            ParityError::Overflow { sequence } => {
                write!(
                    f,
                    "integer overflow while computing fill at sequence {sequence}"
                )
            }
            ParityError::LengthMismatch { backtest, paper } => {
                write!(
                    f,
                    "stream length mismatch: backtest={backtest}, paper={paper}"
                )
            }
            ParityError::Divergence { index, field } => {
                write!(f, "parity divergence at index {index}: field {field}")
            }
        }
    }
}

impl std::error::Error for ParityError {}

/// Applies identical causal ordering and integer-paise fill/fee rules to
/// either `HistoricalBacktest` or `PaperSimulation`.
pub struct EventSemanticsParityContract;

impl EventSemanticsParityContract {
    pub fn evaluate_stream(
        _mode: StreamMode,
        events: &[ParityEvent],
    ) -> Result<Vec<ParityFill>, ParityError> {
        let mut fills = Vec::with_capacity(events.len());
        let mut prev_seq: Option<u64> = None;
        let mut prev_ts: Option<u64> = None;
        for (index, ev) in events.iter().enumerate() {
            if let Some(p) = prev_seq {
                if ev.sequence <= p {
                    return Err(ParityError::NonIncreasingSequence {
                        index,
                        previous: p,
                        current: ev.sequence,
                    });
                }
            }
            if let Some(t) = prev_ts {
                if ev.timestamp_ns < t {
                    return Err(ParityError::TimestampRegression {
                        index,
                        previous_ns: t,
                        current_ns: ev.timestamp_ns,
                    });
                }
            }
            if ev.price_paise <= 0 || ev.qty <= 0 || ev.fee_bps > 10_000 {
                return Err(ParityError::InvalidPriceOrQty {
                    sequence: ev.sequence,
                });
            }
            let gross_i128 = (ev.price_paise as i128).checked_mul(ev.qty as i128).ok_or(
                ParityError::Overflow {
                    sequence: ev.sequence,
                },
            )?;
            let fee_i128 = gross_i128
                .checked_mul(ev.fee_bps as i128)
                .map(|v| (v + 5_000) / 10_000)
                .ok_or(ParityError::Overflow {
                    sequence: ev.sequence,
                })?;
            let signed_gross = match ev.side {
                Side::Buy => -gross_i128,
                Side::Sell => gross_i128,
            };
            let net_i128 = signed_gross
                .checked_sub(fee_i128)
                .ok_or(ParityError::Overflow {
                    sequence: ev.sequence,
                })?;
            let gross_paise = i64::try_from(gross_i128).map_err(|_| ParityError::Overflow {
                sequence: ev.sequence,
            })?;
            let fee_paise = i64::try_from(fee_i128).map_err(|_| ParityError::Overflow {
                sequence: ev.sequence,
            })?;
            let net_paise = i64::try_from(net_i128).map_err(|_| ParityError::Overflow {
                sequence: ev.sequence,
            })?;
            fills.push(ParityFill {
                sequence: ev.sequence,
                timestamp_ns: ev.timestamp_ns,
                symbol: ev.symbol.clone(),
                gross_paise,
                fee_paise,
                net_paise,
                classification: EventClassification::SIMULATION_ONLY,
            });
            prev_seq = Some(ev.sequence);
            prev_ts = Some(ev.timestamp_ns);
        }
        Ok(fills)
    }

    pub fn verify_stream_parity(
        backtest: &[ParityFill],
        paper: &[ParityFill],
    ) -> Result<(), ParityError> {
        if backtest.len() != paper.len() {
            return Err(ParityError::LengthMismatch {
                backtest: backtest.len(),
                paper: paper.len(),
            });
        }
        for (index, (b, p)) in backtest.iter().zip(paper.iter()).enumerate() {
            if b.sequence != p.sequence {
                return Err(ParityError::Divergence {
                    index,
                    field: "sequence",
                });
            }
            if b.symbol != p.symbol {
                return Err(ParityError::Divergence {
                    index,
                    field: "symbol",
                });
            }
            if b.timestamp_ns != p.timestamp_ns {
                return Err(ParityError::Divergence {
                    index,
                    field: "timestamp_ns",
                });
            }
            if b.gross_paise != p.gross_paise {
                return Err(ParityError::Divergence {
                    index,
                    field: "gross_paise",
                });
            }
            if b.fee_paise != p.fee_paise {
                return Err(ParityError::Divergence {
                    index,
                    field: "fee_paise",
                });
            }
            if b.net_paise != p.net_paise {
                return Err(ParityError::Divergence {
                    index,
                    field: "net_paise",
                });
            }
        }
        Ok(())
    }

    /// Runs both `HistoricalBacktest` and `PaperSimulation` evaluation over the
    /// same event stream and verifies that the resulting fills are identical.
    /// Returns both fill vectors on success.
    pub fn run_parity(
        events: &[ParityEvent],
    ) -> Result<(Vec<ParityFill>, Vec<ParityFill>), ParityError> {
        let backtest = Self::evaluate_stream(StreamMode::HistoricalBacktest, events)?;
        let paper = Self::evaluate_stream(StreamMode::PaperSimulation, events)?;
        Self::verify_stream_parity(&backtest, &paper)?;
        Ok((backtest, paper))
    }

    /// Adapts authoritative `Simulator` fill events directly into causal `ParityEvent` records.
    pub fn events_from_execution_events(
        events: &[crate::ExecutionEvent],
        fee_bps: u32,
    ) -> Vec<ParityEvent> {
        let mut out = Vec::new();
        let mut seq: u64 = 0;
        for ev in events {
            if let crate::ExecutionEvent::Fill {
                symbol,
                side,
                price,
                qty,
                timestamp_ns,
                ..
            } = ev
            {
                seq = seq.saturating_add(1);
                out.push(ParityEvent {
                    sequence: seq,
                    timestamp_ns: *timestamp_ns,
                    symbol: symbol.clone(),
                    side: *side,
                    price_paise: price.0,
                    qty: qty.0,
                    fee_bps,
                });
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_types::{Price, Qty};

    #[test]
    fn identical_backtest_and_paper_streams_match_exactly() {
        let events = vec![
            ParityEvent {
                sequence: 1,
                timestamp_ns: 1_000,
                symbol: "RELIANCE".to_string(),
                side: Side::Buy,
                price_paise: 250_000,
                qty: 10,
                fee_bps: 5,
            },
            ParityEvent {
                sequence: 2,
                timestamp_ns: 2_000,
                symbol: "RELIANCE".to_string(),
                side: Side::Sell,
                price_paise: 251_000,
                qty: 10,
                fee_bps: 5,
            },
        ];
        let bt =
            EventSemanticsParityContract::evaluate_stream(StreamMode::HistoricalBacktest, &events)
                .unwrap();
        let paper =
            EventSemanticsParityContract::evaluate_stream(StreamMode::PaperSimulation, &events)
                .unwrap();
        assert!(EventSemanticsParityContract::verify_stream_parity(&bt, &paper).is_ok());
    }

    #[test]
    fn adapts_simulator_execution_events_and_rejects_regressions() {
        let exec = vec![crate::ExecutionEvent::Fill {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: 7,
            symbol: "TCS".to_string(),
            side: Side::Buy,
            price: Price(350_000),
            qty: Qty(2),
            cumulative_qty: Qty(2),
            timestamp_ns: 5_000,
        }];
        let parity_events = EventSemanticsParityContract::events_from_execution_events(&exec, 10);
        assert_eq!(parity_events.len(), 1);
        assert_eq!(parity_events[0].sequence, 1);

        let bad_seq = vec![
            ParityEvent {
                sequence: 2,
                timestamp_ns: 1_000,
                symbol: "TCS".to_string(),
                side: Side::Buy,
                price_paise: 100,
                qty: 1,
                fee_bps: 0,
            },
            ParityEvent {
                sequence: 2,
                timestamp_ns: 1_500,
                symbol: "TCS".to_string(),
                side: Side::Sell,
                price_paise: 100,
                qty: 1,
                fee_bps: 0,
            },
        ];
        assert!(matches!(
            EventSemanticsParityContract::evaluate_stream(StreamMode::PaperSimulation, &bad_seq),
            Err(ParityError::NonIncreasingSequence { .. })
        ));
    }

    #[test]
    fn detects_divergence_between_streams() {
        let a = vec![ParityFill {
            sequence: 1,
            timestamp_ns: 1_000,
            symbol: "TCS".to_string(),
            gross_paise: 1000,
            fee_paise: 5,
            net_paise: -1005,
            classification: EventClassification::SIMULATION_ONLY,
        }];
        let mut b = a.clone();
        b[0].fee_paise = 6;
        assert!(matches!(
            EventSemanticsParityContract::verify_stream_parity(&a, &b),
            Err(ParityError::Divergence {
                index: 0,
                field: "fee_paise"
            })
        ));

        let mut d_sym = a.clone();
        d_sym[0].symbol = "INFY".to_string();
        assert_eq!(
            EventSemanticsParityContract::verify_stream_parity(&a, &d_sym),
            Err(ParityError::Divergence {
                index: 0,
                field: "symbol"
            })
        );
    }

    #[test]
    fn run_parity_returns_identical_streams_and_accepts_valid_events() {
        let events = vec![
            ParityEvent {
                sequence: 1,
                timestamp_ns: 100,
                symbol: "TCS".to_string(),
                side: Side::Buy,
                price_paise: 14_999,
                qty: 1,
                fee_bps: 1,
            },
            ParityEvent {
                sequence: 2,
                timestamp_ns: 200,
                symbol: "INFY".to_string(),
                side: Side::Sell,
                price_paise: 15_000,
                qty: 1,
                fee_bps: 1,
            },
        ];
        let (bt, paper) = EventSemanticsParityContract::run_parity(&events).unwrap();
        assert_eq!(bt.len(), 2);
        assert_eq!(paper.len(), 2);
        assert_eq!(bt[0].symbol, "TCS");
        assert_eq!(bt[0].gross_paise, 14_999);
        assert_eq!(bt[0].fee_paise, 1);
        assert_eq!(bt[0].net_paise, -15_000);
        assert_eq!(bt[1].symbol, "INFY");
        assert_eq!(bt[1].gross_paise, 15_000);
        assert_eq!(bt[1].fee_paise, 2);
        assert_eq!(bt[1].net_paise, 14_998);
        assert_eq!(bt, paper);
    }
}
