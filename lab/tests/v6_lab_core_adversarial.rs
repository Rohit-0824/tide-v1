#![forbid(unsafe_code)]
//! QH-10J adversarial contract tests for the lab core (`lab/src/lib.rs`) on
//! base commit 62494a85cf71dae96f65e257a3a14699cd2f82f3.
//!
//! Every expected value below is hand-derived from the public API and source
//! behavior of the base commit. `lab/src/lib.rs:NN` comments pin base-commit
//! line numbers for sharp edges and boundary semantics; no private production
//! helper is called and no production code is modified.

use tide_lab::{fees, Lab, Policy, Quote, ENGINE_VERSION, HEADER};

const SERIES: &str = include_str!("../fixtures/rounds.csv");
const EXPECTED: &str = include_str!("../fixtures/expected.txt");
const N: i64 = 100;

fn quote(now: i64, source: i64, bid: i64, ask: i64, bq: i64, aq: i64) -> Quote {
    match Quote::new_validated(now, source, bid, ask, bq, aq) {
        Ok(q) => q,
        Err(e) => panic!("invalid test quote ({now},{source},{bid},{ask},{bq},{aq}): {e}"),
    }
}

fn paper(tick: i64) -> Lab {
    Lab::new(Policy::Paper, tick).unwrap()
}

fn step_row(lab: &mut Lab, now: i64, bid: i64, ask: i64) -> String {
    lab.step(quote(now, now, bid, ask, 300, 100)).unwrap()
}

fn step_all(lab: &mut Lab, quotes: &[Quote]) -> Vec<String> {
    quotes.iter().map(|&q| lab.step(q).unwrap()).collect()
}

fn run_quotes(policy: Policy, tick: i64, quotes: &[Quote]) -> (Lab, Vec<String>) {
    let mut lab = Lab::new(policy, tick).unwrap();
    let messages = step_all(&mut lab, quotes);
    (lab, messages)
}

fn snapshot(lab: &Lab) -> (String, u32, i64, bool, bool) {
    (
        lab.report(),
        lab.entries(),
        lab.closed_net_paise(),
        lab.is_blocked(),
        lab.has_open_exposure(),
    )
}

fn base_intent_quotes() -> Vec<Quote> {
    vec![
        quote(0, 0, 9997, 9998, 300, 100),
        quote(100, 100, 9998, 9999, 300, 100),
        quote(200, 200, 9999, 10000, 300, 100),
    ]
}

fn held_quotes() -> Vec<Quote> {
    let mut rows = base_intent_quotes();
    rows.push(quote(300, 300, 9999, 10000, 300, 100));
    rows
}

fn target_armed_quotes() -> Vec<Quote> {
    let mut rows = held_quotes();
    rows.push(quote(400, 400, 10038, 10039, 300, 100));
    rows
}

fn gate_quotes(bid: i64, ask: i64, bq: i64, aq: i64) -> Vec<Quote> {
    vec![
        quote(0, 0, bid - 2, ask, bq, aq),
        quote(100, 100, bid - 1, ask, bq, aq),
        quote(200, 200, bid, ask, bq, aq),
    ]
}

fn fixture_quotes() -> Vec<Quote> {
    SERIES
        .lines()
        .skip(1)
        .map(|line| Quote::parse(line).unwrap())
        .collect()
}

#[test]
fn header_and_engine_version_match_fixture_contract() {
    assert_eq!(HEADER, "now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty");
    assert_eq!(SERIES.lines().next(), Some(HEADER));
    assert_eq!(ENGINE_VERSION, env!("CARGO_PKG_VERSION"));
    assert!(!ENGINE_VERSION.is_empty());
}

#[test]
fn quote_parse_and_new_validated_preserve_valid_boundary_fields() {
    let min = Quote::parse("0,0,1,2,1,1").unwrap();
    assert_eq!(
        (
            min.now_ms(),
            min.source_ms(),
            min.bid_paise(),
            min.ask_paise(),
            min.bid_qty(),
            min.ask_qty()
        ),
        (0, 0, 1, 2, 1, 1)
    );

    let max = Quote::parse("4000000000000,4000000000000,99999999,100000000,1000000000,1000000000")
        .unwrap();
    assert_eq!(
        (
            max.now_ms(),
            max.source_ms(),
            max.bid_paise(),
            max.ask_paise(),
            max.bid_qty(),
            max.ask_qty()
        ),
        (
            4_000_000_000_000,
            4_000_000_000_000,
            99_999_999,
            100_000_000,
            1_000_000_000,
            1_000_000_000
        )
    );

    let zero_source = Quote::new_validated(
        4_000_000_000_000,
        0,
        99_999_999,
        100_000_000,
        1,
        1_000_000_000,
    )
    .unwrap();
    assert_eq!(zero_source.now_ms(), 4_000_000_000_000);
    assert_eq!(zero_source.source_ms(), 0);
    assert_eq!(zero_source.bid_paise(), 99_999_999);
    assert_eq!(zero_source.ask_paise(), 100_000_000);
    assert_eq!(zero_source.bid_qty(), 1);
    assert_eq!(zero_source.ask_qty(), 1_000_000_000);

    // Rust's i64 FromStr accepts a leading '+', leading zeros, and "-0"
    // (lab/src/lib.rs:50-54).
    let plus = Quote::parse("0,0,+1,+2,+1,+1").unwrap();
    assert_eq!(
        (
            plus.bid_paise(),
            plus.ask_paise(),
            plus.bid_qty(),
            plus.ask_qty()
        ),
        (1, 2, 1, 1)
    );
    let zeros = Quote::parse("0000,0000,00001,00002,00001,00001").unwrap();
    assert_eq!(
        (
            zeros.now_ms(),
            zeros.source_ms(),
            zeros.bid_paise(),
            zeros.ask_paise(),
            zeros.bid_qty(),
            zeros.ask_qty()
        ),
        (0, 0, 1, 2, 1, 1)
    );
    let neg_zero = Quote::parse("0,-0,1,2,1,1").unwrap();
    assert_eq!(neg_zero.source_ms(), 0);
}

#[test]
fn quote_validation_rejects_every_out_of_bound_field() {
    let cases: &[(i64, i64, i64, i64, i64, i64)] = &[
        (-1, 0, 1, 2, 1, 1),
        (0, -1, 1, 2, 1, 1),
        (0, 1, 1, 2, 1, 1), // source > now
        (4_000_000_000_001, 4_000_000_000_001, 1, 2, 1, 1),
        (i64::MAX, i64::MAX, 1, 2, 1, 1),
        (i64::MIN, i64::MIN, 1, 2, 1, 1),
        (0, 0, 0, 2, 1, 1),
        (0, 0, -1, 2, 1, 1),
        (0, 0, 1, 1, 1, 1), // ask == bid
        (0, 0, 2, 1, 1, 1), // ask < bid
        (0, 0, 1, 100_000_001, 1, 1),
        (0, 0, 100_000_000, 100_000_001, 1, 1),
        (0, 0, 1, 2, 0, 1),
        (0, 0, 1, 2, -1, 1),
        (0, 0, 1, 2, 1_000_000_001, 1),
        (0, 0, 1, 2, 1, 0),
        (0, 0, 1, 2, 1, -1),
        (0, 0, 1, 2, 1, 1_000_000_001),
    ];
    for &(now, source, bid, ask, bq, aq) in cases {
        assert_eq!(
            Quote::new_validated(now, source, bid, ask, bq, aq).err(),
            Some("invalid book or future timestamp"),
            "new_validated input {now},{source},{bid},{ask},{bq},{aq}"
        );
        let line = format!("{now},{source},{bid},{ask},{bq},{aq}");
        assert_eq!(
            Quote::parse(&line).err(),
            Some("invalid book or future timestamp"),
            "line {line:?}"
        );
    }

    // Lexing failures are reported separately as "bad integer" before validation
    // (lab/src/lib.rs:50-66, 85).
    assert_eq!(
        Quote::parse("9223372036854775808,0,1,2,1,1").err(),
        Some("bad integer")
    );
    assert_eq!(
        Quote::parse("0,0,1,2,1,-9223372036854775809").err(),
        Some("bad integer")
    );
    assert_eq!(
        Quote::parse("0,0,1,2,1,-9223372036854775808").err(),
        Some("invalid book or future timestamp")
    );
}

