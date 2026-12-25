"""V6-20 AI Provider Interface (pure Python 3.11 stdlib, SIMULATION_ONLY).

Mirrors `desktop/src/hft-app/src/ai_provider.rs` (`LlmProviderPort`):
- Default `PROVIDERS_OFF` (0 MB, always offline)
- Tier 0 deterministic offline template provider (`Tier0TemplateProvider`)
- Optional Tier 1 local loopback sidecar (`<= 1.7B Q4_K_M`, `dwMemoryLoad < 82%`)
- Optional Tier 2 BYO cloud provider (disabled by default, hard spend cap)
- Secret/private-path sanitization, strict JSON (no NaN/Infinity), schema validation,
  bounded output & timeouts, and deterministic fallback to Tier 0 so paper outcomes
  match the deterministic control run when providers are disabled or malformed.
"""

from __future__ import annotations

import ipaddress
import json
import math
import queue
import threading
from collections.abc import Callable
from dataclasses import dataclass, field
from typing import Any
from urllib.parse import urlsplit

AI_PROVIDER_SCHEMA_VERSION = 1
PROVIDER_TIER_0 = "TIER0_TEMPLATE"
PROVIDER_TIER_1 = "TIER1_LOCAL_SIDECAR"
PROVIDER_TIER_2 = "TIER2_BYO_CLOUD"

PROVIDER_MODE_OFF = "PROVIDERS_OFF"
PROVIDER_MODE_TIER0 = "TIER0_ONLY"
PROVIDER_MODE_TIER1 = "TIER1_LOCAL"
PROVIDER_MODE_TIER2 = "TIER2_BYO_CLOUD"

VALID_PROVIDER_MODES = frozenset(
    {PROVIDER_MODE_OFF, PROVIDER_MODE_TIER0, PROVIDER_MODE_TIER1, PROVIDER_MODE_TIER2}
)

RAM_EVICTION_THRESHOLD_PCT = 82
MAX_TIER1_PARAMS_TENTHS = 17  # <= 1.7B parameters
MAX_EXPLANATION_BYTES = 65_536
MAX_TIMEOUT_SECONDS = 30.0
MAX_TOPIC_BYTES = 512
MAX_FACTS_COUNT = 256

_RAW_SECRET_MARKERS = (
    "sk-",
    "AIza",
    "ghp_",
    "github_pat_",
    "PRIVATE_AUTHORIZED",
    "/home/",
    "\\users\\",
)
_CI_SECRET_MARKERS = (
    "bearer ",
    "api_key=",
    "api-key=",
    "secret=",
    "password=",
    "token=",
    "c:\\users\\",
    "authorization:",
)


class ProviderError(RuntimeError):
    """Typed fail-closed provider error with machine-readable reason code."""

    def __init__(self, reason_code: str, message: str) -> None:
        super().__init__(f"{reason_code}: {message}")
        self.reason_code = reason_code
        self.message = message


@dataclass(frozen=True)
class MemorySnapshot:
    dw_memory_load_pct: int
    available_ram_mb: int


@dataclass(frozen=True)
class ProviderConfig:
    mode: str = PROVIDER_MODE_OFF
    timeout_seconds: float = 5.0
    max_output_bytes: int = MAX_EXPLANATION_BYTES
    tier1_endpoint: str | None = None
    tier1_model_params_tenths: int | None = None
    allow_cloud_byo: bool = False
    monthly_spend_cap_paise: int = 0


@dataclass(frozen=True)
class GroundedContext:
    topic: str
    facts: dict[str, Any]
    schema_version: int = AI_PROVIDER_SCHEMA_VERSION
    simulation_only: bool = True
    snapshot_sha256: str | None = None


@dataclass(frozen=True)
class Explanation:
    provider_tier: str
    provider_id: str
    summary: str
    cited_fields: tuple[str, ...]
    caveats: tuple[str, ...] = field(default_factory=tuple)
    schema_version: int = AI_PROVIDER_SCHEMA_VERSION
    simulation_only: bool = True
    authorizes_live_trading: bool = False
    mutates_oms_or_risk: bool = False
    fallback_used: bool = False
    fallback_reason: str | None = None


def _reject_json_constant(token: str) -> None:
    raise ValueError(f"non-finite JSON constant: {token}")


