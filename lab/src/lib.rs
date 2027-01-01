#![forbid(unsafe_code)]
//! Bounded, single-symbol, single-session research oracle. All cash in INR paise.
pub mod agents;
pub mod math;
pub mod strategy;
const N: i64 = 100;
const DELAY: i64 = 50;
const TTL: i64 = 250;
const TARGET: i64 = 10 * N;
const LIMIT: i64 = 12000 * 100;
const MAX_LOSS: i64 = 100 * 100;
pub const HEADER: &str = "now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty";
/// Engine version for evaluation provenance.
pub const ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Estimate one executed order per side. Smooth sell-side STT. Round only the total.
/// Rates use parts per ten million. The GST factor introduces two extra digits.
pub fn fees(buy: i64, sell: i64, qty: i64) -> Option<i64> {
    if !(1..=1_000_000).contains(&qty)
        || !(1..=100_000_000).contains(&buy)
        || !(1..=100_000_000).contains(&sell)
    {
        return None;
    }
    let (b, s) = (
        (buy as i128) * (qty as i128),
        (sell as i128) * (qty as i128),
    );
    let per_order = |v: i128| (v * 10_000).min(2000 * 10_000_000);
    let taxable = per_order(b) + per_order(s) + (b + s) * 307;
    let other = (b + s) * 10 + b * 300 + s * 2500;
    i64::try_from((taxable * 118 + other * 100 + 500_000_000) / 1_000_000_000).ok()
}
fn pnl(b: i64, s: i64) -> i64 {
    (s - b) * N - fees(b, s, N).expect("bounded quote")
}

#[derive(Copy, Clone, Debug)]
pub struct Quote {
    now: i64,
    source: i64,
    bid: i64,
    ask: i64,
    bq: i64,
    aq: i64,
}
impl Quote {
    pub fn parse(line: &str) -> Result<Self, &'static str> {
        let mut it = line.split(',');
        let mut field = || {
            it.next()
                .and_then(|s| s.parse::<i64>().ok())
                .ok_or("bad integer")
        };
        let x = Self {
            now: field()?,
            source: field()?,
            bid: field()?,
            ask: field()?,
            bq: field()?,
            aq: field()?,
        };
        if it.next().is_some() {
            return Err("invalid book or future timestamp");
        }
        Self::new_validated(x.now, x.source, x.bid, x.ask, x.bq, x.aq)
    }
    /// Constructs a validated read-only `Quote` using the exact bounds enforced by `parse`.
    pub fn new_validated(
        now_ms: i64,
        source_ms: i64,
        bid_paise: i64,
        ask_paise: i64,
        bid_qty: i64,
        ask_qty: i64,
    ) -> Result<Self, &'static str> {
        if !(0..=4_000_000_000_000).contains(&now_ms)
            || !(0..=now_ms).contains(&source_ms)
            || bid_paise < 1
            || ask_paise <= bid_paise
            || ask_paise > 100_000_000
            || !(1..=1_000_000_000).contains(&bid_qty)
            || !(1..=1_000_000_000).contains(&ask_qty)
        {
            return Err("invalid book or future timestamp");
        }
        Ok(Self {
            now: now_ms,
            source: source_ms,
            bid: bid_paise,
            ask: ask_paise,
            bq: bid_qty,
            aq: ask_qty,
        })
    }
    pub const fn now_ms(&self) -> i64 {
        self.now
    }
    pub const fn source_ms(&self) -> i64 {
        self.source
    }
    pub const fn bid_paise(&self) -> i64 {
        self.bid
    }
    pub const fn ask_paise(&self) -> i64 {
        self.ask
    }
    pub const fn bid_qty(&self) -> i64 {
        self.bq
    }
    pub const fn ask_qty(&self) -> i64 {
        self.aq
    }
    fn pressure(&self) -> bool {
        10 * (self.bq - self.aq) >= 3 * (self.bq + self.aq)
    }
}
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum Policy {
    Certainty,
    Paper,
}
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Exit {
    Target,
    Stop,
    Time,
    Loss,
}
/// Pure `Copy` value describing one [`Lab::step_outcome`] transition.
/// `Display` is byte-identical to the legacy `String` returned by [`Lab::step`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum StepOutcome {
    Duplicate,
    Stale,
    Latency,
    BuyMissed,
    Buy {
        qty: i64,
        price_p: i64,
    },
    Sell {
        why: Exit,
        price_p: i64,
        gross_p: i64,
        fees_p: i64,
        net_p: i64,
    },
    RetryExit,
    Hold,
    ExitIntent(Exit),
    NoCertainty,
    RiskOrCooldown,
    WaitRise,
    WeakDepth,
    SpreadOrSize,
    RiskCap,
    EntryVeto,
    BuyIntent {
        cap_p: i64,
    },
}