#[test]
fn quote_parse_rejects_malformed_shape_whitespace_and_overflow_tokens() {
    let bad_int = "bad integer";
    let bad_book = "invalid book or future timestamp";
    let cases: &[(&str, &str)] = &[
        ("", bad_int),
        (" ", bad_int),
        (",", bad_int),
        (",,,,,", bad_int),
        ("0", bad_int),
        ("0,0,1,2", bad_int),
        ("0,0,1,2,1", bad_int),
        ("0,0,1,2,1,", bad_int), // sixth field is empty -> bad integer
        ("0,0,,2,1,1", bad_int),
        (",0,1,2,1,1", bad_int),
        ("0,0,1,2,1,1,0", bad_book), // seventh field rejected (lib.rs:63-65)
        ("0,0,1,2,1,1,", bad_book),
        ("0,0,1,2,1,1, ", bad_book),
        ("0,0,1,2,1,1,extra", bad_book),
        // parse never trims whitespace; callers such as main.rs trim their input.
        (" 0,0,1,2,1,1", bad_int),
        ("\t0,0,1,2,1,1", bad_int),
        ("0, 0,1,2,1,1", bad_int),
        ("0,0, 1,2,1,1", bad_int),
        ("0,0,1,2,1, 1", bad_int),
        ("0,0,1,2,1,1 ", bad_int),
        ("0,0,1,2,1,1\n", bad_int),
        ("0,0,1,2,1,1\r", bad_int),
        ("0,0,1,2,1,1\r\n", bad_int),
        // Non-integer tokens.
        ("0,0,1.0,2,1,1", bad_int),
        ("0,0,1e3,2,1,1", bad_int),
        ("0,0,0x1,2,1,1", bad_int),
        ("0,0,1,2,1,1.0", bad_int),
        ("0,0,1,2,1_0,1", bad_int),
        ("NaN,0,1,2,1,1", bad_int),
        ("inf,0,1,2,1,1", bad_int),
        // i64 overflow tokens fail parsing; i64::MIN parses and fails bounds.
        ("9223372036854775808,0,1,2,1,1", bad_int),
        ("0,9223372036854775808,1,2,1,1", bad_int),
        ("0,0,9223372036854775808,2,1,1", bad_int),
        ("0,0,1,2,1,9223372036854775808", bad_int),
        ("0,0,1,2,1,-9223372036854775809", bad_int),
        ("0,0,1,2,1,-9223372036854775808", bad_book),
        ("999999999999999999999999999999,0,1,2,1,1", bad_int),
    ];
    for &(line, expected) in cases {
        assert_eq!(Quote::parse(line).err(), Some(expected), "line {line:?}");
    }
}

#[test]
fn fees_rejects_out_of_bounds_and_keeps_bounds_inclusive() {
    assert_eq!(fees(1, 1, 0), None);
    assert_eq!(fees(1, 1, -1), None);
    assert_eq!(fees(1, 1, 1_000_001), None);
    assert_eq!(fees(0, 1, 1), None);
    assert_eq!(fees(-1, 1, 1), None);
    assert_eq!(fees(100_000_001, 1, 1), None);
    assert_eq!(fees(1, 0, 1), None);
    assert_eq!(fees(1, -1, 1), None);
    assert_eq!(fees(1, 100_000_001, 1), None);
    assert_eq!(fees(i64::MIN, i64::MIN, i64::MIN), None);
    assert_eq!(fees(i64::MAX, i64::MAX, i64::MAX), None);

    // Inclusive boundaries (lab/src/lib.rs:19-23).
    assert_eq!(fees(1, 1, 1), Some(0));
    assert_eq!(fees(1, 1, 1_000_000), Some(2_714));
    assert_eq!(fees(100_000_000, 100_000_000, 1), Some(40_165));
    assert!(fees(100_000_000, 1, 1_000_000).is_some());
    assert!(fees(1, 100_000_000, 1_000_000).is_some());
    assert!(fees(100_000_000, 100_000_000, 1_000_000).is_some());
}

#[test]
fn fees_hand_computed_tariff_points_rounding_and_asymmetry() {
    // Fixture trade fees (lab/src/lib.rs:16-33).
    assert_eq!(fees(10_000, 10_000, 100), Some(2_714));
    assert_eq!(fees(10_000, 10_010, 100), Some(2_716));
    assert_eq!(fees(10_000, 10_038, 100), Some(2_720));
    assert_eq!(fees(10_000, 10_001, 100), Some(2_715));
    assert_eq!(fees(10_001, 10_001, 100), Some(2_715));
    assert_eq!(fees(9_999, 10_000, 100), Some(2_714));
    assert_eq!(fees(10_000, 9_992, 100), Some(2_713));
    assert_eq!(fees(10_000, 9_991, 100), Some(2_713));
    assert_eq!(fees(10_000, 9_900, 100), Some(2_700));
    assert_eq!(fees(10_000, 9_927, 100), Some(2_704));
    assert_eq!(fees(10_000, 9_928, 100), Some(2_704));
    assert_eq!(fees(10_000, 10_037, 100), Some(2_720));
    assert_eq!(fees(10_000, 10_049, 100), Some(2_722));
    assert_eq!(fees(10_003, 10_053, 100), Some(2_723));
    assert_eq!(fees(12_000, 12_000, 100), Some(3_257));

    // Brokerage cap (2000 INR per order) kicks in once buy*qty >= 2_000_000.
    assert_eq!(fees(100_000, 100_000, 100), Some(8_265));

    // Buy-side stamp duty and sell-side STT make the tariff asymmetric.
    assert_eq!(fees(100_000, 101_000, 100), Some(8_293));
    assert_eq!(fees(101_000, 100_000, 100), Some(8_271));

    // Fees depend on turnover (price * qty), not price or quantity separately.
    assert_eq!(fees(20_000, 20_000, 100), Some(5_429));
    assert_eq!(fees(20_001, 20_001, 100), Some(5_429));
    assert_eq!(fees(10_000, 10_000, 200), Some(5_429));
    assert_eq!(fees(20_000, 20_076, 50), Some(2_720));

    // Small turnovers round half-up to zero until the threshold is reached.
    assert_eq!(fees(1, 2, 1), Some(0));
    assert_eq!(fees(166, 199, 1), Some(0));
    assert_eq!(fees(167, 199, 1), Some(1));
    assert_eq!(fees(199, 167, 1), Some(0));

    // Largest in-bounds fee still fits i64 (uses i128 internally, lab/src/lib.rs:25-32).
    assert_eq!(
        fees(100_000_000, 100_000_000, 1_000_000),
        Some(35_445_204_720)
    );
}

#[test]
fn fees_arithmetic_properties_on_bounded_grid() {
    let prices = [
        1i64,
        2,
        3,
        7,
        100,
        999,
        10_000,
        19_999,
        20_000,
        20_001,
        100_000,
        1_000_000,
        100_000_000,
    ];
    let qtys = [1i64, 7, 100, 10_000, 1_000_000];

    for &buy in &prices {
        for &sell in &prices {
            for &qty in &qtys {
                let fee = fees(buy, sell, qty).unwrap();
                assert!(fee >= 0, "negative fee {buy},{sell},{qty}");
                if qty < 1_000_000 {
                    assert!(
                        fees(buy, sell, qty + 1).unwrap() >= fee,
                        "non-monotone qty {buy},{sell},{qty}"
                    );
                }
            }
        }
    }

    // Monotone in both price arguments.
    for &fixed in &prices {
        for window in prices.windows(2) {
            for &qty in &qtys {
                let low = fees(fixed, window[0], qty).unwrap();
                let high = fees(fixed, window[1], qty).unwrap();
                assert!(high >= low, "sell monotonicity {fixed},{window:?},{qty}");
                let low = fees(window[0], fixed, qty).unwrap();
                let high = fees(window[1], fixed, qty).unwrap();
                assert!(high >= low, "buy monotonicity {fixed},{window:?},{qty}");
            }
        }
    }

    // Homogeneity in turnover: doubling both prices and halving an even qty
    // produces the same fee.
    let scaled = [
        1i64, 2, 100, 9_999, 10_000, 19_999, 20_000, 20_001, 25_000_000,
    ];
    for &buy in &scaled {
        for &sell in &scaled {
            for &qty in &[2i64, 100, 10_000, 1_000_000] {
                assert_eq!(
                    fees(buy, sell, qty),
                    fees(buy * 2, sell * 2, qty / 2),
                    "homogeneity {buy},{sell},{qty}"
                );
            }
        }
    }
}

#[test]
fn lab_new_tick_bounds_initial_accessors_and_policy_traits() {
    assert_eq!(Policy::Paper, Policy::Paper);
    assert_ne!(Policy::Paper, Policy::Certainty);
    assert_eq!(format!("{:?}", Policy::Paper), "Paper");
    assert_eq!(format!("{:?}", Policy::Certainty), "Certainty");

    for policy in [Policy::Paper, Policy::Certainty] {
        let lab = Lab::new(policy, 1).unwrap();
        assert_eq!(
            snapshot(&lab),
            (
                "state=FLAT entries=0 closed_net_p=0 locked=false".to_string(),
                0,
                0,
                false,
                false
            )
        );
        assert!(Lab::new(policy, 10_000).is_ok());
        for tick in [0, -1, 10_001, i64::MIN, i64::MAX] {
            assert_eq!(Lab::new(policy, tick).err(), Some("set tick size in paise"));
        }
    }
}

