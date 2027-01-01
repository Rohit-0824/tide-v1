use super::*;

fn features() -> Features {
    Features {
        price: 10000,
        rise: 2,
        last_move: 1,
        span: 200,
        pressure: 50,
        spread: 1,
        size: 100,
        age: 0,
    }
}
fn trained() -> Committee {
    let mut model = Model::default();
    for i in 0..40 {
        model.add(Sample {
            x: features(),
            day: i / 8 - 5,
            net: 1080,
            stressed: 880,
        })
    }
    Committee {
        model,
        tick: 1,
        latest: Some(-1),
    }
}
const TRACE: &str = include_str!("../../fixtures/rounds.csv");
fn trace(c: &Committee, s: &str) -> String {
    let mut a = Vec::new();
    c.evaluate(s.as_bytes(), |r| a.push(r)).unwrap();
    a.join("\n")
}
#[test]
fn sparse_history_abstains_and_no_fake_rate() {
    let mut c = trained();
    assert!(c.model.pop_front().is_some());
    let report = trace(&c, TRACE);
    assert!(report.contains("INSUFFICIENT_HISTORY"));
    assert!(report.contains(r#""win_rate_bp":null"#));
    assert!(!report.contains("PAPER_ACCEPT"));
}
#[test]
fn one_day_cannot_supply_all_votes() {
    let mut c = trained();
    c.model.set_all_days(0);
    assert_eq!(c.model.vote(features(), 0).n, 8);
    assert_eq!(c.model.decide(features(), 0).1, "INSUFFICIENT_HISTORY");
}
#[test]
fn adverse_price_move_outside_neighbourhood() {
    let mut x = features();
    x.price = 12000;
    assert_eq!(trained().model.decide(x, 0).1, "INSUFFICIENT_HISTORY")
}
#[test]
fn distinct_depth_veto() {
    let mut c = trained();
    for i in 0..40 {
        let mut x = features();
        x.span = 700;
        c.model.add(Sample {
            x,
            day: i / 8,
            net: -1,
            stressed: -201,
        });
    }
    let (v, reason) = c.model.decide(features(), 0);
    assert!(v[0].pass() && v[2].stress_ok());
    assert_eq!(reason, "DEPTH_VETO");
}
#[test]
fn momentum_veto_and_exact_boundary() {
    let mut c = trained();
    for i in 0..3 {
        *c.model.sample_net_mut(i) = -20;
        *c.model.sample_stressed_mut(i) = -220;
    }
    assert_eq!(c.model.decide(features(), 0).1, "PAPER_ACCEPT");
    *c.model.sample_net_mut(3) = -20;
    assert_eq!(c.model.decide(features(), 0).1, "MOMENTUM_VETO");
}
#[test]
fn tail_loss_overrides_high_scores() {
    let mut c = trained();
    *c.model.sample_net_mut(0) = -20000;
    *c.model.sample_stressed_mut(0) = -20200;
    let (v, reason) = c.model.decide(features(), 0);
    assert!(v[0].pass() && v[1].pass() && v[2].stress_sum > 0);
    assert_eq!(reason, "COST_VETO");
}
#[test]
fn training_uses_closed_net_and_checks_prior_days() {
    let mut c = trained();
    c.model.clear();
    c.learn(TRACE.as_bytes()).unwrap();
    assert_eq!(c.model.sample_at(0).net, 1080);
    assert_eq!(c.model.sample_at(1).net, -3613);
    assert!(c.learn(TRACE.as_bytes()).is_err());
    assert!(c.evaluate(TRACE.as_bytes(), |_| {}).is_err());
    assert_eq!(c.model.len(), 2);
}
#[test]
fn unfinished_session_not_used() {
    let mut c = trained();
    let partial = TRACE.lines().take(5).collect::<Vec<_>>().join("\n");
    assert!(c.learn(partial.as_bytes()).is_err());
    assert_eq!(c.model.len(), 40);
    assert!(c.evaluate(partial.as_bytes(), |_| {}).is_err());
}
#[test]
fn replay_deterministic_stops_always_fire() {
    let c = trained();
    let a = trace(&c, TRACE);
    assert!(a.contains("SELL Stop") && a.contains("SELL Target"));
    assert!(a.contains(r#""net_p":-2533"#));
    assert_eq!(a, trace(&c, TRACE));
}
#[test]
fn no_lookahead() {
    let c = trained();
    let a = trace(&c, TRACE);
    let b = trace(&c, &TRACE.replace("10038,10039", "9990,9991"));
    assert_eq!(a.lines().nth(1), b.lines().nth(1));
    assert_ne!(a, b);
}
#[test]
fn two_losses_disable_more_entries() {
    let c = trained();
    let a = TRACE.trim_end().replace("10038,10039", "9990,9991");
    let s=format!("{a}\n8000,8000,9997,9998,300,100\n8100,8100,9998,9999,300,100\n8200,8200,9999,10000,300,100\n8300,8300,9999,10000,300,100\n8400,8400,10038,10039,300,100\n8500,8500,10038,10039,300,100");
    assert!(trace(&c, &s).contains("TWO_LOSSES"))
}
#[test]
fn outside_session_is_invalid() {
    let s = format!("{}\n86400000,86400000,9999,10000,300,100", TRACE.trim_end());
    assert!(trained()
        .evaluate(s.as_bytes(), |_| {})
        .unwrap_err()
        .contains("IST day"));
}
struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 11
    }
    fn range(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}
fn random_features(rng: &mut Lcg) -> Features {
    Features {
        price: 10_000 + rng.range(101) as i64 - 50,
        rise: rng.range(3) as i64,
        last_move: rng.range(2) as i64,
        span: rng.range(5) as i64 * 10,
        pressure: 45 + rng.range(11) as i64,
        spread: rng.range(2) as i64,
        size: rng.range(201) as i64,
        age: rng.range(101) as i64,
    }
}
fn oracle(model: &Model) -> std::collections::VecDeque<Sample> {
    let mut past = std::collections::VecDeque::with_capacity(MAX_HISTORY);
    for i in 0..model.len() {
        past.push_back(model.sample_at(i));
    }
    past
}
fn naive_decide(
    past: &std::collections::VecDeque<Sample>,
    x: Features,
    losses: u32,
) -> ([Vote; 3], &'static str) {
    let vote = |index: usize| -> Vote {
        let mut near: Vec<(i64, usize, Sample)> = Vec::new();
        for (recency, s) in past.iter().rev().enumerate() {
            if 100 * (s.x.price - x.price).abs() > x.price {
                continue;
            }
            let d = x.distances(s.x)[index];
            if d <= [25, 20, 32][index] {
                near.push((d, recency, *s));
            }
        }
        near.sort_unstable_by_key(|(d, r, _)| (*d, *r));
        let mut days = std::collections::BTreeMap::new();
        let mut v = Vote::default();
        for (_, _, s) in near {
            let count = days.entry(s.day).or_insert(0u8);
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
    };
    let [m, d, c] = [vote(0), vote(1), vote(2)];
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
#[test]
fn decide_with_scratch_matches_naive_oracle() {
    let mut rng = Lcg(0x05b5_a9e1_2345_6789);
    let mut model = Model::default();
    for _ in 0..(MAX_HISTORY + 37) {
        model.add(Sample {
            x: random_features(&mut rng),
            day: 1 + rng.range(5) as i64,
            net: rng.range(301) as i64 - 120,
            stressed: rng.range(351) as i64 - 180,
        });
    }
    assert_eq!(model.len(), MAX_HISTORY);
    let past = oracle(&model);
    let mut scratch = DecideScratch::with_capacity();
    for i in 0..600 {
        let x = random_features(&mut rng);
        let losses = (i % 4) as u32;
        let got = model.decide_with_scratch(x, losses, &mut scratch);
        let want = naive_decide(&past, x, losses);
        assert_eq!(got, want, "query {i} diverged");
    }
}
#[test]
fn parity_day_cap_ties_zero_worst_and_wraparound() {
    let mut model = Model::default();
    for i in 0..(MAX_HISTORY + 25) {
        model.add(Sample {
            x: features(),
            day: if i >= MAX_HISTORY - 100 { 5 } else { 1 + i as i64 % 4 },
            net: 100 + i as i64 % 7,
            stressed: 50 + i as i64 % 5,
        });
    }
    assert_eq!(model.len(), MAX_HISTORY);
    let past = oracle(&model);
    let mut scratch = DecideScratch::default();
    for losses in 0..3 {
        let want = naive_decide(&past, features(), losses);
        let got = model.decide_with_scratch(features(), losses, &mut scratch);
        assert_eq!(got, want);
        assert_eq!(got.1, if losses >= 2 { "TWO_LOSSES" } else { "PAPER_ACCEPT" });
        assert!(got.0.iter().all(|v| v.n == K && v.wins == K && v.worst == 0));
    }
}
#[test]
fn write_json_is_byte_identical_to_legacy_format() {
    let cases = [
        Vote { n: 0, wins: 0, stress_sum: 0, worst: 0 },
        Vote { n: 8, wins: 3, stress_sum: 120, worst: -220 },
        Vote { n: K, wins: 0, stress_sum: -1000, worst: -5000 },
        Vote { n: K, wins: K, stress_sum: 35_200, worst: 0 },
        Vote { n: K, wins: 36, stress_sum: 28_000, worst: -88 },
    ];
    for v in cases {
        let mut out = String::new();
        v.write_json(&mut out);
        assert_eq!(out, v.json());
    }
    let mut out = String::new();
    Vote { n: K, wins: 36, stress_sum: 28_000, worst: -88 }.write_json(&mut out);
    assert_eq!(
        out,
        r#"{"n":40,"wins":36,"score_bp":8809,"stress_sum_p":28000,"extra_loss_p":-88}"#
    );
}
#[test]
fn committee_exposes_tick_and_samples_for_batch() {
    let c = trained();
    assert_eq!(c.tick(), 1);
    assert_eq!(c.samples(), 40);
    assert!(trace(&c, TRACE).contains(r#""samples":40"#));
}
