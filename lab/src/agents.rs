//! Frozen local nearest-neighbour models. Only the entry filter calls these.
use super::{Lab, Policy, Quote, HEADER, N};
#[cfg(test)]
mod tests;
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::io::{BufRead, Read};
use std::path::Path;

const K: usize = 40;
const MAX_HISTORY: usize = 1200;
const DAY: i64 = 86_400_000;
fn day(ms: i64) -> i64 {
    (ms + 19_800_000) / DAY
}

#[derive(Clone, Copy, Debug)]
struct Features {
    price: i64,
    rise: i64,
    last_move: i64,
    span: i64,
    pressure: i64,
    spread: i64,
    size: i64,
    age: i64,
}
impl Features {
    fn new(window: &VecDeque<Quote>, tick: i64) -> Self {
        let (a, b, c) = (window[0], window[1], window[2]);
        Self {
            price: c.ask,
            rise: (c.bid - a.bid) / tick,
            last_move: (c.bid - b.bid) / tick,
            span: c.now - a.now,
            pressure: 100 * (c.bq - c.aq) / (c.bq + c.aq),
            spread: (c.ask - c.bid) / tick,
            size: c.aq.min(1000),
            age: c.now - c.source,
        }
    }
    fn distances(self, other: Self) -> [i64; 3] {
        let momentum = 15 * (self.rise - other.rise).abs()
            + 10 * (self.last_move - other.last_move).abs()
            + (self.span - other.span).abs() / 10;
        let depth = (self.pressure - other.pressure).abs()
            + 25 * (self.spread - other.spread).abs()
            + (self.size - other.size).abs() / 20
            + (self.age - other.age).abs() / 10;
        [momentum, depth, momentum + depth]
    }
}
#[derive(Clone, Copy)]
struct Sample {
    x: Features,
    day: i64,
    net: i64,
    stressed: i64,
}
const THRESH: [i64; 3] = [25, 20, 32];
#[derive(Default)]
struct DecideScratch {
    near: [Vec<u32>; 3],
}
impl DecideScratch {
    fn with_capacity() -> Self {
        Self {
            near: std::array::from_fn(|_| Vec::with_capacity(MAX_HISTORY)),
        }
    }
}
#[inline]
fn pack_cand(d: i64, recency: usize, slot: usize) -> u32 {
    debug_assert!((0..=32).contains(&d) && recency < MAX_HISTORY && slot < MAX_HISTORY);
    ((d as u32) << 22) | ((recency as u32) << 11) | (slot as u32)
}
#[inline]
fn unpack_slot(packed: u32) -> usize {
    (packed & 0x7ff) as usize
}
struct Model {
    price: Vec<i64>,
    rise: Vec<i64>,
    last_move: Vec<i64>,
    span: Vec<i64>,
    pressure: Vec<i64>,
    spread: Vec<i64>,
    size: Vec<i64>,
    age: Vec<i64>,
    day: Vec<i64>,
    net: Vec<i64>,
    stressed: Vec<i64>,
    head: usize,
    len: usize,
}
impl Default for Model {
    fn default() -> Self {
        Self {
            price: vec![0; MAX_HISTORY],
            rise: vec![0; MAX_HISTORY],
            last_move: vec![0; MAX_HISTORY],
            span: vec![0; MAX_HISTORY],
            pressure: vec![0; MAX_HISTORY],
            spread: vec![0; MAX_HISTORY],
            size: vec![0; MAX_HISTORY],
            age: vec![0; MAX_HISTORY],
            day: vec![0; MAX_HISTORY],
            net: vec![0; MAX_HISTORY],
            stressed: vec![0; MAX_HISTORY],
            head: 0,
            len: 0,
        }
    }
}
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Vote {
    n: usize,
    wins: usize,
    stress_sum: i64,
    worst: i64,
}
impl Vote {
    fn score_bp(&self) -> usize {
        10000 * (self.wins + 1) / (self.n + 2)
    }
    fn pass(&self) -> bool {
        self.n == K && self.score_bp() >= 9000
    }
    fn stress_ok(&self) -> bool {
        // Add one more instance of the worst stressed loss to the stress test.
        self.n == K && self.stress_sum + self.worst > 0
    }
    fn write_json(&self, out: &mut String) {
        out.push_str("{\"n\":");
        let _ = write!(out, "{}", self.n);
        out.push_str(",\"wins\":");
        let _ = write!(out, "{}", self.wins);
        out.push_str(",\"score_bp\":");
        if self.n == K {
            let _ = write!(out, "{}", self.score_bp());
        } else {
            out.push_str("null");
        }
        out.push_str(",\"stress_sum_p\":");
        let _ = write!(out, "{}", self.stress_sum);
        out.push_str(",\"extra_loss_p\":");
        let _ = write!(out, "{}", self.worst);
        out.push('}');
    }
    #[cfg(test)]
    fn json(&self) -> String {
        format!(
            r#"{{"n":{},"wins":{},"score_bp":{},"stress_sum_p":{},"extra_loss_p":{}}}"#,
            self.n,
            self.wins,
            if self.n == K {
                self.score_bp().to_string()
            } else {
                "null".into()
            },
            self.stress_sum,
            self.worst
        )
    }
}
impl Model {
    fn len(&self) -> usize {
        self.len
    }
    fn ring_idx(&self, logical: usize) -> usize {
        debug_assert!(logical <= self.len && logical < MAX_HISTORY);
        (self.head + logical) % MAX_HISTORY
    }
    fn newest_slot(&self, recency: usize) -> usize {
        debug_assert!(recency < self.len);
        (self.head + self.len - 1 - recency) % MAX_HISTORY
    }
    fn add(&mut self, s: Sample) {
        let slot = if self.len == MAX_HISTORY {
            let slot = self.ring_idx(0);
            self.head = (self.head + 1) % MAX_HISTORY;
            slot
        } else {
            let slot = self.ring_idx(self.len);
            self.len += 1;
            slot
        };
        self.price[slot] = s.x.price;
        self.rise[slot] = s.x.rise;
        self.last_move[slot] = s.x.last_move;
        self.span[slot] = s.x.span;
        self.pressure[slot] = s.x.pressure;
        self.spread[slot] = s.x.spread;
        self.size[slot] = s.x.size;
        self.age[slot] = s.x.age;
        self.day[slot] = s.day;
        self.net[slot] = s.net;
        self.stressed[slot] = s.stressed;
    }
    #[cfg(test)]
    fn pop_front(&mut self) -> Option<Sample> {
        if self.len == 0 {
            return None;
        }
        let sample = self.sample_at(0);
        self.head = (self.head + 1) % MAX_HISTORY;
        self.len -= 1;
        Some(sample)
    }
    #[cfg(test)]
    fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
    }
    #[cfg(test)]
    fn set_all_days(&mut self, d: i64) {
        for i in 0..self.len {
            let slot = self.ring_idx(i);
            self.day[slot] = d;
        }
    }
    #[cfg(test)]
    fn sample_net_mut(&mut self, logical: usize) -> &mut i64 {
        let slot = self.ring_idx(logical);
        &mut self.net[slot]
    }
    #[cfg(test)]
    fn sample_stressed_mut(&mut self, logical: usize) -> &mut i64 {
        let slot = self.ring_idx(logical);
        &mut self.stressed[slot]
    }
    #[cfg(test)]
    fn sample_at(&self, logical: usize) -> Sample {
        let slot = self.ring_idx(logical);
        Sample {
            x: Features {
                price: self.price[slot],
                rise: self.rise[slot],
                last_move: self.last_move[slot],
                span: self.span[slot],
                pressure: self.pressure[slot],
                spread: self.spread[slot],
                size: self.size[slot],
                age: self.age[slot],
            },
            day: self.day[slot],
            net: self.net[slot],
            stressed: self.stressed[slot],
        }
    }
    fn tally(&self, cands: &mut [u32]) -> Vote {
        cands.sort_unstable();
        let mut days = [(0i64, 0u8); K];
        let mut day_len = 0usize;
        let mut v = Vote::default();
        for &packed in cands.iter() {
            let slot = unpack_slot(packed);
            let d = self.day[slot];
            let mut found = None;
            for (i, &(kd, _)) in days[..day_len].iter().enumerate() {
                if kd == d {
                    found = Some(i);
                    break;
                }
            }
            let idx = match found {
                Some(i) => i,
                None => {
                    let i = day_len;
                    days[i] = (d, 0);
                    day_len += 1;
                    i
                }
            };
            if days[idx].1 >= 8 {
                continue;
            }
            days[idx].1 += 1;
            v.n += 1;
            let net = self.net[slot];
            let stressed = self.stressed[slot];
            v.wins += usize::from(net > 0);
            v.stress_sum += stressed;
            v.worst = v.worst.min(stressed);
            if v.n == K {
                break;
            }
        }
        v
    }
    fn decide_with_scratch(
        &self,
        x: Features,
        losses: u32,
        scratch: &mut DecideScratch,
    ) -> ([Vote; 3], &'static str) {
        for buf in &mut scratch.near {
            buf.clear();
        }
        for recency in 0..self.len {
            let slot = self.newest_slot(recency);
            if 100 * (self.price[slot] - x.price).abs() > x.price {
                continue;
            }
            let other = Features {
                price: self.price[slot],
                rise: self.rise[slot],
                last_move: self.last_move[slot],
                span: self.span[slot],
                pressure: self.pressure[slot],
                spread: self.spread[slot],
                size: self.size[slot],
                age: self.age[slot],
            };
            let dists = x.distances(other);
            for i in 0..3 {
                if dists[i] <= THRESH[i] {
                    scratch.near[i].push(pack_cand(dists[i], recency, slot));
                }
            }
        }
        let m = self.tally(&mut scratch.near[0]);
        let d = self.tally(&mut scratch.near[1]);
        let c = self.tally(&mut scratch.near[2]);
        let reason = if losses >= 2 {
            "TWO_LOSSES"
        } else if m.n < K || d.n < K || c.n < K {
            "INSUFFICIENT_HISTORY"
        } else if !m.pass() {
            "MOMENTUM_VETO"
        } else if !d.pass() {
            "DEPTH_VETO"
        } else if !c.stress_ok() {
            "COST_VETO"
        } else {
            "PAPER_ACCEPT"
        };
        ([m, d, c], reason)
    }
    #[allow(dead_code)]
    fn decide(&self, x: Features, losses: u32) -> ([Vote; 3], &'static str) {
        self.decide_with_scratch(x, losses, &mut DecideScratch::default())
    }
    #[cfg(test)]
    fn vote(&self, x: Features, index: usize) -> Vote {
        self.decide_with_scratch(x, 0, &mut DecideScratch::default()).0[index]
    }
}

