//! V6-20 AI Provider Interface (`LlmProviderPort`, DR08, DR20, DR30, DR90, DR100).
//!
//! Strictly read-only, offline-first, and `SIMULATION_ONLY`:
//! - Default mode is [`ProviderMode::ProvidersOff`] (0 MB LLM memory).
//! - [`Tier0TemplateProvider`] produces deterministic explanations offline (0 MB).
//! - [`Tier1LocalSidecarAdapter`] enforces loopback-only endpoints, `<= 1.7B` models,
//!   and `dwMemoryLoad < 82%` memory pressure eviction.
//! - [`Tier2ByoCloudAdapter`] is disabled by default, requires explicit opt-in and
//!   a positive monthly INR spend cap (paise) with atomic accumulating reservation,
//!   and never logs credentials.
//! - [`ProviderRouter`] falls back deterministically to Tier 0 on any provider error,
//!   timeout, schema violation, or privacy violation, propagating `NonSimulationRejected`.
//! - Zero references to `ControlService`, `OrderManager`, `RiskEngine`, or `EventJournal`:
//!   AI providers cannot mutate financial state or submit orders.

use core_types::Money;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;
use thiserror::Error;

pub const AI_PROVIDER_SCHEMA_VERSION: u32 = 1;
pub const RAM_EVICTION_THRESHOLD_PCT: u8 = 82;
pub const MAX_TIER1_MODEL_PARAMS_TENTHS: u16 = 17; 
// <= 1.7B parameters
pub const MAX_EXPLANATION_BYTES: usize = 65_536;
pub const MAX_TIMEOUT_MS: u64 = 30_000;
pub const MAX_TOPIC_BYTES: usize = 512;
pub const MAX_FACTS_COUNT: usize = 256;
pub const MAX_FACT_KEY_BYTES: usize = 128;
pub const MAX_FACT_VALUE_BYTES: usize = 4_096;
pub const MAX_IN_FLIGHT_CALLS: usize = 2;
pub const MAX_AI_CACHE_ENTRIES: usize = 32;
pub const MAX_AI_CACHE_BYTES: usize = 2 * 1024 * 1024;

/// Job dispatched to a pooled AI worker thread.
struct Job {
    payload: String,
    timeout: Duration,
    result_tx: mpsc::Sender<Result<String, ProviderUnavailable>>,
}

/// One pooled worker: a dedicated channel slot plus its OS thread.
struct Worker<T: ProviderTransport> {
    tx: mpsc::SyncSender<Job>,
    busy: Arc<AtomicBool>,
    _transport: Arc<T>,
    handle: Option<thread::JoinHandle<()>>,
}

/// Inner mutable state of `AiWorkerPool`, guarded by a mutex.
struct AiWorkerPoolInner<T: ProviderTransport> {
    workers: Vec<Worker<T>>,
}

/// Bounded, lazy 2-worker AI thread pool.
///
/// Zero threads are spawned under `ProvidersOff` or `Tier0Only`. Workers are
/// created lazily on the first external call. Each worker stays reserved until
/// its call returns; a free channel slot alone does not mean a worker is idle.
pub struct AiWorkerPool<T: ProviderTransport> {
    inner: Arc<Mutex<AiWorkerPoolInner<T>>>,
}

impl<T: ProviderTransport + 'static> AiWorkerPool<T> {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(AiWorkerPoolInner {
                workers: Vec::new(),
            })),
        }
    }

    pub fn spawned_worker_count(&self) -> usize {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.workers.iter().filter(|w| w.handle.is_some()).count()
    }

    /// Submit a job to an idle worker. Fails fast with `TransportError` when
    /// both workers are busy — never spawns a 3rd thread.
    pub fn submit(
        &self,
        transport: Arc<T>,
        payload: String,
        timeout: Duration,
    ) -> Result<mpsc::Receiver<Result<String, ProviderUnavailable>>, ProviderUnavailable> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());

        // Lazy initialization: spawn workers on first external call.
        if inner.workers.is_empty() {
            for i in 0..MAX_IN_FLIGHT_CALLS {
                let (tx, rx) = mpsc::sync_channel::<Job>(1);
                let busy = Arc::new(AtomicBool::new(false));
                let worker_busy = Arc::clone(&busy);
                let transport_for_thread = Arc::clone(&transport);
                let transport_for_worker = Arc::clone(&transport);
                let handle = thread::Builder::new()
                    .name(format!("tide-ai-worker-{}", i))
                    .spawn(move || {
                        worker_loop(transport_for_thread, rx, worker_busy);
                    })
                    .map_err(|e| {
                        ProviderUnavailable::TransportError(format!("thread spawn failed: {e}"))
                    })?;
                inner.workers.push(Worker {
                    tx,
                    busy,
                    _transport: transport_for_worker,
                    handle: Some(handle),
                });
            }
        }

        let (result_tx, result_rx) = mpsc::channel();
        for worker in &mut inner.workers {
            if worker
                .busy
                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_err()
            {
                continue;
            }
            match worker.tx.try_send(Job {
                payload: payload.clone(),
                timeout,
                result_tx: result_tx.clone(),
            }) {
                Ok(()) => return Ok(result_rx),
                Err(_) => worker.busy.store(false, Ordering::Release),
            }
        }

        Err(ProviderUnavailable::TransportError(
            "in-flight concurrency limit reached".into(),
        ))
    }
}

impl<T: ProviderTransport> Drop for AiWorkerPool<T> {
    fn drop(&mut self) {
        // Briefly lock to drop all Worker structs, closing their channels
        // and causing worker threads to exit cleanly.
        drop(self.inner.lock());
    }
}

/// Worker main loop: pull jobs off the dedicated channel until it closes.
fn worker_loop<T: ProviderTransport + 'static>(
    transport: Arc<T>,
    rx: mpsc::Receiver<Job>,
    busy: Arc<AtomicBool>,
) {
    struct ReleaseReservation<'a>(&'a AtomicBool);
    impl Drop for ReleaseReservation<'_> {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }

    for job in rx {
        let reservation = ReleaseReservation(&busy);
        let res = transport.call(&job.payload, job.timeout);
        // A caller receiving the result can immediately submit again.
        drop(reservation);
        let _ = job.result_tx.send(res);
    }
}

