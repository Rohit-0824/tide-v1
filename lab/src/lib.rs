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
#[derive(Copy, Clone, Debug)]
enum Exit {
    Target,
    Stop,
    Time,
    Loss,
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
    pub fn step(&mut self, q: Quote) -> Result<String, &'static str> {
        self.step_filtered(q, || true)
    }
    // The model can only decline a buy after every baseline guard has passed.
    // Never call a learned policy on an exit, risk observation or fill.
    fn step_filtered(
        &mut self,
        q: Quote,
        allow_entry: impl FnOnce() -> bool,
    ) -> Result<String, &'static str> {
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
                return Ok("DUPLICATE".into());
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
            return Ok("STALE".into());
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
                return Ok("LATENCY".into());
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
                        return Ok("BUY_MISSED".into());
                    }
                    self.entries += 1;
                    self.held = Some((q.ask, q.now));
                    return Ok(format!("BUY qty={N} price_p={}", q.ask));
                }
                Pending::Sell(_, why) => {
                    let (b, _) = self.held.expect("sell requires position");
                    let net = pnl(b, q.bid);
                    if age <= TTL && q.bq >= N && (!matches!(why, Exit::Target) || net >= TARGET) {
                        self.closed += net;
                        self.blocked |= self.closed <= -MAX_LOSS;
                        self.held = None;
                        self.cooldown = q.now + 3000;
                        self.rising = 0;
                        return Ok(format!(
                            "SELL {why:?} price_p={} gross_p={} fees_p={} net_p={net}",
                            q.bid,
                            (q.bid - b) * N,
                            fees(b, q.bid, N).unwrap()
                        ));
                    }
                    // A missed target must not mask a new stop. Re-evaluate on this book.
                    if !matches!(why, Exit::Target) {
                        self.pending = Some(Pending::Sell(q.now, why));
                        return Ok("RETRY_EXIT".into());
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
                return Ok("HOLD".into());
            };
            self.pending = Some(Pending::Sell(q.now, why));
            return Ok(format!("EXIT_INTENT {why:?}"));
        }
        if self.policy == Policy::Certainty {
            return Ok("NO_CERTAINTY".into());
        }
        if self.blocked || self.entries >= 20 || q.now < self.cooldown {
            return Ok("RISK_OR_COOLDOWN".into());
        }
        if self.rising < 3 {
            return Ok("WAIT_RISE".into());
        }
        if !q.pressure() {
            return Ok("WEAK_DEPTH".into());
        }
        if q.ask - q.bid > 2 * self.tick || q.aq < N {
            return Ok("SPREAD_OR_SIZE".into());
        }
        let cap = q.ask + self.tick;
        if cap * N > LIMIT || cap * N + fees(cap, cap, N).unwrap() > 5_000_000 + self.closed {
            return Ok("RISK_CAP".into());
        }
        if !allow_entry() {
            return Ok("ENTRY_VETO".into());
        }
        self.pending = Some(Pending::Buy(q));
        Ok(format!("BUY_INTENT cap_p={cap}"))
    }
}