def _is_strict_int(value: object) -> bool:
    return type(value) is int


def _is_finite_number(value: object) -> bool:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return False
    try:
        return math.isfinite(float(value))
    except OverflowError:
        return False


def contains_secret_pattern(text: str) -> bool:
    if any(marker in text for marker in _RAW_SECRET_MARKERS):
        return True
    lower = text.lower()
    return any(marker in lower for marker in _CI_SECRET_MARKERS)


def is_loopback_endpoint(url: str) -> bool:
    if not isinstance(url, str):
        return False
    trimmed = url.strip()
    if not trimmed or "@" in trimmed or any(ch.isspace() for ch in trimmed):
        return False
    parsed = urlsplit(trimmed)
    if parsed.scheme not in ("http", "https") or not parsed.hostname:
        return False
    if parsed.username is not None or parsed.password is not None:
        return False
    try:
        _ = parsed.port
    except ValueError:
        return False
    host = parsed.hostname
    if host == "localhost":
        return True
    try:
        return ipaddress.ip_address(host).is_loopback
    except ValueError:
        return False


def validate_config(config: ProviderConfig) -> ProviderConfig:
    if not isinstance(config, ProviderConfig):
        raise ProviderError("INVALID_CONFIG", "config must be ProviderConfig")
    if config.mode not in VALID_PROVIDER_MODES:
        raise ProviderError("INVALID_CONFIG", f"unsupported mode {config.mode!r}")
    if not _is_finite_number(config.timeout_seconds) or not (
        0.0 < float(config.timeout_seconds) <= MAX_TIMEOUT_SECONDS
    ):
        raise ProviderError(
            "INVALID_CONFIG",
            f"timeout_seconds must be finite in (0, {MAX_TIMEOUT_SECONDS}]",
        )
    if not _is_strict_int(config.max_output_bytes) or not (
        1 <= config.max_output_bytes <= MAX_EXPLANATION_BYTES
    ):
        raise ProviderError(
            "INVALID_CONFIG",
            f"max_output_bytes must be int in [1, {MAX_EXPLANATION_BYTES}]",
        )
    if not _is_strict_int(config.monthly_spend_cap_paise) or config.monthly_spend_cap_paise < 0:
        raise ProviderError("INVALID_CONFIG", "monthly_spend_cap_paise must be non-negative int")
    return config


def _validate_context_core(context: GroundedContext) -> None:
    if type(context.schema_version) is not int or context.schema_version != AI_PROVIDER_SCHEMA_VERSION:
        raise ProviderError("SCHEMA_VIOLATION", f"unsupported context schema_version {context.schema_version!r}")
    if context.simulation_only is not True:
        raise ProviderError("NON_SIMULATION_REJECTED", "non-simulation context rejected")
    if not isinstance(context.topic, str) or not context.topic.strip() or len(context.topic.encode("utf-8")) > MAX_TOPIC_BYTES:
        raise ProviderError("SCHEMA_VIOLATION", f"topic must be non-empty <= {MAX_TOPIC_BYTES} bytes")
    if not isinstance(context.facts, dict) or len(context.facts) > MAX_FACTS_COUNT:
        raise ProviderError("SCHEMA_VIOLATION", f"facts must be dict with <= {MAX_FACTS_COUNT} entries")
    for k, v in context.facts.items():
        if not isinstance(k, str) or not k.strip():
            raise ProviderError("SCHEMA_VIOLATION", "fact keys must be non-empty strings")
        if isinstance(v, float) and not math.isfinite(v):
            raise ProviderError("SCHEMA_VIOLATION", f"non-finite float in fact {k!r}")


def sanitize_context_for_external(context: GroundedContext) -> GroundedContext:
    _validate_context_core(context)
    if contains_secret_pattern(context.topic):
        raise ProviderError("PRIVACY_VIOLATION", "topic contains secret or private path pattern")
    for k, v in context.facts.items():
        if contains_secret_pattern(k):
            raise ProviderError("PRIVACY_VIOLATION", "fact key contains secret or private path pattern")
        if isinstance(v, str) and contains_secret_pattern(v):
            raise ProviderError("PRIVACY_VIOLATION", f"fact {k!r} contains secret or private path pattern")
    return GroundedContext(
        topic=context.topic,
        facts=dict(context.facts),
        schema_version=context.schema_version,
        simulation_only=True,
        snapshot_sha256=context.snapshot_sha256,
    )


