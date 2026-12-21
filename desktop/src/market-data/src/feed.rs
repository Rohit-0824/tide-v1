//! Offline synthetic feed (W05), integrated by W11 with the actual
//! `Normalizer` in `contracts.rs`.
//!
//! Wire format: one `SourceEvent` as JSON per line (`serde_json` tagging
//! of the frozen enum, e.g. `{"Snapshot":{...}}`). Records are bounded by
//! `MAX_RECORD_BYTES` checked bytes before deserialization and the feed
//! delivers at most `MAX_EPISODES` records. Any I/O, oversize, or
//! malformed record is an interruption: the normalizer is reset
//! (`reset_all`) before the error is returned, so only a fresh validated
//! snapshot can restore a usable mark afterwards. The clock is explicit
//! and deterministic; this module never reads a wall clock.

use crate::contracts::{MarketDataConfig, Normalizer, SourceEvent};
use crate::instrument::InstrumentRegistry;
use std::io::{BufReader, Read};

pub const MAX_RECORD_BYTES: usize = 1 << 16;
pub const MAX_EPISODES: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyntheticClock {
    pub now_ms: u64,
}

impl SyntheticClock {
    pub fn new(start_ms: u64) -> Self {
        Self { now_ms: start_ms }
    }
    pub fn tick(&mut self, delta_ms: u64) {
        self.now_ms = self.now_ms.saturating_add(delta_ms);
    }
}

pub struct SyntheticFeed<R: Read> {
    reader: BufReader<R>,
    clock: SyntheticClock,
    normalizer: Normalizer,
    episodes: usize,
    applies: usize,
}

impl<R: Read> SyntheticFeed<R> {
    pub fn new(reader: R, config: MarketDataConfig, start_ms: u64) -> Self {
        Self {
            reader: BufReader::new(reader),
            clock: SyntheticClock::new(start_ms),
            normalizer: Normalizer::new(config),
            episodes: 0,
            applies: 0,
        }
    }

    /// Validated-metadata mode: events are applied through a
    /// `Normalizer::with_registry`, so W04 metadata is enforced before
    /// application (see `contracts::Normalizer::with_registry`).
    pub fn with_registry(
        reader: R,
        config: MarketDataConfig,
        start_ms: u64,
        registry: InstrumentRegistry,
    ) -> Self {
        Self {
            reader: BufReader::new(reader),
            clock: SyntheticClock::new(start_ms),
            normalizer: Normalizer::with_registry(config, registry),
            episodes: 0,
            applies: 0,
        }
    }

    fn interrupt<T>(&mut self, err: &'static str) -> Result<T, &'static str> {
        self.normalizer.reset_all();
        Err(err)
    }

    fn discard_rest_of_line(&mut self) -> Result<(), &'static str> {
        let mut byte = [0u8; 1];
        loop {
            let n = self.reader.by_ref().read(&mut byte).map_err(|_| "io")?;
            if n == 0 || byte[0] == b'\n' {
                return Ok(());
            }
        }
    }

