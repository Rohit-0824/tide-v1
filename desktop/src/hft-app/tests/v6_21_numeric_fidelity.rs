//! V6-21 pure-std redaction hardening, Unicode whitespace loopback rejection, and NumericFidelityGuard tests.

use hft_app::ai_provider::{
    contains_secret_pattern, is_loopback_endpoint, verify_numeric_fidelity, Explanation,
    GroundedContext, GroundedValue, ProviderTier, AI_PROVIDER_SCHEMA_VERSION,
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
        "\"authorization\": \"placeholder\"",
        "'api_key': 'placeholder'",
        "'token' = 'placeholder'",
        "x-api-key: placeholder",
        "Set-Cookie: sid=placeholder",
    ] {
        assert!(contains_secret_pattern(sample), "expected secret match for {sample}");
    }
    assert!(!is_loopback_endpoint("http://127.0.0.1\u{00a0}:8080/v1"));
    assert!(!is_loopback_endpoint("http://localhost\u{2003}/v1"));
    assert!(is_loopback_endpoint("http://127.0.0.1:8080/v1"));
}

#[test]
fn numeric_fidelity_passes_exact_values_and_rejects_fabrications_and_scale_mismatch() {
    let ctx = sample_context();
    let ok = Explanation {
        schema_version: AI_PROVIDER_SCHEMA_VERSION,
        provider_tier: ProviderTier::Tier1LocalSidecar,
        provider_id: "stub".to_string(),
        summary: "Study src-alpha (DR30) reports INR 125.50 (12550 paise), -INR 125.50 stress, 4 trades, sharpe 0.42. Tier 0 baseline.".to_string(),
        cited_fields: vec![
            "net_pnl_p".to_string(),
            "loss_pnl_p".to_string(),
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
    let ok_rep = verify_numeric_fidelity(&ok, &ctx);
    assert!(ok_rep.verified, "expected verified report: {ok_rep:?}");

    let bad_num = Explanation {
        summary: "Net profit INR 999.00 across 4 trades.".to_string(),
        ..ok.clone()
    };
    let bad_rep = verify_numeric_fidelity(&bad_num, &ctx);
    assert!(!bad_rep.verified);
    assert!(bad_rep.reason_codes.iter().any(|c| c == "NUMERIC_FIDELITY_FAILED"));

    let bad_scale = Explanation {
        summary: "Net result is INR 12550.".to_string(),
        cited_fields: vec!["net_pnl_p".to_string()],
        ..ok.clone()
    };
    let scale_rep = verify_numeric_fidelity(&bad_scale, &ctx);
    assert!(!scale_rep.verified);
    assert!(scale_rep.reason_codes.iter().any(|c| c == "NUMERIC_FIDELITY_FAILED"));

    let sign_flip = Explanation {
        summary: "Trades were -4 and sharpe -0.42.".to_string(),
        cited_fields: vec!["trade_count".to_string(), "sharpe_ratio".to_string()],
        ..ok.clone()
    };
    assert!(!verify_numeric_fidelity(&sign_flip, &ctx).verified);

    let no_cite = Explanation {
        summary: "Net pnl was 12550 paise.".to_string(),
        cited_fields: vec![],
        ..ok
    };
    let nc_rep = verify_numeric_fidelity(&no_cite, &ctx);
    assert!(!nc_rep.verified);
    assert!(nc_rep.reason_codes.iter().any(|c| c == "MISSING_CITATION"));
}