/// Replaced the old global `InFlightGuard` / `static IN_FLIGHT_CALLS` pattern
/// with per-adapter `AiWorkerPool`. Each adapter owns its own pool via
/// `Arc<AiWorkerPool<T>>`, eliminating cross-test and multi-service contention.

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
#[serde(deny_unknown_fields)]
pub struct GroundedContext {
    pub schema_version: u32,
    pub topic: String,
    pub simulation_only: bool,
    pub snapshot_sha256: Option<String>,
    pub facts: BTreeMap<String, GroundedValue>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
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
#[serde(deny_unknown_fields)]
pub struct MemorySnapshot {
    pub dw_memory_load_pct: u8,
    pub available_ram_mb: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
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

fn contains_kv_secret(lower: &str) -> bool {
    for kw in [
        "api_key",
        "api-key",
        "secret",
        "password",
        "token",
        "authorization",
        "x-api-key",
        "set-cookie",
        "cookie",
    ] {
        let mut start = 0usize;
        while let Some(rel) = lower[start..].find(kw) {
            let pos = start + rel;
            let prev_ok = lower[..pos]
                .chars()
                .next_back()
                .map_or(true, |c| !c.is_alphanumeric() && c != '_');
            let after = pos + kw.len();
            if prev_ok {
                let mut rest = lower[after..].chars().peekable();
                if matches!(rest.peek(), Some('"' | '\'')) {
                    rest.next();
                }
                while matches!(rest.peek(), Some(c) if c.is_whitespace()) {
                    rest.next();
                }
                if matches!(rest.peek(), Some('=' | ':')) {
                    return true;
                }
            }
            start = after;
        }
    }
    false
}

fn contains_bearer_secret(lower: &str) -> bool {
    let needle = "bearer";
    let mut start = 0usize;
    while let Some(rel) = lower[start..].find(needle) {
        let pos = start + rel;
        let prev_ok = lower[..pos]
            .chars()
            .next_back()
            .map_or(true, |c| !c.is_alphanumeric());
        let after = pos + needle.len();
        let next_ws = lower[after..].chars().next().is_some_and(char::is_whitespace);
        if prev_ok && next_ws {
            return true;
        }
        start = after;
    }
    false
}

fn contains_sk_key(lower: &str) -> bool {
    let bytes = lower.as_bytes();
    let needle = "sk-";
    let mut start = 0usize;
    while let Some(rel) = lower[start..].find(needle) {
        let pos = start + rel;
        let prev_ok = pos == 0 || !bytes[pos - 1].is_ascii_alphanumeric();
        let mut idx = pos + needle.len();
        let mut run = 0usize;
        while idx < bytes.len()
            && (bytes[idx].is_ascii_alphanumeric() || bytes[idx] == b'_' || bytes[idx] == b'-')
        {
            run += 1;
            idx += 1;
        }
        if prev_ok && run >= 8 {
            return true;
        }
        start = pos + needle.len();
    }
    false
}

pub fn contains_secret_pattern(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let ci_markers = [
        "\\users\\",
        "/users/",
        "/home/",
        "private_authorized",
        "authorization:",
        "ghp_",
        "github_pat_",
        "aiza",
    ];
    if ci_markers.iter().any(|m| lower.contains(m)) {
        return true;
    }
    contains_bearer_secret(&lower) || contains_kv_secret(&lower) || contains_sk_key(&lower)
}

pub fn is_loopback_endpoint(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed.contains('@')
        || trimmed
            .chars()
            .any(|c| (c as u32) < 0x20 || (c as u32) == 0x7f || c.is_whitespace())
    {
        return false;
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return false;
    };
    let scheme_lower = scheme.to_ascii_lowercase();
    if scheme_lower != "http" && scheme_lower != "https" {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return false;
    }
    let host_raw = if let Some(after_open) = authority.strip_prefix('[') {
        let Some((ipv6, tail)) = after_open.split_once(']') else {
            return false;
        };
        if !tail.is_empty() {
            let Some(port_s) = tail.strip_prefix(':') else {
                return false;
            };
            if port_s.is_empty()
                || !port_s.bytes().all(|b| b.is_ascii_digit())
                || port_s.parse::<u16>().map_or(true, |p| p == 0)
            {
                return false;
            }
        }
        ipv6
    } else if let Some((h, port_s)) = authority.rsplit_once(':') {
        if port_s.is_empty()
            || !port_s.bytes().all(|b| b.is_ascii_digit())
            || port_s.parse::<u16>().map_or(true, |p| p == 0)
        {
            return false;
        }
        h
    } else {
        authority
    };
    let host = host_raw.to_ascii_lowercase();
    matches!(host.as_str(), "127.0.0.1" | "::1" | "localhost")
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

fn is_lower_hex_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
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
    if let Some(sha) = &context.snapshot_sha256 {
        if contains_secret_pattern(sha) {
            return Err(ProviderUnavailable::PrivacyViolation(
                "snapshot_sha256 contains secret or private path pattern".into(),
            ));
        }
        if !is_lower_hex_sha256(sha) {
            return Err(ProviderUnavailable::SchemaViolation(
                "snapshot_sha256 must be 64 lowercase hex chars".into(),
            ));
        }
    }
    if context.facts.len() > MAX_FACTS_COUNT {
        return Err(ProviderUnavailable::SchemaViolation(format!(
            "facts count {} exceeds max {MAX_FACTS_COUNT}",
            context.facts.len()
        )));
    }
    for (k, v) in &context.facts {
        if k.trim().is_empty() || k.len() > MAX_FACT_KEY_BYTES {
            return Err(ProviderUnavailable::SchemaViolation(format!(
                "fact key must be non-empty and <= {MAX_FACT_KEY_BYTES} bytes"
            )));
        }
        match v {
            GroundedValue::Float(f) if !f.is_finite() => {
                return Err(ProviderUnavailable::SchemaViolation(format!(
                    "non-finite float in fact {k}"
                )));
            }
            GroundedValue::Text(s) if s.len() > MAX_FACT_VALUE_BYTES => {
                return Err(ProviderUnavailable::SchemaViolation(format!(
                    "fact {k} exceeds max {MAX_FACT_VALUE_BYTES} bytes"
                )));
            }
            _ => {}
        }
    }
    let ctx_len = serde_json::to_vec(context)
        .map_err(|e| ProviderUnavailable::SchemaViolation(e.to_string()))?
        .len();
    if ctx_len > MAX_EXPLANATION_BYTES {
        return Err(ProviderUnavailable::SchemaViolation(format!(
            "context byte size {ctx_len} exceeds max {MAX_EXPLANATION_BYTES}"
        )));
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
    if max_bytes == 0 || max_bytes > MAX_EXPLANATION_BYTES {
        return Err(ProviderUnavailable::InvalidConfig(format!(
            "max_bytes must be in 1..={MAX_EXPLANATION_BYTES}"
        )));
    }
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
    let mut seen_cited: BTreeSet<&str> = BTreeSet::new();
    for field in &explanation.cited_fields {
        if !allowed.contains(field.as_str()) {
            return Err(ProviderUnavailable::SchemaViolation(format!(
                "cited field '{field}' not present in GroundedContext"
            )));
        }
        if !seen_cited.insert(field.as_str()) {
            return Err(ProviderUnavailable::SchemaViolation(format!(
                "duplicate cited field '{field}'"
            )));
        }
        if contains_secret_pattern(field) {
            return Err(ProviderUnavailable::PrivacyViolation(
                "cited field contains secret or private path pattern".into(),
            ));
        }
    }
    if contains_secret_pattern(&explanation.provider_id)
        || contains_secret_pattern(&explanation.summary)
        || explanation.caveats.iter().any(|c| contains_secret_pattern(c))
        || explanation
            .fallback_reason
            .as_deref()
            .is_some_and(contains_secret_pattern)
    {
        return Err(ProviderUnavailable::PrivacyViolation(
            "explanation contains secret or private path pattern".into(),
        ));
    }
    Ok(())
}

fn format_paise_inr(paise: i64) -> String {
    format!("INR {} ({paise} paise)", Money(paise).to_inr_decimal_string())
}

fn redact_for_template(s: &str) -> String {
    if contains_secret_pattern(s) {
        "[REDACTED]".to_string()
    } else {
        s.to_string()
    }
}

fn sanitize_fallback_reason(reason: String) -> String {
    let trimmed = reason.trim();
    if trimmed.is_empty() || contains_secret_pattern(trimmed) {
        return "provider unavailable (details redacted)".to_string();
    }
    let mut out = String::new();
    for ch in trimmed.chars() {
        if out.len() + ch.len_utf8() > 256 {
            break;
        }
        out.push(ch);
    }
    out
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
        self.explain_with_limit(context, fallback_reason, MAX_EXPLANATION_BYTES)
    }

    pub fn explain_with_limit(
        &self,
        context: &GroundedContext,
        fallback_reason: Option<String>,
        max_output_bytes: usize,
    ) -> Result<Explanation, ProviderUnavailable> {
        validate_context_core(context)?;
        let safe_reason = fallback_reason.map(sanitize_fallback_reason);
        let mut parts = Vec::with_capacity(context.facts.len());
        let mut cited = Vec::with_capacity(context.facts.len());
        for (key, value) in &context.facts {
            if !contains_secret_pattern(key) {
                cited.push(key.clone());
            }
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
            fallback_used: safe_reason.is_some(),
            fallback_reason: safe_reason,
        };
        validate_explanation(&explanation, context, max_output_bytes)?;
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

fn invoke_with_pool<T: ProviderTransport + 'static>(
    pool: &AiWorkerPool<T>,
    transport: Arc<T>,
    payload: String,
    timeout_ms: u64,
) -> Result<String, ProviderUnavailable> {
    let timeout = Duration::from_millis(timeout_ms);
    let result_rx = pool.submit(Arc::clone(&transport), payload, timeout)?;
    match result_rx.recv_timeout(timeout) {
        Ok(res) => res,
        Err(mpsc::RecvTimeoutError::Timeout) => Err(ProviderUnavailable::Timeout { timeout_ms }),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(ProviderUnavailable::TransportError(
            "transport worker disconnected".into(),
        )),
    }
}

fn parse_and_validate_external(
    raw: &str,
    expected_tier: ProviderTier,
    context: &GroundedContext,
    max_bytes: usize,
) -> Result<Explanation, ProviderUnavailable> {
    if raw.len() > max_bytes {
        return Err(ProviderUnavailable::SchemaViolation(format!(
            "raw response byte size {} exceeds max {max_bytes}",
            raw.len()
        )));
    }
    let mut parsed: Explanation = serde_json::from_str(raw)
        .map_err(|e| ProviderUnavailable::SchemaViolation(format!("invalid JSON: {e}")))?;
    if parsed.provider_tier != expected_tier {
        return Err(ProviderUnavailable::SchemaViolation(
            "adapter returned mismatched provider_tier".into(),
        ));
    }
    parsed.fallback_used = false;
    parsed.fallback_reason = None;
    validate_explanation(&parsed, context, max_bytes)?;
    Ok(parsed)
}

/// Optional Tier 1 loopback-only local sidecar (`<= 1.7B`, `dwMemoryLoad < 82%`).
pub struct Tier1LocalSidecarAdapter<T: ProviderTransport + 'static, M: MemoryProbe> {
    config: ProviderConfig,
    transport: Arc<T>,
    memory_probe: M,
    id: String,
    pool: Arc<AiWorkerPool<T>>,
}

impl<T: ProviderTransport + 'static, M: MemoryProbe> Tier1LocalSidecarAdapter<T, M> {
    pub fn new(config: ProviderConfig, transport: T, memory_probe: M) -> Self {
        Self {
            config,
            transport: Arc::new(transport),
            memory_probe,
            id: "tier1-local-sidecar".to_string(),
            pool: Arc::new(AiWorkerPool::new()),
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
        if !context.simulation_only {
            return Err(ProviderUnavailable::NonSimulationRejected);
        }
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
        if params_tenths == 0 {
            return Err(ProviderUnavailable::InvalidConfig(
                "tier1_model_params_tenths must be >= 1".into(),
            ));
        }
        if params_tenths > MAX_TIER1_MODEL_PARAMS_TENTHS {
            return Err(ProviderUnavailable::ModelSizeExceeded {
                params_tenths,
                max_tenths: MAX_TIER1_MODEL_PARAMS_TENTHS,
            });
        }
        let mem = self.memory_probe.sample();
        if mem.dw_memory_load_pct > 100 || mem.dw_memory_load_pct >= RAM_EVICTION_THRESHOLD_PCT {
            return Err(ProviderUnavailable::MemoryPressureEvicted {
                load_pct: mem.dw_memory_load_pct,
                threshold_pct: RAM_EVICTION_THRESHOLD_PCT,
            });
        }
        let clean = sanitize_context_for_external(context)?;
        let payload = serde_json::to_string(&clean)
            .map_err(|e| ProviderUnavailable::SchemaViolation(e.to_string()))?;
        let raw = invoke_with_pool(
            &self.pool,
            Arc::clone(&self.transport),
            payload,
            self.config.timeout_ms,
        )?;
        parse_and_validate_external(
            &raw,
            ProviderTier::Tier1LocalSidecar,
            &clean,
            self.config.max_output_bytes,
        )
    }
}

/// Optional Tier 2 BYO cloud adapter (disabled by default; atomic accumulating spend cap).
pub struct Tier2ByoCloudAdapter<T: ProviderTransport + 'static> {
    config: ProviderConfig,
    transport: Arc<T>,
    spend_used_paise: AtomicU64,
    estimated_call_cost_paise: u64,
    id: String,
    pool: Arc<AiWorkerPool<T>>,
}

impl<T: ProviderTransport + 'static> Tier2ByoCloudAdapter<T> {
    pub fn new(config: ProviderConfig, transport: T, spend_used_paise: u64) -> Self {
        Self {
            config,
            transport: Arc::new(transport),
            spend_used_paise: AtomicU64::new(spend_used_paise),
            estimated_call_cost_paise: 1,
            id: "tier2-byo-cloud".to_string(),
            pool: Arc::new(AiWorkerPool::new()),
        }
    }

