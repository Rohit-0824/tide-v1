//! V6-20 AI Provider Interface (`LlmProviderPort`, DR08, DR20, DR30, DR90, DR100).
//!
//! Strictly read-only, offline-first, and `SIMULATION_ONLY`:
//! - Default mode is [`ProviderMode::ProvidersOff`] (0 MB LLM memory).
//! - [`Tier0TemplateProvider`] produces deterministic explanations offline (0 MB).
//! - [`Tier1LocalSidecarAdapter`] enforces loopback-only endpoints, `<= 1.7B` models,
//!   and `dwMemoryLoad < 82%` memory pressure eviction.
//! - [`Tier2ByoCloudAdapter`] is disabled by default, requires explicit opt-in and
//!   a positive monthly INR spend cap (paise), and never logs credentials.
//! - [`ProviderRouter`] falls back deterministically to Tier 0 on any provider error,
//!   timeout, schema violation, or privacy violation.
//! - Zero references to `ControlService`, `OrderManager`, `RiskEngine`, or `EventJournal`:
//!   AI providers cannot mutate financial state or submit orders.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;
use thiserror::Error;

pub const AI_PROVIDER_SCHEMA_VERSION: u32 = 1;
pub const RAM_EVICTION_THRESHOLD_PCT: u8 = 82;
pub const MAX_TIER1_MODEL_PARAMS_TENTHS: u16 = 17; // <= 1.7B parameters
pub const MAX_EXPLANATION_BYTES: usize = 65_536;
pub const MAX_TIMEOUT_MS: u64 = 30_000;
pub const MAX_TOPIC_BYTES: usize = 512;
pub const MAX_FACTS_COUNT: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProviderTier {
    Tier0Template,
    Tier1LocalSidecar,
    Tier2ByoCloud,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProviderMode {
    #[default]
    ProvidersOff,
    Tier0Only,
    Tier1LocalOptIn,
    Tier2CloudOptIn,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum GroundedValue {
    IntPaise(i64),
    Count(u64),
    Float(f64),
    Text(String),
    Bool(bool),
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GroundedContext {
    pub schema_version: u32,
    pub topic: String,
    pub simulation_only: bool,
    pub snapshot_sha256: Option<String>,
    pub facts: BTreeMap<String, GroundedValue>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Explanation {
    pub schema_version: u32,
    pub provider_tier: ProviderTier,
    pub provider_id: String,
    pub summary: String,
    pub cited_fields: Vec<String>,
    pub caveats: Vec<String>,
    pub simulation_only: bool,
    pub authorizes_live_trading: bool,
    pub mutates_oms_or_risk: bool,
    pub fallback_used: bool,
    pub fallback_reason: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySnapshot {
    pub dw_memory_load_pct: u8,
    pub available_ram_mb: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub mode: ProviderMode,
    pub timeout_ms: u64,
    pub max_output_bytes: usize,
    pub tier1_endpoint: Option<String>,
    pub tier1_model_params_tenths: Option<u16>,
    pub allow_cloud_byo: bool,
    pub monthly_spend_cap_paise: u64,
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self {
            mode: ProviderMode::ProvidersOff,
            timeout_ms: 5_000,
            max_output_bytes: MAX_EXPLANATION_BYTES,
            tier1_endpoint: None,
            tier1_model_params_tenths: None,
            allow_cloud_byo: false,
            monthly_spend_cap_paise: 0,
        }
    }
}

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum ProviderUnavailable {
    #[error("providers are disabled (PROVIDERS_OFF)")]
    ProvidersDisabled,
    #[error("non-simulation context rejected")]
    NonSimulationRejected,
    #[error("invalid provider configuration: {0}")]
    InvalidConfig(String),
    #[error("memory pressure {load_pct}% >= threshold {threshold_pct}%")]
    MemoryPressureEvicted { load_pct: u8, threshold_pct: u8 },
    #[error("tier 1 model size {params_tenths}/10B exceeds max {max_tenths}/10B")]
    ModelSizeExceeded { params_tenths: u16, max_tenths: u16 },
    #[error("non-loopback tier 1 endpoint rejected: {0}")]
    NonLoopbackEndpoint(String),
    #[error("cloud provider not authorized: {0}")]
    CloudNotAuthorized(String),
    #[error("monthly cloud spend cap reached")]
    SpendCapReached,
    #[error("provider timed out after {timeout_ms} ms")]
    Timeout { timeout_ms: u64 },
    #[error("explanation schema violation: {0}")]
    SchemaViolation(String),
    #[error("privacy violation: {0}")]
    PrivacyViolation(String),
    #[error("provider transport error: {0}")]
    TransportError(String),
}

pub trait LlmProviderPort: Send + Sync {
    fn provider_id(&self) -> &str;
    fn tier(&self) -> ProviderTier;
    fn explain(&self, context: &GroundedContext) -> Result<Explanation, ProviderUnavailable>;
}

pub trait ProviderTransport: Send + Sync {
    fn call(&self, payload_json: &str, timeout: Duration) -> Result<String, ProviderUnavailable>;
}

pub trait MemoryProbe: Send + Sync {
    fn sample(&self) -> MemorySnapshot;
}

pub fn contains_secret_pattern(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let raw_markers = [
        "sk-",
        "AIza",
        "ghp_",
        "github_pat_",
        "PRIVATE_AUTHORIZED",
        "/home/",
        "\\users\\",
    ];
    if raw_markers.iter().any(|m| text.contains(m)) {
        return true;
    }
    let ci_markers = [
        "bearer ",
        "api_key=",
        "api-key=",
        "secret=",
        "password=",
        "token=",
        "c:\\users\\",
        "authorization:",
    ];
    ci_markers.iter().any(|m| lower.contains(m))
}

pub fn is_loopback_endpoint(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.contains('@') || trimmed.chars().any(char::is_whitespace) {
        return false;
    }
    let rest = if let Some(r) = trimmed.strip_prefix("http://") {
        r
    } else if let Some(r) = trimmed.strip_prefix("https://") {
        r
    } else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return false;
    }
    let host = if let Some(after_open) = authority.strip_prefix('[') {
        let Some((ipv6, tail)) = after_open.split_once(']') else {
            return false;
        };
        if !tail.is_empty() && !tail.starts_with(':') {
            return false;
        }
        if let Some(port_s) = tail.strip_prefix(':') {
            if port_s.is_empty() || port_s.parse::<u16>().is_err() {
                return false;
            }
        }
        ipv6
    } else if let Some((h, port_s)) = authority.rsplit_once(':') {
        if port_s.is_empty() || port_s.parse::<u16>().is_err() {
            return false;
        }
        h
    } else {
        authority
    };
    matches!(host, "127.0.0.1" | "::1" | "localhost")
}

pub fn validate_config(config: &ProviderConfig) -> Result<(), ProviderUnavailable> {
    if config.timeout_ms == 0 || config.timeout_ms > MAX_TIMEOUT_MS {
        return Err(ProviderUnavailable::InvalidConfig(format!(
            "timeout_ms must be in 1..={MAX_TIMEOUT_MS}"
        )));
    }
    if config.max_output_bytes == 0 || config.max_output_bytes > MAX_EXPLANATION_BYTES {
        return Err(ProviderUnavailable::InvalidConfig(format!(
            "max_output_bytes must be in 1..={MAX_EXPLANATION_BYTES}"
        )));
    }
    Ok(())
}

fn validate_context_core(context: &GroundedContext) -> Result<(), ProviderUnavailable> {
    if context.schema_version != AI_PROVIDER_SCHEMA_VERSION {
        return Err(ProviderUnavailable::SchemaViolation(format!(
            "unsupported context schema_version {}",
            context.schema_version
        )));
    }
    if !context.simulation_only {
        return Err(ProviderUnavailable::NonSimulationRejected);
    }
    if context.topic.trim().is_empty() || context.topic.len() > MAX_TOPIC_BYTES {
        return Err(ProviderUnavailable::SchemaViolation(
            "topic must be non-empty and <= 512 bytes".into(),
        ));
    }
    if context.facts.len() > MAX_FACTS_COUNT {
        return Err(ProviderUnavailable::SchemaViolation(format!(
            "facts count {} exceeds max {MAX_FACTS_COUNT}",
            context.facts.len()
        )));
    }
    for (k, v) in &context.facts {
        if k.trim().is_empty() {
            return Err(ProviderUnavailable::SchemaViolation("empty fact key".into()));
        }
        if let GroundedValue::Float(f) = v {
            if !f.is_finite() {
                return Err(ProviderUnavailable::SchemaViolation(format!(
                    "non-finite float in fact {k}"
                )));
            }
        }
    }
    Ok(())
}

pub fn sanitize_context_for_external(
    context: &GroundedContext,
) -> Result<GroundedContext, ProviderUnavailable> {
    validate_context_core(context)?;
    if contains_secret_pattern(&context.topic) {
        return Err(ProviderUnavailable::PrivacyViolation(
            "topic contains secret or private path pattern".into(),
        ));
    }
    for (k, v) in &context.facts {
        if contains_secret_pattern(k) {
            return Err(ProviderUnavailable::PrivacyViolation(
                "fact key contains secret or private path pattern".into(),
            ));
        }
        if let GroundedValue::Text(s) = v {
            if contains_secret_pattern(s) {
                return Err(ProviderUnavailable::PrivacyViolation(format!(
                    "fact {k} contains secret or private path pattern"
                )));
            }
        }
    }
    Ok(context.clone())
}

pub fn validate_explanation(
    explanation: &Explanation,
    context: &GroundedContext,
    max_bytes: usize,
) -> Result<(), ProviderUnavailable> {
    if explanation.schema_version != AI_PROVIDER_SCHEMA_VERSION {
        return Err(ProviderUnavailable::SchemaViolation(
            "unsupported explanation schema_version".into(),
        ));
    }
    if !explanation.simulation_only {
        return Err(ProviderUnavailable::SchemaViolation(
            "explanation must set simulation_only=true".into(),
        ));
    }
    if explanation.authorizes_live_trading {
        return Err(ProviderUnavailable::SchemaViolation(
            "explanation must set authorizes_live_trading=false".into(),
        ));
    }
    if explanation.mutates_oms_or_risk {
        return Err(ProviderUnavailable::SchemaViolation(
            "explanation must set mutates_oms_or_risk=false".into(),
        ));
    }
    if explanation.provider_id.trim().is_empty() {
        return Err(ProviderUnavailable::SchemaViolation("empty provider_id".into()));
    }
    if explanation.summary.trim().is_empty() {
        return Err(ProviderUnavailable::SchemaViolation("empty summary".into()));
    }
    let encoded_len = serde_json::to_vec(explanation)
        .map_err(|e| ProviderUnavailable::SchemaViolation(e.to_string()))?
        .len();
    if encoded_len > max_bytes {
        return Err(ProviderUnavailable::SchemaViolation(format!(
            "explanation byte size {encoded_len} exceeds max {max_bytes}"
        )));
    }
    let allowed: BTreeSet<&str> = context.facts.keys().map(String::as_str).collect();
    for field in &explanation.cited_fields {
        if !allowed.contains(field.as_str()) {
            return Err(ProviderUnavailable::SchemaViolation(format!(
                "cited field '{field}' not present in GroundedContext"
            )));
        }
    }
    if contains_secret_pattern(&explanation.summary)
        || explanation.caveats.iter().any(|c| contains_secret_pattern(c))
    {
        return Err(ProviderUnavailable::PrivacyViolation(
            "explanation contains secret or private path pattern".into(),
        ));
    }
    Ok(())
}

fn format_paise_inr(paise: i64) -> String {
    let neg = paise < 0;
    let abs = paise.unsigned_abs();
    let rupees = abs / 100;
    let rem = abs % 100;
    if neg {
        format!("-INR {rupees}.{rem:02} ({paise} paise)")
    } else {
        format!("INR {rupees}.{rem:02} ({paise} paise)")
    }
}

fn redact_for_template(s: &str) -> String {
    if contains_secret_pattern(s) {
        "[REDACTED]".to_string()
    } else {
        s.to_string()
    }
}

/// Default deterministic 0 MB offline template provider.
#[derive(Clone, Debug, Default)]
pub struct Tier0TemplateProvider;

impl Tier0TemplateProvider {
    pub const ID: &'static str = "tier0-deterministic-template";

    pub fn explain_with_fallback(
        &self,
        context: &GroundedContext,
        fallback_reason: Option<String>,
    ) -> Result<Explanation, ProviderUnavailable> {
        validate_context_core(context)?;
        let mut parts = Vec::with_capacity(context.facts.len());
        let mut cited = Vec::with_capacity(context.facts.len());
        for (key, value) in &context.facts {
            cited.push(key.clone());
            let rendered = match value {
                GroundedValue::IntPaise(p) => format_paise_inr(*p),
                GroundedValue::Count(c) => c.to_string(),
                GroundedValue::Float(f) => format!("{f:.6}"),
                GroundedValue::Text(s) => redact_for_template(s),
                GroundedValue::Bool(b) => b.to_string(),
                GroundedValue::Unavailable => "Unavailable".to_string(),
            };
            parts.push(format!("{}={rendered}", redact_for_template(key)));
        }
        let summary = format!(
            "[SIMULATION_ONLY] {}: {}.",
            redact_for_template(&context.topic),
            if parts.is_empty() {
                "no facts provided".to_string()
            } else {
                parts.join(", ")
            }
        );
        let explanation = Explanation {
            schema_version: AI_PROVIDER_SCHEMA_VERSION,
            provider_tier: ProviderTier::Tier0Template,
            provider_id: Self::ID.to_string(),
            summary,
            cited_fields: cited,
            caveats: vec![
                "SIMULATION_ONLY: does not authorize live trading or guarantee profitability."
                    .to_string(),
                "Deterministic offline template (0 MB LLM memory).".to_string(),
            ],
            simulation_only: true,
            authorizes_live_trading: false,
            mutates_oms_or_risk: false,
            fallback_used: fallback_reason.is_some(),
            fallback_reason,
        };
        validate_explanation(&explanation, context, MAX_EXPLANATION_BYTES)?;
        Ok(explanation)
    }
}

impl LlmProviderPort for Tier0TemplateProvider {
    fn provider_id(&self) -> &str {
        Self::ID
    }

    fn tier(&self) -> ProviderTier {
        ProviderTier::Tier0Template
    }

    fn explain(&self, context: &GroundedContext) -> Result<Explanation, ProviderUnavailable> {
        self.explain_with_fallback(context, None)
    }
}

fn invoke_with_timeout<T: ProviderTransport + 'static>(
    transport: std::sync::Arc<T>,
    payload: String,
    timeout_ms: u64,
) -> Result<String, ProviderUnavailable> {
    let (tx, rx) = mpsc::channel();
    let timeout = Duration::from_millis(timeout_ms);
    thread::spawn(move || {
        let res = transport.call(&payload, timeout);
        let _ = tx.send(res);
    });
    match rx.recv_timeout(timeout) {
        Ok(res) => res,
        Err(mpsc::RecvTimeoutError::Timeout) => Err(ProviderUnavailable::Timeout { timeout_ms }),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(ProviderUnavailable::TransportError(
            "transport worker disconnected".into(),
        )),
    }
}

/// Optional Tier 1 loopback-only local sidecar (`<= 1.7B`, `dwMemoryLoad < 82%`).
pub struct Tier1LocalSidecarAdapter<T: ProviderTransport + 'static, M: MemoryProbe> {
    config: ProviderConfig,
    transport: std::sync::Arc<T>,
    memory_probe: M,
    id: String,
}

impl<T: ProviderTransport + 'static, M: MemoryProbe> Tier1LocalSidecarAdapter<T, M> {
    pub fn new(config: ProviderConfig, transport: T, memory_probe: M) -> Self {
        Self {
            config,
            transport: std::sync::Arc::new(transport),
            memory_probe,
            id: "tier1-local-sidecar".to_string(),
        }
    }
}

