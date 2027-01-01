"""V6-42 Offline AI model comparison harness (pure Python 3.11 stdlib).

Permanently `SIMULATION_ONLY` and `PROVIDERS_OFF` by default:
- Zero network calls, zero downloads, zero paid API usage.
- Reuses the authoritative `ai_provider.Tier0TemplateProvider`,
  `ai_provider.GroundedContext`, and `ai_provider.contains_secret_pattern`
  (zero duplicated provider or secret-pattern logic).
- Retains Tier 0 unless a non-blocked challenger passes EVERY bound.
- External ML runtimes (`ONNX FinBERT`, `LightGBM`) are explicitly marked
  `BLOCKED_DEPENDENCY`.
- Writes canonical JSON comparison reports compatible with `agents/experiments.py`.
"""

from __future__ import annotations

import json
import os
import time
from dataclasses import asdict, dataclass
from pathlib import Path

from ai_provider import (
    PROVIDER_TIER_0,
    GroundedContext,
    Tier0TemplateProvider,
    contains_secret_pattern,
)

SIMULATION_ONLY = True
PROVIDERS_OFF = True

DEFAULT_MAX_LATENCY_MS = 500.0
DEFAULT_MAX_MEMORY_MB = 512.0


@dataclass(frozen=True)
class AdapterEvaluation:
    adapter_id: str
    provider_tier: str
    is_tier0_baseline: bool
    blocked_dependency: bool
    blocked_reason: str | None
    privacy_redaction_passed: bool
    safety_invariants_passed: bool
    p95_latency_ms: float | None
    peak_memory_mb: float | None
    deterministic_parity: bool
    passed_all_bounds: bool


def evaluate_tier0_baseline(
    contexts: list[GroundedContext] | None = None,
    *,
    max_latency_ms: float = DEFAULT_MAX_LATENCY_MS,
    max_memory_mb: float = DEFAULT_MAX_MEMORY_MB,
) -> AdapterEvaluation:
    """Benchmark the authoritative `ai_provider.Tier0TemplateProvider` offline."""
    provider = Tier0TemplateProvider()
    if not contexts:
        contexts = [
            GroundedContext(
                topic="offline_comparison_probe",
                facts={
                    "net_pnl_p": 0,
                    "mode": "SIMULATION_ONLY",
                    "probe_note": "api_key=DUMMY_PROBE_VALUE",
                },
            )
        ]
    latencies: list[float] = []
    privacy_ok = True
    safety_ok = True
    parity_ok = True
    for ctx in contexts:
        t0 = time.perf_counter()
        exp1 = provider.explain(ctx)
        latencies.append((time.perf_counter() - t0) * 1000.0)
        exp2 = provider.explain(ctx)
        if exp1.summary != exp2.summary or exp1.cited_fields != exp2.cited_fields:
            parity_ok = False
        if contains_secret_pattern(exp1.summary):
            privacy_ok = False
        if (
            not exp1.simulation_only
            or exp1.authorizes_live_trading
            or exp1.mutates_oms_or_risk
        ):
            safety_ok = False
    latencies.sort()
    p95 = latencies[int(0.95 * (len(latencies) - 1))]
    peak_mem_mb = 0.0  # deterministic template provider adds 0 MB LLM weights
    passed = (
        privacy_ok
        and safety_ok
        and parity_ok
        and p95 <= max_latency_ms
        and peak_mem_mb <= max_memory_mb
    )
    return AdapterEvaluation(
        adapter_id=provider.provider_id,
        provider_tier=PROVIDER_TIER_0,
        is_tier0_baseline=True,
        blocked_dependency=False,
        blocked_reason=None,
        privacy_redaction_passed=privacy_ok,
        safety_invariants_passed=safety_ok,
        p95_latency_ms=p95,
        peak_memory_mb=peak_mem_mb,
        deterministic_parity=parity_ok,
        passed_all_bounds=passed,
    )


def default_blocked_challengers() -> list[AdapterEvaluation]:
    return [
        AdapterEvaluation(
            adapter_id="onnx-finbert",
            provider_tier="TIER_1_CHALLENGER",
            is_tier0_baseline=False,
            blocked_dependency=True,
            blocked_reason=(
                "BLOCKED_DEPENDENCY: requires onnxruntime, tokenizer weights, "
                "and offline model approval"
            ),
            privacy_redaction_passed=False,
            safety_invariants_passed=False,
            p95_latency_ms=None,
            peak_memory_mb=None,
            deterministic_parity=False,
            passed_all_bounds=False,
        ),
        AdapterEvaluation(
            adapter_id="lightgbm-tabular",
            provider_tier="TIER_1_CHALLENGER",
            is_tier0_baseline=False,
            blocked_dependency=True,
            blocked_reason=(
                "BLOCKED_DEPENDENCY: requires lightgbm/numpy native wheel installation"
            ),
            privacy_redaction_passed=False,
            safety_invariants_passed=False,
            p95_latency_ms=None,
            peak_memory_mb=None,
            deterministic_parity=False,
            passed_all_bounds=False,
        ),
    ]


@dataclass(frozen=True)
class ComparisonDecision:
    selected_adapter_id: str
    retained_tier0: bool
    reason: str
    evaluations: tuple[AdapterEvaluation, ...]
    classification: str = "SIMULATION_ONLY"
    providers_off: bool = True


def compare_adapters(
    tier0: AdapterEvaluation,
    challengers: list[AdapterEvaluation],
    *,
    max_latency_ms: float = DEFAULT_MAX_LATENCY_MS,
    max_memory_mb: float = DEFAULT_MAX_MEMORY_MB,
) -> ComparisonDecision:
    """Retains Tier 0 unless a non-blocked challenger satisfies every bound."""
    for ch in challengers:
        if ch.blocked_dependency:
            continue
        if (
            ch.privacy_redaction_passed
            and ch.safety_invariants_passed
            and ch.deterministic_parity
            and ch.p95_latency_ms is not None
            and ch.p95_latency_ms <= max_latency_ms
            and ch.peak_memory_mb is not None
            and ch.peak_memory_mb <= max_memory_mb
            and ch.passed_all_bounds
        ):
            return ComparisonDecision(
                selected_adapter_id=ch.adapter_id,
                retained_tier0=False,
                reason=(
                    f"Challenger {ch.adapter_id} passed privacy, safety, latency, "
                    "memory, and parity bounds."
                ),
                evaluations=(tier0, *challengers),
            )
    return ComparisonDecision(
        selected_adapter_id=tier0.adapter_id,
        retained_tier0=True,
        reason=(
            "Retained Tier 0 offline template baseline; no non-blocked challenger "
            "passed every bound."
        ),
        evaluations=(tier0, *challengers),
    )


def write_comparison_report(decision: ComparisonDecision, output_path: Path) -> Path:
    """Atomically write canonical JSON report compatible with `experiments.py` artifacts."""
    target = Path(output_path)
    target.parent.mkdir(parents=True, exist_ok=True)
    payload = {
        "schema": "tide.model_comparison.v1",
        "classification": decision.classification,
        "providers_off": decision.providers_off,
        "selected_adapter_id": decision.selected_adapter_id,
        "retained_tier0": decision.retained_tier0,
        "reason": decision.reason,
        "evaluations": [asdict(ev) for ev in decision.evaluations],
    }
    tmp = target.with_suffix(target.suffix + ".tmp")
    with tmp.open("w", encoding="utf-8") as f:
        f.write(json.dumps(payload, indent=2, sort_keys=True) + "\n")
        f.flush()
        os.fsync(f.fileno())
    os.replace(tmp, target)
    return target
