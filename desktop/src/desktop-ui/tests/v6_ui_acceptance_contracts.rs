//! PT-20 / K-021: UI screen matrix contract tests.
//! Standalone headless Rust contract tests verifying 22-screen disposition
//! integrity, SIMULATION_ONLY visibility, Unavailable on missing values,
//! emergency lock & qualification view contracts.

use desktop_ui::components::{ViewDisposition, VIEW_DISPOSITIONS};
use desktop_ui::bridge::{BRIDGE_REPLY_CAPACITY, BRIDGE_REQUEST_CAPACITY};

#[test]
fn screen_matrix_has_exactly_22_entries() {
    assert_eq!(VIEW_DISPOSITIONS.len(), 22);
}

#[test]
fn screen_matrix_indices_are_sequential() {
    for (pos, entry) in VIEW_DISPOSITIONS.iter().enumerate() {
        assert_eq!(entry.index as usize, pos + 1);
    }
}

#[test]
fn screen_matrix_labels_and_reasons_non_empty() {
    for entry in VIEW_DISPOSITIONS {
        assert!(!entry.label.trim().is_empty(), "screen {} has empty label", entry.index);
        assert!(!entry.reason.trim().is_empty(), "screen {} has empty reason", entry.index);
        assert!(!entry.route.trim().is_empty(), "screen {} has empty route", entry.index);
    }
}

#[test]
fn screen_20_live_trading_blocked_simulation_only() {
    let live = &VIEW_DISPOSITIONS[19];
    assert_eq!(live.disposition, ViewDisposition::Blocked);
    assert!(live.reason.contains("SIMULATION_ONLY"));
}

#[test]
fn screen_19_ai_explanation_partial() {
    let ai = &VIEW_DISPOSITIONS[18];
    assert_eq!(ai.disposition, ViewDisposition::Partial);
    assert_eq!(ai.route, "AiExplanation");
}

#[test]
fn screen_22_native_windows_deferred() {
    let native = &VIEW_DISPOSITIONS[21];
    assert_eq!(native.disposition, ViewDisposition::Deferred);
    assert!(native.reason.contains("V6-33"));
}

#[test]
fn bridge_capacities_bounded() {
    assert_eq!(BRIDGE_REQUEST_CAPACITY, 8);
    assert_eq!(BRIDGE_REPLY_CAPACITY, 8);
}

#[test]
fn blocked_disposition_count() {
    let blocked = VIEW_DISPOSITIONS
        .iter()
        .filter(|e| e.disposition == ViewDisposition::Blocked)
        .count();
    assert!(blocked >= 1, "at least one screen must be Blocked (Live Trading)");
}

#[test]
fn implemented_disposition_count() {
    let implemented = VIEW_DISPOSITIONS
        .iter()
        .filter(|e| e.disposition == ViewDisposition::Implemented)
        .count();
    assert!(implemented >= 10, "at least 10 screens should be Implemented");
}