impl<T: ProviderTransport + 'static, M: MemoryProbe> LlmProviderPort
    for Tier1LocalSidecarAdapter<T, M>
{
    fn provider_id(&self) -> &str {
        &self.id
    }

    fn tier(&self) -> ProviderTier {
        ProviderTier::Tier1LocalSidecar
    }

    fn explain(&self, context: &GroundedContext) -> Result<Explanation, ProviderUnavailable> {
        validate_config(&self.config)?;
        if self.config.mode != ProviderMode::Tier1LocalOptIn {
            return Err(ProviderUnavailable::ProvidersDisabled);
        }
        let endpoint = self
            .config
            .tier1_endpoint
            .as_deref()
            .ok_or_else(|| ProviderUnavailable::InvalidConfig("missing tier1_endpoint".into()))?;
        if !is_loopback_endpoint(endpoint) {
            return Err(ProviderUnavailable::NonLoopbackEndpoint(endpoint.to_string()));
        }
        let params_tenths = self.config.tier1_model_params_tenths.ok_or_else(|| {
            ProviderUnavailable::InvalidConfig("missing tier1_model_params_tenths".into())
        })?;
        if params_tenths == 0 || params_tenths > MAX_TIER1_MODEL_PARAMS_TENTHS {
            return Err(ProviderUnavailable::ModelSizeExceeded {
                params_tenths,
                max_tenths: MAX_TIER1_MODEL_PARAMS_TENTHS,
            });
        }
        let mem = self.memory_probe.sample();
        if mem.dw_memory_load_pct >= RAM_EVICTION_THRESHOLD_PCT {
            return Err(ProviderUnavailable::MemoryPressureEvicted {
                load_pct: mem.dw_memory_load_pct,
                threshold_pct: RAM_EVICTION_THRESHOLD_PCT,
            });
        }
        let clean = sanitize_context_for_external(context)?;
        let payload = serde_json::to_string(&clean)
            .map_err(|e| ProviderUnavailable::SchemaViolation(e.to_string()))?;
        let raw = invoke_with_timeout(
            std::sync::Arc::clone(&self.transport),
            payload,
            self.config.timeout_ms,
        )?;
        let mut parsed: Explanation = serde_json::from_str(&raw)
            .map_err(|e| ProviderUnavailable::SchemaViolation(format!("invalid JSON: {e}")))?;
        if parsed.provider_tier != ProviderTier::Tier1LocalSidecar {
            return Err(ProviderUnavailable::SchemaViolation(
                "tier 1 adapter returned mismatched provider_tier".into(),
            ));
        }
        parsed.fallback_used = false;
        parsed.fallback_reason = None;
        validate_explanation(&parsed, &clean, self.config.max_output_bytes)?;
        Ok(parsed)
    }
}

