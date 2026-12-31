//! Deterministic, bounded local replay primitives. Source timestamps and
//! recorded local receive timestamps remain distinct. Timer advancement never
//! creates a `SourceEvent`; the caller chooses the next risk deadline.
use crate::{
    InstrumentId, MarketDataError, Normalizer, PriceLevelInput, RawSnapshot, SourceClass,
    SourceEvent, StreamId,
};
use std::io::{BufRead, Read};
use serde::{Deserialize, Serialize};

const HEADER: &[u8] = b"now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty";
const MAX_LINE_BYTES: usize = 256;
pub const MAX_TAPE_BYTES: usize = 64 * 1024 * 1024;
const MAX_TAPE_ROWS: u64 = 1_000_000;
const MAX_EQUAL_TIME_ROWS: usize = 1024;
pub(crate) const MAX_RECORDED_MS: u64 = 4_000_000_000_000;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ReplayError {
    #[error("invalid or unsupported replay source/session contract")]
    Contract,
    #[error("invalid six-column CSV header")]
    Header,
    #[error("EOF before any market observations")]
    Empty,
    #[error("replay I/O interruption")]
    Io,
    #[error("replay bound exceeded")]
    Bound,
    #[error("invalid replay record {0}")]
    Record(u64),
    #[error("recorded receive or source timestamp regressed at row {0}")]
    TimeRegression(u64),
    #[error("replay faulted; a new run is required")]
    Faulted,
    #[error("invalid replay clock transition")]
    ClockState,
    #[error("replay clock overflow or time regression")]
    ClockTime,
}

