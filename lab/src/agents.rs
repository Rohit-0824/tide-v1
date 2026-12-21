//! Frozen local nearest-neighbour models. Only the entry filter calls these.
use super::{Lab, Policy, Quote, HEADER, N};
#[cfg(test)]
mod tests;
use std::collections::{BTreeMap, VecDeque};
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
#[derive(Default)]
struct Model {
    past: VecDeque<Sample>,
}
#[derive(Default, Debug)]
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
    fn add(&mut self, s: Sample) {
        if self.past.len() == MAX_HISTORY {
            self.past.pop_front();
        }
        self.past.push_back(s);
    }
    fn vote(&self, x: Features, index: usize) -> Vote {
        let mut near = Vec::new();
        for (recency, s) in self.past.iter().rev().enumerate() {
            if 100 * (s.x.price - x.price).abs() > x.price {
                continue;
            }
            let d = x.distances(s.x)[index];
            if d <= [25, 20, 32][index] {
                near.push((d, recency, s));
            }
        }
        near.sort_unstable_by_key(|(d, r, _)| (*d, *r));
        let mut days = BTreeMap::new();
        let mut v = Vote::default();
        for (_, _, s) in near {
            let count = days.entry(s.day).or_insert(0);
            if *count >= 8 {
                continue;
            }
            *count += 1;
            v.n += 1;
            v.wins += usize::from(s.net > 0);
            v.stress_sum += s.stressed;
            v.worst = v.worst.min(s.stressed);
            if v.n == K {
                break;
            }
        }
        v
    }
    fn decide(&self, x: Features, losses: u32) -> ([Vote; 3], &'static str) {
        let [m, d, c] = std::array::from_fn(|i| self.vote(x, i));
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
}

struct Session {
    lab: Lab,
    window: VecDeque<Quote>,
    active: Option<Features>,
    outcomes: Vec<Sample>,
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
        let action = self.lab.step_filtered(q, || {
            let x = Features::new(&self.window, tick);
            self.decisions += 1;
            if let Some(m) = model {
                let ([momentum, depth, cost], reason) = m.decide(x, self.losses);
                let record = format!(
                    concat!(
                        r#"{{"type":"decision","now_ms":{},"ask_p":{},"rise_ticks":{},"span_ms":{},"#,
                        r#""imbalance_pct":{},"spread_ticks":{},"momentum":{},"depth":{},"#,
                        r#""cost":{},"reason":"{}"}}"#
                    ),
                    q.now, x.price, x.rise, x.span, x.pressure, x.spread,
                    momentum.json(), depth.json(), cost.json(), reason
                );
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
        if model.is_some()
            && (action.starts_with("BUY")
                || action.starts_with("SELL")
                || action.starts_with("EXIT")
                || matches!(action.as_str(), "STALE" | "RETRY_EXIT"))
        {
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
            self.model.past.len(),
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