#[test]
fn off_tick_guard_precedes_clock_checks_and_never_mutates_state() {
    // Fresh lab rejects off-tick quotes on either side.
    let mut fresh = Lab::new(Policy::Paper, 5).unwrap();
    assert_eq!(
        fresh.step(quote(100, 100, 9999, 10005, 300, 100)).err(),
        Some("off tick")
    );
    assert_eq!(
        fresh.step(quote(100, 100, 10000, 10006, 300, 100)).err(),
        Some("off tick")
    );
    assert_eq!(
        fresh.report(),
        "state=FLAT entries=0 closed_net_p=0 locked=false"
    );

    // Valid multiples of tick pass; an off-tick quote that would also be a
    // clock regression still reports "off tick" (lab/src/lib.rs:201-206) and
    // leaves last/rising untouched.
    assert_eq!(step_row(&mut fresh, 100, 10000, 10005), "WAIT_RISE");
    assert_eq!(
        fresh.step(quote(50, 50, 9999, 10005, 300, 100)).err(),
        Some("off tick")
    );
    assert_eq!(step_row(&mut fresh, 200, 10005, 10010), "WAIT_RISE");
    assert_eq!(
        step_row(&mut fresh, 300, 10010, 10015),
        "BUY_INTENT cap_p=10020"
    );

    // Tick upper bound 10_000 is accepted and still applied via modulo.
    let mut big = Lab::new(Policy::Paper, 10_000).unwrap();
    assert_eq!(step_row(&mut big, 100, 10_000, 20_000), "WAIT_RISE");
    assert_eq!(
        big.step(quote(200, 200, 10_000, 20_001, 300, 100)).err(),
        Some("off tick")
    );
}

#[test]
fn clock_regression_is_rejected_without_mutating_state() {
    let mut lab = paper(1);
    assert_eq!(
        lab.step(quote(200, 100, 9997, 9998, 300, 100)).unwrap(),
        "WAIT_RISE"
    );
    assert_eq!(
        lab.step(quote(199, 100, 9998, 9999, 300, 100)).err(),
        Some("clock regression")
    );
    assert_eq!(
        lab.step(quote(200, 99, 9998, 9999, 300, 100)).err(),
        Some("clock regression")
    );
    // Rejected rows did not replace last: the original row is still the
    // duplicate reference.
    assert_eq!(
        lab.step(quote(200, 100, 9997, 9998, 300, 100)).unwrap(),
        "DUPLICATE"
    );
    // Only prev > current is a regression; source may advance while now is equal
    // (lab/src/lib.rs:205).
    assert_eq!(
        lab.step(quote(200, 101, 9998, 9999, 300, 100)).unwrap(),
        "WAIT_RISE"
    );
    assert_eq!(
        lab.step(quote(200, 200, 9999, 10000, 300, 100)).unwrap(),
        "BUY_INTENT cap_p=10001"
    );

    // Held position survives rejected rows untouched (a crash quote at 9700
    // would otherwise set the loss block and exit Loss).
    let mut held = paper(1);
    step_all(&mut held, &held_quotes());
    assert_eq!(
        held.step(quote(250, 250, 9700, 9701, 300, 100)).err(),
        Some("clock regression")
    );
    assert_eq!(
        held.step(quote(350, 299, 9999, 10000, 300, 100)).err(),
        Some("clock regression")
    );
    assert_eq!(
        held.report(),
        "state=UNRESOLVED entries=1 closed_net_p=0 locked=false"
    );
    assert_eq!(
        held.step(quote(400, 400, 9999, 10000, 300, 100)).unwrap(),
        "HOLD"
    );
    assert_eq!(
        held.report(),
        "state=UNRESOLVED entries=1 closed_net_p=0 locked=false"
    );
}

#[test]
fn duplicate_detection_uses_source_book_and_window_without_mutating_state() {
    let base = base_intent_quotes();

    // Duplicate while a buy is pending keeps the pending order and its original
    // start timestamp (lib.rs:208-213).
    let mut pending = paper(1);
    step_all(&mut pending, &base);
    assert_eq!(
        pending
            .step(quote(400, 200, 9999, 10000, 300, 100))
            .unwrap(),
        "DUPLICATE"
    );
    assert_eq!(
        pending.report(),
        "state=UNRESOLVED entries=0 closed_net_p=0 locked=false"
    );
    // The source differs from the pending last row; age is 400 - 200.
    assert_eq!(
        pending
            .step(quote(400, 400, 9999, 10000, 300, 100))
            .unwrap(),
        "BUY qty=100 price_p=10000"
    );

    // now - source == 500 is still DUPLICATE; 501 is STALE even with an
    // otherwise identical source/book.
    let mut dup_edge = paper(1);
    step_all(&mut dup_edge, &base);
    assert_eq!(
        dup_edge
            .step(quote(700, 200, 9999, 10000, 300, 100))
            .unwrap(),
        "DUPLICATE"
    );
    let mut stale_edge = paper(1);
    step_all(&mut stale_edge, &base);
    assert_eq!(
        stale_edge
            .step(quote(701, 200, 9999, 10000, 300, 100))
            .unwrap(),
        "STALE"
    );
    assert_eq!(
        stale_edge.report(),
        "state=FLAT entries=0 closed_net_p=0 locked=false"
    );

    // All four book fields participate; changed qty is a fresh row.
    let mut changed = paper(1);
    assert_eq!(
        changed.step(quote(100, 100, 9997, 9998, 300, 100)).unwrap(),
        "WAIT_RISE"
    );
    assert_eq!(
        changed.step(quote(200, 100, 9997, 9998, 300, 101)).unwrap(),
        "WAIT_RISE"
    );

    // A duplicate does not replace last (lib.rs:212 returns early). Because
    // last remains the fill row at now=300, the row at now=1000 is a >500 gap
    // and locks the held position.
    let mut held = paper(1);
    step_all(&mut held, &held_quotes());
    assert_eq!(
        held.step(quote(700, 300, 9999, 10000, 300, 100)).unwrap(),
        "DUPLICATE"
    );
    assert_eq!(
        held.report(),
        "state=UNRESOLVED entries=1 closed_net_p=0 locked=false"
    );
    assert_eq!(
        held.step(quote(1000, 1000, 9999, 10000, 300, 100)).unwrap(),
        "EXIT_INTENT Loss"
    );
    assert_eq!(
        held.report(),
        "state=UNRESOLVED entries=1 closed_net_p=0 locked=true"
    );
}

