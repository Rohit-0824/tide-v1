use tide_lab::{fees, Lab, Policy, Quote};
const SERIES: &str = include_str!("../fixtures/rounds.csv");
fn feed(lab: &mut Lab, line: &str) -> String {
    lab.step(Quote::parse(line).unwrap()).unwrap()
}
fn run(n: usize, policy: Policy) -> Lab {
    let mut lab = Lab::new(policy, 1).unwrap();
    for l in SERIES.lines().skip(1).take(n) {
        feed(&mut lab, l);
    }
    lab
}
#[test]
fn costs() {
    assert_eq!(fees(10_000, 10_010, 100), Some(2716));
    assert_eq!(fees(10_000, 10_038, 100), Some(2720));
    // INR (40 + 6.14) * 1.18 + 0.20 + 3 + 25 = 82.6452.
    assert_eq!(fees(100_000, 100_000, 100), Some(8265));
    assert_eq!(fees(-1, 1, 1), None);
}
#[test]
fn certainty() {
    assert_eq!(
        run(13, Policy::Certainty).report(),
        "state=FLAT entries=0 closed_net_p=0 locked=false"
    )
}
#[test]
fn round_trips() {
    assert_eq!(
        run(7, Policy::Paper).report(),
        "state=FLAT entries=1 closed_net_p=1080 locked=false"
    );
    assert_eq!(
        run(13, Policy::Paper).report(),
        "state=FLAT entries=2 closed_net_p=-2533 locked=false"
    )
}
#[test]
fn boundary() {
    let mut l = run(4, Policy::Paper);
    assert_eq!(feed(&mut l, "400,400,10037,10038,250,100"), "HOLD");
    assert_eq!(
        feed(&mut l, "500,500,10038,10039,250,100"),
        "EXIT_INTENT Target"
    );
    assert_eq!(feed(&mut l, "600,600,10035,10036,250,100"), "HOLD");
    assert!(l.report().contains("UNRESOLVED"))
}
#[test]
fn no_same_frame_fill() {
    let mut l = run(3, Policy::Paper);
    assert_eq!(feed(&mut l, "210,210,9999,10000,300,100"), "LATENCY");
    assert_eq!(feed(&mut l, "250,250,9998,9999,300,100"), "BUY_MISSED")
}
#[test]
fn stale_gap_and_duplicate() {
    let mut l = run(3, Policy::Paper);
    assert_eq!(feed(&mut l, "220,200,9999,10000,300,100"), "DUPLICATE");
    assert_eq!(feed(&mut l, "899,300,9999,10000,300,100"), "STALE");
    assert_eq!(feed(&mut l, "999,999,10000,10001,300,100"), "WAIT_RISE");
    let mut open = run(4, Policy::Paper);
    assert_eq!(
        feed(&mut open, "900,900,10000,10001,300,100"),
        "EXIT_INTENT Loss"
    );
    assert!(open.report().contains("locked=true"))
}
#[test]
fn rejects() {
    assert!(Quote::parse("2,3,1,2,3,4").is_err());
    assert!(Quote::parse("3,1,1,1,3,4").is_err());
    assert!(Quote::parse("3,1,1,2,0,4").is_err());
    assert!(Lab::new(Policy::Paper, 5)
        .unwrap()
        .step(Quote::parse("3,1,1,2,3,4").unwrap())
        .is_err());
    assert!(run(3, Policy::Paper)
        .step(Quote::parse("50,50,1,2,3,4").unwrap())
        .is_err())
}
#[test]
fn gates() {
    for (row, why) in [
        ("200,200,9999,10000,101,100", "WEAK_DEPTH"),
        ("200,200,9999,10002,300,100", "SPREAD_OR_SIZE"),
        ("200,200,11999,12000,300,100", "RISK_CAP"),
        ("200,200,9997,9998,300,100", "WAIT_RISE"),
    ] {
        assert_eq!(feed(&mut run(2, Policy::Paper), row), why)
    }
    assert_eq!(
        feed(&mut run(3, Policy::Paper), "451,451,9999,10000,300,100"),
        "BUY_MISSED"
    )
}
#[test]
fn loss_and_shallow_exit() {
    let mut l = run(4, Policy::Paper);
    assert_eq!(feed(&mut l, "400,400,9900,9901,1,1"), "EXIT_INTENT Loss");
    assert_eq!(feed(&mut l, "500,500,9900,9901,1,1"), "RETRY_EXIT");
    assert!(feed(&mut l, "600,600,9900,9901,100,1").starts_with("SELL Loss"));
    assert!(l.report().contains("locked=true"))
}
#[test]
fn time_exit() {
    let mut l = run(4, Policy::Paper);
    for t in (800..5300).step_by(500) {
        assert_eq!(feed(&mut l, &format!("{t},{t},9999,10000,300,100")), "HOLD");
    }
    assert_eq!(
        feed(&mut l, "5300,5300,9999,10000,300,100"),
        "EXIT_INTENT Time"
    )
}