    pub fn with_call_cost(mut self, cost_paise: u64) -> Self {
        self.estimated_call_cost_paise = cost_paise;
        self
    }

    pub fn spend_used_paise(&self) -> u64 {
        self.spend_used_paise.load(Ordering::Acquire)
    }

    fn reserve_spend(&self) -> Result<(), ProviderUnavailable> {
        let cap = self.config.monthly_spend_cap_paise;
        let cost = self.estimated_call_cost_paise;
        if cost == 0 {
            return Err(ProviderUnavailable::InvalidConfig(
                "estimated_call_cost_paise must be >= 1".into(),
            ));
        }
        let mut cur = self.spend_used_paise.load(Ordering::Acquire);
        loop {
            let next = cur
                .checked_add(cost)
                .filter(|&sum| sum <= cap)
                .ok_or(ProviderUnavailable::SpendCapReached)?;
            match self.spend_used_paise.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Ok(()),
                Err(obs) => cur = obs,
            }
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
        if !context.simulation_only {
            return Err(ProviderUnavailable::NonSimulationRejected);
        }
        validate_config(&self.config)?;
        if self.config.mode != ProviderMode::Tier2CloudOptIn
            || !self.config.allow_cloud_byo
            || self.config.monthly_spend_cap_paise == 0
        {
            return Err(ProviderUnavailable::CloudNotAuthorized(
                "requires Tier2CloudOptIn, allow_cloud_byo=true, and spend cap > 0".into(),
            ));
        }
        let clean = sanitize_context_for_external(context)?;
        self.reserve_spend()?;
        let payload = serde_json::to_string(&clean)
            .map_err(|e| ProviderUnavailable::SchemaViolation(e.to_string()))?;
        let raw = invoke_with_pool(
            &self.pool,
            Arc::clone(&self.transport),
            payload,
            self.config.timeout_ms,
        )?;
        parse_and_validate_external(
            &raw,
            ProviderTier::Tier2ByoCloud,
            &clean,
            self.config.max_output_bytes,
        )
    }
}