#[test]
fn stale_and_gap_boundaries_reset_state_and_lock_held_positions() {
    // Stale/regression boundary: now - source == 500 is fresh, > 500 is STALE.
    let mut fresh = paper(1);
    assert_eq!(
        fresh.step(quote(0, 0, 9997, 9998, 300, 100)).unwrap(),
        "WAIT_RISE"
    );
    assert_eq!(
        fresh.step(quote(500, 0, 9998, 9999, 300, 100)).unwrap(),
        "WAIT_RISE"
    );
    let mut stale = paper(1);
    assert_eq!(
        stale.step(quote(0, 0, 9997, 9998, 300, 100)).unwrap(),
        "WAIT_RISE"
    );
    assert_eq!(
        stale.step(quote(501, 0, 9998, 9999, 300, 100)).unwrap(),
        "STALE"
    );
    assert_eq!(
        stale.report(),
        "state=FLAT entries=0 closed_net_p=0 locked=false"
    );

    // STALE clears a pending buy and keeps the session flat (lib.rs:217-233).
    let mut pending = paper(1);
    step_all(&mut pending, &base_intent_quotes());
    assert!(pending.has_open_exposure());
    assert_eq!(
        pending
            .step(quote(800, 200, 9999, 10000, 300, 100))
            .unwrap(),
        "STALE"
    );
    assert_eq!(
        pending.report(),
        "state=FLAT entries=0 closed_net_p=0 locked=false"
    );
    assert!(!pending.has_open_exposure());

    // STALE while holding sets the permanent block but returns STALE without an
    // exit intent; the next fresh row then evaluates Loss (lib.rs:220-234, 290).
    let mut held = paper(1);
    step_all(&mut held, &held_quotes());
    assert_eq!(
        held.step(quote(900, 300, 10050, 10051, 300, 100)).unwrap(),
        "STALE"
    );
    assert_eq!(
        held.report(),
        "state=UNRESOLVED entries=1 closed_net_p=0 locked=true"
    );
    assert_eq!(
        held.step(quote(1000, 1000, 10050, 10051, 300, 100))
            .unwrap(),
        "EXIT_INTENT Loss"
    );
    assert_eq!(
        held.report(),
        "state=UNRESOLVED entries=1 closed_net_p=0 locked=true"
    );

    // A gap (>500 since last now) without staleness clears pending but keeps
    // processing; rising resets to 1, so three new rising rows are required.
    let mut gap_pending = paper(1);
    step_all(&mut gap_pending, &base_intent_quotes());
    assert_eq!(
        gap_pending
            .step(quote(800, 800, 10000, 10001, 300, 100))
            .unwrap(),
        "WAIT_RISE"
    );
    assert!(!gap_pending.has_open_exposure());
    assert_eq!(
        gap_pending
            .step(quote(900, 900, 10001, 10002, 300, 100))
            .unwrap(),
        "WAIT_RISE"
    );
    assert_eq!(
        gap_pending
            .step(quote(1000, 1000, 10002, 10003, 300, 100))
            .unwrap(),
        "BUY_INTENT cap_p=10004"
    );

    // Gap boundary observed through a pending order: at 700 the gap is exactly
    // 500 so the row is processed and misses TTL; at 701 the gap clears pending.
    let mut gap_ok = paper(1);
    step_all(&mut gap_ok, &base_intent_quotes());
    assert_eq!(
        gap_ok.step(quote(700, 700, 9999, 10000, 300, 100)).unwrap(),
        "BUY_MISSED"
    );
    assert_eq!(
        gap_ok.report(),
        "state=FLAT entries=0 closed_net_p=0 locked=false"
    );
    let mut gap_over = paper(1);
    step_all(&mut gap_over, &base_intent_quotes());
    assert_eq!(
        gap_over
            .step(quote(701, 701, 9999, 10000, 300, 100))
            .unwrap(),
        "WAIT_RISE"
    );
    assert_eq!(
        gap_over.report(),
        "state=FLAT entries=0 closed_net_p=0 locked=false"
    );

    // A gap while a Sell exit is pending clears it and re-evaluates on this
    // book, re-arming the exit as Loss because the position is now blocked.
    let mut sell_gap = paper(1);
    step_all(&mut sell_gap, &target_armed_quotes());
    assert_eq!(
        sell_gap
            .step(quote(1000, 1000, 10038, 10039, 300, 100))
            .unwrap(),
        "EXIT_INTENT Loss"
    );
    assert_eq!(
        sell_gap.report(),
        "state=UNRESOLVED entries=1 closed_net_p=0 locked=true"
    );
}

#[test]
fn rising_counter_requires_strict_bid_increases_and_caps_at_three() {
    // bq == aq means pressure is false, so once rising reaches 3 the observable
    // gate is WEAK_DEPTH instead of BUY_INTENT.
    let weak = |t: i64, bid: i64| quote(t, t, bid, bid + 1, 100, 100);

    let mut cap_lab = paper(1);
    let cap_rows: [(i64, i64, &str); 5] = [
        (0, 10000, "WAIT_RISE"),
        (100, 10001, "WAIT_RISE"),
        (200, 10002, "WEAK_DEPTH"),
        (300, 10003, "WEAK_DEPTH"),
        (400, 10004, "WEAK_DEPTH"),
    ];
    for &(t, bid, expected) in &cap_rows {
        assert_eq!(cap_lab.step(weak(t, bid)).unwrap(), expected, "cap row {t}");
    }

    let mut reset = paper(1);
    assert_eq!(reset.step(weak(0, 10000)).unwrap(), "WAIT_RISE");
    assert_eq!(reset.step(weak(100, 10001)).unwrap(), "WAIT_RISE");
    assert_eq!(reset.step(weak(200, 10002)).unwrap(), "WEAK_DEPTH");
    assert_eq!(reset.step(weak(300, 10002)).unwrap(), "WAIT_RISE"); // equal bid -> 1
    assert_eq!(reset.step(weak(400, 10001)).unwrap(), "WAIT_RISE"); // lower -> 1
    assert_eq!(reset.step(weak(500, 10002)).unwrap(), "WAIT_RISE"); // up -> 2
    assert_eq!(reset.step(weak(600, 10003)).unwrap(), "WEAK_DEPTH"); // up -> 3

    // Ask changes do not count as rising; only bid participates (lib.rs:225-229).
    let mut ask_only = paper(1);
    assert_eq!(
        ask_only.step(quote(0, 0, 10000, 10001, 100, 100)).unwrap(),
        "WAIT_RISE"
    );
    assert_eq!(
        ask_only
            .step(quote(100, 100, 10000, 10002, 100, 100))
            .unwrap(),
        "WAIT_RISE"
    );

    // STALE resets rising to zero; the next strictly rising bid only reaches 1.
    let mut stale_reset = paper(1);
    assert_eq!(stale_reset.step(weak(0, 10000)).unwrap(), "WAIT_RISE");
    assert_eq!(stale_reset.step(weak(100, 10001)).unwrap(), "WAIT_RISE");
    assert_eq!(
        stale_reset
            .step(quote(700, 100, 10002, 10003, 100, 100))
            .unwrap(),
        "STALE"
    );
    assert_eq!(stale_reset.step(weak(800, 10003)).unwrap(), "WAIT_RISE");
}

#[test]
fn entry_pressure_boundary_and_gate_order() {
    let cases: &[(i64, i64, i64, i64, &str)] = &[
        // 10*(bq-aq) >= 3*(bq+aq) is inclusive at (13, 7): 60 >= 60.
        (9999, 10000, 186, 100, "BUY_INTENT cap_p=10001"),
        (9999, 10000, 185, 100, "WEAK_DEPTH"),
        (9999, 10000, 100, 100, "WEAK_DEPTH"),
        (9999, 10000, 13, 7, "SPREAD_OR_SIZE"),
        (9999, 10000, 12, 7, "WEAK_DEPTH"),
        (9999, 10000, 2, 1, "SPREAD_OR_SIZE"),
        (9999, 10000, 1, 1, "WEAK_DEPTH"),
        // Max quantities must not overflow the pressure comparison (lib.rs:115).
        (9999, 10000, 1_000_000_000, 1, "SPREAD_OR_SIZE"),
        (9999, 10000, 1_000_000_000, 1_000_000_000, "WEAK_DEPTH"),
    ];
    for &(bid, ask, bq, aq, expected) in cases {
        let (lab, messages) = run_quotes(Policy::Paper, 1, &gate_quotes(bid, ask, bq, aq));
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[0], "WAIT_RISE", "row 1 for {bid},{ask},{bq},{aq}");
        assert_eq!(messages[1], "WAIT_RISE", "row 2 for {bid},{ask},{bq},{aq}");
        assert_eq!(messages[2], expected, "row 3 for {bid},{ask},{bq},{aq}");
        if expected.starts_with("BUY_INTENT") {
            assert_eq!(
                lab.report(),
                "state=UNRESOLVED entries=0 closed_net_p=0 locked=false"
            );
            assert!(lab.has_open_exposure());
        } else {
            assert_eq!(
                lab.report(),
                "state=FLAT entries=0 closed_net_p=0 locked=false"
            );
            assert!(!lab.has_open_exposure());
        }
    }
}

