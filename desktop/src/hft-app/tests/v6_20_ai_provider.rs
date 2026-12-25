//! V6-20 AI Provider Interface acceptance & DR20 conformance tests.

use hft_app::ai_provider::{
    contains_secret_pattern, is_loopback_endpoint, sanitize_context_for_external,
    validate_config, GroundedContext, GroundedValue, LlmProviderPort, MemoryProbe,
    MemorySnapshot, ProviderConfig, ProviderMode, ProviderRouter, ProviderTier,
    ProviderTransport, ProviderUnavailable, Tier0TemplateProvider, Tier1LocalSidecarAdapter,
    Tier2ByoCloudAdapter, AI_PROVIDER_SCHEMA_VERSION, MAX_EXPLANATION_BYTES,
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
    assert!(exp.simulation_only);
    assert!(!exp.authorizes_live_trading);
    assert!(!exp.mutates_oms_or_risk);
    assert!(!exp.summary.trim().is_empty());
    let allowed: BTreeSet<&str> = ctx.facts.keys().map(String::as_str).collect();
    assert!(exp
        .cited_fields
        .iter()
        .all(|f| allowed.contains(f.as_str())));
    assert!(!contains_secret_pattern(&exp.summary));
}

#[test]
fn dr20_conformance_passes_for_two_offline_adapters() {
    let ctx = sample_context(true);
    let tier0 = Tier0TemplateProvider;
    assert_conformance(&tier0, &ctx);
    let e0_a = tier0.explain(&ctx).unwrap();
    let e0_b = tier0.explain(&ctx).unwrap();
    assert_eq!(e0_a, e0_b);
    assert!(e0_a.summary.contains("Unavailable"));
    assert!(e0_a.summary.contains("125.50"));

    let cfg = ProviderConfig {
        mode: ProviderMode::Tier1LocalOptIn,
        timeout_ms: 2_000,
        tier1_endpoint: Some("http://127.0.0.1:8080/explain".into()),
        tier1_model_params_tenths: Some(17),
        ..ProviderConfig::default()
    };
    let tier1 = Tier1LocalSidecarAdapter::new(
        cfg,
        StubTransport {
            body: valid_json_for(&ctx, "Tier1LocalSidecar", "tier1-local-sidecar"),
            delay: Duration::ZERO,
            called: None,
        },
        StubMemory(MemorySnapshot {
            dw_memory_load_pct: 60,
            available_ram_mb: 3_200,
        }),
    );
    assert_conformance(&tier1, &ctx);
}

#[test]
fn non_simulation_invalid_config_and_secret_sanitization() {
    let bad_ctx = sample_context(false);
    assert_eq!(
        Tier0TemplateProvider.explain(&bad_ctx),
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

    assert!(contains_secret_pattern("sk-abcdef123456"));
    assert!(contains_secret_pattern("Bearer jwt.token.here"));
    assert!(contains_secret_pattern("C:\\Users\\alice\\private.csv"));
    assert!(!contains_secret_pattern("net_pnl_p=12550 SIMULATION_ONLY"));

    let mut dirty = sample_context(true);
    dirty
        .facts
        .insert("note".into(), GroundedValue::Text("api_key=SECRET123".into()));
    assert!(matches!(
        sanitize_context_for_external(&dirty),
        Err(ProviderUnavailable::PrivacyViolation(_))
    ));
}

#[test]
fn tier1_enforces_ram_eviction_model_size_and_loopback() {
    let ctx = sample_context(true);
    assert!(is_loopback_endpoint("http://127.0.0.1:8080/v1"));
    assert!(is_loopback_endpoint("http://[::1]:8080/v1"));
    assert!(is_loopback_endpoint("http://localhost:11434/api"));
    assert!(!is_loopback_endpoint("https://api.example.com/v1"));
    assert!(!is_loopback_endpoint("http://127.0.0.1@evil.com/v1"));
    assert!(!is_loopback_endpoint("http://127.0.0.1.evil.com/v1"));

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

    let oversized = Tier1LocalSidecarAdapter::new(
        ProviderConfig {
            mode: ProviderMode::Tier1LocalOptIn,
            tier1_endpoint: Some("http://127.0.0.1:8080/explain".into()),
            tier1_model_params_tenths: Some(40),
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
    assert_eq!(
        oversized.explain(&ctx),
        Err(ProviderUnavailable::ModelSizeExceeded {
            params_tenths: 40,
            max_tenths: 17,
        })
    );

    let remote = Tier1LocalSidecarAdapter::new(
        ProviderConfig {
            mode: ProviderMode::Tier1LocalOptIn,
            tier1_endpoint: Some("http://192.168.1.10:8080/explain".into()),
            tier1_model_params_tenths: Some(17),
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
    assert!(matches!(
        remote.explain(&ctx),
        Err(ProviderUnavailable::NonLoopbackEndpoint(_))
    ));
}

#[test]
fn tier2_enforces_opt_in_and_spend_cap() {
    let ctx = sample_context(true);
    let body = valid_json_for(&ctx, "Tier2ByoCloud", "tier2-byo-cloud");
    let unauth = Tier2ByoCloudAdapter::new(
        ProviderConfig {
            mode: ProviderMode::Tier2CloudOptIn,
            allow_cloud_byo: false,
            monthly_spend_cap_paise: 10_000,
            ..ProviderConfig::default()
        },
        StubTransport {
            body: body.clone(),
            delay: Duration::ZERO,
            called: None,
        },
        0,
    );
    assert!(matches!(
        unauth.explain(&ctx),
        Err(ProviderUnavailable::CloudNotAuthorized(_))
    ));

    let capped = Tier2ByoCloudAdapter::new(
        ProviderConfig {
            mode: ProviderMode::Tier2CloudOptIn,
            allow_cloud_byo: true,
            monthly_spend_cap_paise: 10_000,
            ..ProviderConfig::default()
        },
        StubTransport {
            body,
            delay: Duration::ZERO,
            called: None,
        },
        10_000,
    );
    assert_eq!(capped.explain(&ctx), Err(ProviderUnavailable::SpendCapReached));
}

#[test]
fn router_falls_back_deterministically_on_off_malformed_hallucination_and_timeout() {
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
    assert_eq!(off_res.summary, control.summary);
    assert_eq!(off_res.cited_fields, control.cited_fields);

    let bad_bodies = [
        ("not-json".to_string(), Duration::ZERO),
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
        assert!(res.simulation_only);
        assert!(!res.authorizes_live_trading);
        assert!(!res.mutates_oms_or_risk);
    }
}