/// Bounded cache for AI explanations.
struct ExplanationCache {
    entries: Vec<([u8; 32], Explanation, usize)>,
    total_bytes: usize,
}

impl ExplanationCache {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
            total_bytes: 0,
        }
    }

    fn lookup(&self, key: &[u8; 32]) -> Option<&Explanation> {
        self.entries.iter().find(|(k, _, _)| k == key).map(|(_, e, _)| e)
    }

    fn insert(&mut self, key: [u8; 32], exp: Explanation, entry_bytes: usize) {
        if entry_bytes > MAX_AI_CACHE_BYTES {
            return;
        }
        while self.entries.len() >= MAX_AI_CACHE_ENTRIES
            || self.total_bytes + entry_bytes > MAX_AI_CACHE_BYTES
        {
            if self.entries.is_empty() {
                break;
            }
            let (_, _, removed_bytes) = self.entries.remove(0);
            self.total_bytes = self.total_bytes.saturating_sub(removed_bytes);
        }
        self.total_bytes += entry_bytes;
        self.entries.push((key, exp, entry_bytes));
    }
}

fn explanation_cache_key(
    schema_version: u32,
    mode: ProviderMode,
    provider_tier: ProviderTier,
    provider_id: &str,
    max_output_bytes: usize,
    canonical_context: &GroundedContext,
) -> Result<[u8; 32], ProviderUnavailable> {
    use sha2::{Digest, Sha256};
    let ctx_bytes = serde_json::to_vec(canonical_context)
        .map_err(|_| ProviderUnavailable::SchemaViolation("context serialization failed".into()))?;
    let mut hasher = Sha256::new();
    hasher.update(schema_version.to_le_bytes());
    hasher.update(format!("{:?}", mode).as_bytes());
    hasher.update(format!("{:?}", provider_tier).as_bytes());
    hasher.update(provider_id.as_bytes());
    hasher.update(max_output_bytes.to_le_bytes());
    hasher.update(&ctx_bytes);
    let result = hasher.finalize();
    let mut key = [0u8; 32];
    key.copy_from_slice(&result);
    Ok(key)
}