#[test]
fn entry_spread_size_and_risk_cap_boundaries() {
    // Spread equal to 2*tick is accepted; one paise wider is SPREAD_OR_SIZE.
    let (lab, messages) = run_quotes(Policy::Paper, 1, &gate_quotes(9999, 10001, 186, 100));
    assert_eq!(messages[2], "BUY_INTENT cap_p=10002");
    assert_eq!(
        lab.report(),
        "state=UNRESOLVED entries=0 closed_net_p=0 locked=false"
    );
    let (_, messages) = run_quotes(Policy::Paper, 1, &gate_quotes(9999, 10002, 186, 100));
    assert_eq!(messages[2], "SPREAD_OR_SIZE");

    // tick=2: spread 4 == 2*tick accepted, spread 6 rejected.
    let tick_two_ok = vec![
        quote(0, 0, 9996, 10004, 300, 100),
        quote(100, 100, 9998, 10004, 300, 100),
        quote(200, 200, 10000, 10004, 300, 100),
    ];
    let (_, messages) = run_quotes(Policy::Paper, 2, &tick_two_ok);
    assert_eq!(messages[2], "BUY_INTENT cap_p=10006");
    let tick_two_wide = vec![
        quote(0, 0, 9996, 10006, 300, 100),
        quote(100, 100, 9998, 10006, 300, 100),
        quote(200, 200, 10000, 10006, 300, 100),
    ];
    let (_, messages) = run_quotes(Policy::Paper, 2, &tick_two_wide);
    assert_eq!(messages[2], "SPREAD_OR_SIZE");

    // Ask quantity gate: aq == 100 accepted, aq == 99 rejected (pressured).
    let (_, messages) = run_quotes(Policy::Paper, 1, &gate_quotes(9999, 10000, 186, 100));
    assert_eq!(messages[2], "BUY_INTENT cap_p=10001");
    let (_, messages) = run_quotes(Policy::Paper, 1, &gate_quotes(9999, 10000, 184, 99));
    assert_eq!(messages[2], "SPREAD_OR_SIZE");

    // Risk cap: cap = ask + tick; cap*N == LIMIT is accepted, > LIMIT rejected.
    let (_, messages) = run_quotes(Policy::Paper, 1, &gate_quotes(11998, 11999, 300, 100));
    assert_eq!(messages[2], "BUY_INTENT cap_p=12000");
    let (_, messages) = run_quotes(Policy::Paper, 1, &gate_quotes(11999, 12000, 300, 100));
    assert_eq!(messages[2], "RISK_CAP");

    // Max valid ask: cap = 100_000_001; the LIMIT comparison short-circuits
    // before fees(cap, cap, N).unwrap() would see an out-of-bound price
    // (lab/src/lib.rs:319-321).
    let (_, messages) = run_quotes(
        Policy::Paper,
        1,
        &gate_quotes(99_999_999, 100_000_000, 300, 100),
    );
    assert_eq!(messages[2], "RISK_CAP");
}

#[test]
fn certainty_policy_stays_flat_and_never_enters() {
    let mut lab = Lab::new(Policy::Certainty, 1).unwrap();
    assert_eq!(
        lab.report(),
        "state=FLAT entries=0 closed_net_p=0 locked=false"
    );
    assert_eq!(
        lab.step(quote(0, 0, 9997, 9998, 300, 100)).unwrap(),
        "NO_CERTAINTY"
    );
    // Even weak depth returns NO_CERTAINTY because the policy check precedes
    // all entry gates (lab/src/lib.rs:304-306).
    assert_eq!(
        lab.step(quote(100, 100, 9998, 9999, 100, 100)).unwrap(),
        "NO_CERTAINTY"
    );
    assert_eq!(
        lab.step(quote(200, 100, 9998, 9999, 100, 100)).unwrap(),
        "DUPLICATE"
    );
    assert_eq!(
        lab.step(quote(701, 100, 9999, 10000, 300, 100)).unwrap(),
        "STALE"
    );
    // A gap without staleness falls through to policy and returns NO_CERTAINTY.
    assert_eq!(
        lab.step(quote(1400, 1400, 9999, 10000, 300, 100)).unwrap(),
        "NO_CERTAINTY"
    );
    assert_eq!(
        snapshot(&lab),
        (
            "state=FLAT entries=0 closed_net_p=0 locked=false".to_string(),
            0,
            0,
            false,
            false
        )
    );

    let fixture = fixture_quotes();
    let (fixture_lab, fixture_messages) = run_quotes(Policy::Certainty, 1, &fixture);
    assert!(fixture_messages.iter().all(|m| m == "NO_CERTAINTY"));
    assert_eq!(fixture_lab.entries(), 0);
    assert_eq!(
        fixture_lab.report(),
        "state=FLAT entries=0 closed_net_p=0 locked=false"
    );
}

#[test]
fn buy_pending_latency_ttl_and_miss_conditions() {
    let base = base_intent_quotes();

    // Latency is strict age < 50; row at 249 is LATENCY and leaves the pending
    // buy open; row at 250 fills.
    let mut lab = paper(1);
    let messages = step_all(&mut lab, &base);
    assert_eq!(messages[2], "BUY_INTENT cap_p=10001");
    assert_eq!(
        lab.report(),
        "state=UNRESOLVED entries=0 closed_net_p=0 locked=false"
    );
    assert_eq!(
        lab.step(quote(249, 249, 9999, 10000, 300, 100)).unwrap(),
        "LATENCY"
    );
    assert_eq!(
        lab.report(),
        "state=UNRESOLVED entries=0 closed_net_p=0 locked=false"
    );
    assert_eq!(
        lab.step(quote(250, 250, 9999, 10000, 300, 100)).unwrap(),
        "BUY qty=100 price_p=10000"
    );
    assert_eq!(
        lab.report(),
        "state=UNRESOLVED entries=1 closed_net_p=0 locked=false"
    );

    // TTL is inclusive at 250 (age 450-200) and missed at 251.
    let mut ttl_ok = base.clone();
    ttl_ok.push(quote(450, 450, 9999, 10000, 300, 100));
    let (lab, messages) = run_quotes(Policy::Paper, 1, &ttl_ok);
    assert_eq!(messages[3], "BUY qty=100 price_p=10000");
    assert_eq!(lab.entries(), 1);
    let mut ttl_miss = base.clone();
    ttl_miss.push(quote(451, 451, 9999, 10000, 300, 100));
    let (lab, messages) = run_quotes(Policy::Paper, 1, &ttl_miss);
    assert_eq!(messages[3], "BUY_MISSED");
    assert_eq!(
        lab.report(),
        "state=FLAT entries=0 closed_net_p=0 locked=false"
    );
    assert!(!lab.has_open_exposure());

    // Individual fill-time miss conditions (each row is age 100 from 200).
    let miss_cases: &[(i64, i64, i64, i64, &str)] = &[
        // bid fell below the intent bid
        (9998, 10000, 300, 100, "BUY_MISSED"),
        // pressure false at the fill row
        (9999, 10000, 100, 100, "BUY_MISSED"),
        // pressure true but aq < N
        (9999, 10000, 184, 99, "BUY_MISSED"),
        (9999, 10000, 186, 100, "BUY qty=100 price_p=10000"),
        // ask above intent ask + tick (spread itself is within 2*tick)
        (10000, 10002, 300, 100, "BUY_MISSED"),
    ];
    for &(bid, ask, bq, aq, expected) in miss_cases {
        let mut rows = base.clone();
        rows.push(quote(300, 300, bid, ask, bq, aq));
        let (lab, messages) = run_quotes(Policy::Paper, 1, &rows);
        assert_eq!(messages[2], "BUY_INTENT cap_p=10001");
        assert_eq!(messages[3], expected, "fill quote {bid},{ask},{bq},{aq}");
        if expected == "BUY_MISSED" {
            assert_eq!(lab.entries(), 0);
            assert_eq!(
                lab.report(),
                "state=FLAT entries=0 closed_net_p=0 locked=false"
            );
        } else {
            assert_eq!(lab.entries(), 1);
        }
    }

    // Spread > 2*tick at fill while ask <= intent ask + tick: intent at
    // bid 9997/ask 9999, fill at bid 9997/ask 10000 (spread 3).
    let spread_intent = vec![
        quote(0, 0, 9995, 9999, 300, 100),
        quote(100, 100, 9996, 9999, 300, 100),
        quote(200, 200, 9997, 9999, 300, 100),
    ];
    let mut spread_miss = spread_intent.clone();
    spread_miss.push(quote(300, 300, 9997, 10000, 300, 100));
    let (_, messages) = run_quotes(Policy::Paper, 1, &spread_miss);
    assert_eq!(messages[2], "BUY_INTENT cap_p=10000");
    assert_eq!(messages[3], "BUY_MISSED");

    // ask exactly intent ask + tick is accepted and fills at the fill row's ask
    // (10000), not the intent ask (9999) (lab/src/lib.rs:262-263).
    let narrow_intent = vec![
        quote(0, 0, 9996, 9999, 300, 100),
        quote(100, 100, 9997, 9999, 300, 100),
        quote(200, 200, 9998, 9999, 300, 100),
    ];
    let mut boundary_fill = narrow_intent.clone();
    boundary_fill.push(quote(300, 300, 9998, 10000, 300, 100));
    let (_, messages) = run_quotes(Policy::Paper, 1, &boundary_fill);
    assert_eq!(messages[2], "BUY_INTENT cap_p=10000");
    assert_eq!(messages[3], "BUY qty=100 price_p=10000");
    let mut over_ask = narrow_intent.clone();
    over_ask.push(quote(300, 300, 9999, 10001, 300, 100));
    let (_, messages) = run_quotes(Policy::Paper, 1, &over_ask);
    assert_eq!(messages[2], "BUY_INTENT cap_p=10000");
    assert_eq!(messages[3], "BUY_MISSED");
}

