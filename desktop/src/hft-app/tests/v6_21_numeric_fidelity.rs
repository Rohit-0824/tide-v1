//! V6-21 pure-std redaction hardening, Unicode whitespace loopback rejection, and NumericFidelityGuard tests.

use hft_app::ai_provider::{
    contains_secret_pattern, is_loopback_endpoint, verify_numeric_fidelity,
    verify_numeric_fidelity_with_citations, Explanation, GroundedContext, GroundedValue,
    ProviderTier, AI_PROVIDER_SCHEMA_VERSION,
};
use std::collections::BTreeMap;

fn sample_context() -> GroundedContext {
    let mut facts = BTreeMap::new();
    facts.insert("net_pnl_p".to_string(), GroundedValue::IntPaise(12_550));
    facts.insert("loss_pnl_p".to_string(), GroundedValue::IntPaise(-12_550));
    facts.insert("min_pnl_p".to_string(), GroundedValue::IntPaise(i64::MIN));
    facts.insert("trade_count".to_string(), GroundedValue::Count(4));
    facts.insert("sharpe_ratio".to_string(), GroundedValue::Float(0.42));
    GroundedContext {
        schema_version: AI_PROVIDER_SCHEMA_VERSION,
        topic: "V6-21 numeric fidelity".to_string(),
        simulation_only: true,
        snapshot_sha256: Some("a".repeat(64)),
        facts,
    }
}

#[test]
fn redaction_and_unicode_whitespace_loopback_hardening() {
    for sample in [
        "Authorization : placeholder",
        "Authorization\u{00a0}: placeholder",
        "\"authorization\": \"placeholder\"",
        "'api_key': 'placeholder'",
        "'token' = 'placeholder'",
        "x-api-key: placeholder",
        "Cookie: sid=placeholder",
        "Set-Cookie: sid=placeholder",
    ] {
        assert!(contains_secret_pattern(sample), "expected secret match for {sample}");
    }
    assert!(!contains_secret_pattern("max_token: 512"));
    assert!(!is_loopback_endpoint("http://127.0.0.1\u{00a0}:8080/v1"));
    assert!(!is_loopback_endpoint("http://localhost\u{2003}/v1"));
    assert!(is_loopback_endpoint("http://127.0.0.1:8080/v1"));
}

#[test]
fn numeric_fidelity_passes_exact_values_and_closes_goldfish_bypasses() {
    let ctx = sample_context();
    let ok = Explanation {
        schema_version: AI_PROVIDER_SCHEMA_VERSION,
        provider_tier: ProviderTier::Tier1LocalSidecar,
        provider_id: "stub".to_string(),
        summary: "Study src-alpha (DR30) reports INR 125.50 (12550 paise), - INR 125.50 stress, INR-125.50 alt, -9223372036854775808 paise floor, 4 trades, sharpe 0.42. Tier 0 baseline.".to_string(),
        cited_fields: vec![
            "net_pnl_p".to_string(),
            "loss_pnl_p".to_string(),
            "min_pnl_p".to_string(),
            "trade_count".to_string(),
            "sharpe_ratio".to_string(),
        ],
        caveats: vec![],
        simulation_only: true,
        authorizes_live_trading: false,
        mutates_oms_or_risk: false,
        fallback_used: false,
        fallback_reason: None,
    };
    let ok_rep = verify_numeric_fidelity_with_citations(&ok, &ctx, &["src-alpha"], &["DR30"]);
    assert!(ok_rep.verified, "expected verified report: {ok_rep:?}");

    // Ensure no hang/loop on signed prefix forms and reject fabricated/bypass strings.
    for bad_summary in [
        "Net profit INR 999.00 across 4 trades.",
        "Net result is INR 12550.",
        "Net result is Rs 999.",
        "Net result is INR999.",
        "Net result is INR 1e309.",
        "Double neg -INR -125.50.",
        "Contradictory -INR +125.50.",
        "Contradictory plain - +12550.",
        "Spaced plain loss - 12550.",
        "Spaced plain trades - 4.",
        "Spaced plain sharpe - 0.42.",
        "Mixed INR 125.50 paise.",
        "Word bypass profit999 and profit_999.",
        "Unbounded v6-999999.99 and rev-999999.",
        "Signed edge _-1 src--1 exp-+5.",
        "Trades were -4 and sharpe -0.42.",
    ] {
        let bad = Explanation {
            summary: bad_summary.to_string(),
            cited_fields: vec![
                "net_pnl_p".to_string(),
                "trade_count".to_string(),
                "sharpe_ratio".to_string(),
            ],
            ..ok.clone()
        };
        let rep = verify_numeric_fidelity_with_citations(&bad, &ctx, &["src-alpha"], &["DR30"]);
        assert!(!rep.verified, "expected rejection for: {bad_summary} ({rep:?})");
    }

    // "orders. 4" must NOT misparse as INR 4.
    let orders_dot = Explanation {
        summary: "Count across orders. 4.".to_string(),
        cited_fields: vec!["trade_count".to_string()],
        ..ok.clone()
    };
    assert!(
        verify_numeric_fidelity_with_citations(&orders_dot, &ctx, &[], &[]).verified,
        "orders. 4 should parse 4 as plain Count(4)"
    );

    // Fabricated DR citation rejected even with lowercase dr999 and empty allowlist.
    let fab_dr = Explanation {
        summary: "Per dr999, net 12550 paise.".to_string(),
        cited_fields: vec!["net_pnl_p".to_string()],
        ..ok.clone()
    };
    let dr_rep = verify_numeric_fidelity(&fab_dr, &ctx);
    assert!(!dr_rep.verified);
    assert!(dr_rep.reason_codes.iter().any(|c| c == "FABRICATED_CITATION"));

    // Missing citation when numeric claims appear.
    let no_cite = Explanation {
        summary: "Net pnl was 12550 paise.".to_string(),
        cited_fields: vec![],
        ..ok
    };
    let nc_rep = verify_numeric_fidelity(&no_cite, &ctx);
    assert!(!nc_rep.verified);
    assert!(nc_rep.reason_codes.iter().any(|c| c == "MISSING_CITATION"));
}