/// Fail-closed router that deterministically falls back to Tier 0 templates.
pub struct ProviderRouter<'a> {
    config: ProviderConfig,
    tier0: Tier0TemplateProvider,
    external: Option<&'a dyn LlmProviderPort>,
    cache: std::sync::Mutex<Option<ExplanationCache>>,
}

impl<'a> ProviderRouter<'a> {
    pub fn new(config: ProviderConfig, external: Option<&'a dyn LlmProviderPort>) -> Self {
        Self {
            config,
            tier0: Tier0TemplateProvider,
            external,
            cache: std::sync::Mutex::new(Some(ExplanationCache::new())),
        }
    }

    pub fn explain(&self, context: &GroundedContext) -> Result<Explanation, ProviderUnavailable> {
        if !context.simulation_only {
            return Err(ProviderUnavailable::NonSimulationRejected);
        }
        validate_config(&self.config)?;
        match self.config.mode {
            ProviderMode::ProvidersOff => self.tier0.explain_with_limit(
                context,
                Some("PROVIDERS_OFF".to_string()),
                self.config.max_output_bytes,
            ),
            ProviderMode::Tier0Only => {
                self.tier0
                    .explain_with_limit(context, None, self.config.max_output_bytes)
            }
            ProviderMode::Tier1LocalOptIn | ProviderMode::Tier2CloudOptIn => {
                let expected_tier = if self.config.mode == ProviderMode::Tier1LocalOptIn {
                    ProviderTier::Tier1LocalSidecar
                } else {
                    ProviderTier::Tier2ByoCloud
                };
                if let Some(ext) = self.external {
                    if ext.tier() != expected_tier {
                        return self.tier0.explain_with_limit(
                            context,
                            Some("external provider tier mismatch".to_string()),
                            self.config.max_output_bytes,
                        );
                    }
                    match sanitize_context_for_external(context)
                        .and_then(|clean| {
                            // Cache lookup after sanitization
                            let cache_key = explanation_cache_key(
                                AI_PROVIDER_SCHEMA_VERSION,
                                self.config.mode,
                                expected_tier,
                                ext.provider_id(),
                                self.config.max_output_bytes,
                                &clean,
                            )?;
                            if let Some(cache) = self.cache.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                                if let Some(cached) = cache.lookup(&cache_key) {
                                    if validate_explanation(cached, &clean, self.config.max_output_bytes).is_ok() {
                                        return Ok((clean, cached.clone()));
                                    }
                                }
                            }
                            ext.explain(&clean).map(|e| (clean, e))
                        })
                        .and_then(|(clean, exp)| {
                            if exp.provider_tier != expected_tier {
                                return Err(ProviderUnavailable::SchemaViolation(
                                    "external explanation provider_tier mismatch".into(),
                                ));
                            }
                            validate_explanation(&exp, &clean, self.config.max_output_bytes)
                                .map(|()| {
                                    // Cache the validated result
                                    let entry_bytes = serde_json::to_vec(&exp).map(|v| v.len()).unwrap_or(0);
                                    let cache_key = explanation_cache_key(
                                        AI_PROVIDER_SCHEMA_VERSION,
                                        self.config.mode,
                                        expected_tier,
                                        ext.provider_id(),
                                        self.config.max_output_bytes,
                                        &clean,
                                    ).ok();
                                    if let Some(key) = cache_key {
                                        if let Some(cache) = self.cache.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                                            cache.insert(key, exp.clone(), entry_bytes);
                                        }
                                    }
                                    exp
                                })
                        }) {
                        Ok(exp) => Ok(exp),
                        Err(ProviderUnavailable::NonSimulationRejected) => {
                            Err(ProviderUnavailable::NonSimulationRejected)
                        }
                        Err(err) => self.tier0.explain_with_limit(
                            context,
                            Some(err.to_string()),
                            self.config.max_output_bytes,
                        ),
                    }
                } else {
                    self.tier0.explain_with_limit(
                        context,
                        Some("external provider unavailable".to_string()),
                        self.config.max_output_bytes,
                    )
                }
            }
        }
    }
}

/// V6-21 pure-std numeric fidelity verification report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NumericFidelityReport {
    pub verified: bool,
    pub extracted_numbers: Vec<String>,
    pub unmatched_numbers: Vec<String>,
    pub missing_citations: Vec<String>,
    pub fabricated_citations: Vec<String>,
    pub reason_codes: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NumUnit {
    Plain,
    Inr,
    Paise,
    Invalid,
}

#[derive(Clone, Debug)]
struct ExtractedClaim {
    raw: String,
    unit: NumUnit,
    negative: bool,
    scaled_100: Option<i128>,
    float_val: f64,
    non_finite: bool,
}

fn parse_exact_scaled_100(unsigned: &str) -> Option<i128> {
    if unsigned.contains('e') || unsigned.contains('E') {
        return None;
    }
    let (int_part, frac_part) = match unsigned.split_once('.') {
        Some((i, f)) => (i, f),
        None => (unsigned, ""),
    };
    if int_part.is_empty() || !int_part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if !frac_part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let whole: i128 = int_part.parse().ok()?;
    if frac_part.len() > 2 && frac_part[2..].bytes().any(|b| b != b'0') {
        return None;
    }
    let mut frac_100: i128 = 0;
    if let Some(&b0) = frac_part.as_bytes().first() {
        frac_100 += i128::from(b0 - b'0') * 10;
    }
    if let Some(&b1) = frac_part.as_bytes().get(1) {
        frac_100 += i128::from(b1 - b'0');
    }
    whole.checked_mul(100)?.checked_add(frac_100)
}