#[test]
fn sell_target_latency_ttl_and_invalidation() {
    let armed = target_armed_quotes();
    let (lab, messages) = run_quotes(Policy::Paper, 1, &armed);
    assert_eq!(messages[3], "BUY qty=100 price_p=10000");
    assert_eq!(messages[4], "EXIT_INTENT Target");
    assert_eq!(
        lab.report(),
        "state=UNRESOLVED entries=1 closed_net_p=0 locked=false"
    );

    // Latency 49 keeps pending; 50 fills the target.
    let mut latency = armed.clone();
    latency.push(quote(449, 449, 10038, 10039, 300, 100));
    latency.push(quote(450, 450, 10038, 10039, 300, 100));
    let (lab, messages) = run_quotes(Policy::Paper, 1, &latency);
    assert_eq!(messages[5], "LATENCY");
    assert_eq!(
        messages[6],
        "SELL Target price_p=10038 gross_p=3800 fees_p=2720 net_p=1080"
    );
    assert_eq!(
        lab.report(),
        "state=FLAT entries=1 closed_net_p=1080 locked=false"
    );

    // Sell TTL is inclusive at 250 (400 -> 650).
    let mut ttl_ok = armed.clone();
    ttl_ok.push(quote(650, 650, 10038, 10039, 300, 100));
    let (lab, messages) = run_quotes(Policy::Paper, 1, &ttl_ok);
    assert_eq!(
        messages[5],
        "SELL Target price_p=10038 gross_p=3800 fees_p=2720 net_p=1080"
    );
    assert_eq!(lab.closed_net_paise(), 1080);

    // Age 251: Target miss falls through to held re-evaluation and re-arms
    // EXIT_INTENT Target instead of returning RETRY_EXIT (lab/src/lib.rs:265-285).
    let mut ttl_late = armed.clone();
    ttl_late.push(quote(651, 651, 10038, 10039, 300, 100));
    let (lab, messages) = run_quotes(Policy::Paper, 1, &ttl_late);
    assert_eq!(messages[5], "EXIT_INTENT Target");
    assert_eq!(
        lab.report(),
        "state=UNRESOLVED entries=1 closed_net_p=0 locked=false"
    );
    assert!(lab.has_open_exposure());

    // Target armed on net 1080 (>= TARGET), but a fill row at bid 10037 has
    // net 980: Target fail drops pending entirely and returns HOLD; a later
    // qualifying row re-arms.
    let mut invalid = armed.clone();
    invalid.push(quote(450, 450, 10037, 10038, 300, 100));
    let (lab, messages) = run_quotes(Policy::Paper, 1, &invalid);
    assert_eq!(messages[5], "HOLD");
    assert_eq!(
        lab.report(),
        "state=UNRESOLVED entries=1 closed_net_p=0 locked=false"
    );
    invalid.push(quote(500, 500, 10038, 10039, 300, 100));
    let (lab, messages) = run_quotes(Policy::Paper, 1, &invalid);
    assert_eq!(messages[6], "EXIT_INTENT Target");
    assert_eq!(lab.closed_net_paise(), 0);

    // Sell-side bid quantity bq < N rejects the Target fill, and the fall-
    // through immediately re-arms the Target exit on this same book.
    let mut thin = armed.clone();
    thin.push(quote(450, 450, 10038, 10039, 99, 300));
    let (lab, messages) = run_quotes(Policy::Paper, 1, &thin);
    assert_eq!(messages[5], "EXIT_INTENT Target");
    assert_eq!(
        lab.report(),
        "state=UNRESOLVED entries=1 closed_net_p=0 locked=false"
    );
}

#[test]
fn sell_non_target_retry_resets_timestamp_and_ttl() {
    let mut stop_armed = held_quotes();
    stop_armed.push(quote(400, 400, 9991, 9992, 1, 1));
    let (lab, messages) = run_quotes(Policy::Paper, 1, &stop_armed);
    assert_eq!(messages[4], "EXIT_INTENT Stop");
    assert_eq!(
        lab.report(),
        "state=UNRESOLVED entries=1 closed_net_p=0 locked=false"
    );

    // bq < 100 on a non-Target exit returns RETRY_EXIT and keeps the position.
    let mut retry = stop_armed.clone();
    retry.push(quote(450, 450, 9991, 9992, 1, 1));
    let (lab, messages) = run_quotes(Policy::Paper, 1, &retry);
    assert_eq!(messages[5], "RETRY_EXIT");
    assert_eq!(
        lab.report(),
        "state=UNRESOLVED entries=1 closed_net_p=0 locked=false"
    );
    retry.push(quote(500, 500, 9991, 9992, 100, 1));
    let (lab, messages) = run_quotes(Policy::Paper, 1, &retry);
    assert_eq!(
        messages[6],
        "SELL Stop price_p=9991 gross_p=-900 fees_p=2713 net_p=-3613"
    );
    assert_eq!(
        lab.report(),
        "state=FLAT entries=1 closed_net_p=-3613 locked=false"
    );

    // Retry resets the pending timestamp: arm at 400, retry at 500, fill at
    // 700 has age 200 <= 250 even though 700 - 400 == 300.
    let mut reset = stop_armed.clone();
    reset.push(quote(500, 500, 9991, 9992, 1, 1));
    reset.push(quote(700, 700, 9991, 9992, 100, 1));
    let (lab, messages) = run_quotes(Policy::Paper, 1, &reset);
    assert_eq!(messages[5], "RETRY_EXIT");
    assert_eq!(
        messages[6],
        "SELL Stop price_p=9991 gross_p=-900 fees_p=2713 net_p=-3613"
    );
    assert_eq!(lab.closed_net_paise(), -3613);

    // Non-Target sell TTL is inclusive at 250 and RETRY_EXIT at 251.
    let mut ttl_ok = stop_armed.clone();
    ttl_ok.push(quote(650, 650, 9991, 9992, 300, 100));
    let (lab, messages) = run_quotes(Policy::Paper, 1, &ttl_ok);
    assert_eq!(
        messages[5],
        "SELL Stop price_p=9991 gross_p=-900 fees_p=2713 net_p=-3613"
    );
    assert_eq!(lab.closed_net_paise(), -3613);
    let mut ttl_late = stop_armed.clone();
    ttl_late.push(quote(651, 651, 9991, 9992, 300, 100));
    let (lab, messages) = run_quotes(Policy::Paper, 1, &ttl_late);
    assert_eq!(messages[5], "RETRY_EXIT");
    assert_eq!(
        lab.report(),
        "state=UNRESOLVED entries=1 closed_net_p=0 locked=false"
    );
}

#[test]
fn held_exit_stop_time_and_anchor_boundaries() {
    // Stop condition is bid <= entry_ask - 8, inclusive (lab/src/lib.rs:292).
    let mut stop_hold = held_quotes();
    stop_hold.push(quote(400, 400, 9993, 9994, 300, 100));
    let (lab, messages) = run_quotes(Policy::Paper, 1, &stop_hold);
    assert_eq!(messages[4], "HOLD");
    assert_eq!(
        lab.report(),
        "state=UNRESOLVED entries=1 closed_net_p=0 locked=false"
    );
    let mut stop_hit = held_quotes();
    stop_hit.push(quote(400, 400, 9992, 9993, 300, 100));
    let (_, messages) = run_quotes(Policy::Paper, 1, &stop_hit);
    assert_eq!(messages[4], "EXIT_INTENT Stop");

    // Stop anchor is the fill ask (10000), not the intent ask (9999).
    let intent_fill = vec![
        quote(0, 0, 9996, 9999, 300, 100),
        quote(100, 100, 9997, 9999, 300, 100),
        quote(200, 200, 9998, 9999, 300, 100),
        quote(300, 300, 9998, 10000, 300, 100),
        quote(400, 400, 9992, 9993, 300, 100),
    ];
    let (lab, messages) = run_quotes(Policy::Paper, 1, &intent_fill);
    assert_eq!(messages[2], "BUY_INTENT cap_p=10000");
    assert_eq!(messages[3], "BUY qty=100 price_p=10000");
    assert_eq!(messages[4], "EXIT_INTENT Stop");
    assert_eq!(
        lab.report(),
        "state=UNRESOLVED entries=1 closed_net_p=0 locked=false"
    );

    // Time exit is anchored on fill time 300, not intent time 200: at now 5200
    // elapsed is 4900 (HOLD), while 5200 - 200 would be 5000.
    let mut time_seq = held_quotes();
    for t in (800..=4800).step_by(500) {
        time_seq.push(quote(t, t, 9999, 10000, 300, 100));
    }
    time_seq.push(quote(5200, 5200, 9999, 10000, 300, 100));
    time_seq.push(quote(5300, 5300, 9999, 10000, 300, 100));
    let (lab, messages) = run_quotes(Policy::Paper, 1, &time_seq);
    assert_eq!(messages[messages.len() - 2], "HOLD");
    assert_eq!(messages[messages.len() - 1], "EXIT_INTENT Time");
    assert_eq!(
        lab.report(),
        "state=UNRESOLVED entries=1 closed_net_p=0 locked=false"
    );
}

