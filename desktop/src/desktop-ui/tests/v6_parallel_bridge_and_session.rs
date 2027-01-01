#![forbid(unsafe_code)]

//! Parallel verification suite: desktop bridge constants, 22-screen disposition
//! contract, accessibility zoom/defaults, and bounded local UI caches.
//!
//! Runs without spawning a native OS GUI window.
//! NOT executed locally under workspace resource restrictions.

use desktop_ui::bridge::{BRIDGE_REPLY_CAPACITY, BRIDGE_REQUEST_CAPACITY, WORKER_IDLE_POLL_MS};
use desktop_ui::{
    clamp_text_zoom, ExperimentRegistryCache, FinancialNewsCache, ThemeMode, UiExperienceMode,
    UiSettingsState, ViewDisposition, MAX_TEXT_ZOOM, MIN_TEXT_ZOOM, VIEW_DISPOSITIONS,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "tide-v6-par-ui-{label}-{}-{nanos}-{seq}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn bridge_bounds_and_22_screen_disposition_matrix_stay_authoritative() {
    assert_eq!(BRIDGE_REQUEST_CAPACITY, 8);
    assert_eq!(BRIDGE_REPLY_CAPACITY, 8);
    assert_eq!(WORKER_IDLE_POLL_MS, 50);

    assert_eq!(VIEW_DISPOSITIONS.len(), 22);
    for (pos, entry) in VIEW_DISPOSITIONS.iter().enumerate() {
        assert_eq!(entry.index as usize, pos + 1);
        assert!(!entry.label.trim().is_empty());
        assert!(!entry.reason.trim().is_empty());
    }

    // Screen 19: the offline AI form is partial pending the remaining V6-27 UI.
    let ai_entry = &VIEW_DISPOSITIONS[18];
    assert_eq!(ai_entry.disposition, ViewDisposition::Partial);
    assert_eq!(ai_entry.route, "AiExplanation");
    assert!(ai_entry.reason.contains("V6-27"));

    // Screen 20: Live Trading Authorization permanently blocked.
    let live_entry = &VIEW_DISPOSITIONS[19];
    assert_eq!(live_entry.disposition, ViewDisposition::Blocked);
    assert!(live_entry.reason.contains("SIMULATION_ONLY"));

    // Screen 22: Native Windows acceptance deferred to owner (V6-33).
    let native_entry = &VIEW_DISPOSITIONS[21];
    assert_eq!(native_entry.disposition, ViewDisposition::Deferred);
    assert!(native_entry.reason.contains("V6-33"));
}

#[test]
fn text_zoom_clamping_and_ui_settings_defaults_are_safe() {
    assert_eq!(clamp_text_zoom(0.1), MIN_TEXT_ZOOM);
    assert_eq!(clamp_text_zoom(5.0), MAX_TEXT_ZOOM);
    assert_eq!(clamp_text_zoom(1.25), 1.25);

    let defaults = UiSettingsState::default();
    assert_eq!(defaults.mode, ThemeMode::Dark);
    assert_eq!(defaults.text_zoom, 1.0);
    assert_eq!(defaults.experience, UiExperienceMode::Beginner);
    assert!(!defaults.constrained_pressure_mode);
    assert!(defaults.status_note.is_none());
}

#[test]
fn experiment_and_news_caches_enforce_bounds_and_quarantine_corrupt_records() {
    let dir = temp_dir("caches");

    // Missing directory / file report clean non-panicking errors.
    let mut exp_cache = ExperimentRegistryCache::default();
    let missing_dir = dir.join("missing");
    exp_cache.refresh(&missing_dir.display().to_string(), 16);
    assert!(exp_cache.loaded);
    assert!(exp_cache.error.is_some());
    assert!(exp_cache.rows.is_empty());

    // First check all three fixture types without hitting the scan limit.
    let exp_dir = dir.join("exps");
    std::fs::create_dir_all(&exp_dir).unwrap();
    for i in 0..3 {
        let p = exp_dir.join(format!("exp_{i:02}.json"));
        let body = if i == 0 {
            "{not-valid-json".to_string()
        } else if i == 1 {
            format!("{{\"pad\":\"{}\"}}", "x".repeat(70_000))
        } else {
            serde_json::json!({
                "experiment_id": format!("exp-{i:02}"),
                "strategy_id": "strat-a",
                "trial_count": i,
                "verdict": if i == 2 { "QUALIFIED" } else { "REJECTED" }
            })
            .to_string()
        };
        std::fs::write(p, body).unwrap();
    }
    exp_cache.refresh(&exp_dir.display().to_string(), 64);
    assert!(exp_cache.error.is_none());
    assert_eq!(exp_cache.rows.len(), 2);
    assert!(exp_cache.rows.iter().any(|row| row.verdict == "QUALIFIED" && !row.rejected));
    assert!(exp_cache.rows.iter().any(|row| row.verdict == "MALFORMED" && row.rejected));

    // Directory enumeration order may vary. At most one of the 32 scanned
    // records can be skipped, because only the oversized file is excluded.
    for i in 3..35 {
        let file = exp_dir.join(format!("exp_{i:02}.json"));
        std::fs::write(file, r#"{"verdict":"REJECTED"}"#).unwrap();
    }
    exp_cache.refresh(&exp_dir.display().to_string(), 64);
    assert!(exp_cache.error.is_none());
    assert!((31..=32).contains(&exp_cache.rows.len()));

    // News JSONL: malformed JSON line, schema-incomplete JSON line, valid line.
    let news_file = dir.join("news.jsonl");
    let valid_line = serde_json::json!({
        "record_id": "n-1",
        "source": "exchange-filing",
        "published_at_utc": "2026-04-01T09:00:00Z",
        "observed_at_utc": "2026-04-01T09:01:00Z",
        "quarantined": false,
        "text": "Quarterly filing published."
    })
    .to_string();
    let schema_bad = serde_json::json!({"record_id": "n-bad"}).to_string();
    std::fs::write(
        &news_file,
        format!("{valid_line}\n{{broken-json\n{schema_bad}\n"),
    )
    .unwrap();

    let mut news_cache = FinancialNewsCache::default();
    news_cache.refresh(&news_file.display().to_string(), 10);
    assert!(news_cache.error.is_none());
    assert_eq!(news_cache.records.len(), 3);
    assert!(!news_cache.records[0].quarantined);
    assert!(news_cache.records[1].quarantined);
    assert_eq!(
        news_cache.records[1].quarantine_reason.as_deref(),
        Some("MALFORMED_JSONL")
    );
    assert!(news_cache.records[2].quarantined);
    assert_eq!(
        news_cache.records[2].quarantine_reason.as_deref(),
        Some("MALFORMED_SCHEMA")
    );

    // Oversized (>256 KiB) news JSONL is refused cleanly.
    let big_news = dir.join("big-news.jsonl");
    std::fs::write(&big_news, vec![b'a'; 270_000]).unwrap();
    news_cache.refresh(&big_news.display().to_string(), 10);
    assert!(news_cache.records.is_empty());
    assert!(news_cache
        .error
        .as_deref()
        .is_some_and(|e| e.contains("256 KiB")));

    let _ = std::fs::remove_dir_all(&dir);
}