fn ends_with_word_ci(bytes: &[u8], pos: usize, needle: &[u8]) -> bool {
    if pos < needle.len() {
        return false;
    }
    let start = pos - needle.len();
    if !bytes[start..pos].eq_ignore_ascii_case(needle) {
        return false;
    }
    start == 0 || !(bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_')
}

/// Collect exact whole-token safe non-metric spans (`DR\d+`, `src-...`, `exp-[a-z]+-\d{1,4}`,
/// `exp-\d{1,4}`, `Tier [012]`, `rev-\d{1,4}`, `v6-\d{1,2}`).
fn collect_safe_spans(summary: &str) -> (Vec<(usize, usize)>, Vec<String>, Vec<String>) {
    let bytes = summary.as_bytes();
    let mut spans = Vec::new();
    let mut dr_refs = Vec::new();
    let mut src_refs = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let prev_ok = i == 0
            || !(bytes[i - 1].is_ascii_alphanumeric()
                || bytes[i - 1] == b'_'
                || bytes[i - 1] == b'-');
        if !prev_ok {
            i += 1;
            continue;
        }
        // DR\d+
        if i + 3 <= bytes.len()
            && bytes[i..i + 2].eq_ignore_ascii_case(b"dr")
            && bytes[i + 2].is_ascii_digit()
        {
            let mut j = i + 2;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j == bytes.len() || !(bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                dr_refs.push(format!("DR{}", &summary[i + 2..j]));
                spans.push((i, j));
                i = j;
                continue;
            }
        }
        // src-[a-z0-9_-]+
        if i + 5 <= bytes.len()
            && bytes[i..i + 4].eq_ignore_ascii_case(b"src-")
            && bytes[i + 4].is_ascii_alphanumeric()
        {
            let mut j = i + 4;
            while j < bytes.len()
                && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_' || bytes[j] == b'-')
            {
                j += 1;
            }
            src_refs.push(summary[i..j].to_string());
            spans.push((i, j));
            i = j;
            continue;
        }
        // exp-\d{1,4} or exp-[a-z]+-\d{1,4}
        if i + 5 <= bytes.len() && bytes[i..i + 4].eq_ignore_ascii_case(b"exp-") {
            let mut j = i + 4;
            if bytes[j].is_ascii_alphabetic() {
                while j < bytes.len() && bytes[j].is_ascii_alphabetic() {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'-' {
                    j += 1;
                }
            }
            let dstart = j;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            let dlen = j - dstart;
            if (1..=4).contains(&dlen)
                && (j == bytes.len()
                    || !(bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_' || bytes[j] == b'.'))
            {
                spans.push((i, j));
                i = j;
                continue;
            }
        }
        // rev-\d{1,4}
        if i + 5 <= bytes.len()
            && bytes[i..i + 4].eq_ignore_ascii_case(b"rev-")
            && bytes[i + 4].is_ascii_digit()
        {
            let mut j = i + 4;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if (1..=4).contains(&(j - (i + 4)))
                && (j == bytes.len() || !(bytes[j].is_ascii_alphanumeric() || bytes[j] == b'.'))
            {
                spans.push((i, j));
                i = j;
                continue;
            }
        }
        // v6-\d{1,2}
        if i + 4 <= bytes.len()
            && bytes[i..i + 3].eq_ignore_ascii_case(b"v6-")
            && bytes[i + 3].is_ascii_digit()
        {
            let mut j = i + 3;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if (1..=2).contains(&(j - (i + 3)))
                && (j == bytes.len() || !(bytes[j].is_ascii_alphanumeric() || bytes[j] == b'.'))
            {
                spans.push((i, j));
                i = j;
                continue;
            }
        }
        // Tier [012]
        if i + 6 <= bytes.len()
            && bytes[i..i + 4].eq_ignore_ascii_case(b"tier")
            && bytes[i + 4].is_ascii_whitespace()
        {
            let mut j = i + 4;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len()
                && matches!(bytes[j], b'0' | b'1' | b'2')
                && (j + 1 == bytes.len()
                    || !(bytes[j + 1].is_ascii_alphanumeric() || bytes[j + 1] == b'.'))
            {
                spans.push((i, j + 1));
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    (spans, dr_refs, src_refs)
}

fn in_spans(start: usize, end: usize, spans: &[(usize, usize)]) -> bool {
    spans.iter().any(|&(s, e)| s <= start && end <= e)
}

fn detect_currency_prefix(bytes: &[u8], lookback: usize) -> Option<usize> {
    if ends_with_word_ci(bytes, lookback, b"inr") {
        Some(lookback - 3)
    } else if ends_with_word_ci(bytes, lookback, b"rs.") {
        Some(lookback - 3)
    } else if ends_with_word_ci(bytes, lookback, b"rs") {
        Some(lookback - 2)
    } else if lookback >= 3 && &bytes[lookback - 3..lookback] == "\u{20b9}".as_bytes() {
        Some(lookback - 3)
    } else {
        None
    }
}

fn extract_numeric_claims(summary: &str, safe_spans: &[(usize, usize)]) -> Vec<ExtractedClaim> {
    let mut claims = Vec::new();
    let bytes = summary.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let ch = bytes[i];
        let starts_signed_num = (ch == b'-' || ch == b'+')
            && i + 1 < bytes.len()
            && bytes[i + 1].is_ascii_digit();
        if !ch.is_ascii_digit() && !starts_signed_num {
            i += 1;
            continue;
        }
        let tok_start = i;
        let has_explicit_sign = bytes[i] == b'-' || bytes[i] == b'+';
        let neg_token = bytes[i] == b'-';
        if has_explicit_sign {
            i += 1;
        }
        let num_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        while i + 1 < bytes.len() && bytes[i] == b',' && bytes[i + 1].is_ascii_digit() {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
        }
        if i < bytes.len()
            && bytes[i] == b'.'
            && i + 1 < bytes.len()
            && bytes[i + 1].is_ascii_digit()
        {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
        }
        if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
            let save = i;
            i += 1;
            if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
                i += 1;
            }
            let exp_digits_start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i == exp_digits_start {
                i = save;
            }
        }
        let num_end = i;
        debug_assert!(num_end > tok_start);
        if num_end <= num_start {
            i = tok_start + 1;
            continue;
        }

        // Check currency prefix immediately before tok_start (skipping ASCII whitespace).
        let mut lookback = tok_start;
        while lookback > 0 && bytes[lookback - 1].is_ascii_whitespace() {
            lookback -= 1;
        }
        let cur_start_opt = detect_currency_prefix(bytes, lookback);
        let mut unit = NumUnit::Plain;
        let mut neg = neg_token;
        let mut double_neg = false;
        if let Some(cur_start) = cur_start_opt {
            unit = NumUnit::Inr;
            let mut before_cur = cur_start;
            while before_cur > 0 && bytes[before_cur - 1].is_ascii_whitespace() {
                before_cur -= 1;
            }
            if before_cur > 0 && bytes[before_cur - 1] == b'-' {
                if has_explicit_sign {
                    double_neg = true;
                } else {
                    neg = true;
                }
            }
        }
        // Check paise suffix (including leading "- 12550 paise" and mixed "INR 125.50 paise").
        let mut lookahead = num_end;
        while lookahead < bytes.len() && bytes[lookahead].is_ascii_whitespace() {
            lookahead += 1;
        }
        let has_paise = bytes[lookahead..].len() >= 5
            && bytes[lookahead..lookahead + 5].eq_ignore_ascii_case(b"paise")
            && (lookahead + 5 == bytes.len() || !bytes[lookahead + 5].is_ascii_alphanumeric());
        if has_paise {
            if unit == NumUnit::Inr {
                unit = NumUnit::Invalid;
            } else {
                unit = NumUnit::Paise;
                if !neg_token && lookback > 0 && bytes[lookback - 1] == b'-' {
                    neg = true;
                }
            }
        } else if unit == NumUnit::Plain
            && lookback > 0
            && bytes[lookback - 1] == b'-'
            && (lookback == 1
                || !(bytes[lookback - 2].is_ascii_alphanumeric() || bytes[lookback - 2] == b'_'))
        {
            if has_explicit_sign {
                unit = NumUnit::Invalid;
            } else {
                neg = true;
            }
        }
        if double_neg {
            unit = NumUnit::Invalid;
        }

        // Skip safe non-metric identifier tokens ONLY when no currency/paise/invalid marker applies.
        if unit == NumUnit::Plain && !has_explicit_sign && in_spans(num_start, num_end, safe_spans) {
            continue;
        }
        // Ignore hyphenated word-joined digits inside safe spans (e.g., "exp-alpha-001").
        if unit == NumUnit::Plain && neg_token && in_spans(num_start, num_end, safe_spans) {
            continue;
        }

        let raw_slice = &summary[tok_start..num_end];
        let unsigned_clean: String = summary[num_start..num_end]
            .chars()
            .filter(|&c| c != ',')
            .collect();
        let (float_val, non_finite, scaled_100, is_zero) = match unsigned_clean.parse::<f64>() {
            Ok(abs_f) if abs_f.is_finite() => {
                let fv = if neg && abs_f != 0.0 { -abs_f } else { abs_f };
                let s100 = parse_exact_scaled_100(&unsigned_clean)
                    .and_then(|v| if neg { v.checked_neg() } else { Some(v) });
                (fv, false, s100, abs_f == 0.0)
            }
            _ => (f64::INFINITY, true, None, false),
        };
        claims.push(ExtractedClaim {
            raw: raw_slice.to_string(),
            unit,
            negative: neg && !is_zero,
            scaled_100,
            float_val,
            non_finite,
        });
    }
    claims
}

fn claim_matches_value(claim: &ExtractedClaim, value: &GroundedValue) -> bool {
    if claim.non_finite || claim.unit == NumUnit::Invalid {
        return false;
    }
    match value {
        GroundedValue::IntPaise(p) => {
            let p128 = i128::from(*p);
            match claim.unit {
                NumUnit::Inr => claim.scaled_100 == Some(p128),
                NumUnit::Paise | NumUnit::Plain => claim.scaled_100 == p128.checked_mul(100),
                NumUnit::Invalid => false,
            }
        }
        GroundedValue::Count(c) => {
            if claim.unit != NumUnit::Plain || claim.negative {
                return false;
            }
            claim.scaled_100 == i128::from(*c).checked_mul(100)
        }
        GroundedValue::Float(f) => {
            if claim.unit != NumUnit::Plain || !f.is_finite() {
                return false;
            }
            if *f == 0.0 {
                return claim.float_val == 0.0;
            }
            if claim.float_val.is_sign_negative() != f.is_sign_negative() {
                return false;
            }
            let diff = (claim.float_val - f).abs();
            diff <= (1e-6_f64 * f.abs()).max(1e-9_f64)
        }
        GroundedValue::Text(_) | GroundedValue::Bool(_) | GroundedValue::Unavailable => false,
    }
}

/// Verifies numeric and citation claims inside `explanation.summary` against `context.facts`
/// and caller-supplied allowlists (never auto-allowing fabricated `DR`/`src-` references).
pub fn verify_numeric_fidelity_with_citations(
    explanation: &Explanation,
    context: &GroundedContext,
    allowed_source_ids: &[&str],
    allowed_dr_ids: &[&str],
) -> NumericFidelityReport {
    let (safe_spans, dr_refs, src_refs) = collect_safe_spans(&explanation.summary);
    let mut fabricated_citations = Vec::new();
    let mut reason_codes = Vec::new();

    for dr in dr_refs {
        if !allowed_dr_ids.iter().any(|a| a.eq_ignore_ascii_case(&dr))
            && !fabricated_citations.contains(&dr)
        {
            fabricated_citations.push(dr);
        }
    }
    for src in src_refs {
        if !allowed_source_ids.iter().any(|a| a.eq_ignore_ascii_case(&src))
            && !fabricated_citations.contains(&src)
        {
            fabricated_citations.push(src);
        }
    }
    if !fabricated_citations.is_empty() {
        reason_codes.push("FABRICATED_CITATION".to_string());
    }

    let claims = extract_numeric_claims(&explanation.summary, &safe_spans);
    let extracted_numbers: Vec<String> = claims.iter().map(|c| c.raw.clone()).collect();
    let mut missing_citations = Vec::new();
    let valid_cited: Vec<&str> = explanation
        .cited_fields
        .iter()
        .map(String::as_str)
        .filter(|k| context.facts.contains_key(*k))
        .collect();
    if !claims.is_empty() && valid_cited.is_empty() {
        missing_citations.push("cited_fields".to_string());
        reason_codes.push("MISSING_CITATION".to_string());
    }
    let mut unmatched_numbers = Vec::new();
    for claim in &claims {
        let matched = valid_cited
            .iter()
            .filter_map(|k| context.facts.get(*k))
            .any(|v| claim_matches_value(claim, v));
        if !matched {
            unmatched_numbers.push(claim.raw.clone());
        }
    }
    if !unmatched_numbers.is_empty() {
        reason_codes.push("NUMERIC_FIDELITY_FAILED".to_string());
    }
    NumericFidelityReport {
        verified: fabricated_citations.is_empty()
            && missing_citations.is_empty()
            && unmatched_numbers.is_empty(),
        extracted_numbers,
        unmatched_numbers,
        missing_citations,
        fabricated_citations,
        reason_codes,
    }
}

/// Convenience wrapper verifying numeric claims with empty DR/source allowlists (fail-closed on
/// any unverified `DR\d+` or `src-...` citation).
pub fn verify_numeric_fidelity(
    explanation: &Explanation,
    context: &GroundedContext,
) -> NumericFidelityReport {
    verify_numeric_fidelity_with_citations(explanation, context, &[], &[])
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockTransport {
        gate: Option<(mpsc::Sender<()>, Mutex<mpsc::Receiver<()>>)>,
        call_count: AtomicU64,
        thread_ids: std::sync::Mutex<Vec<std::thread::ThreadId>>,
    }

    impl MockTransport {
        fn new() -> Self {
            Self {
                gate: None,
                call_count: AtomicU64::new(0),
                thread_ids: std::sync::Mutex::new(Vec::new()),
            }
        }

        fn with_gate(started: mpsc::Sender<()>, release: mpsc::Receiver<()>) -> Self {
            Self {
                gate: Some((started, Mutex::new(release))),
                call_count: AtomicU64::new(0),
                thread_ids: std::sync::Mutex::new(Vec::new()),
            }
        }
    }

    impl ProviderTransport for MockTransport {
        fn call(&self, payload: &str, _timeout: Duration) -> Result<String, ProviderUnavailable> {
            self.call_count.fetch_add(1, Ordering::AcqRel);
            self.thread_ids.lock().unwrap().push(std::thread::current().id());
            if let Some((started, release)) = &self.gate {
                let _ = started.send(());
                let _ = release.lock().unwrap().recv();
            }
            Ok(format!("response for {payload}"))
        }
    }

    #[test]
    fn test_zero_threads_before_first_call() {
        let pool: AiWorkerPool<MockTransport> = AiWorkerPool::new();
        assert_eq!(pool.spawned_worker_count(), 0);
    }

    #[test]
    fn test_at_most_two_worker_threads() {
        let pool: AiWorkerPool<MockTransport> = AiWorkerPool::new();
        let transport = Arc::new(MockTransport::new());

        for _ in 0..50 {
            let rx = pool
                .submit(
                    Arc::clone(&transport),
                    "test".to_string(),
                    Duration::from_millis(100),
                )
                .unwrap();
            let _ = rx.recv_timeout(Duration::from_millis(1000));
        }

        let thread_ids = transport.thread_ids.lock().unwrap();
        let unique_count = thread_ids.iter().collect::<std::collections::HashSet<_>>().len();
        assert!(
            unique_count <= 2,
            "expected at most 2 unique thread IDs, got {unique_count}"
        );
        assert_eq!(transport.call_count.load(Ordering::Acquire), 50);
    }

    #[test]
    fn test_saturation_fail_fast_recovers() {
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let transport = Arc::new(MockTransport::with_gate(started_tx, release_rx));
        let pool: AiWorkerPool<MockTransport> = AiWorkerPool::new();
        let wait = Duration::from_secs(5);

        // Wait until the first worker has dequeued its job before submitting again.
        let rx1 = pool
            .submit(
                Arc::clone(&transport),
                "job1".to_string(),
                Duration::from_millis(5000),
            )
            .unwrap();
        started_rx.recv_timeout(wait).unwrap();
        let rx2 = pool
            .submit(
                Arc::clone(&transport),
                "job2".to_string(),
                Duration::from_millis(5000),
            )
            .unwrap();
        started_rx.recv_timeout(wait).unwrap();

        // 3rd call should fail fast
        let result = pool.submit(
            Arc::clone(&transport),
            "job3".to_string(),
            Duration::from_millis(100),
        );
        assert!(matches!(
            result,
            Err(ProviderUnavailable::TransportError(_))
        ));

        // Dropping the sender releases both workers, including on test failure.
        drop(release_tx);

        assert_eq!(
            rx1.recv_timeout(wait).unwrap().unwrap(),
            "response for job1"
        );
        assert_eq!(
            rx2.recv_timeout(wait).unwrap().unwrap(),
            "response for job2"
        );

        // Pool should be recovered: a new submission should succeed
        let rx3 = pool.submit(
            Arc::clone(&transport),
            "job3-retry".to_string(),
            Duration::from_millis(1000),
        );
        assert_eq!(
            rx3.unwrap().recv_timeout(wait).unwrap().unwrap(),
            "response for job3-retry"
        );
    }

    #[test]
    fn test_pool_drop_clean() {
        let pool = Arc::new(AiWorkerPool::<MockTransport>::new());
        let transport = Arc::new(MockTransport::new());

        let rx = pool
            .submit(
                Arc::clone(&transport),
                "test".to_string(),
                Duration::from_millis(100),
            )
            .unwrap();
        let _ = rx.recv_timeout(Duration::from_millis(1000));

        // Drop the pool — should not panic or deadlock
        drop(pool);
    }
}