def validate_explanation(
    explanation: Explanation,
    context: GroundedContext,
    *,
    max_bytes: int = MAX_EXPLANATION_BYTES,
) -> Explanation:
    if type(explanation.schema_version) is not int or explanation.schema_version != AI_PROVIDER_SCHEMA_VERSION:
        raise ProviderError("SCHEMA_VIOLATION", "unsupported explanation schema_version")
    if explanation.simulation_only is not True:
        raise ProviderError("SCHEMA_VIOLATION", "explanation must set simulation_only=True")
    if explanation.authorizes_live_trading is not False:
        raise ProviderError("SCHEMA_VIOLATION", "explanation must set authorizes_live_trading=False")
    if explanation.mutates_oms_or_risk is not False:
        raise ProviderError("SCHEMA_VIOLATION", "explanation must set mutates_oms_or_risk=False")
    if not isinstance(explanation.provider_id, str) or not explanation.provider_id.strip():
        raise ProviderError("SCHEMA_VIOLATION", "empty provider_id")
    if not isinstance(explanation.summary, str) or not explanation.summary.strip():
        raise ProviderError("SCHEMA_VIOLATION", "empty summary")
    encoded = json.dumps(
        {
            "schema_version": explanation.schema_version,
            "provider_tier": explanation.provider_tier,
            "provider_id": explanation.provider_id,
            "summary": explanation.summary,
            "cited_fields": list(explanation.cited_fields),
            "caveats": list(explanation.caveats),
            "simulation_only": explanation.simulation_only,
            "authorizes_live_trading": explanation.authorizes_live_trading,
            "mutates_oms_or_risk": explanation.mutates_oms_or_risk,
            "fallback_used": explanation.fallback_used,
            "fallback_reason": explanation.fallback_reason,
        },
        allow_nan=False,
        ensure_ascii=False,
    ).encode("utf-8")
    if len(encoded) > max_bytes:
        raise ProviderError("SCHEMA_VIOLATION", f"explanation byte size {len(encoded)} exceeds {max_bytes}")
    allowed = set(context.facts.keys())
    for field_name in explanation.cited_fields:
        if not isinstance(field_name, str) or field_name not in allowed:
            raise ProviderError("SCHEMA_VIOLATION", f"cited field {field_name!r} not in GroundedContext")
    if contains_secret_pattern(explanation.summary) or any(
        contains_secret_pattern(c) for c in explanation.caveats
    ):
        raise ProviderError("PRIVACY_VIOLATION", "explanation contains secret or private path pattern")
    return explanation


def _format_paise_inr(paise: int) -> str:
    neg = paise < 0
    abs_p = abs(paise)
    rupees, rem = divmod(abs_p, 100)
    prefix = "-INR" if neg else "INR"
    return f"{prefix} {rupees}.{rem:02d} ({paise} paise)"


def _redact_for_template(text: str) -> str:
    return "[REDACTED]" if contains_secret_pattern(text) else text


def _invoke_with_timeout(
    transport: Callable[[dict[str, Any], float], str | dict[str, Any]],
    payload: dict[str, Any],
    timeout_seconds: float,
) -> str | dict[str, Any]:
    out_q: queue.Queue[tuple[bool, Any]] = queue.Queue(maxsize=1)

    def _run() -> None:
        try:
            out_q.put((True, transport(payload, timeout_seconds)))
        except Exception as error:  # noqa: BLE001 - isolate transport failures fail-closed
            out_q.put((False, error))

    worker = threading.Thread(target=_run, daemon=True)
    worker.start()
    try:
        ok, value = out_q.get(timeout=timeout_seconds)
    except queue.Empty as error:
        raise ProviderError("TIMEOUT", f"provider timed out after {timeout_seconds}s") from error
    if not ok:
        raise ProviderError("TRANSPORT_ERROR", str(value)) from value
    return value