/// Optional Tier 2 BYO cloud adapter (disabled by default; hard spend cap).
pub struct Tier2ByoCloudAdapter<T: ProviderTransport + 'static> {
    config: ProviderConfig,
    transport: std::sync::Arc<T>,
    spend_used_paise: u64,
    id: String,
}

impl<T: ProviderTransport + 'static> Tier2ByoCloudAdapter<T> {
    pub fn new(config: ProviderConfig, transport: T, spend_used_paise: u64) -> Self {
        Self {
            config,
            transport: std::sync::Arc::new(transport),
            spend_used_paise,
            id: "tier2-byo-cloud".to_string(),
        }
    }
}

impl<T: ProviderTransport + 'static> LlmProviderPort for Tier2ByoCloudAdapter<T> {
    fn provider_id(&self) -> &str {
        &self.id
    }

    fn tier(&self) -> ProviderTier {
        ProviderTier::Tier2ByoCloud
    }

    fn explain(&self, context: &GroundedContext) -> Result<Explanation, ProviderUnavailable> {
        validate_config(&self.config)?;
        if self.config.mode != ProviderMode::Tier2CloudOptIn
            || !self.config.allow_cloud_byo
            || self.config.monthly_spend_cap_paise == 0
        {
            return Err(ProviderUnavailable::CloudNotAuthorized(
                "requires Tier2CloudOptIn, allow_cloud_byo=true, and spend cap > 0".into(),
            ));
        }
        if self.spend_used_paise >= self.config.monthly_spend_cap_paise {
            return Err(ProviderUnavailable::SpendCapReached);
        }
        let clean = sanitize_context_for_external(context)?;
        let payload = serde_json::to_string(&clean)
            .map_err(|e| ProviderUnavailable::SchemaViolation(e.to_string()))?;
        let raw = invoke_with_timeout(
            std::sync::Arc::clone(&self.transport),
            payload,
            self.config.timeout_ms,
        )?;
        let mut parsed: Explanation = serde_json::from_str(&raw)
            .map_err(|e| ProviderUnavailable::SchemaViolation(format!("invalid JSON: {e}")))?;
        if parsed.provider_tier != ProviderTier::Tier2ByoCloud {
            return Err(ProviderUnavailable::SchemaViolation(
                "tier 2 adapter returned mismatched provider_tier".into(),
            ));
        }
        parsed.fallback_used = false;
        parsed.fallback_reason = None;
        validate_explanation(&parsed, &clean, self.config.max_output_bytes)?;
        Ok(parsed)
    }
}