struct Session {
    lab: Lab,
    window: VecDeque<Quote>,
    active: Option<Features>,
    outcomes: Vec<Sample>,
    scratch: DecideScratch,
    losses: u32,
    decisions: u32,
    approved: u32,
    worst_drawdown: i64,
    peak: i64,
}
impl Session {
    fn new(tick: i64) -> Result<Self, String> {
        Ok(Self {
            lab: Lab::new(Policy::Paper, tick)?,
            window: VecDeque::new(),
            active: None,
            outcomes: Vec::new(),
            scratch: DecideScratch::with_capacity(),
            losses: 0,
            decisions: 0,
            approved: 0,
            worst_drawdown: 0,
            peak: 0,
        })
    }
    fn process(
        &mut self,
        q: Quote,
        model: Option<&Model>,
        emit: &mut impl FnMut(String),
    ) -> Result<(), String> {
        let last = self.lab.last;
        let stale = q.now - q.source > 500;
        let duplicate = last.is_some_and(|p| {
            (q.source, q.bid, q.ask, q.bq, q.aq) == (p.source, p.bid, p.ask, p.bq, p.aq)
        }) && !stale;
        if stale || last.is_some_and(|p| q.now - p.now > 500) {
            self.window.clear()
        }
        if !duplicate && !stale {
            if self.window.len() == 3 {
                self.window.pop_front();
            }
            self.window.push_back(q);
        }
        let before = self.lab.held;
        let closed = self.lab.closed;
        let tick = self.lab.tick;
        let action = self.lab.step_outcome_filtered(q, || {
            let x = Features::new(&self.window, tick);
            self.decisions += 1;
            if let Some(m) = model {
                let ([momentum, depth, cost], reason) =
                    m.decide_with_scratch(x, self.losses, &mut self.scratch);
                let mut record = format!(
                    concat!(
                        r#"{{"type":"decision","now_ms":{},"ask_p":{},"rise_ticks":{},"span_ms":{},"#,
                        r#""imbalance_pct":{},"spread_ticks":{},"momentum":"#
                    ),
                    q.now, x.price, x.rise, x.span, x.pressure, x.spread
                );
                momentum.write_json(&mut record);
                record.push_str(",\"depth\":");
                depth.write_json(&mut record);
                record.push_str(",\"cost\":");
                cost.write_json(&mut record);
                let _ = write!(record, ",\"reason\":\"{}\"}}", reason);
                emit(record);
                if reason != "PAPER_ACCEPT" { return false }
            }
            self.approved += 1;
            self.active = Some(x);
            true
        })?;
        if let (Some((buy, _)), None) = (before, self.lab.held) {
            let x = self.active.take().ok_or("unmatched decision")?;
            let net = self.lab.closed - closed;
            // Reprice a filled pair one tick worse on each side, including changed fees.
            let stressed = super::pnl(buy + tick, (q.bid - tick).max(tick));
            self.outcomes.push(Sample {
                x,
                day: day(q.now),
                net,
                stressed,
            });
            self.losses += u32::from(net < 0);
            self.peak = self.peak.max(self.lab.closed);
            self.worst_drawdown = self.worst_drawdown.max(self.peak - self.lab.closed);
        }
        if model.is_some() && action.should_emit_event() {
            emit(format!(
                r#"{{"type":"event","now_ms":{},"action":"{}"}}"#,
                q.now, action
            ));
        }
        Ok(())
    }
    fn complete(&self) -> bool {
        self.lab.pending.is_none() && self.lab.held.is_none()
    }
    fn summary(&self, tag: &str) -> String {
        let wins = self.outcomes.iter().filter(|s| s.net > 0).count();
        let total = self.outcomes.len();
        let mut rate = "null".to_string();
        let mut ret = "null".to_string();
        if self.complete() {
            if let Some(bp) = (wins * 10000).checked_div(total) {
                rate = bp.to_string();
            }
            ret = format!("{:.6}", self.lab.closed as f64 * 100.0 / 5_000_000.0);
        }
        format!(
            r#"{{"type":"summary","policy":"{}","flat":{},"locked":{},"candidates":{},"approved":{},"closed":{},"wins":{},"losses":{},"win_rate_bp":{},"net_p":{},"return_pct":{},"closed_drawdown_p":{},"loss_pause":{}}}"#,
            tag,
            self.complete(),
            self.lab.blocked,
            self.decisions,
            self.approved,
            total,
            wins,
            self.losses,
            rate,
            self.lab.closed,
            ret,
            self.worst_drawdown,
            tag == "agents" && self.losses >= 2
        )
    }
}