#[test]
fn held_exit_priority_and_loss_blocking_boundaries() {
    let mut time_seq = held_quotes();
    for t in (800..=4800).step_by(500) {
        time_seq.push(quote(t, t, 9999, 10000, 300, 100));
    }

    // Priority Stop > Time > Target (lab/src/lib.rs:290-299). At now 5300
    // elapsed is exactly 5000.
    let mut time_vs_target = time_seq.clone();
    time_vs_target.push(quote(5299, 5299, 9999, 10000, 300, 100));
    time_vs_target.push(quote(5300, 5300, 10038, 10039, 300, 100));
    let (_, messages) = run_quotes(Policy::Paper, 1, &time_vs_target);
    assert_eq!(messages[messages.len() - 2], "HOLD");
    assert_eq!(messages[messages.len() - 1], "EXIT_INTENT Time");

    let mut stop_vs_time = time_seq.clone();
    stop_vs_time.push(quote(5299, 5299, 9999, 10000, 300, 100));
    stop_vs_time.push(quote(5300, 5300, 9992, 9993, 300, 100));
    let (_, messages) = run_quotes(Policy::Paper, 1, &stop_vs_time);
    assert_eq!(messages[messages.len() - 2], "HOLD");
    assert_eq!(messages[messages.len() - 1], "EXIT_INTENT Stop");

    // Loss threshold check is closed + pnl <= -MAX_LOSS (inclusive, lib.rs:236):
    // bid 9928 -> pnl -9904 stays unlocked; bid 9927 -> pnl -10004 locks and
    // Loss outranks Stop.
    let mut not_blocked = held_quotes();
    not_blocked.push(quote(400, 400, 9928, 9929, 300, 100));
    let (lab, messages) = run_quotes(Policy::Paper, 1, &not_blocked);
    assert_eq!(messages[4], "EXIT_INTENT Stop");
    assert_eq!(
        lab.report(),
        "state=UNRESOLVED entries=1 closed_net_p=0 locked=false"
    );
    let mut blocked = held_quotes();
    blocked.push(quote(400, 400, 9927, 9928, 300, 100));
    let (lab, messages) = run_quotes(Policy::Paper, 1, &blocked);
    assert_eq!(messages[4], "EXIT_INTENT Loss");
    assert_eq!(
        lab.report(),
        "state=UNRESOLVED entries=1 closed_net_p=0 locked=true"
    );

    // Sell-fill lock threshold is also inclusive (lab/src/lib.rs:270):
    // armed Stop at now 400, fill at now 450 with bid 9928 -> -9904 unlocked;
    // bid 9927 -> -10004 locked.
    let mut stop_armed = held_quotes();
    stop_armed.push(quote(400, 400, 9991, 9992, 300, 100));
    let mut fill_ok = stop_armed.clone();
    fill_ok.push(quote(450, 450, 9928, 9929, 300, 100));
    let (lab, messages) = run_quotes(Policy::Paper, 1, &fill_ok);
    assert_eq!(messages[4], "EXIT_INTENT Stop");
    assert_eq!(
        messages[5],
        "SELL Stop price_p=9928 gross_p=-7200 fees_p=2704 net_p=-9904"
    );
    assert_eq!(
        lab.report(),
        "state=FLAT entries=1 closed_net_p=-9904 locked=false"
    );
    let mut fill_block = stop_armed;
    fill_block.push(quote(450, 450, 9927, 9928, 300, 100));
    let (lab, messages) = run_quotes(Policy::Paper, 1, &fill_block);
    assert_eq!(messages[4], "EXIT_INTENT Stop");
    assert_eq!(
        messages[5],
        "SELL Stop price_p=9927 gross_p=-7300 fees_p=2704 net_p=-10004"
    );
    assert_eq!(
        lab.report(),
        "state=FLAT entries=1 closed_net_p=-10004 locked=true"
    );
}

#[test]
fn loss_block_is_one_way_and_denies_future_entries() {
    let mut loss = held_quotes();
    loss.push(quote(400, 400, 9900, 9901, 300, 100));
    loss.push(quote(450, 450, 9900, 9901, 300, 100));
    let (lab, messages) = run_quotes(Policy::Paper, 1, &loss);
    assert_eq!(messages[4], "EXIT_INTENT Loss");
    assert_eq!(
        messages[5],
        "SELL Loss price_p=9900 gross_p=-10000 fees_p=2700 net_p=-12700"
    );
    assert_eq!(
        lab.report(),
        "state=FLAT entries=1 closed_net_p=-12700 locked=true"
    );
    assert!(lab.is_blocked());
    assert!(!lab.has_open_exposure());

    // Cooldown from the sell is 450 + 3000 = 3450. Even after expiry and three
    // strictly rising bids, the one-way block denies entry (lab/src/lib.rs:221,
    // 237, 270 never clear blocked).
    let mut after = loss.clone();
    after.push(quote(4000, 4000, 9902, 9903, 300, 100));
    after.push(quote(4100, 4100, 9903, 9904, 300, 100));
    after.push(quote(4200, 4200, 9904, 9905, 300, 100));
    let (lab, messages) = run_quotes(Policy::Paper, 1, &after);
    assert_eq!(
        messages[5],
        "SELL Loss price_p=9900 gross_p=-10000 fees_p=2700 net_p=-12700"
    );
    assert_eq!(messages[6], "RISK_OR_COOLDOWN");
    assert_eq!(messages[7], "RISK_OR_COOLDOWN");
    assert_eq!(messages[8], "RISK_OR_COOLDOWN");
    assert_eq!(
        lab.report(),
        "state=FLAT entries=1 closed_net_p=-12700 locked=true"
    );
}

#[test]
fn sell_cooldown_boundary_allows_entry_exactly_at_expiry() {
    let fixture = fixture_quotes();
    let build = |boundary: i64| -> Vec<Quote> {
        let mut rows = fixture[..7].to_vec();
        let bids = [10039i64, 10040, 10041, 10042, 10043];
        for (k, &bid) in bids.iter().enumerate() {
            let t = 1100 + 500 * k as i64;
            rows.push(quote(t, t, bid, bid + 1, 300, 100));
        }
        rows.push(quote(boundary, boundary, 10044, 10045, 300, 100));
        rows
    };

    // Sell at now 600 sets cooldown = 3600. Rows during cooldown still update
    // rising, so at 3600 the rising gate is already satisfied.
    let before = build(3599);
    let (lab, messages) = run_quotes(Policy::Paper, 1, &before);
    assert_eq!(messages.len(), 13);
    assert_eq!(
        messages[6],
        "SELL Target price_p=10038 gross_p=3800 fees_p=2720 net_p=1080"
    );
    for message in &messages[7..] {
        assert_eq!(message, "RISK_OR_COOLDOWN");
    }
    assert_eq!(
        lab.report(),
        "state=FLAT entries=1 closed_net_p=1080 locked=false"
    );

    let at = build(3600);
    let (lab, messages) = run_quotes(Policy::Paper, 1, &at);
    assert_eq!(messages.len(), 13);
    assert_eq!(
        messages[6],
        "SELL Target price_p=10038 gross_p=3800 fees_p=2720 net_p=1080"
    );
    for message in &messages[7..12] {
        assert_eq!(message, "RISK_OR_COOLDOWN");
    }
    assert_eq!(messages[12], "BUY_INTENT cap_p=10046");
    assert_eq!(
        lab.report(),
        "state=UNRESOLVED entries=1 closed_net_p=1080 locked=false"
    );
}

