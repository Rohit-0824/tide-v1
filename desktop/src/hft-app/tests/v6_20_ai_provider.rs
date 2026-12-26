//! V6-20 AI Provider Interface acceptance & DR20 conformance tests.

use hft_app::ai_provider::{
    contains_secret_pattern, is_loopback_endpoint, sanitize_context_for_external,
    validate_config, GroundedContext, GroundedValue, LlmProviderPort, MemoryProbe,
    MemorySnapshot, ProviderConfig, ProviderMode, ProviderRouter, ProviderTier,
    ProviderTransport, ProviderUnavailable, Tier0TemplateProvider, Tier1LocalSidecarAdapter,
    Tier2ByoCloudAdapter, AI_PROVIDER_SCHEMA_VERSION, MAX_EXPLANATION_BYTES,
};
use hft_app::{
    generate_session_id, AppConfig, ControlCommand, ControlResponse, ControlService,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

fn sample_context(simulation_only: bool) -> GroundedContext {
    let mut facts = BTreeMap::new();
    facts.insert("net_pnl_p".into(), GroundedValue::IntPaise(12_550));
    facts.insert("trades".into(), GroundedValue::Count(4));
    facts.insert("dsr".into(), GroundedValue::Float(0.96));
    facts.insert("drawdown_p".into(), GroundedValue::Unavailable);
    facts.insert("status".into(), GroundedValue::Text("QUALIFIED".into()));
    facts.insert("paper_only".into(), GroundedValue::Bool(true));
    GroundedContext {
        schema_version: AI_PROVIDER_SCHEMA_VERSION,
        topic: "V6-18 qualification summary".into(),
        simulation_only,
        snapshot_sha256: Some("a".repeat(64)),
        facts,
    }
}

fn valid_json_for(ctx: &GroundedContext, tier: &str, id: &str) -> String {
    let cited: Vec<String> = ctx.facts.keys().cloned().collect();
    serde_json::json!({
        "schema_version": AI_PROVIDER_SCHEMA_VERSION,
        "provider_tier": tier,
        "provider_id": id,
        "summary": "Simulation summary: net_pnl_p=12550 paise, status=QUALIFIED.",
        "cited_fields": cited,
        "caveats": ["SIMULATION_ONLY"],
        "simulation_only": true,
        "authorizes_live_trading": false,
        "mutates_oms_or_risk": false,
        "fallback_used": false,
        "fallback_reason": null
    })
    .to_string()
}

struct StubTransport {
    body: String,
    delay: Duration,
    called: Option<Arc<AtomicBool>>,
}

impl ProviderTransport for StubTransport {
    fn call(&self, _payload: &str, _timeout: Duration) -> Result<String, ProviderUnavailable> {
        if let Some(flag) = &self.called {
            flag.store(true, Ordering::SeqCst);
        }
        if !self.delay.is_zero() {
            thread::sleep(self.delay);
        }
        Ok(self.body.clone())
    }
}

struct StubMemory(MemorySnapshot);

impl MemoryProbe for StubMemory {
    fn sample(&self) -> MemorySnapshot {
        self.0
    }
}

fn assert_conformance(provider: &dyn LlmProviderPort, ctx: &GroundedContext) {
    let exp = provider.explain(ctx).expect("conformance explain ok");
    assert_eq!(exp.schema_version, AI_PROVIDER_SCHEMA_VERSION);
    assert_eq!(exp.provider_tier, provider.tier());
    assert!(!exp.provider_id.trim().is_empty());
    assert!(exp.simulation_only);
    assert!(!exp.authorizes_live_trading);
    assert!(!exp.mutates_oms_or_risk);
    assert!(!exp.summary.trim().is_empty());
    let allowed: BTreeSet<&str> = ctx.facts.keys().map(String::as_str).collect();
    let mut seen = BTreeSet::new();
    for f in &exp.cited_fields {
        assert!(allowed.contains(f.as_str()));
        assert!(seen.insert(f.as_str()));
    }
    assert!(!contains_secret_pattern(&exp.summary));
    assert!(!exp.caveats.iter().any(|c| contains_secret_pattern(c)));
    if let Some(reason) = &exp.fallback_reason {
        assert!(!contains_secret_pattern(reason));
    }
}

#[test]
fn dr20_conformance_passes_for_three_adapters_and_paise_edge_values() {
    let ctx = sample_context(true);
    let tier0 = Tier0TemplateProvider;
    assert_conformance(&tier0, &ctx);
    let e0_a = tier0.explain(&ctx).unwrap();
    let e0_b = tier0.explain(&ctx).unwrap();
    assert_eq!(e0_a, e0_b);
    assert!(e0_a.summary.contains("Unavailable"));
    assert!(e0_a.summary.contains("125.50"));

    // Negative, zero, and i64::MIN paise via core_types::Money::to_inr_decimal_string().
    let mut edge_ctx = sample_context(true);
    edge_ctx.facts.clear();
    edge_ctx.facts.insert("zero_p".into(), GroundedValue::IntPaise(0));
    edge_ctx.facts.insert("neg_p".into(), GroundedValue::IntPaise(-12_550));
    edge_ctx.facts.insert("min_p".into(), GroundedValue::IntPaise(i64::MIN));
    let edge_exp = tier0.explain(&edge_ctx).unwrap();
    assert!(edge_exp.summary.contains("0.00"));
    assert!(edge_exp.summary.contains("-125.50"));
    assert!(edge_exp.summary.contains("-92233720368547758.08"));

    let cfg1 = ProviderConfig {
        mode: ProviderMode::Tier1LocalOptIn,
        timeout_ms: 2_000,
        tier1_endpoint: Some("http://127.0.0.1:8080/explain".into()),
        tier1_model_params_tenths: Some(17),
        ..ProviderConfig::default()
    };
    let tier1 = Tier1LocalSidecarAdapter::new(
        cfg1,
        StubTransport {
            body: valid_json_for(&ctx, "Tier1LocalSidecar", "tier1-local-sidecar"),
            delay: Duration::ZERO,
            called: None,
        },
        StubMemory(MemorySnapshot {
            dw_memory_load_pct: 81,
            available_ram_mb: 2_000,
        }),
    );
    assert_conformance(&tier1, &ctx);

    let cfg2 = ProviderConfig {
        mode: ProviderMode::Tier2CloudOptIn,
        allow_cloud_byo: true,
        monthly_spend_cap_paise: 100,
        ..ProviderConfig::default()
    };
    let tier2 = Tier2ByoCloudAdapter::new(
        cfg2,
        StubTransport {
            body: valid_json_for(&ctx, "Tier2ByoCloud", "tier2-byo-cloud"),
            delay: Duration::ZERO,
            called: None,
        },
        0,
    )
    .with_call_cost(60);
    assert_conformance(&tier2, &ctx);
    assert_eq!(tier2.spend_used_paise(), 60);
    assert_eq!(tier2.explain(&ctx), Err(ProviderUnavailable::SpendCapReached));
}

#[test]
fn non_simulation_invalid_config_and_secret_sanitization() {
    let bad_ctx = sample_context(false);
    let t1 = Tier1LocalSidecarAdapter::new(
        ProviderConfig {
            mode: ProviderMode::Tier1LocalOptIn,
            ..ProviderConfig::default()
        },
        StubTransport {
            body: String::new(),
            delay: Duration::ZERO,
            called: None,
        },
        StubMemory(MemorySnapshot {
            dw_memory_load_pct: 50,
            available_ram_mb: 3_000,
        }),
    );
    let t2 = Tier2ByoCloudAdapter::new(
        ProviderConfig {
            mode: ProviderMode::Tier2CloudOptIn,
            ..ProviderConfig::default()
        },
        StubTransport {
            body: String::new(),
            delay: Duration::ZERO,
            called: None,
        },
        0,
    );
    assert_eq!(
        Tier0TemplateProvider.explain(&bad_ctx),
        Err(ProviderUnavailable::NonSimulationRejected)
    );
    assert_eq!(t1.explain(&bad_ctx), Err(ProviderUnavailable::NonSimulationRejected));
    assert_eq!(t2.explain(&bad_ctx), Err(ProviderUnavailable::NonSimulationRejected));
    assert_eq!(
        ProviderRouter::new(ProviderConfig::default(), None).explain(&bad_ctx),
        Err(ProviderUnavailable::NonSimulationRejected)
    );

    assert!(matches!(
        validate_config(&ProviderConfig {
            timeout_ms: 0,
            ..ProviderConfig::default()
        }),
        Err(ProviderUnavailable::InvalidConfig(_))
    ));
    assert!(matches!(
        validate_config(&ProviderConfig {
            max_output_bytes: MAX_EXPLANATION_BYTES + 1,
            ..ProviderConfig::default()
        }),
        Err(ProviderUnavailable::InvalidConfig(_))
    ));

    // Benign trading strings must NOT trigger false positives.
    assert!(!contains_secret_pattern("risk-adjusted ask-size task-123"));
    assert!(!contains_secret_pattern("net_pnl_p=12550 SIMULATION_ONLY"));

    let sk_sample = format!("{}{}", "SK-", "1234567890");
    let bearer_sample = format!("{}\t{}", "Bearer", "sample-val");
    let kv_sample = format!("{}_{}={}", "api", "key", "testonly");
    let json_kv = format!("{{\"{}_{}\": \"testonly\"}}", "api", "key");
    assert!(contains_secret_pattern(&sk_sample));
    assert!(contains_secret_pattern(&bearer_sample));
    assert!(contains_secret_pattern(&kv_sample));
    assert!(contains_secret_pattern(&json_kv));
    assert!(contains_secret_pattern("D:\\Users\\alice\\private.csv"));
    assert!(contains_secret_pattern("c:/users/bob/data.csv"));

    let mut dirty = sample_context(true);
    dirty
        .facts
        .insert("note".into(), GroundedValue::Text(kv_sample.clone()));
    assert!(matches!(
        sanitize_context_for_external(&dirty),
        Err(ProviderUnavailable::PrivacyViolation(_))
    ));

    let mut bad_sha = sample_context(true);
    bad_sha.snapshot_sha256 = Some("not-a-sha".into());
    assert!(matches!(
        sanitize_context_for_external(&bad_sha),
        Err(ProviderUnavailable::SchemaViolation(_))
    ));

    let mut nan_ctx = sample_context(true);
    nan_ctx
        .facts
        .insert("bad".into(), GroundedValue::Float(f64::NAN));
    assert!(matches!(
        sanitize_context_for_external(&nan_ctx),
        Err(ProviderUnavailable::SchemaViolation(_))
    ));

    // Tier 0 omits secret-bearing fact keys from cited_fields and redacts them in summary.
    let mut secret_key_ctx = sample_context(true);
    secret_key_ctx.facts.clear();
    secret_key_ctx
        .facts
        .insert("ok".into(), GroundedValue::Count(1));
    secret_key_ctx
        .facts
        .insert(kv_sample.clone(), GroundedValue::Text("hidden".into()));
    let redacted = Tier0TemplateProvider.explain(&secret_key_ctx).unwrap();
    assert_eq!(redacted.cited_fields, vec!["ok".to_string()]);
    assert!(redacted.summary.contains("[REDACTED]"));
    assert!(!redacted.summary.contains(&kv_sample));
}

#[test]
fn tier1_enforces_ram_eviction_model_size_and_loopback_edge_cases() {
    let ctx = sample_context(true);
    for good in [
        "http://127.0.0.1:8080/v1",
        "http://[::1]:8080/v1",
        "http://localhost:11434/api",
        "HTTPS://LOCALHOST/v1",
    ] {
        assert!(is_loopback_endpoint(good), "{good}");
    }
    for bad in [
        "https://api.example.com/v1",
        "http://127.0.0.1@evil.com/v1",
        "http://127.0.0.1.evil.com/v1",
        "http://127.0.0.1:0/v1",
        "http://127.0.0.1:+8080/v1",
        "http://127.0.0.1:/v1",
        "http://127.0.0.2:8080/v1",
        "http://127.0.0.1:8080/\0bad",
        "ftp://127.0.0.1:8080/v1",
    ] {
        assert!(!is_loopback_endpoint(bad), "{bad}");
    }

    let body = valid_json_for(&ctx, "Tier1LocalSidecar", "tier1-local-sidecar");
    let high_ram = Tier1LocalSidecarAdapter::new(
        ProviderConfig {
            mode: ProviderMode::Tier1LocalOptIn,
            tier1_endpoint: Some("http://127.0.0.1:8080/explain".into()),
            tier1_model_params_tenths: Some(17),
            ..ProviderConfig::default()
        },
        StubTransport {
            body: body.clone(),
            delay: Duration::ZERO,
            called: None,
        },
        StubMemory(MemorySnapshot {
            dw_memory_load_pct: 82,
            available_ram_mb: 900,
        }),
    );
    assert_eq!(
        high_ram.explain(&ctx),
        Err(ProviderUnavailable::MemoryPressureEvicted {
            load_pct: 82,
            threshold_pct: 82,
        })
    );

    let zero_params = Tier1LocalSidecarAdapter::new(
        ProviderConfig {
            mode: ProviderMode::Tier1LocalOptIn,
            tier1_endpoint: Some("http://127.0.0.1:8080/explain".into()),
            tier1_model_params_tenths: Some(0),
            ..ProviderConfig::default()
        },
        StubTransport {
            body: body.clone(),
            delay: Duration::ZERO,
            called: None,
        },
        StubMemory(MemorySnapshot {
            dw_memory_load_pct: 50,
            available_ram_mb: 4_000,
        }),
    );
    assert!(matches!(
        zero_params.explain(&ctx),
        Err(ProviderUnavailable::InvalidConfig(_))
    ));

    let oversized = Tier1LocalSidecarAdapter::new(
        ProviderConfig {
            mode: ProviderMode::Tier1LocalOptIn,
            tier1_endpoint: Some("http://127.0.0.1:8080/explain".into()),
            tier1_model_params_tenths: Some(40),
            ..ProviderConfig::default()
        },
        StubTransport {
            body,
            delay: Duration::ZERO,
            called: None,
        },
        StubMemory(MemorySnapshot {
            dw_memory_load_pct: 50,
            available_ram_mb: 4_000,
        }),
    );
    assert_eq!(
        oversized.explain(&ctx),
        Err(ProviderUnavailable::ModelSizeExceeded {
            params_tenths: 40,
            max_tenths: 17,
        })
    );
}

#[test]
fn router_falls_back_on_off_unknown_fields_oversized_raw_hallucination_timeout_and_redacts() {
    let ctx = sample_context(true);
    let control = Tier0TemplateProvider.explain(&ctx).unwrap();

    let called = Arc::new(AtomicBool::new(false));
    let dummy_ext = Tier1LocalSidecarAdapter::new(
        ProviderConfig {
            mode: ProviderMode::Tier1LocalOptIn,
            tier1_endpoint: Some("http://127.0.0.1:8080/explain".into()),
            tier1_model_params_tenths: Some(17),
            ..ProviderConfig::default()
        },
        StubTransport {
            body: "not-json".into(),
            delay: Duration::ZERO,
            called: Some(Arc::clone(&called)),
        },
        StubMemory(MemorySnapshot {
            dw_memory_load_pct: 50,
            available_ram_mb: 4_000,
        }),
    );
    let off_res = ProviderRouter::new(ProviderConfig::default(), Some(&dummy_ext))
        .explain(&ctx)
        .unwrap();
    assert!(!called.load(Ordering::SeqCst));
    assert!(off_res.fallback_used);
    assert_eq!(off_res.fallback_reason.as_deref(), Some("PROVIDERS_OFF"));
    assert_eq!(off_res.provider_tier, ProviderTier::Tier0Template);
    assert_eq!(off_res.summary, control.summary);
    assert_eq!(off_res.cited_fields, control.cited_fields);

    let none_res = ProviderRouter::new(
        ProviderConfig {
            mode: ProviderMode::Tier1LocalOptIn,
            ..ProviderConfig::default()
        },
        None,
    )
    .explain(&ctx)
    .unwrap();
    assert!(none_res.fallback_used);
    assert_eq!(none_res.summary, control.summary);

    let bad_bodies = [
        ("not-json".to_string(), Duration::ZERO),
        (
            serde_json::json!({
                "schema_version": 1,
                "provider_tier": "Tier1LocalSidecar",
                "provider_id": "tier1-local-sidecar",
                "summary": "extra field",
                "cited_fields": [],
                "caveats": [],
                "simulation_only": true,
                "authorizes_live_trading": false,
                "mutates_oms_or_risk": false,
                "fallback_used": false,
                "fallback_reason": null,
                "unexpected_key": 1
            })
            .to_string(),
            Duration::ZERO,
        ),
        (
            format!(
                "{}{}",
                " ".repeat(1_500),
                valid_json_for(&ctx, "Tier1LocalSidecar", "tier1-local-sidecar")
            ),
            Duration::ZERO,
        ),
        (
            serde_json::json!({
                "schema_version": 1,
                "provider_tier": "Tier1LocalSidecar",
                "provider_id": "tier1-local-sidecar",
                "summary": "hallucinated",
                "cited_fields": ["nonexistent_field"],
                "caveats": [],
                "simulation_only": true,
                "authorizes_live_trading": false,
                "mutates_oms_or_risk": false,
                "fallback_used": false,
                "fallback_reason": null
            })
            .to_string(),
            Duration::ZERO,
        ),
        (
            valid_json_for(&ctx, "Tier1LocalSidecar", "tier1-local-sidecar"),
            Duration::from_millis(250),
        ),
    ];

    for (body, delay) in bad_bodies {
        let cfg = ProviderConfig {
            mode: ProviderMode::Tier1LocalOptIn,
            timeout_ms: 60,
            max_output_bytes: 1_200,
            tier1_endpoint: Some("http://127.0.0.1:8080/explain".into()),
            tier1_model_params_tenths: Some(17),
            ..ProviderConfig::default()
        };
        let ext = Tier1LocalSidecarAdapter::new(
            cfg.clone(),
            StubTransport {
                body,
                delay,
                called: None,
            },
            StubMemory(MemorySnapshot {
                dw_memory_load_pct: 50,
                available_ram_mb: 4_000,
            }),
        );
        let res = ProviderRouter::new(cfg, Some(&ext)).explain(&ctx).unwrap();
        assert!(res.fallback_used);
        assert!(res.fallback_reason.is_some());
        assert_eq!(res.provider_tier, ProviderTier::Tier0Template);
        assert_eq!(res.summary, control.summary);
        assert_eq!(res.cited_fields, control.cited_fields);
    }

    // Non-vacuous fallback-reason redaction check: secret path passed directly inside
    // fallback_reason must be replaced with the static redacted message.
    let secret_path = "D:\\Users\\alice\\secret.txt";
    let direct_red = Tier0TemplateProvider
        .explain_with_fallback(&ctx, Some(format!("transport failed reading {secret_path}")))
        .unwrap();
    assert!(direct_red.fallback_used);
    assert_eq!(
        direct_red.fallback_reason.as_deref(),
        Some("provider unavailable (details redacted)")
    );
    assert!(!direct_red.fallback_reason.as_deref().unwrap().contains(secret_path));
}

#[test]
fn control_service_explain_path_is_simulated_and_zero_authority() {
    use hft_app::{
        generate_session_id, AppConfig, ControlCommand, ControlResponse, ControlService,
    };
    use market_data::SourceClass;
    use std::time::Instant;

    let dir = std::env::temp_dir().join(format!("tide-explain-{}", generate_session_id()));
    std::fs::create_dir_all(&dir).expect("create temp explain dir");
    let config = AppConfig {
        data_dir: dir.display().to_string(),
        journal_path: dir.join("journal.sqlite").display().to_string(),
        emergency_lock_path: dir.join("emergency.lock").display().to_string(),
        ..AppConfig::default()
    };
    let mut svc = ControlService::open(config).expect("open isolated ControlService");
    let now_ms = 1_000_000u64;

    // Register a synthetic instrument so Explain can cite a real market fact.
    svc.handle_command(
        ControlCommand::RegisterMarketInstrument {
            metadata: market_data::RawInstrumentMetadata {
                instrument_id: market_data::InstrumentId::new("TCS").expect("valid instrument"),
                source_class: SourceClass::Synthetic,
                tick_size_paise: 1,
                lot_size_shares: 1,
                lower_circuit_paise: None,
                upper_circuit_paise: None,
                valid_from_ms: 0,
                valid_until_ms: None,
            },
        },
        now_ms,
    )
    .expect("register synthetic TCS");

    let mut facts = std::collections::BTreeMap::new();
    facts.insert("net_pnl_p".into(), GroundedValue::IntPaise(12_550));
    facts.insert("trade_count".into(), GroundedValue::Count(4));
    let context = GroundedContext {
        schema_version: AI_PROVIDER_SCHEMA_VERSION,
        topic: "V6-27 ControlService Explain path".into(),
        simulation_only: true,
        snapshot_sha256: None,
        facts,
    };

    // Explain through ControlService returns a deterministic Tier 0 explanation
    // with zero execution authority and SIMULATION_ONLY classification.
    let start = Instant::now();
    let resp = svc
        .handle_command(ControlCommand::Explain { context: context.clone() }, now_ms)
        .expect("explain through ControlService");
    let elapsed = start.elapsed();
    let ControlResponse::Explanation(exp) = resp else {
        panic!("expected ControlResponse::Explanation");
    };
    assert_eq!(exp.provider_tier, ProviderTier::Tier0Template);
    assert!(exp.simulation_only);
    assert!(!exp.authorizes_live_trading, "Explain must never authorize live trading");
    assert!(!exp.mutates_oms_or_risk, "Explain must never mutate OMS or risk");
    assert_eq!(exp.schema_version, AI_PROVIDER_SCHEMA_VERSION);
    assert!(!exp.summary.trim().is_empty());
    assert!(!exp.cited_fields.is_empty(), "Tier 0 must cite the facts it rendered");
    assert!(exp.cited_fields.contains(&"net_pnl_p".to_string()));
    assert!(exp.cited_fields.contains(&"trade_count".to_string()));
    // Direct Tier0 path via ControlService has no fallback (Tier0TemplateProvider
    // is the terminal provider; fallback belongs to ProviderRouter).
    assert!(!exp.fallback_used, "direct Tier0 path uses no fallback");
    assert_eq!(exp.fallback_reason, None, "direct Tier0 path has no fallback reason");

    // Non-simulation context must fail closed through the same path.
    let bad_context = GroundedContext {
        schema_version: AI_PROVIDER_SCHEMA_VERSION,
        topic: "V6-27 non-simulation rejection".into(),
        simulation_only: false,
        snapshot_sha256: None,
        facts,
    };
    assert!(svc
        .handle_command(ControlCommand::Explain { context: bad_context }, now_ms)
        .is_err());

    // Deterministic parity: two fresh Explain calls on identical context match.
    let a = svc
        .handle_command(ControlCommand::Explain { context: context.clone() }, now_ms)
        .expect("explain a");
    let b = svc
        .handle_command(ControlCommand::Explain { context }, now_ms)
        .expect("explain b");
    let ControlResponse::Explanation(a) = a else { panic!("expected Explanation a") };
    let ControlResponse::Explanation(b) = b else { panic!("expected Explanation b") };
    assert_eq!(a, b, "Explain must be deterministic");
    assert!(elapsed.as_nanos() > 0);

    drop(svc);
    let _ = std::fs::remove_dir_all(&dir);
}
