//! PT-22 / T01/T02/T08: independent desktop-UI presentation acceptance.
//!
//! This module is an *independent* acceptance layer for the presentation
//! boundary. It re-derives the expected Indian-grouped financial text from a
//! from-scratch reference oracle (never calling the production algorithm it is
//! checking) and cross-checks the 22-screen disposition matrix against the
//! navigation model it is actually rendered through. The SIMULATION_ONLY
//! contract is asserted, not assumed.
//!
//! It adds no production code, introduces no dependencies, touches no reserved
//! file, and keeps the presentation layer free of any trading behaviour.

use core_types::{Money, Price, Qty};
use desktop_ui::{
    format_money_ascii, format_money_inr, format_pnl_inr, format_price_inr, format_qty,
    ViewDisposition, PRIMARY_NAV, REFERENCE_SCREEN_LABELS, VIEW_DISPOSITIONS,
};

const RUPEE: char = '\u{20b9}';

/// Independent reference implementation of Indian digit grouping:
/// the final three digits form one group, and every remaining group holds two
/// digits. Written to be obviously correct rather than fast.
fn ref_group_indian(n: u64) -> String {
    let digits = n.to_string();
    if digits.len() <= 3 {
        return digits;
    }
    let (head, tail) = digits.split_at(digits.len() - 3);
    let mut parts: Vec<&str> = Vec::new();
    let mut end = head.len();
    while end > 2 {
        parts.push(&head[end - 2..end]);
        end -= 2;
    }
    parts.push(&head[..end]);
    parts.reverse();
    format!("{},{}", parts.join(","), tail)
}

/// `(negative, rupee_integer_part, paise_fraction)` for a paise amount.
fn ref_parts(v: i64) -> (bool, u64, u64) {
    let magnitude = v.unsigned_abs();
    (v < 0, magnitude / 100, magnitude % 100)
}

fn ref_money_inr(v: i64) -> String {
    let (negative, int_part, frac_part) = ref_parts(v);
    format!(
        "{}{}{}.{:02}",
        if negative { "-" } else { "" },
        RUPEE,
        ref_group_indian(int_part),
        frac_part
    )
}

fn ref_money_ascii(v: i64) -> String {
    let (negative, int_part, frac_part) = ref_parts(v);
    format!(
        "{}Rs. {}.{:02}",
        if negative { "-" } else { "" },
        ref_group_indian(int_part),
        frac_part
    )
}

fn ref_pnl_inr(v: i64) -> String {
    if v > 0 {
        format!("+{}", ref_money_inr(v))
    } else {
        ref_money_inr(v)
    }
}

/// Deterministic 64-bit LCG (numerical recipes constants): a reproducible
/// spread across the whole `i64` domain without pulling in an rng dependency.
fn next_lcg(state: &mut u64) -> u64 {
    *state = state
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    *state
}

const BOUNDARY_PAISE: &[i64] = &[
    0,
    1,
    -1,
    5,
    -5,
    99,
    100,
    999,
    -999,
    1_000,
    -1_000,
    99_999,
    100_000,
    -100_000,
    999_999,
    1_000_000,
    -1_000_000,
    125_000_000,
    -125_000_000,
    1_000_000_000,
    100_000_000_00, // 10,000,000,000 paise = 100,000,000 rupees -> 9-digit rupee part
    i64::MAX,
    i64::MIN,
];

#[test]
fn indian_money_formatting_matches_independent_oracle_on_boundaries() {
    for &v in BOUNDARY_PAISE {
        assert_eq!(
            format_money_inr(Money(v)),
            ref_money_inr(v),
            "money INR mismatch at {v} paise"
        );
        assert_eq!(
            format_money_ascii(Money(v)),
            ref_money_ascii(v),
            "money ASCII mismatch at {v} paise"
        );
    }
}

#[test]
fn indian_money_formatting_matches_independent_oracle_on_seeded_random_range() {
    let mut state = 0x1234_5678_9abc_def0u64;
    for _ in 0..3_000 {
        let v = next_lcg(&mut state) as i64;
        assert_eq!(format_money_inr(Money(v)), ref_money_inr(v), "mismatch at {v}");
        assert_eq!(format_money_ascii(Money(v)), ref_money_ascii(v), "ascii mismatch at {v}");
    }
}

#[test]
fn price_projection_equals_money_projection_of_same_paise() {
    for &p in &[1i64, 5, 100, 250_000, 12_345_678, i64::MAX] {
        assert_eq!(format_price_inr(Price(p)), ref_money_inr(p), "price mismatch at {p}");
        assert_eq!(format_price_inr(Price(p)), format_money_inr(Money(p)));
    }
}