def _parse_external_explanation(
    raw: str | dict[str, Any],
    *,
    expected_tier: str,
    context: GroundedContext,
    max_bytes: int,
) -> Explanation:
    if isinstance(raw, str):
        try:
            data = json.loads(raw, parse_constant=_reject_json_constant)
        except (ValueError, json.JSONDecodeError) as error:
            raise ProviderError("SCHEMA_VIOLATION", f"invalid JSON: {error}") from error
    elif isinstance(raw, dict):
        data = raw
    else:
        raise ProviderError("SCHEMA_VIOLATION", "transport must return str or dict")

    if not isinstance(data, dict):
        raise ProviderError("SCHEMA_VIOLATION", "response must be a JSON object")
    if data.get("provider_tier") != expected_tier:
        raise ProviderError("SCHEMA_VIOLATION", f"expected provider_tier {expected_tier!r}")
    cited_raw = data.get("cited_fields")
    if not isinstance(cited_raw, list) or not all(isinstance(x, str) for x in cited_raw):
        raise ProviderError("SCHEMA_VIOLATION", "cited_fields must be list[str]")
    caveats_raw = data.get("caveats", [])
    if not isinstance(caveats_raw, list) or not all(isinstance(x, str) for x in caveats_raw):
        raise ProviderError("SCHEMA_VIOLATION", "caveats must be list[str]")

    exp = Explanation(
        schema_version=data.get("schema_version"),  # type: ignore[arg-type]
        provider_tier=data["provider_tier"],
        provider_id=data.get("provider_id"),  # type: ignore[arg-type]
        summary=data.get("summary"),  # type: ignore[arg-type]
        cited_fields=tuple(cited_raw),
        caveats=tuple(caveats_raw),
        simulation_only=data.get("simulation_only"),  # type: ignore[arg-type]
        authorizes_live_trading=data.get("authorizes_live_trading"),  # type: ignore[arg-type]
        mutates_oms_or_risk=data.get("mutates_oms_or_risk"),  # type: ignore[arg-type]
        fallback_used=False,
        fallback_reason=None,
    )
    return validate_explanation(exp, context, max_bytes=max_bytes)


class Tier0TemplateProvider:
    provider_id = "tier0-deterministic-template"
    tier = PROVIDER_TIER_0

    def explain_with_fallback(
        self,
        context: GroundedContext,
        *,
        fallback_reason: str | None = None,
    ) -> Explanation:
        _validate_context_core(context)
        parts: list[str] = []
        cited: list[str] = []
        for key in sorted(context.facts.keys()):
            val = context.facts[key]
            cited.append(key)
            if val is None:
                rendered = "Unavailable"
            elif isinstance(val, bool):
                rendered = "true" if val else "false"
            elif _is_strict_int(val) and key.endswith("_p"):
                rendered = _format_paise_inr(val)
            elif _is_strict_int(val):
                rendered = str(val)
            elif isinstance(val, float):
                rendered = f"{val:.6f}"
            elif isinstance(val, str):
                rendered = _redact_for_template(val)
            else:
                rendered = "Unavailable"
            parts.append(f"{_redact_for_template(key)}={rendered}")

        body = ", ".join(parts) if parts else "no facts provided"
        summary = f"[SIMULATION_ONLY] {_redact_for_template(context.topic)}: {body}."
        exp = Explanation(
            provider_tier=self.tier,
            provider_id=self.provider_id,
            summary=summary,
            cited_fields=tuple(cited),
            caveats=(
                "SIMULATION_ONLY: does not authorize live trading or guarantee profitability.",
                "Deterministic offline template (0 MB LLM memory).",
            ),
            simulation_only=True,
            authorizes_live_trading=False,
            mutates_oms_or_risk=False,
            fallback_used=fallback_reason is not None,
            fallback_reason=fallback_reason,
        )
        return validate_explanation(exp, context, max_bytes=MAX_EXPLANATION_BYTES)

    def explain(self, context: GroundedContext) -> Explanation:
        return self.explain_with_fallback(context, fallback_reason=None)