#[test]
fn maximum_entries_cap_stops_the_twenty_first_entry() {
    let mut lab = paper(1);

    // First profitable cycle: entry fill at ask 10000, Target sell at bid 10049,
    // gross 4900, fees 2722, net 2178.
    let base_rows: [(i64, i64, i64); 6] = [
        (0, 9997, 9998),
        (100, 9998, 9999),
        (200, 9999, 10000),
        (300, 9999, 10000),
        (400, 10049, 10050),
        (500, 10049, 10050),
    ];
    let base_messages = step_rows(&mut lab, &base_rows);
    assert_eq!(base_messages.len(), 6);
    assert_eq!(base_messages[0], "WAIT_RISE");
    assert_eq!(base_messages[1], "WAIT_RISE");
    assert_eq!(base_messages[2], "BUY_INTENT cap_p=10001");
    assert_eq!(base_messages[3], "BUY qty=100 price_p=10000");
    assert_eq!(base_messages[4], "EXIT_INTENT Target");
    assert_eq!(
        base_messages[5],
        "SELL Target price_p=10049 gross_p=4900 fees_p=2722 net_p=2178"
    );
    assert_eq!(
        lab.report(),
        "state=FLAT entries=1 closed_net_p=2178 locked=false"
    );

    // Each next cycle waits out cooldown with rising bids, enters at the exact
    // cooldown boundary (now == sell_time + 3000), and closes +2277.
    let mut sell_time = 500i64;
    let cooldown_bids = [9997i64, 9998, 9999, 10000, 10001, 10002];
    for cycle in 0..19 {
        for (k, &bid) in cooldown_bids.iter().enumerate() {
            let t = sell_time + 500 * (k as i64 + 1);
            let message = step_row(&mut lab, t, bid, bid + 1);
            if k < 5 {
                assert_eq!(message, "RISK_OR_COOLDOWN", "cycle {cycle} row {k}");
            } else {
                assert_eq!(message, "BUY_INTENT cap_p=10004", "cycle {cycle} boundary");
            }
        }
        assert_eq!(
            step_row(&mut lab, sell_time + 3100, 10002, 10003),
            "BUY qty=100 price_p=10003"
        );
        assert_eq!(
            step_row(&mut lab, sell_time + 3200, 10053, 10054),
            "EXIT_INTENT Target"
        );
        assert_eq!(
            step_row(&mut lab, sell_time + 3300, 10053, 10054),
            "SELL Target price_p=10053 gross_p=5000 fees_p=2723 net_p=2277"
        );
        sell_time += 3300;
    }
    assert_eq!(sell_time, 63_200);
    // 2178 + 19 * 2277 = 45441.
    assert_eq!(
        snapshot(&lab),
        (
            "state=FLAT entries=20 closed_net_p=45441 locked=false".to_string(),
            20,
            45_441,
            false,
            false
        )
    );

    // Past cooldown expiry (63200 + 3000 = 66200), entries >= 20 alone denies
    // entry even with rising 3 and clean gates (lab/src/lib.rs:307).
    for k in 0..8 {
        let t = sell_time + 500 * (k as i64 + 1);
        let bid = 9997 + k as i64;
        assert_eq!(
            step_row(&mut lab, t, bid, bid + 1),
            "RISK_OR_COOLDOWN",
            "post-cap row {k}"
        );
    }
    assert_eq!(
        lab.report(),
        "state=FLAT entries=20 closed_net_p=45441 locked=false"
    );
}

fn step_rows(lab: &mut Lab, rows: &[(i64, i64, i64)]) -> Vec<String> {
    rows.iter()
        .map(|&(now, bid, ask)| step_row(lab, now, bid, ask))
        .collect()
}

#[test]
fn build15_fixture_oracle_explicit_paper_run_and_flat_default() {
    assert_eq!(SERIES.lines().count(), 14);
    let expected: Vec<&str> = EXPECTED.lines().collect();
    assert_eq!(expected.len(), 15);
    assert_eq!(expected[0], "SIMULATION_ONLY policy=Paper tick_p=1");
    assert_eq!(
        expected[14],
        "state=FLAT entries=2 closed_net_p=-2533 locked=false"
    );

    let quotes = fixture_quotes();
    assert_eq!(quotes.len(), 13);
    let (paper, messages) = run_quotes(Policy::Paper, 1, &quotes);
    for (index, line) in expected[1..14].iter().enumerate() {
        let (row_no, expected_message) = line.split_once(' ').expect("fixture row format");
        assert_eq!(row_no.parse::<usize>().unwrap(), index + 1);
        assert_eq!(
            messages[index],
            expected_message,
            "fixture row {}",
            index + 1
        );
    }
    assert_eq!(paper.report(), expected[14]);
    assert_eq!(paper.entries(), 2);
    assert_eq!(paper.closed_net_paise(), -2_533);
    assert!(!paper.is_blocked());
    assert!(!paper.has_open_exposure());

    // BUILD section 15 oracle: trade 1 +1080, trade 2 -3613, total -2533.
    assert_eq!(fees(10_000, 10_038, 100), Some(2_720));
    assert_eq!(fees(10_000, 9_991, 100), Some(2_713));
    assert_eq!((10_038 - 10_000) * N - 2_720, 1_080);
    assert_eq!((9_991 - 10_000) * N - 2_713, -3_613);
    assert_eq!(1_080 - 3_613, -2_533);
    let (first_trade, first_messages) = run_quotes(Policy::Paper, 1, &quotes[..7]);
    assert_eq!(
        first_messages[6],
        "SELL Target price_p=10038 gross_p=3800 fees_p=2720 net_p=1080"
    );
    assert_eq!(
        first_trade.report(),
        "state=FLAT entries=1 closed_net_p=1080 locked=false"
    );
    assert_eq!(
        paper.closed_net_paise() - first_trade.closed_net_paise(),
        -3_613
    );

    // Fixture prices are off-tick for tick=2.
    let mut tick_two = Lab::new(Policy::Paper, 2).unwrap();
    assert_eq!(tick_two.step(quotes[0]).err(), Some("off tick"));

    // Default policy (Certainty) stays flat with no entries on the same series.
    let (certainty, certainty_messages) = run_quotes(Policy::Certainty, 1, &quotes);
    assert!(certainty_messages.iter().all(|m| m == "NO_CERTAINTY"));
    assert_eq!(certainty.entries(), 0);
    assert_eq!(certainty.closed_net_paise(), 0);
    assert_eq!(
        certainty.report(),
        "state=FLAT entries=0 closed_net_p=0 locked=false"
    );
}

#[test]
fn deterministic_replay_matches_across_fresh_labs() {
    let quotes = fixture_quotes();
    let mut first = paper(1);
    let mut second = paper(1);
    for q in &quotes {
        assert_eq!(first.step(*q).unwrap(), second.step(*q).unwrap());
        assert_eq!(snapshot(&first), snapshot(&second));
    }
    assert_eq!(
        snapshot(&first),
        (
            "state=FLAT entries=2 closed_net_p=-2533 locked=false".to_string(),
            2,
            -2_533,
            false,
            false
        )
    );

    // Replay a second, pending-buy/exits sequence on fresh labs as well.
    let mut custom = target_armed_quotes();
    custom.push(quote(449, 449, 10038, 10039, 300, 100));
    custom.push(quote(450, 450, 10038, 10039, 300, 100));
    let (a, messages_a) = run_quotes(Policy::Paper, 1, &custom);
    let (b, messages_b) = run_quotes(Policy::Paper, 1, &custom);
    assert_eq!(messages_a, messages_b);
    assert_eq!(snapshot(&a), snapshot(&b));
    assert_eq!(messages_a[5], "LATENCY");
    assert_eq!(
        messages_a[6],
        "SELL Target price_p=10038 gross_p=3800 fees_p=2720 net_p=1080"
    );
    assert_eq!(
        snapshot(&a),
        (
            "state=FLAT entries=1 closed_net_p=1080 locked=false".to_string(),
            1,
            1_080,
            false,
            false
        )
    );
}

#[test]
fn report_and_metric_accessors_track_session_lifecycle() {
    let mut lab = paper(1);
    assert_eq!(
        snapshot(&lab),
        (
            "state=FLAT entries=0 closed_net_p=0 locked=false".to_string(),
            0,
            0,
            false,
            false
        )
    );

    step_all(&mut lab, &base_intent_quotes());
    assert_eq!(
        snapshot(&lab),
        (
            "state=UNRESOLVED entries=0 closed_net_p=0 locked=false".to_string(),
            0,
            0,
            false,
            true
        )
    );

    assert_eq!(
        lab.step(quote(300, 300, 9999, 10000, 300, 100)).unwrap(),
        "BUY qty=100 price_p=10000"
    );
    assert_eq!(
        snapshot(&lab),
        (
            "state=UNRESOLVED entries=1 closed_net_p=0 locked=false".to_string(),
            1,
            0,
            false,
            true
        )
    );

    assert_eq!(
        lab.step(quote(400, 400, 10038, 10039, 300, 100)).unwrap(),
        "EXIT_INTENT Target"
    );
    assert_eq!(
        snapshot(&lab),
        (
            "state=UNRESOLVED entries=1 closed_net_p=0 locked=false".to_string(),
            1,
            0,
            false,
            true
        )
    );

    assert_eq!(
        lab.step(quote(500, 500, 10038, 10039, 300, 100)).unwrap(),
        "SELL Target price_p=10038 gross_p=3800 fees_p=2720 net_p=1080"
    );
    assert_eq!(
        snapshot(&lab),
        (
            "state=FLAT entries=1 closed_net_p=1080 locked=false".to_string(),
            1,
            1080,
            false,
            false
        )
    );
}