#[test]
fn pnl_sign_is_carried_by_text_not_colour_only() {
    assert!(format_pnl_inr(Money(1)).starts_with('+'));
    assert!(format_pnl_inr(Money(i64::MAX)).starts_with('+'));
    assert!(format_pnl_inr(Money(-1)).starts_with('-'));
    assert!(format_pnl_inr(Money(i64::MIN)).starts_with('-'));
    // Zero is unsigned: neither a gain nor a loss is implied.
    assert_eq!(format_pnl_inr(Money(0)), ref_money_inr(0));
    for &v in BOUNDARY_PAISE {
        assert_eq!(format_pnl_inr(Money(v)), ref_pnl_inr(v), "pnl mismatch at {v}");
    }
}

#[test]
fn qty_formatting_matches_independent_grouping_with_suffix() {
    for &n in &[0i64, 1, 999, 1_000, 99_999, 100_000, 125_000, i64::MAX] {
        assert_eq!(
            format_qty(Qty(n)),
            format!("{} shares", ref_group_indian(n as u64)),
            "qty mismatch at {n}"
        );
    }
}

#[test]
fn primary_routes_resolve_within_navigation_bounds() {
    for entry in VIEW_DISPOSITIONS {
        assert!(!entry.route.trim().is_empty(), "screen {} has empty route", entry.index);
        if let Some(inner) = entry.route.strip_prefix("Primary(").and_then(|r| r.strip_suffix(')')) {
            let index: usize = inner
                .parse()
                .unwrap_or_else(|_| panic!("screen {} route {} is not numeric", entry.index, entry.route));
            assert!(
                index < PRIMARY_NAV.len(),
                "screen {} routes to Primary({index}) but navigation has only {} entries",
                entry.index,
                PRIMARY_NAV.len()
            );
        }
    }
}

#[test]
fn navigation_model_is_unique_and_well_formed() {
    let mut ids = std::collections::BTreeSet::new();
    let mut labels = std::collections::BTreeSet::new();
    for item in PRIMARY_NAV {
        assert!(!item.id.trim().is_empty());
        assert!(!item.label.trim().is_empty());
        assert!(!item.description.trim().is_empty(), "nav {} lacks a description", item.id);
        assert!(ids.insert(item.id), "duplicate nav id {}", item.id);
        assert!(labels.insert(item.label), "duplicate nav label {}", item.label);
    }
    assert_eq!(PRIMARY_NAV.len(), 6);

    let mut reference = std::collections::BTreeSet::new();
    for label in REFERENCE_SCREEN_LABELS {
        assert!(!label.trim().is_empty());
        assert!(reference.insert(*label), "duplicate reference label {label}");
    }
    assert_eq!(REFERENCE_SCREEN_LABELS.len(), 9);
}

#[test]
fn screen_matrix_labels_are_unique_and_counts_are_consistent() {
    let mut labels = std::collections::BTreeSet::new();
    let mut implemented = 0usize;
    let mut partial = 0usize;
    let mut blocked = 0usize;
    let mut deferred = 0usize;
    for entry in VIEW_DISPOSITIONS {
        assert!(labels.insert(entry.label), "duplicate screen label {}", entry.label);
        match entry.disposition {
            ViewDisposition::Implemented => implemented += 1,
            ViewDisposition::Partial => partial += 1,
            ViewDisposition::Blocked => blocked += 1,
            ViewDisposition::Deferred => deferred += 1,
        }
    }
    assert_eq!(implemented + partial + blocked + deferred, 22);
    // V6-27 (AI drawer) is the only Partial; the two live-money screens are
    // Blocked; the native installer gate is Deferred for the owner.
    assert_eq!(partial, 1, "only the AI explanation screen may be Partial");
    assert!(deferred >= 1, "the native installer acceptance gate must be Deferred");
    assert!(implemented >= 18, "at least 18 screens must be Implemented");
}

#[test]
fn blocked_screens_are_safety_blocked_and_simulation_only_is_preserved() {
    let blocked: Vec<_> = VIEW_DISPOSITIONS
        .iter()
        .filter(|e| e.disposition == ViewDisposition::Blocked)
        .collect();
    assert_eq!(blocked.len(), 2, "exactly the two live-money screens are Blocked");
    for entry in blocked {
        let reason = entry.reason;
        assert!(
            reason.contains("SIMULATION_ONLY")
                || reason.contains("PROVIDERS_OFF")
                || reason.to_ascii_lowercase().contains("not authorized"),
            "blocked screen {} has a non-safety reason: {reason}",
            entry.index
        );
    }
}