class Tier1LocalSidecarProvider:
    def __init__(
        self,
        config: ProviderConfig,
        transport: Callable[[dict[str, Any], float], str | dict[str, Any]],
        memory_probe: Callable[[], MemorySnapshot],
        *,
        provider_id: str = "tier1-local-sidecar",
    ) -> None:
        self.config = config
        self.transport = transport
        self.memory_probe = memory_probe
        self.provider_id = provider_id
        self.tier = PROVIDER_TIER_1

    def explain(self, context: GroundedContext) -> Explanation:
        validate_config(self.config)
        if self.config.mode != PROVIDER_MODE_TIER1:
            raise ProviderError("PROVIDERS_DISABLED", "tier 1 requires TIER1_LOCAL mode")
        endpoint = self.config.tier1_endpoint
        if not endpoint or not is_loopback_endpoint(endpoint):
            raise ProviderError("NON_LOOPBACK_ENDPOINT", f"rejected non-loopback endpoint {endpoint!r}")
        params = self.config.tier1_model_params_tenths
        if not _is_strict_int(params) or params < 1 or params > MAX_TIER1_PARAMS_TENTHS:
            raise ProviderError(
                "MODEL_SIZE_EXCEEDED",
                f"tier 1 model params {params!r}/10B exceeds max {MAX_TIER1_PARAMS_TENTHS}/10B",
            )
        mem = self.memory_probe()
        if not _is_strict_int(mem.dw_memory_load_pct) or mem.dw_memory_load_pct >= RAM_EVICTION_THRESHOLD_PCT:
            raise ProviderError(
                "MEMORY_PRESSURE_EVICTED",
                f"dwMemoryLoad {mem.dw_memory_load_pct}% >= {RAM_EVICTION_THRESHOLD_PCT}%",
            )
        clean = sanitize_context_for_external(context)
        payload = {
            "schema_version": clean.schema_version,
            "topic": clean.topic,
            "simulation_only": True,
            "snapshot_sha256": clean.snapshot_sha256,
            "facts": clean.facts,
        }
        raw = _invoke_with_timeout(self.transport, payload, float(self.config.timeout_seconds))
        return _parse_external_explanation(
            raw,
            expected_tier=self.tier,
            context=clean,
            max_bytes=self.config.max_output_bytes,
        )


class Tier2ByoCloudProvider:
    def __init__(
        self,
        config: ProviderConfig,
        transport: Callable[[dict[str, Any], float], str | dict[str, Any]],
        *,
        spend_used_paise: int = 0,
        provider_id: str = "tier2-byo-cloud",
    ) -> None:
        self.config = config
        self.transport = transport
        self.spend_used_paise = spend_used_paise
        self.provider_id = provider_id
        self.tier = PROVIDER_TIER_2

    def explain(self, context: GroundedContext) -> Explanation:
        validate_config(self.config)
        if (
            self.config.mode != PROVIDER_MODE_TIER2
            or not self.config.allow_cloud_byo
            or self.config.monthly_spend_cap_paise == 0
        ):
            raise ProviderError(
                "CLOUD_NOT_AUTHORIZED",
                "requires TIER2_BYO_CLOUD, allow_cloud_byo=True, and spend cap > 0",
            )
        if self.spend_used_paise >= self.config.monthly_spend_cap_paise:
            raise ProviderError("SPEND_CAP_REACHED", "monthly cloud spend cap reached")
        clean = sanitize_context_for_external(context)
        payload = {
            "schema_version": clean.schema_version,
            "topic": clean.topic,
            "simulation_only": True,
            "snapshot_sha256": clean.snapshot_sha256,
            "facts": clean.facts,
        }
        raw = _invoke_with_timeout(self.transport, payload, float(self.config.timeout_seconds))
        return _parse_external_explanation(
            raw,
            expected_tier=self.tier,
            context=clean,
            max_bytes=self.config.max_output_bytes,
        )


class ProviderRouter:
    def __init__(
        self,
        config: ProviderConfig,
        *,
        external_provider: Tier1LocalSidecarProvider | Tier2ByoCloudProvider | None = None,
    ) -> None:
        self.config = config
        self.tier0 = Tier0TemplateProvider()
        self.external_provider = external_provider

    def explain(self, context: GroundedContext) -> Explanation:
        validate_config(self.config)
        if self.config.mode == PROVIDER_MODE_OFF:
            return self.tier0.explain_with_fallback(context, fallback_reason=PROVIDER_MODE_OFF)
        if self.config.mode == PROVIDER_MODE_TIER0:
            return self.tier0.explain(context)
        if self.external_provider is None:
            return self.tier0.explain_with_fallback(
                context, fallback_reason="external provider unavailable"
            )
        try:
            return self.external_provider.explain(context)
        except ProviderError as error:
            if error.reason_code == "NON_SIMULATION_REJECTED":
                raise
            return self.tier0.explain_with_fallback(context, fallback_reason=str(error))