impl StepOutcome {
    /// Legacy event-emission predicate: `BUY*`, `SELL*`, `EXIT*`, `STALE`, `RETRY_EXIT`.
    pub const fn should_emit_event(self) -> bool {
        matches!(
            self,
            Self::BuyMissed
                | Self::Buy { .. }
                | Self::BuyIntent { .. }
                | Self::Sell { .. }
                | Self::ExitIntent(_)
                | Self::Stale
                | Self::RetryExit
        )
    }
}

impl std::fmt::Display for StepOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            Self::Duplicate => f.write_str("DUPLICATE"),
            Self::Stale => f.write_str("STALE"),
            Self::Latency => f.write_str("LATENCY"),
            Self::BuyMissed => f.write_str("BUY_MISSED"),
            Self::Buy { qty, price_p } => write!(f, "BUY qty={qty} price_p={price_p}"),
            Self::Sell {
                why,
                price_p,
                gross_p,
                fees_p,
                net_p,
            } => write!(
                f,
                "SELL {why:?} price_p={price_p} gross_p={gross_p} fees_p={fees_p} net_p={net_p}"
            ),
            Self::RetryExit => f.write_str("RETRY_EXIT"),
            Self::Hold => f.write_str("HOLD"),
            Self::ExitIntent(why) => write!(f, "EXIT_INTENT {why:?}"),
            Self::NoCertainty => f.write_str("NO_CERTAINTY"),
            Self::RiskOrCooldown => f.write_str("RISK_OR_COOLDOWN"),
            Self::WaitRise => f.write_str("WAIT_RISE"),
            Self::WeakDepth => f.write_str("WEAK_DEPTH"),
            Self::SpreadOrSize => f.write_str("SPREAD_OR_SIZE"),
            Self::RiskCap => f.write_str("RISK_CAP"),
            Self::EntryVeto => f.write_str("ENTRY_VETO"),
            Self::BuyIntent { cap_p } => write!(f, "BUY_INTENT cap_p={cap_p}"),
        }
    }
}
#[derive(Copy, Clone, Debug)]
enum Pending {
    Buy(Quote),
    Sell(i64, Exit),
}