/// Fail-closed router that deterministically falls back to Tier 0 templates.
pub struct ProviderRouter<'a> {
    config: ProviderConfig,
    tier0: Tier0TemplateProvider,
    external: Option<&'a dyn LlmProviderPort>,
}

impl<'a> ProviderRouter<'a> {
    pub fn new(config: ProviderConfig, external: Option<&'a dyn LlmProviderPort>) -> Self {
        Self {
            config,
            tier0: Tier0TemplateProvider,
            external,
        }
    }

    pub fn explain(&self, context: &GroundedContext) -> Result<Explanation, ProviderUnavailable> {
        validate_config(&self.config)?;
        match self.config.mode {
            ProviderMode::ProvidersOff => self
                .tier0
                .explain_with_fallback(context, Some("PROVIDERS_OFF".to_string())),
            ProviderMode::Tier0Only => self.tier0.explain(context),
            ProviderMode::Tier1LocalOptIn | ProviderMode::Tier2CloudOptIn => {
                if let Some(ext) = self.external {
                    match ext.explain(context) {
                        Ok(exp) => Ok(exp),
                        Err(ProviderUnavailable::NonSimulationRejected) => {
                            Err(ProviderUnavailable::NonSimulationRejected)
                        }
                        Err(err) => self
                            .tier0
                            .explain_with_fallback(context, Some(err.to_string())),
                    }
                } else {
                    self.tier0.explain_with_fallback(
                        context,
                        Some("external provider unavailable".to_string()),
                    )
                }
            }
        }
    }
}