#[derive(Debug, thiserror::Error)]
pub enum ApplyReplayError {
    #[error(transparent)]
    Replay(#[from] ReplayError),
    #[error("normalizer rejected replay frame: {0}")]
    Normalize(#[from] MarketDataError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReplaySessionStatus {
    BeforeOpen,
    Open,
    ExitOnly,
    Closed,
}

/// A dated, explicit schedule input. The caller must obtain calendar and
/// trading-status eligibility independently; absent eligibility stays closed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplaySessionWindow {
    pub calendar_version: String,
    pub open_ms: u64,
    pub entry_cutoff_ms: u64,
    pub close_ms: u64,
    pub verified_open_session: bool,
}
impl ReplaySessionWindow {
    pub(crate) fn validate(&self) -> Result<(), ReplayError> {
        if self.calendar_version.is_empty()
            || self.calendar_version.len() > 128
            || self.open_ms >= self.entry_cutoff_ms
            || self.entry_cutoff_ms > self.close_ms
            || self.close_ms > MAX_RECORDED_MS
        {
            return Err(ReplayError::Contract);
        }
        Ok(())
    }
    pub fn status_at(&self, receive_ms: u64) -> ReplaySessionStatus {
        if !self.verified_open_session || receive_ms >= self.close_ms {
            ReplaySessionStatus::Closed
        } else if receive_ms < self.open_ms {
            ReplaySessionStatus::BeforeOpen
        } else if receive_ms >= self.entry_cutoff_ms {
            ReplaySessionStatus::ExitOnly
        } else {
            ReplaySessionStatus::Open
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayFrame {
    /// Local CSV ordinal is only a deterministic tie breaker. It is NOT an
    /// exchange sequence and is never assigned to the SourceEvent sequence.
    pub ordinal: u64,
    pub receive_ms: u64,
    pub event: SourceEvent,
    pub session_status: ReplaySessionStatus,
    pub gap_before: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayBatch {
    pub receive_ms: u64,
    /// All observations with this receive timestamp in original file order.
    /// Apply the whole group before processing equal-time execution arrivals.
    pub frames: Vec<ReplayFrame>,
}

/// Streaming TOP_OF_BOOK adapter for the original six-column CSV contract.
/// The complete input has no exchange sequence, reliable trades or true queue.
pub struct CsvReplay<R: BufRead> {
    reader: R,
    stream: StreamId,
    instrument: InstrumentId,
    source: SourceClass,
    session: ReplaySessionWindow,
    max_gap_ms: u64,
    last_receive: Option<u64>,
    last_source: Option<u64>,
    ordinal: u64,
    bytes_read: usize,
    line_buf: Vec<u8>,
    lookahead: Option<ReplayFrame>,
    ended: bool,
    faulted: bool,
}
impl<R: BufRead> CsvReplay<R> {
    pub fn new(
        reader: R,
        stream: StreamId,
        instrument: InstrumentId,
        source: SourceClass,
        session: ReplaySessionWindow,
        max_gap_ms: u64,
    ) -> Result<Self, ReplayError> {
        session.validate()?;
        if source == SourceClass::UnknownSource || max_gap_ms == 0 || max_gap_ms > 60_000 {
            return Err(ReplayError::Contract);
        }
        let mut tape = Self {
            reader,
            stream,
            instrument,
            source,
            session,
            max_gap_ms,
            last_receive: None,
            last_source: None,
            ordinal: 0,
            bytes_read: 0,
            line_buf: Vec::with_capacity(MAX_LINE_BYTES + 1),
            lookahead: None,
            ended: false,
            faulted: false,
        };
        if !tape.read_line()? || tape.line_buf.as_slice() != HEADER {
            return Err(ReplayError::Header);
        }
        Ok(tape)
    }

    fn read_line(&mut self) -> Result<bool, ReplayError> {
        self.line_buf.clear();
        let size = self
            .reader
            .by_ref()
            .take((MAX_LINE_BYTES + 1) as u64)
            .read_until(b'\n', &mut self.line_buf)
            .map_err(|_| ReplayError::Io)?;
        self.bytes_read = self
            .bytes_read
            .checked_add(size)
            .ok_or(ReplayError::Bound)?;
        if size > MAX_LINE_BYTES || self.bytes_read > MAX_TAPE_BYTES {
            return Err(ReplayError::Bound);
        }
        if size == 0 {
            return Ok(false);
        }
        if self.line_buf.last() == Some(&b'\n') {
            self.line_buf.pop();
        }
        if self.line_buf.last() == Some(&b'\r') {
            self.line_buf.pop();
        }
        Ok(true)
    }

    fn next_frame(&mut self) -> Result<Option<ReplayFrame>, ReplayError> {
        if self.ended {
            return Ok(None);
        }
        if !self.read_line()? {
            self.ended = true;
            return if self.ordinal == 0 {
                Err(ReplayError::Empty)
            } else {
                Ok(None)
            };
        }
        self.ordinal = self.ordinal.checked_add(1).ok_or(ReplayError::Bound)?;
        if self.ordinal > MAX_TAPE_ROWS {
            return Err(ReplayError::Bound);
        }
        let ordinal = self.ordinal;
        let invalid = || ReplayError::Record(ordinal);
        let text = std::str::from_utf8(&self.line_buf).map_err(|_| invalid())?;
        let mut fields = text.split(',');
        let mut number = || {
            fields
                .next()
                .and_then(|s| s.parse::<u64>().ok())
                .ok_or_else(invalid)
        };
        let receive_ms = number()?;
        let source_ms = number()?;
        let bid = number()?;
        let ask = number()?;
        let bid_qty = number()?;
        let ask_qty = number()?;
        if fields.next().is_some()
            || receive_ms > MAX_RECORDED_MS
            || source_ms > receive_ms
            || bid < 1
            || ask <= bid
            || ask > 100_000_000
            || !(1..=1_000_000_000).contains(&bid_qty)
            || !(1..=1_000_000_000).contains(&ask_qty)
        {
            return Err(invalid());
        }
        if self.last_receive.is_some_and(|last| receive_ms < last)
            || self.last_source.is_some_and(|last| source_ms < last)
        {
            return Err(ReplayError::TimeRegression(self.ordinal));
        }
        let gap_before = self
            .last_receive
            .is_some_and(|last| receive_ms - last > self.max_gap_ms);
        self.last_receive = Some(receive_ms);
        self.last_source = Some(source_ms);
        let event = SourceEvent::Snapshot(RawSnapshot {
            stream_id: self.stream.clone(),
            instrument_id: self.instrument.clone(),
            source_class: self.source,
            sequence: None,
            source_time_ms: source_ms,
            bids: vec![PriceLevelInput {
                price_paise: bid as i64,
                qty_shares: bid_qty as i64,
            }],
            asks: vec![PriceLevelInput {
                price_paise: ask as i64,
                qty_shares: ask_qty as i64,
            }],
            last_trade: None,
        });
        Ok(Some(ReplayFrame {
            ordinal: self.ordinal,
            receive_ms,
            event,
            session_status: self.session.status_at(receive_ms),
            gap_before,
        }))
    }

    /// Look ahead one frame, group equal receive times and retain the next frame.
    /// A malformed record makes the stream unusable until opened as a new run.
    pub fn next_batch(&mut self) -> Result<Option<ReplayBatch>, ReplayError> {
        if self.faulted {
            return Err(ReplayError::Faulted);
        }
        let result = self.read_batch();
        if result.is_err() {
            self.faulted = true;
            self.lookahead = None;
        }
        result
    }

    /// Read at most one pending frame without consuming it. The playback
    /// scheduler can compare its receive time with the clock before advancing
    /// a complete equal-time group. EOF and faults remain sticky.
    pub fn next_receive_ms(&mut self) -> Result<Option<u64>, ReplayError> {
        if self.faulted {
            return Err(ReplayError::Faulted);
        }
        if self.lookahead.is_none() {
            match self.next_frame() {
                Ok(frame) => self.lookahead = frame,
                Err(error) => {
                    self.faulted = true;
                    return Err(error);
                }
            }
        }
        Ok(self.lookahead.as_ref().map(|frame| frame.receive_ms))
    }
    fn read_batch(&mut self) -> Result<Option<ReplayBatch>, ReplayError> {
        let Some(receive_ms) = self.next_receive_ms()? else {
            return Ok(None);
        };
        let mut frames = Vec::new();
        while self.next_receive_ms()? == Some(receive_ms) {
            if frames.len() == MAX_EQUAL_TIME_ROWS {
                return Err(ReplayError::Bound);
            }
            frames.extend(self.lookahead.take());
        }
        Ok(Some(ReplayBatch { receive_ms, frames }))
    }

    /// Apply the next equal-receive-time batch to the validated normalizer.
    ///
    /// Frames are normalized in file order at the batch receive time. A gap
    /// resets the old book before the replacement snapshot is validated; a
    /// rejected replacement cannot leave the pre-gap book visible. On any
    /// rejection, earlier frames remain applied unless invalidated by a gap,
    /// and the replay faults until opened as a new run.
    pub fn apply_next_batch(
        &mut self,
        normalizer: &mut Normalizer,
    ) -> Result<Option<ReplayBatch>, ApplyReplayError> {
        let Some(batch) = self.next_batch()? else {
            return Ok(None);
        };
        for frame in &batch.frames {
            if frame.gap_before {
                normalizer.reset_stream(frame.event.stream_id().as_str(), frame.event.instrument_id().as_str());
            }
            if let Err(error) = normalizer.normalize(frame.event.clone(), batch.receive_ms) {
                self.faulted = true;
                self.lookahead = None;
                return Err(ApplyReplayError::Normalize(error));
            }
        }
        Ok(Some(batch))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub enum ReplayState {
    Ready,
    Running,
    Paused,
    Stopped,
    Finished,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReplaySpeed {
    Quarter,
    Half,
    One,
    Two,
    Four,
}
impl ReplaySpeed {
    fn quarters(self) -> u128 {
        match self {
            Self::Quarter => 1,
            Self::Half => 2,
            Self::One => 4,
            Self::Two => 8,
            Self::Four => 16,
        }
    }
}

/// Explicit monotonic elapsed time controls playback. No system time is read,
/// so identical recorded input and deadlines can be replayed deterministically.
/// Speed only scales elapsed playback time, not source or decision timestamps.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReplayClock {
    run_id: u64,
    state: ReplayState,
    speed: ReplaySpeed,
    virtual_ns: u64,
    last_monotonic_ns: Option<u64>,
    fractional_quarters: u8,
}
impl ReplayClock {
    pub fn new(run_id: u64, start_ms: u64) -> Result<Self, ReplayError> {
        if run_id == 0 || start_ms > MAX_RECORDED_MS {
            return Err(ReplayError::Contract);
        }
        Ok(Self {
            run_id,
            state: ReplayState::Ready,
            speed: ReplaySpeed::One,
            virtual_ns: start_ms
                .checked_mul(1_000_000)
                .ok_or(ReplayError::ClockTime)?,
            last_monotonic_ns: None,
            fractional_quarters: 0,
        })
    }
    pub fn run_id(&self) -> u64 {
        self.run_id
    }
    pub fn state(&self) -> ReplayState {
        self.state
    }
    pub fn now_ms(&self) -> u64 {
        self.virtual_ns / 1_000_000
    }
    pub fn now_ns(&self) -> u64 {
        self.virtual_ns
    }
    pub fn speed(&self) -> ReplaySpeed {
        self.speed
    }
    pub fn set_speed(&mut self, speed: ReplaySpeed) -> Result<(), ReplayError> {
        if self.state == ReplayState::Running {
            return Err(ReplayError::ClockState);
        }
        self.speed = speed;
        Ok(())
    }
    pub fn start(&mut self, monotonic_ns: u64) -> Result<(), ReplayError> {
        if !matches!(self.state, ReplayState::Ready | ReplayState::Paused) {
            return Err(ReplayError::ClockState);
        }
        if self
            .last_monotonic_ns
            .is_some_and(|last| monotonic_ns < last)
        {
            return Err(ReplayError::ClockTime);
        }
        self.last_monotonic_ns = Some(monotonic_ns);
        self.state = ReplayState::Running;
        Ok(())
    }
    pub fn advance(&mut self, monotonic_ns: u64) -> Result<u64, ReplayError> {
        if self.state != ReplayState::Running {
            return Err(ReplayError::ClockState);
        }
        let elapsed = monotonic_ns
            .checked_sub(self.last_monotonic_ns.ok_or(ReplayError::ClockState)?)
            .ok_or(ReplayError::ClockTime)?;
        let scaled =
            u128::from(elapsed) * self.speed.quarters() + u128::from(self.fractional_quarters);
        let increment = u64::try_from(scaled / 4).map_err(|_| ReplayError::ClockTime)?;
        let virtual_ns = self
            .virtual_ns
            .checked_add(increment)
            .ok_or(ReplayError::ClockTime)?;
        if virtual_ns / 1_000_000 > MAX_RECORDED_MS {
            return Err(ReplayError::ClockTime);
        }
        self.virtual_ns = virtual_ns;
        self.fractional_quarters = (scaled % 4) as u8;
        self.last_monotonic_ns = Some(monotonic_ns);
        Ok(self.now_ms())
    }
    pub fn pause(&mut self, monotonic_ns: u64) -> Result<(), ReplayError> {
        self.advance(monotonic_ns)?;
        self.state = ReplayState::Paused;
        Ok(())
    }
    /// Manual step while paused/ready advances only time. The scheduler applies
    /// pending external batches before equal-time execution and risk deadlines.
    pub fn step_to(&mut self, receive_ms: u64) -> Result<(), ReplayError> {
        if !matches!(self.state, ReplayState::Ready | ReplayState::Paused) {
            return Err(ReplayError::ClockState);
        }
        let ns = receive_ms
            .checked_mul(1_000_000)
            .ok_or(ReplayError::ClockTime)?;
        if ns < self.virtual_ns || receive_ms > MAX_RECORDED_MS {
            return Err(ReplayError::ClockTime);
        }
        self.virtual_ns = ns;
        self.fractional_quarters = 0;
        self.state = ReplayState::Paused;
        Ok(())
    }
    pub fn stop(&mut self) {
        self.state = ReplayState::Stopped;
    }
    pub fn finish(&mut self) {
        self.state = ReplayState::Finished;
    }
    pub fn rewind(&self, new_run_id: u64, start_ms: u64) -> Result<Self, ReplayError> {
        if !matches!(self.state, ReplayState::Stopped | ReplayState::Finished)
            || new_run_id <= self.run_id
        {
            return Err(ReplayError::ClockState);
        }
        Self::new(new_run_id, start_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn session(open: bool) -> ReplaySessionWindow {
        ReplaySessionWindow {
            calendar_version: "synthetic-fixture-v1".into(),
            open_ms: 0,
            entry_cutoff_ms: 4_500,
            close_ms: 5_000,
            verified_open_session: open,
        }
    }
    fn tape(data: &[u8]) -> CsvReplay<Cursor<&[u8]>> {
        CsvReplay::new(
            Cursor::new(data),
            StreamId::new("fixture").unwrap(),
            InstrumentId::new("TCS").unwrap(),
            SourceClass::Synthetic,
            session(true),
            500,
        )
        .unwrap()
    }

    #[test]
    fn registered_fixture_preserves_timestamps_gap_and_deterministic_order() {
        let fixture = include_bytes!("../../../../lab/fixtures/rounds.csv");
        let run = || {
            let mut reader = tape(fixture);
            let mut frames = Vec::new();
            while let Some(batch) = reader.next_batch().unwrap() {
                frames.extend(batch.frames);
            }
            frames
        };
        let first = run();
        assert_eq!(first, run());
        assert_eq!(first.len(), 13);
        assert_eq!(
            first
                .iter()
                .filter(|f| f.gap_before)
                .map(|f| f.ordinal)
                .collect::<Vec<_>>(),
            vec![8]
        );
        assert_eq!(first[12].session_status, ReplaySessionStatus::ExitOnly);
        assert!(first.iter().all(|f| f.event.sequence().is_none()));
        for frame in first {
            let SourceEvent::Snapshot(snapshot) = frame.event else {
                panic!("expected book snapshot")
            };
            assert_eq!(snapshot.source_time_ms, frame.receive_ms);
            assert!(snapshot.last_trade.is_none());
        }
    }

    #[test]
    fn ties_form_one_ordered_batch_and_unknown_session_stays_closed() {
        let data = b"now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n100,90,100,101,10,20\n100,91,101,102,10,20\n101,92,102,103,10,20\n";
        let mut reader = tape(data);
        assert_eq!(reader.next_receive_ms(), Ok(Some(100)));
        assert_eq!(reader.next_receive_ms(), Ok(Some(100)));
        let batch = reader.next_batch().unwrap().unwrap();
        assert_eq!(batch.receive_ms, 100);
        assert_eq!(
            batch.frames.iter().map(|f| f.ordinal).collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert_eq!(reader.next_receive_ms(), Ok(Some(101)));
        assert_eq!(reader.next_batch().unwrap().unwrap().receive_ms, 101);
        assert_eq!(reader.next_receive_ms(), Ok(None));
        assert!(reader.next_batch().unwrap().is_none());
        assert_eq!(session(false).status_at(101), ReplaySessionStatus::Closed);
    }

    #[test]
    fn missing_invalid_future_and_regressed_records_fail_closed() {
        let mut empty = tape(b"now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n");
        assert_eq!(empty.next_receive_ms(), Err(ReplayError::Empty));
        assert_eq!(empty.next_batch(), Err(ReplayError::Faulted));
        for row in [
            "10,11,100,101,10,20",
            "10,10,101,100,10,20",
            "10,10,100,101,0,20",
        ] {
            let text = format!("now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n{row}\n");
            let mut reader = tape(text.as_bytes());
            assert_eq!(reader.next_batch(), Err(ReplayError::Record(1)));
            assert_eq!(reader.next_batch(), Err(ReplayError::Faulted));
        }
        let mut reader = tape(b"now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n10,10,100,101,10,20\n9,9,100,101,10,20\n");
        assert_eq!(reader.next_batch(), Err(ReplayError::TimeRegression(2)));
        assert_eq!(reader.next_batch(), Err(ReplayError::Faulted));
        let oversized = format!(
            "now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n{}\n",
            "9".repeat(300)
        );
        let mut reader = tape(oversized.as_bytes());
        assert_eq!(reader.next_batch(), Err(ReplayError::Bound));
    }

    #[test]
    fn line_buf_reused_capacity_stays_bounded_across_rows() {
        let data = b"now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n100,90,100,101,10,20\n101,91,101,102,10,20\n";
        let mut reader = tape(data);
        assert_eq!(reader.line_buf.capacity(), MAX_LINE_BYTES + 1);
        let _ = reader.next_batch();
        assert_eq!(reader.line_buf.capacity(), MAX_LINE_BYTES + 1);
        let _ = reader.next_batch();
        assert_eq!(reader.line_buf.capacity(), MAX_LINE_BYTES + 1);
    }

    #[test]
    fn boundary_256_accepted_257_rejected_without_growth() {
        let line257 = "9".repeat(257);
        let data = format!("now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n{}\n", line257);
        let mut reader = tape(data.as_bytes());
        assert!(matches!(reader.next_batch(), Err(ReplayError::Bound)));
        assert_eq!(reader.line_buf.capacity(), MAX_LINE_BYTES + 1);

        // MAX_LINE_BYTES counts the newline terminator, so 255 content bytes total 256 (accepted)
        // and 256 content bytes total 257 (Bound), matching base 629470a behavior.
        let line255 = "9".repeat(255);
        let data = format!("now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n{}\n", line255);
        let mut reader = tape(data.as_bytes());
        assert!(!matches!(reader.next_batch(), Err(ReplayError::Bound)));
        assert_eq!(reader.line_buf.capacity(), MAX_LINE_BYTES + 1);

        let line256 = "9".repeat(256);
        let data = format!("now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n{}\n", line256);
        let mut reader = tape(data.as_bytes());
        assert!(matches!(reader.next_batch(), Err(ReplayError::Bound)));
        assert_eq!(reader.line_buf.capacity(), MAX_LINE_BYTES + 1);
    }

    #[test]
    fn empty_header_and_crlf_only_lines_fail_closed() {
        let result = CsvReplay::new(
            Cursor::new(b""),
            StreamId::new("fixture").unwrap(),
            InstrumentId::new("TCS").unwrap(),
            SourceClass::Synthetic,
            session(true),
            500,
        );
        assert!(matches!(result, Err(ReplayError::Header)));

        let data = b"now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n\r\n";
        let mut reader = tape(data);
        assert_eq!(reader.next_batch(), Err(ReplayError::Record(1)));
        assert_eq!(reader.next_batch(), Err(ReplayError::Faulted));
    }

    #[test]
    fn virtual_clock_pause_speed_timer_and_rewind_are_deterministic() {
        let mut clock = ReplayClock::new(1, 1_000).unwrap();
        clock.set_speed(ReplaySpeed::Quarter).unwrap();
        clock.start(10).unwrap();
        for monotonic in [11, 12, 13, 14] {
            clock.advance(monotonic).unwrap();
        }
        assert_eq!(clock.now_ns(), 1_000_000_001);
        let saved = clock.clone();
        assert_eq!(clock.advance(13), Err(ReplayError::ClockTime));
        assert_eq!(clock, saved);
        clock.pause(14).unwrap();
        assert_eq!(clock.advance(100_000), Err(ReplayError::ClockState));
        clock.step_to(1_050).unwrap();
        clock.set_speed(ReplaySpeed::Two).unwrap();
        clock.start(100_000).unwrap();
        assert_eq!(clock.advance(100_100_000).unwrap(), 1_250);
        // No quote is returned by a clock-only advance.
        clock.stop();
        assert_eq!(clock.rewind(1, 0), Err(ReplayError::ClockState));
        let next = clock.rewind(2, 1_000).unwrap();
        assert_eq!(
            (next.run_id(), next.state(), next.now_ms()),
            (2, ReplayState::Ready, 1_000)
        );
    }

    #[test]
    fn replay_batches_apply_to_the_validated_normalizer() {
        use crate::instrument::{InstrumentMetadata, RawInstrumentMetadata};
        use crate::{InstrumentRegistry, MarketDataConfig};

        let metadata = InstrumentMetadata::new(RawInstrumentMetadata {
            instrument_id: InstrumentId::new("TCS").unwrap(),
            source_class: SourceClass::Synthetic,
            tick_size_paise: 1,
            lot_size_shares: 1,
            lower_circuit_paise: None,
            upper_circuit_paise: None,
            valid_from_ms: 0,
            valid_until_ms: None,
        })
        .unwrap();

        // Validated-metadata mode rejects an unregistered instrument.
        let mut unregistered =
            Normalizer::with_registry(MarketDataConfig::default(), InstrumentRegistry::new());
        let mut rejected = tape(include_bytes!("../../../../lab/fixtures/rounds.csv"));
        assert!(matches!(
            rejected.apply_next_batch(&mut unregistered),
            Err(ApplyReplayError::Normalize(_))
        ));

        let mut gap_normalizer = Normalizer::new(MarketDataConfig::new(600).unwrap());
        gap_normalizer.register_instrument(metadata.clone()).unwrap();
        let mut gapped = tape(b"now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n100,100,100,101,10,20\n1000,101,101,102,10,20\n");
        assert!(gapped.apply_next_batch(&mut gap_normalizer).unwrap().is_some());
        assert!(gap_normalizer.mark("fixture", "TCS").is_some());
        assert!(matches!(
            gapped.apply_next_batch(&mut gap_normalizer),
            Err(ApplyReplayError::Normalize(MarketDataError::StaleSourceTime { .. }))
        ));
        assert!(gap_normalizer.mark("fixture", "TCS").is_none());
        assert!(matches!(
            gapped.apply_next_batch(&mut gap_normalizer),
            Err(ApplyReplayError::Replay(ReplayError::Faulted))
        ));

        let mut normalizer = Normalizer::new(MarketDataConfig::default());
        normalizer.register_instrument(metadata).unwrap();
        let mut reader = tape(include_bytes!("../../../../lab/fixtures/rounds.csv"));
        let mut batches = 0usize;
        while let Some(batch) = reader.apply_next_batch(&mut normalizer).unwrap() {
            assert!(!batch.frames.is_empty());
            batches += 1;
        }
        assert_eq!(batches, 13);
        assert!(normalizer.mark("fixture", "TCS").is_some());
    }
}