#[derive(Debug)]
pub struct Lab {
    policy: Policy,
    tick: i64,
    last: Option<Quote>,
    rising: u8,
    pending: Option<Pending>,
    held: Option<(i64, i64)>,
    blocked: bool,
    cooldown: i64,
    entries: u32,
    closed: i64,
}
impl Lab {
    pub fn new(policy: Policy, tick: i64) -> Result<Self, &'static str> {
        if !(1..=10000).contains(&tick) {
            return Err("set tick size in paise");
        }
        Ok(Self {
            policy,
            tick,
            last: None,
            rising: 0,
            pending: None,
            held: None,
            blocked: false,
            cooldown: 0,
            entries: 0,
            closed: 0,
        })
    }
    pub fn report(&self) -> String {
        let state = if self.held.is_some() || self.pending.is_some() {
            "UNRESOLVED"
        } else {
            "FLAT"
        };
        format!(
            "state={state} entries={} closed_net_p={} locked={}",
            self.entries, self.closed, self.blocked
        )
    }
    /// Read-only metrics for research adapters. No behaviour is changed.
    pub fn entries(&self) -> u32 {
        self.entries
    }
    pub fn closed_net_paise(&self) -> i64 {
        self.closed
    }
    pub fn is_blocked(&self) -> bool {
        self.blocked
    }
    pub fn has_open_exposure(&self) -> bool {
        self.held.is_some() || self.pending.is_some()
    }
    /// Legacy string transition. Byte-identical to `step_outcome(...).to_string()`.
    pub fn step(&mut self, q: Quote) -> Result<String, &'static str> {
        self.step_outcome(q).map(|o| o.to_string())
    }
    /// Typed single-tick transition; performs zero heap allocation for the outcome.
    pub fn step_outcome(&mut self, q: Quote) -> Result<StepOutcome, &'static str> {
        self.step_outcome_filtered(q, || true)
    }
    // Legacy string entry kept for callers that still match on rendered actions.
    fn step_filtered(
        &mut self,
        q: Quote,
        allow_entry: impl FnOnce() -> bool,
    ) -> Result<String, &'static str> {
        self.step_outcome_filtered(q, allow_entry)
            .map(|o| o.to_string())
    }
    // The model can only decline a buy after every baseline guard has passed.
    // Never call a learned policy on an exit, risk observation or fill.
    pub(crate) fn step_outcome_filtered(
        &mut self,
        q: Quote,
        allow_entry: impl FnOnce() -> bool,
    ) -> Result<StepOutcome, &'static str> {
        if q.bid % self.tick != 0 || q.ask % self.tick != 0 {
            return Err("off tick");
        }
        if let Some(prev) = self.last {
            if prev.now > q.now || prev.source > q.source {
                return Err("clock regression");
            }
            if q.source == prev.source
                && (q.bid, q.ask, q.bq, q.aq) == (prev.bid, prev.ask, prev.bq, prev.aq)
                && q.now - q.source <= 500
            {
                return Ok(StepOutcome::Duplicate);
            }
        }
        let gap = self.last.is_some_and(|p| q.now - p.now > 500);
        let stale = q.now - q.source > 500;
        if stale || gap {
            self.pending = None;
            self.rising = 0;
            if self.held.is_some() {
                self.blocked = true
            }
        }
        self.rising = if stale {
            0
        } else if self.rising > 0 && self.last.is_some_and(|p| p.bid < q.bid) {
            (self.rising + 1).min(3)
        } else {
            1
        };
        self.last = Some(q);
        if stale {
            return Ok(StepOutcome::Stale);
        }
        if let Some((b, _)) = self.held {
            if self.closed + pnl(b, q.bid) <= -MAX_LOSS {
                self.blocked = true;
            }
        }
        if let Some(p) = self.pending {
            let start = match p {
                Pending::Buy(x) => x.now,
                Pending::Sell(t, _) => t,
            };
            let age = q.now - start;
            if age < DELAY {
                return Ok(StepOutcome::Latency);
            }
            self.pending = None;
            match p {
                Pending::Buy(x) => {
                    if age > TTL
                        || q.bid < x.bid
                        || !q.pressure()
                        || q.ask - q.bid > 2 * self.tick
                        || q.ask > x.ask + self.tick
                        || q.aq < N
                    {
                        return Ok(StepOutcome::BuyMissed);
                    }
                    self.entries += 1;
                    self.held = Some((q.ask, q.now));
                    return Ok(StepOutcome::Buy {
                        qty: N,
                        price_p: q.ask,
                    });
                }
                Pending::Sell(_, why) => {
                    let (b, _) = self.held.expect("sell requires position");
                    let fee = fees(b, q.bid, N).expect("bounded quote");
                    let gross = (q.bid - b) * N;
                    let net = gross - fee;
                    if age <= TTL && q.bq >= N && (!matches!(why, Exit::Target) || net >= TARGET) {
                        self.closed += net;
                        self.blocked |= self.closed <= -MAX_LOSS;
                        self.held = None;
                        self.cooldown = q.now + 3000;
                        self.rising = 0;
                        return Ok(StepOutcome::Sell {
                            why,
                            price_p: q.bid,
                            gross_p: gross,
                            fees_p: fee,
                            net_p: net,
                        });
                    }
                    // A missed target must not mask a new stop. Re-evaluate on this book.
                    if !matches!(why, Exit::Target) {
                        self.pending = Some(Pending::Sell(q.now, why));
                        return Ok(StepOutcome::RetryExit);
                    }
                }
            }
        }
        if let Some((b, t)) = self.held {
            let why = if self.blocked {
                Exit::Loss
            } else if q.bid <= b - 8 {
                Exit::Stop
            } else if q.now - t >= 5000 {
                Exit::Time
            } else if pnl(b, q.bid) >= TARGET {
                Exit::Target
            } else {
                return Ok(StepOutcome::Hold);
            };
            self.pending = Some(Pending::Sell(q.now, why));
            return Ok(StepOutcome::ExitIntent(why));
        }
        if self.policy == Policy::Certainty {
            return Ok(StepOutcome::NoCertainty);
        }
        if self.blocked || self.entries >= 20 || q.now < self.cooldown {
            return Ok(StepOutcome::RiskOrCooldown);
        }
        if self.rising < 3 {
            return Ok(StepOutcome::WaitRise);
        }
        if !q.pressure() {
            return Ok(StepOutcome::WeakDepth);
        }
        if q.ask - q.bid > 2 * self.tick || q.aq < N {
            return Ok(StepOutcome::SpreadOrSize);
        }
        let cap = q.ask + self.tick;
        if cap * N > LIMIT || cap * N + fees(cap, cap, N).unwrap() > 5_000_000 + self.closed {
            return Ok(StepOutcome::RiskCap);
        }
        if !allow_entry() {
            return Ok(StepOutcome::EntryVeto);
        }
        self.pending = Some(Pending::Buy(q));
        Ok(StepOutcome::BuyIntent { cap_p: cap })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_copy<T: Copy>() {}

    // Legacy event predicate from the model adapter, kept as an independent oracle.
    fn legacy_should_emit(action: &str) -> bool {
        action.starts_with("BUY")
            || action.starts_with("SELL")
            || action.starts_with("EXIT")
            || matches!(action, "STALE" | "RETRY_EXIT")
    }

    fn quote(now: i64, source: i64, bid: i64, ask: i64, bq: i64, aq: i64) -> Quote {
        Quote::new_validated(now, source, bid, ask, bq, aq).expect("valid quote")
    }

    fn all_outcomes() -> Vec<StepOutcome> {
        let mut outcomes = vec![
            StepOutcome::Duplicate,
            StepOutcome::Stale,
            StepOutcome::Latency,
            StepOutcome::BuyMissed,
            StepOutcome::Buy {
                qty: N,
                price_p: 10_005,
            },
            StepOutcome::Sell {
                why: Exit::Target,
                price_p: 10_100,
                gross_p: 1_500,
                fees_p: 42,
                net_p: 1_458,
            },
            StepOutcome::RetryExit,
            StepOutcome::Hold,
            StepOutcome::NoCertainty,
            StepOutcome::RiskOrCooldown,
            StepOutcome::WaitRise,
            StepOutcome::WeakDepth,
            StepOutcome::SpreadOrSize,
            StepOutcome::RiskCap,
            StepOutcome::EntryVeto,
            StepOutcome::BuyIntent { cap_p: 10_005 },
        ];
        for why in [Exit::Target, Exit::Stop, Exit::Time, Exit::Loss] {
            outcomes.push(StepOutcome::ExitIntent(why));
        }
        outcomes
    }

    #[test]
    fn step_outcome_is_copy_and_small() {
        assert_copy::<StepOutcome>();
        let size = std::mem::size_of::<StepOutcome>();
        assert!(size <= 64, "StepOutcome grew beyond 64 bytes: {size}");
    }

    #[test]
    fn display_matches_legacy_strings() {
        assert_eq!(StepOutcome::Duplicate.to_string(), "DUPLICATE");
        assert_eq!(StepOutcome::Stale.to_string(), "STALE");
        assert_eq!(StepOutcome::Latency.to_string(), "LATENCY");
        assert_eq!(StepOutcome::BuyMissed.to_string(), "BUY_MISSED");
        assert_eq!(
            StepOutcome::Buy {
                qty: 100,
                price_p: 10_005,
            }
            .to_string(),
            "BUY qty=100 price_p=10005"
        );
        assert_eq!(
            StepOutcome::Sell {
                why: Exit::Target,
                price_p: 10_100,
                gross_p: 1_500,
                fees_p: 42,
                net_p: 1_458,
            }
            .to_string(),
            "SELL Target price_p=10100 gross_p=1500 fees_p=42 net_p=1458"
        );
        assert_eq!(
            StepOutcome::Sell {
                why: Exit::Loss,
                price_p: 9_900,
                gross_p: -11_500,
                fees_p: 2_700,
                net_p: -14_200,
            }
            .to_string(),
            "SELL Loss price_p=9900 gross_p=-11500 fees_p=2700 net_p=-14200"
        );
        assert_eq!(StepOutcome::RetryExit.to_string(), "RETRY_EXIT");
        assert_eq!(StepOutcome::Hold.to_string(), "HOLD");
        assert_eq!(
            StepOutcome::ExitIntent(Exit::Target).to_string(),
            "EXIT_INTENT Target"
        );
        assert_eq!(
            StepOutcome::ExitIntent(Exit::Stop).to_string(),
            "EXIT_INTENT Stop"
        );
        assert_eq!(
            StepOutcome::ExitIntent(Exit::Time).to_string(),
            "EXIT_INTENT Time"
        );
        assert_eq!(
            StepOutcome::ExitIntent(Exit::Loss).to_string(),
            "EXIT_INTENT Loss"
        );
        assert_eq!(StepOutcome::NoCertainty.to_string(), "NO_CERTAINTY");
        assert_eq!(StepOutcome::RiskOrCooldown.to_string(), "RISK_OR_COOLDOWN");
        assert_eq!(StepOutcome::WaitRise.to_string(), "WAIT_RISE");
        assert_eq!(StepOutcome::WeakDepth.to_string(), "WEAK_DEPTH");
        assert_eq!(StepOutcome::SpreadOrSize.to_string(), "SPREAD_OR_SIZE");
        assert_eq!(StepOutcome::RiskCap.to_string(), "RISK_CAP");
        assert_eq!(StepOutcome::EntryVeto.to_string(), "ENTRY_VETO");
        assert_eq!(
            StepOutcome::BuyIntent { cap_p: 10_005 }.to_string(),
            "BUY_INTENT cap_p=10005"
        );
    }

    #[test]
    fn should_emit_event_matches_legacy_prefix_rules() {
        for outcome in all_outcomes() {
            let rendered = outcome.to_string();
            assert_eq!(
                outcome.should_emit_event(),
                legacy_should_emit(&rendered),
                "emit mismatch for {rendered}"
            );
        }
        // Trap documented in the packet: "BUY_MISSED" starts with "BUY".
        let buy = StepOutcome::Buy {
            qty: N,
            price_p: 10_005,
        };
        let sell = StepOutcome::Sell {
            why: Exit::Target,
            price_p: 10_100,
            gross_p: 1_500,
            fees_p: 42,
            net_p: 1_458,
        };
        assert!(StepOutcome::BuyMissed.should_emit_event());
        assert!(buy.should_emit_event());
        assert!(StepOutcome::BuyIntent { cap_p: 10_005 }.should_emit_event());
        assert!(sell.should_emit_event());
        assert!(StepOutcome::ExitIntent(Exit::Stop).should_emit_event());
        assert!(StepOutcome::Stale.should_emit_event());
        assert!(StepOutcome::RetryExit.should_emit_event());
        assert!(!StepOutcome::Duplicate.should_emit_event());
        assert!(!StepOutcome::Latency.should_emit_event());
        assert!(!StepOutcome::Hold.should_emit_event());
    }

    #[test]
    fn step_and_step_outcome_emit_identical_legacy_strings() {
        let tick = 5;
        let feed = [
            quote(1_000, 1_000, 10_000, 10_005, 1_000, 100),
            quote(1_100, 1_000, 10_000, 10_005, 1_000, 100),
            quote(1_500, 1_500, 10_005, 10_010, 1_000, 100),
            quote(2_000, 2_000, 10_010, 10_015, 1_000, 100),
            quote(2_100, 2_100, 10_010, 10_015, 1_000, 100),
            quote(2_200, 2_200, 10_010, 10_015, 1_000, 100),
            quote(2_600, 2_600, 10_000, 10_005, 1_000, 100),
            quote(2_700, 2_700, 10_000, 10_005, 100, 100),
            quote(2_800, 2_800, 10_005, 10_010, 1_000, 100),
        ];
        let fee = fees(10_015, 10_000, N).expect("bounded quote");
        let net = -1_500 - fee;
        let expected = [
            "WAIT_RISE".to_string(),
            "DUPLICATE".to_string(),
            "WAIT_RISE".to_string(),
            "BUY_INTENT cap_p=10020".to_string(),
            "BUY qty=100 price_p=10015".to_string(),
            "HOLD".to_string(),
            "EXIT_INTENT Stop".to_string(),
            format!("SELL Stop price_p=10000 gross_p=-1500 fees_p={fee} net_p={net}"),
            "RISK_OR_COOLDOWN".to_string(),
        ];
        let mut string_lab = Lab::new(Policy::Paper, tick).expect("lab");
        let mut outcome_lab = Lab::new(Policy::Paper, tick).expect("lab");
        for (q, want) in feed.into_iter().zip(expected) {
            let via_step = string_lab.step(q).expect("step");
            let via_outcome = outcome_lab.step_outcome(q).expect("step_outcome");
            assert_eq!(via_outcome.to_string(), via_step);
            assert_eq!(via_step, want);
            assert_eq!(via_outcome.should_emit_event(), legacy_should_emit(&want));
        }
        assert_eq!(string_lab.report(), outcome_lab.report());
    }

    #[test]
    fn step_outcome_covers_stale_certainty_latency_missed_veto_and_retry() {
        // Stale observation.
        let mut stale_lab = Lab::new(Policy::Paper, 5).expect("lab");
        assert_eq!(
            stale_lab.step_outcome(quote(1_000, 400, 10_000, 10_005, 1_000, 100)),
            Ok(StepOutcome::Stale)
        );

        // Certainty policy abstains at entry.
        let mut certainty_lab = Lab::new(Policy::Certainty, 5).expect("lab");
        let mut certainty_last = None;
        for q in [
            quote(1_000, 1_000, 10_000, 10_005, 1_000, 100),
            quote(1_400, 1_400, 10_005, 10_010, 1_000, 100),
            quote(1_800, 1_800, 10_010, 10_015, 1_000, 100),
        ] {
            certainty_last = Some(certainty_lab.step_outcome(q).expect("step"));
        }
        assert_eq!(certainty_last, Some(StepOutcome::NoCertainty));

        // Entry veto from the model adapter.
        let mut veto_lab = Lab::new(Policy::Paper, 5).expect("lab");
        let mut veto_last = None;
        for (index, q) in [
            quote(1_000, 1_000, 10_000, 10_005, 1_000, 100),
            quote(1_400, 1_400, 10_005, 10_010, 1_000, 100),
            quote(1_800, 1_800, 10_010, 10_015, 1_000, 100),
        ]
        .into_iter()
        .enumerate()
        {
            veto_last = Some(
                veto_lab
                    .step_outcome_filtered(q, || index >= 3)
                    .expect("step"),
            );
        }
        assert_eq!(veto_last, Some(StepOutcome::EntryVeto));

        // Latency before fill.
        let mut latency_lab = Lab::new(Policy::Paper, 5).expect("lab");
        let mut latency_last = None;
        for q in [
            quote(1_000, 1_000, 10_000, 10_005, 1_000, 100),
            quote(1_400, 1_400, 10_005, 10_010, 1_000, 100),
            quote(1_800, 1_800, 10_010, 10_015, 1_000, 100),
            quote(1_840, 1_840, 10_010, 10_015, 1_000, 100),
        ] {
            latency_last = Some(latency_lab.step_outcome(q).expect("step"));
        }
        assert_eq!(latency_last, Some(StepOutcome::Latency));

        // Buy missed on a lower bid.
        let mut missed_lab = Lab::new(Policy::Paper, 5).expect("lab");
        let mut missed_last = None;
        for q in [
            quote(1_000, 1_000, 10_000, 10_005, 1_000, 100),
            quote(1_400, 1_400, 10_005, 10_010, 1_000, 100),
            quote(1_800, 1_800, 10_010, 10_015, 1_000, 100),
            quote(1_900, 1_900, 10_005, 10_010, 1_000, 100),
        ] {
            missed_last = Some(missed_lab.step_outcome(q).expect("step"));
        }
        assert_eq!(missed_last, Some(StepOutcome::BuyMissed));

        // Exit that expires past TTL retries instead of silently clearing.
        let mut retry_lab = Lab::new(Policy::Paper, 5).expect("lab");
        let mut retry_last = None;
        for q in [
            quote(1_000, 1_000, 10_000, 10_005, 1_000, 100),
            quote(1_500, 1_500, 10_005, 10_010, 1_000, 100),
            quote(2_000, 2_000, 10_010, 10_015, 1_000, 100),
            quote(2_100, 2_100, 10_010, 10_015, 1_000, 100),
            quote(2_600, 2_600, 10_000, 10_005, 1_000, 100),
            quote(2_900, 2_900, 10_000, 10_005, 200, 100),
        ] {
            retry_last = Some(retry_lab.step_outcome(q).expect("step"));
        }
        assert_eq!(retry_last, Some(StepOutcome::RetryExit));
    }

    #[test]
    fn error_paths_are_preserved() {
        let mut lab = Lab::new(Policy::Paper, 5).expect("lab");
        assert_eq!(
            lab.step_outcome(quote(1_000, 1_000, 10_001, 10_005, 1_000, 100)),
            Err("off tick")
        );
        assert_eq!(
            lab.step_outcome(quote(1_000, 1_000, 10_000, 10_005, 1_000, 100)),
            Ok(StepOutcome::WaitRise)
        );
        assert_eq!(
            lab.step_outcome(quote(1_000, 900, 10_000, 10_005, 1_000, 100)),
            Err("clock regression")
        );
        // Off-tick rejection runs before any clock comparison.
        assert_eq!(
            lab.step_outcome(quote(990, 990, 10_001, 10_005, 1_000, 100)),
            Err("off tick")
        );
    }
}