fn read_session(
    mut reader: impl BufRead,
    after_day: Option<i64>,
    mut visit: impl FnMut(Quote) -> Result<(), String>,
) -> Result<i64, String> {
    let mut buf = Vec::new();
    let mut row = 0;
    let mut session_day = None;
    loop {
        buf.clear();
        if reader
            .by_ref()
            .take(257)
            .read_until(b'\n', &mut buf)
            .map_err(|_| "read error")?
            == 0
        {
            break;
        }
        if buf.len() > 256 {
            return Err("line too long".into());
        }
        let line = std::str::from_utf8(&buf)
            .map_err(|_| "invalid UTF8")?
            .trim_end();
        row += 1;
        if row == 1 {
            if line != HEADER {
                return Err("invalid header".into());
            }
            continue;
        }
        let q = Quote::parse(line).map_err(|e| format!("row {row}: {e}"))?;
        let d = day(q.now);
        if d != day(q.source)
            || after_day.is_some_and(|x| d <= x)
            || session_day.is_some_and(|x| x != d)
        {
            return Err("each file must be one strictly later IST day".into());
        }
        session_day = Some(d);
        visit(q).map_err(|e| format!("row {row}: {e}"))?;
    }
    session_day.ok_or("empty session".into())
}

/// One stock and tick per folder. Files are sorted by name but dates are checked from the records.
pub struct Committee {
    model: Model,
    latest: Option<i64>,
    tick: i64,
}
impl Committee {
    pub fn train(folder: &Path, tick: i64) -> Result<Self, String> {
        let mut files = Vec::new();
        for entry in std::fs::read_dir(folder).map_err(|_| "cannot read history directory")? {
            let p = entry.map_err(|_| "invalid directory entry")?.path();
            if p.extension().and_then(|s| s.to_str()) == Some("csv") {
                if p.is_symlink() || !p.is_file() {
                    return Err("regular CSV files only".into());
                }
                files.push(p);
            }
        }
        files.sort();
        let mut c = Self {
            model: Model::default(),
            latest: None,
            tick,
        };
        for (i, p) in files.iter().enumerate() {
            let file = std::fs::File::open(p).map_err(|_| "cannot open history")?;
            c.learn(std::io::BufReader::new(file))
                .map_err(|e| format!("history file {}: {e}", i + 1))?;
        }
        Ok(c)
    }
    /// Tick size in paise this committee was trained and evaluated with.
    pub fn tick(&self) -> i64 {
        self.tick
    }
    /// Number of closed training outcomes retained by the nearest-neighbour model.
    pub fn samples(&self) -> usize {
        self.model.len()
    }
    fn learn(&mut self, reader: impl BufRead) -> Result<(), String> {
        let mut baseline = Session::new(self.tick)?;
        let date = read_session(reader, self.latest, |q| {
            baseline.process(q, None, &mut |_| {})
        })?;
        if !baseline.complete() {
            return Err("unresolved training session".into());
        }
        for s in baseline.outcomes {
            self.model.add(s);
        }
        self.latest = Some(date);
        Ok(())
    }
    pub fn evaluate(
        &self,
        input: impl BufRead,
        mut emit: impl FnMut(String),
    ) -> Result<(), String> {
        let mut baseline = Session::new(self.tick)?;
        let mut filtered = Session::new(self.tick)?;
        emit(format!(
            r#"{{"type":"run","mode":"SIMULATION_ONLY","samples":{},"tick_p":{},"shares":{}}}"#,
            self.model.len(),
            self.tick,
            N
        ));
        read_session(input, self.latest, |q| {
            baseline.process(q, None, &mut |_| {})?;
            filtered.process(q, Some(&self.model), &mut emit)
        })?;
        emit(baseline.summary("baseline"));
        emit(filtered.summary("agents"));
        if !baseline.complete() || !filtered.complete() {
            return Err("UNRESOLVED: no paired performance comparison".into());
        }
        emit(r#"{"type":"end","status":"COMPLETE"}"#.into());
        Ok(())
    }
}
