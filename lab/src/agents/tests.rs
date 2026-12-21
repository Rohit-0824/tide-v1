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
    c.model.past.pop_front();
    let report = trace(&c, TRACE);
    assert!(report.contains("INSUFFICIENT_HISTORY"));
    assert!(report.contains(r#""win_rate_bp":null"#));
    assert!(!report.contains("PAPER_ACCEPT"));
}
#[test]
fn one_day_cannot_supply_all_votes() {
    let mut c = trained();
    for s in &mut c.model.past {
        s.day = 0;
    }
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
    for s in c.model.past.iter_mut().take(3) {
        s.net = -20;
        s.stressed = -220;
    }
    assert_eq!(c.model.decide(features(), 0).1, "PAPER_ACCEPT");
    c.model.past[3].net = -20;
    assert_eq!(c.model.decide(features(), 0).1, "MOMENTUM_VETO");
}
#[test]
fn tail_loss_overrides_high_scores() {
    let mut c = trained();
    c.model.past[0].net = -20000;
    c.model.past[0].stressed = -20200;
    let (v, reason) = c.model.decide(features(), 0);
    assert!(v[0].pass() && v[1].pass() && v[2].stress_sum > 0);
    assert_eq!(reason, "COST_VETO");
}
#[test]
fn training_uses_closed_net_and_checks_prior_days() {
    let mut c = trained();
    c.model.past.clear();
    c.learn(TRACE.as_bytes()).unwrap();
    assert_eq!(c.model.past[0].net, 1080);
    assert_eq!(c.model.past[1].net, -3613);
    assert!(c.learn(TRACE.as_bytes()).is_err());
    assert!(c.evaluate(TRACE.as_bytes(), |_| {}).is_err());
    assert_eq!(c.model.past.len(), 2);
}
#[test]
fn unfinished_session_not_used() {
    let mut c = trained();
    let partial = TRACE.lines().take(5).collect::<Vec<_>>().join("\n");
    assert!(c.learn(partial.as_bytes()).is_err());
    assert_eq!(c.model.past.len(), 40);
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