    fn read_line_bounded(&mut self) -> Result<Vec<u8>, &'static str> {
        let mut buf = Vec::with_capacity(256);
        let mut byte = [0u8; 1];
        loop {
            if buf.len() > MAX_RECORD_BYTES {
                return Ok(buf);
            }
            let n = self.reader.by_ref().read(&mut byte).map_err(|_| "io")?;
            if n == 0 {
                return Ok(buf);
            }
            buf.push(byte[0]);
            if byte[0] == b'\n' {
                return Ok(buf);
            }
        }
    }

    pub fn read_next(&mut self) -> Result<Option<SourceEvent>, &'static str> {
        loop {
            if self.episodes >= MAX_EPISODES {
                return Ok(None);
            }
            let buf = match self.read_line_bounded() {
                Ok(buf) => buf,
                Err(_) => return self.interrupt("io"),
            };
            if buf.is_empty() {
                return Ok(None);
            }
            let mut content_len = buf.len();
            if buf.ends_with(b"\n") {
                content_len -= 1;
                if content_len > 0 && buf[content_len - 1] == b'\r' {
                    content_len -= 1;
                }
            }
            if content_len == 0 {
                continue;
            }
            if content_len > MAX_RECORD_BYTES {
                if !buf.ends_with(b"\n") {
                    let _ = self.discard_rest_of_line();
                }
                return self.interrupt("record too large");
            }
            self.episodes += 1;
            return match serde_json::from_slice::<SourceEvent>(&buf) {
                Ok(event) => Ok(Some(event)),
                Err(_) => self.interrupt("malformed"),
            };
        }
    }

    pub fn apply(&mut self, event: SourceEvent) -> Result<(), crate::contracts::MarketDataError> {
        if self.applies >= MAX_EPISODES {
            return Err(crate::contracts::MarketDataError::FeedApplyLimitExceeded {
                limit: MAX_EPISODES,
            });
        }
        self.normalizer.normalize(event, self.clock.now_ms)?;
        self.applies += 1;
        Ok(())
    }

    pub fn tick(&mut self, delta_ms: u64) {
        self.clock.tick(delta_ms);
    }

    pub fn clock(&self) -> SyntheticClock {
        self.clock
    }

    pub fn normalizer(&self) -> &Normalizer {
        &self.normalizer
    }

    pub fn normalizer_mut(&mut self) -> &mut Normalizer {
        &mut self.normalizer
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::{SourceClass, StreamStateView};
    use std::io::Cursor;

    fn snapshot_line(source_time_ms: u64) -> String {
        let event = SourceEvent::Snapshot(crate::contracts::RawSnapshot {
            stream_id: crate::contracts::StreamId::new("s1").unwrap(),
            instrument_id: crate::contracts::InstrumentId::new("AAA").unwrap(),
            source_class: SourceClass::Synthetic,
            sequence: None,
            source_time_ms,
            bids: vec![crate::contracts::PriceLevelInput {
                price_paise: 100,
                qty_shares: 1,
            }],
            asks: vec![crate::contracts::PriceLevelInput {
                price_paise: 102,
                qty_shares: 1,
            }],
            last_trade: None,
        });
        serde_json::to_string(&event).unwrap()
    }

    #[test]
    fn valid_line_reads_and_applies_at_explicit_clock() {
        let input = format!("{}\n", snapshot_line(1_000));
        let mut feed = SyntheticFeed::new(
            Cursor::new(input.into_bytes()),
            MarketDataConfig::default(),
            1_000,
        );
        let event = feed.read_next().unwrap().unwrap();
        feed.apply(event).unwrap();
        assert!(feed.normalizer().mark("s1", "AAA").is_some());
        feed.tick(500);
        assert_eq!(feed.clock().now_ms, 1_500);
    }

    #[test]
    fn malformed_line_is_interruption_and_only_snapshot_recovers() {
        let input = format!("{}\n{{\"bad\":\n", snapshot_line(1_000));
        let mut feed = SyntheticFeed::new(
            Cursor::new(input.into_bytes()),
            MarketDataConfig::default(),
            1_000,
        );
        let event = feed.read_next().unwrap().unwrap();
        feed.apply(event).unwrap();
        assert_eq!(feed.read_next(), Err("malformed"));
        assert_eq!(
            feed.normalizer().stream_state("s1", "AAA"),
            StreamStateView::InvalidatedReset
        );
        assert!(feed.normalizer().mark("s1", "AAA").is_none());
        feed.tick(100);
        let delta = SourceEvent::Delta(crate::contracts::RawDelta {
            stream_id: crate::contracts::StreamId::new("s1").unwrap(),
            instrument_id: crate::contracts::InstrumentId::new("AAA").unwrap(),
            source_class: SourceClass::Synthetic,
            sequence: None,
            source_time_ms: 1_100,
            bids: vec![],
            asks: vec![],
        });
        assert!(matches!(
            feed.apply(delta),
            Err(crate::contracts::MarketDataError::InvalidatedByReset { .. })
        ));
    }

    #[test]
    fn oversized_record_rejected_and_remainder_discarded() {
        let mut input = "x".repeat(MAX_RECORD_BYTES + 1);
        input.push('\n');
        input.push_str(&snapshot_line(1_000));
        input.push('\n');
        let mut feed = SyntheticFeed::new(
            Cursor::new(input.into_bytes()),
            MarketDataConfig::default(),
            1_000,
        );
        assert_eq!(feed.read_next(), Err("record too large"));
        let event = feed.read_next().unwrap().unwrap();
        assert_eq!(event.source_time_ms(), 1_000);
    }

    #[test]
    fn validated_feed_rejects_unregistered_instrument() {
        let input = format!("{}\n", snapshot_line(1_000));
        let mut feed = SyntheticFeed::with_registry(
            Cursor::new(input.into_bytes()),
            MarketDataConfig::default(),
            1_000,
            InstrumentRegistry::new(),
        );
        let event = feed.read_next().unwrap().unwrap();
        assert!(matches!(
            feed.apply(event),
            Err(crate::contracts::MarketDataError::UnregisteredInstrument { .. })
        ));
        assert_eq!(
            feed.normalizer().stream_state("s1", "AAA"),
            StreamStateView::Missing
        );
    }

    #[test]
    fn apply_count_is_bounded_at_max_episodes() {
        let mut feed = SyntheticFeed::new(
            Cursor::new(Vec::<u8>::new()),
            MarketDataConfig::default(),
            1_000,
        );
        for _ in 0..MAX_EPISODES {
            let event: SourceEvent = serde_json::from_str(&snapshot_line(1_000)).unwrap();
            feed.apply(event).unwrap();
        }
        let event: SourceEvent = serde_json::from_str(&snapshot_line(1_000)).unwrap();
        assert_eq!(
            feed.apply(event),
            Err(crate::contracts::MarketDataError::FeedApplyLimitExceeded {
                limit: MAX_EPISODES
            })
        );
    }

    #[test]
    fn valid_fixture_is_tagged_snapshot_event() {
        let raw = include_str!("../fixtures/valid.json");
        let event: SourceEvent = serde_json::from_str(raw).unwrap();
        assert!(matches!(event, SourceEvent::Snapshot(_)));
        assert_eq!(event.stream_id().as_str(), "s");
        assert_eq!(event.instrument_id().as_str(), "I");
        let invalid = include_str!("../fixtures/invalid.json");
        assert!(serde_json::from_str::<SourceEvent>(invalid).is_err());
    }
}
