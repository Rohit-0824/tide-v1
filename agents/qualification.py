"""V6-18 Statistical Qualification orchestration (pure Python stdlib).

Reuses:
- `experiments.py` (V6-17): schema v2 preregistration, `verify_manifest_integrity`,
  `summarize_registry`, logical trial vs execution attempt separation.
- `evaluate.py`: `aggregate` (integer-paise), `whole_session_bootstrap`
  (`BOOTSTRAP_SEED = 20261219`, `10,000` resamples), `prebuilt_agent`.
- `lab/src/math/` (V6-16 Slices 1 & 2): invoked in batched read-only subprocesses
  via `agents.exe --math-eval` (zero duplicated numerical math algorithms).
- V6-14 `calibration.rs` profile parameters (explicitly `UNCALIBRATED` / `ESTIMATED`).

Permanently `SIMULATION_ONLY`: `QUALIFIED` means preregistered research criteria
were met; it never authorizes live trading, guarantees profitability, or modifies
OMS/ledger/risk state.
"""

from __future__ import annotations

import itertools
import json
import math
import subprocess
from collections.abc import Callable, Iterator, Sequence
from dataclasses import dataclass
from pathlib import Path

import experiments
from evaluate import (
    BOOTSTRAP_RESAMPLES,
    BOOTSTRAP_SEED,
    CAPITAL,
    aggregate,
    prebuilt_agent,
    require,
    whole_session_bootstrap,
)

OUTCOME_QUALIFIED = "QUALIFIED"
OUTCOME_REJECTED = "REJECTED"
OUTCOME_INSUFFICIENT_EVIDENCE = "INSUFFICIENT_EVIDENCE"
OUTCOME_INVALID_EXPERIMENT = "INVALID_EXPERIMENT"
OUTCOME_PRECEDENCE = (
    OUTCOME_INVALID_EXPERIMENT,
    OUTCOME_INSUFFICIENT_EVIDENCE,
    OUTCOME_REJECTED,
    OUTCOME_QUALIFIED,
)

MAX_CPCV_COMBINATIONS = 12_870
MATH_EVAL_TIMEOUT_SECONDS = 60

# Exact integer-parameter mirror of desktop/src/simulator/src/calibration.rs.
CALIBRATION_PROFILES: dict[str, dict[str, object]] = {
    "BASELINE": {
        "id": "BASELINE",
        "impact_y_tenths": 5,
        "queue_model": "PROB_QUEUE_LINEAR",
        "latency_ns": 50_000_000,
        "gap_slippage_extra_bps": 0,
        "half_spread_fallback_bps": 5,
        "status": "UNCALIBRATED",
        "observation_kind": "ESTIMATED",
    },
    "CONSERVATIVE": {
        "id": "CONSERVATIVE",
        "impact_y_tenths": 8,
        "queue_model": "RISK_ADVERSE",
        "latency_ns": 150_000_000,
        "gap_slippage_extra_bps": 10,
        "half_spread_fallback_bps": 10,
        "status": "UNCALIBRATED",
        "observation_kind": "ESTIMATED",
    },
    "STRESSED": {
        "id": "STRESSED",
        "impact_y_tenths": 15,
        "queue_model": "RISK_ADVERSE",
        "latency_ns": 500_000_000,
        "gap_slippage_extra_bps": 50,
        "half_spread_fallback_bps": 25,
        "status": "UNCALIBRATED",
        "observation_kind": "ESTIMATED",
    },
}


@dataclass(frozen=True)
class ObservationInterval:
    """Inclusive observation span `[start_ms, end_ms]` with explicit availability timestamps."""

    index: int
    start_ms: int
    end_ms: int
    label_available_ms: int
    feature_available_ms: int | None = None


@dataclass(frozen=True)
class PartitionFold:
    """Chronological or purged/embargoed train/test index split."""

    fold_index: int
    train_indices: tuple[int, ...]
    test_indices: tuple[int, ...]
    purged_indices: tuple[int, ...] = ()
    embargoed_indices: tuple[int, ...] = ()


def _is_strict_int(value: object) -> bool:
    return type(value) is int


def _is_finite_number(value: object) -> bool:
    return type(value) in (int, float) and math.isfinite(float(value))


def validate_chronological_intervals(intervals: Sequence[ObservationInterval]) -> None:
    """Ensure non-empty strictly chronological intervals with valid bounds."""
    require(bool(intervals), "empty intervals")
    prev_start: int | None = None
    for iv in intervals:
        require(_is_strict_int(iv.index) and iv.index >= 0, "invalid interval index")
        require(_is_strict_int(iv.start_ms) and _is_strict_int(iv.end_ms), "invalid interval timestamps")
        require(_is_strict_int(iv.label_available_ms), "invalid label_available_ms")
        require(iv.start_ms <= iv.end_ms, f"interval {iv.index} has start_ms > end_ms")
        require(
            iv.label_available_ms >= iv.start_ms,
            f"interval {iv.index} label_available_ms precedes start_ms",
        )
        if iv.feature_available_ms is not None:
            require(_is_strict_int(iv.feature_available_ms), "invalid feature_available_ms")
        if prev_start is not None:
            require(
                iv.start_ms > prev_start,
                f"intervals must be in strict chronological order at index {iv.index}",
            )
        prev_start = iv.start_ms


def rolling_walk_forward(
    intervals: Sequence[ObservationInterval],
    *,
    train_size: int,
    test_size: int,
    step: int | None = None,
) -> list[PartitionFold]:
    """Chronological rolling walk-forward folds with fixed training window."""
    validate_chronological_intervals(intervals)
    stride = test_size if step is None else step
    require(_is_strict_int(train_size) and train_size >= 1, "invalid train_size")
    require(_is_strict_int(test_size) and test_size >= 1, "invalid test_size")
    require(_is_strict_int(stride) and stride >= 1, "invalid step")
    n = len(intervals)
    require(train_size + test_size <= n, "insufficient intervals for rolling walk-forward")
    folds: list[PartitionFold] = []
    train_end = train_size
    fold_idx = 0
    while train_end + test_size <= n:
        train_start = train_end - train_size
        folds.append(
            PartitionFold(
                fold_index=fold_idx,
                train_indices=tuple(iv.index for iv in intervals[train_start:train_end]),
                test_indices=tuple(iv.index for iv in intervals[train_end : train_end + test_size]),
            )
        )
        fold_idx += 1
        train_end += stride
    require(bool(folds), "rolling walk-forward produced no folds")
    return folds


def expanding_walk_forward(
    intervals: Sequence[ObservationInterval],
    *,
    min_train_size: int,
    test_size: int,
    step: int | None = None,
) -> list[PartitionFold]:
    """Chronological expanding walk-forward folds anchored at the first observation."""
    validate_chronological_intervals(intervals)
    stride = test_size if step is None else step
    require(_is_strict_int(min_train_size) and min_train_size >= 1, "invalid min_train_size")
    require(_is_strict_int(test_size) and test_size >= 1, "invalid test_size")
    require(_is_strict_int(stride) and stride >= 1, "invalid step")
    n = len(intervals)
    require(min_train_size + test_size <= n, "insufficient intervals for expanding walk-forward")
    folds: list[PartitionFold] = []
    train_end = min_train_size
    fold_idx = 0
    while train_end + test_size <= n:
        folds.append(
            PartitionFold(
                fold_index=fold_idx,
                train_indices=tuple(iv.index for iv in intervals[:train_end]),
                test_indices=tuple(iv.index for iv in intervals[train_end : train_end + test_size]),
            )
        )
        fold_idx += 1
        train_end += stride
    require(bool(folds), "expanding walk-forward produced no folds")
    return folds


def _partition_groups(n: int, n_groups: int) -> list[tuple[int, int]]:
    base, rem = divmod(n, n_groups)
    bounds: list[tuple[int, int]] = []
    start = 0
    for g in range(n_groups):
        size = base + (1 if g < rem else 0)
        bounds.append((start, start + size))
        start += size
    return bounds


def _build_purged_fold(
    intervals: Sequence[ObservationInterval],
    fold_index: int,
    test_spans: Sequence[tuple[int, int]],
    purge_ms: int,
    embargo_ms: int,
) -> PartitionFold:
    test_positions = {pos for s, e in test_spans for pos in range(s, e)}
    require(bool(test_positions), f"empty test fold at index {fold_index}")
    train_idx: list[int] = []
    purged_idx: list[int] = []
    embargoed_idx: list[int] = []

    for pos, iv in enumerate(intervals):
        if pos in test_positions:
            continue
        iv_start = iv.start_ms
        iv_label_end = iv.label_available_ms
        purged = False
        embargoed = False
        for s, e in test_spans:
            t_start = intervals[s].start_ms
            t_end = intervals[e - 1].end_ms
            # Purge any training observation whose [start_ms, label_available_ms] overlaps
            # [t_start - purge_ms, t_end].
            if iv_start <= t_end and iv_label_end >= t_start - purge_ms:
                purged = True
                break
            # Embargo observations immediately following a test block inside (t_end, t_end + embargo_ms].
            if embargo_ms > 0 and t_end < iv_start <= t_end + embargo_ms:
                embargoed = True
        if purged:
            purged_idx.append(iv.index)
        elif embargoed:
            embargoed_idx.append(iv.index)
        else:
            train_idx.append(iv.index)

    require(bool(train_idx), f"empty train fold after purge/embargo at index {fold_index}")
    test_idx = tuple(intervals[pos].index for pos in sorted(test_positions))
    return PartitionFold(
        fold_index=fold_index,
        train_indices=tuple(train_idx),
        test_indices=test_idx,
        purged_indices=tuple(purged_idx),
        embargoed_indices=tuple(embargoed_idx),
    )


def purged_k_fold(
    intervals: Sequence[ObservationInterval],
    *,
    n_splits: int,
    purge_ms: int = 0,
    embargo_ms: int = 0,
) -> list[PartitionFold]:
    """Purged K-Fold cross-validation using exact temporal overlap purging and embargo."""
    validate_chronological_intervals(intervals)
    require(_is_strict_int(n_splits) and 2 <= n_splits <= len(intervals), "invalid n_splits")
    require(_is_strict_int(purge_ms) and purge_ms >= 0, "invalid purge_ms")
    require(_is_strict_int(embargo_ms) and embargo_ms >= 0, "invalid embargo_ms")
    groups = _partition_groups(len(intervals), n_splits)
    return [
        _build_purged_fold(intervals, idx, [span], purge_ms, embargo_ms)
        for idx, span in enumerate(groups)
    ]


def cpcv_combination_count(n_groups: int, k_test_groups: int) -> int:
    """Return total CPCV splits `C(n_groups, k_test_groups)`."""
    require(_is_strict_int(n_groups) and n_groups >= 2, "invalid n_groups")
    require(
        _is_strict_int(k_test_groups) and 1 <= k_test_groups < n_groups,
        "invalid k_test_groups",
    )
    return math.comb(n_groups, k_test_groups)


def cpcv_path_count(n_groups: int, k_test_groups: int) -> int:
    """Return number of distinct CPCV backtest paths `k * C(N, k) / N`."""
    total = cpcv_combination_count(n_groups, k_test_groups)
    return (k_test_groups * total) // n_groups


def iter_cpcv(
    intervals: Sequence[ObservationInterval],
    *,
    n_groups: int,
    k_test_groups: int,
    purge_ms: int = 0,
    embargo_ms: int = 0,
    max_combinations: int = MAX_CPCV_COMBINATIONS,
) -> Iterator[PartitionFold]:
    """Lazily yield Combinatorial Purged Cross-Validation folds (distinct from CSCV PBO)."""
    validate_chronological_intervals(intervals)
    require(_is_strict_int(purge_ms) and purge_ms >= 0, "invalid purge_ms")
    require(_is_strict_int(embargo_ms) and embargo_ms >= 0, "invalid embargo_ms")
    require(_is_strict_int(max_combinations) and max_combinations >= 1, "invalid max_combinations")
    require(n_groups <= len(intervals), "n_groups exceeds interval count")
    total = cpcv_combination_count(n_groups, k_test_groups)
    require(total <= max_combinations, f"CPCV combination bound exceeded: {total} > {max_combinations}")
    groups = _partition_groups(len(intervals), n_groups)
    for fold_idx, combo in enumerate(itertools.combinations(range(n_groups), k_test_groups)):
        spans = [groups[g] for g in combo]
        yield _build_purged_fold(intervals, fold_idx, spans, purge_ms, embargo_ms)


def validate_feature_availability(
    feature_available_ms: Sequence[int],
    decision_ms: Sequence[int],
) -> None:
    """Reject any feature whose availability timestamp exceeds its decision timestamp."""
    require(len(feature_available_ms) == len(decision_ms), "feature/decision length mismatch")
    for idx, (avail, dec) in enumerate(zip(feature_available_ms, decision_ms)):
        require(_is_strict_int(avail) and _is_strict_int(dec), "timestamps must be integers")
        require(avail <= dec, f"feature leakage at index {idx}: available {avail} > decision {dec}")


def validate_label_availability(label_available_ms: Sequence[int], *, cutoff_ms: int) -> None:
    """Reject any training label unavailable at or before the training cutoff."""
    require(_is_strict_int(cutoff_ms), "cutoff_ms must be integer")
    for idx, avail in enumerate(label_available_ms):
        require(_is_strict_int(avail), "label timestamp must be integer")
        require(avail <= cutoff_ms, f"label leakage at index {idx}: available {avail} > cutoff {cutoff_ms}")


def validate_warmup_boundary(
    *,
    warmup_count: int,
    available_history_count: int,
    future_rows_used: int = 0,
) -> None:
    """Permit historical warmup observations while forbidding insufficient history or future rows."""
    require(_is_strict_int(warmup_count) and warmup_count >= 0, "invalid warmup_count")
    require(
        _is_strict_int(available_history_count) and available_history_count >= 0,
        "invalid available_history_count",
    )
    require(_is_strict_int(future_rows_used) and future_rows_used >= 0, "invalid future_rows_used")
    require(future_rows_used == 0, f"future warmup rows used: {future_rows_used}")
    require(
        available_history_count >= warmup_count,
        f"insufficient warmup history: need {warmup_count}, have {available_history_count}",
    )


def validate_preprocessing_fit(fit_timestamps_ms: Sequence[int], *, train_end_ms: int) -> None:
    """Reject any preprocessing fit using observations beyond the training cutoff."""
    require(_is_strict_int(train_end_ms), "train_end_ms must be integer")
    for idx, ts in enumerate(fit_timestamps_ms):
        require(_is_strict_int(ts), "fit timestamp must be integer")
        require(ts <= train_end_ms, f"preprocessing leakage at index {idx}: {ts} > {train_end_ms}")


def validate_parameter_selection(splits_used: Sequence[str]) -> None:
    """Forbid parameter selection on test or holdout splits."""
    allowed = {"development", "train", "validation"}
    for split in splits_used:
        norm = str(split).strip().lower()
        require(
            norm in allowed,
            f"unauthorized parameter selection on split {split!r}",
        )


def check_single_touch_holdout_registry(registry: Path) -> None:
    """Verify no holdout session SHA-256 appears in more than one registered attempt."""
    seen: dict[str, str] = {}
    for attempt_path, receipt in experiments.registered_attempts(Path(registry).resolve()):
        if receipt.get("stage") != "holdout":
            continue
        identity = receipt.get("identity") or {}
        holdout_rows = (identity.get("splits") or {}).get("holdout") or []
        for row in holdout_rows:
            sha = row.get("sha256")
            if not sha:
                continue
            require(
                sha not in seen,
                f"holdout session {sha[:12]} accessed multiple times ({seen.get(sha)} and {attempt_path.name})",
            )
            seen[sha] = attempt_path.name


def _parse_math_eval_line(line: str) -> dict[str, object]:
    if line.startswith("OK_PBO "):
        parts = line.split()
        require(len(parts) == 5, f"malformed OK_PBO response: {line!r}")
        return {
            "status": "OK_PBO",
            "pbo": float(parts[1].split(":", 1)[0]),
            "prob_oos_loss": float(parts[2].split(":", 1)[0]),
            "logit_mean": float(parts[3].split(":", 1)[0]),
            "num_splits": int(parts[4]),
        }
    if line.startswith("OK "):
        tok = line[3:].strip().split(":", 1)[0]
        return {"status": "OK", "value": float(tok)}
    if line.startswith("UNAVAIL "):
        return {"status": "UNAVAIL", "reason": line[8:].strip()}
    if line.startswith("ERR "):
        return {"status": "ERR", "error": line[4:].strip()}
    raise ValueError(f"unexpected math-eval output: {line!r}")


def run_math_eval_batch(
    commands: Sequence[str],
    *,
    executable: Path | None = None,
) -> list[dict[str, object]]:
    """Invoke compiled Rust `agents.exe --math-eval` once for a batch of commands."""
    if not commands:
        return []
    binary = Path(executable) if executable is not None else prebuilt_agent()
    proc = subprocess.run(
        [str(binary), "--math-eval"],
        input="\n".join(commands) + "\n",
        text=True,
        capture_output=True,
        timeout=MATH_EVAL_TIMEOUT_SECONDS,
        check=True,
    )
    lines = [ln.strip() for ln in proc.stdout.splitlines() if ln.strip()]
    require(len(lines) == len(commands), f"math-eval count mismatch: {len(lines)} != {len(commands)}")
    return [_parse_math_eval_line(ln) for ln in lines]


def _bps_paise_half_up(turnover_p: int, bps: int) -> int:
    return (turnover_p * bps + 5_000) // 10_000


def evaluate_cost_sensitivity(
    sessions: Sequence[dict[str, object]],
    calibration_profile: str,
    *,
    fidelity: str = "TOP_OF_BOOK",
    cost_basis: str = "NET",
) -> dict[str, object]:
    """Compute integer-paise calibration stress and 2x cost shock without double-counting."""
    require(calibration_profile in CALIBRATION_PROFILES, f"unknown calibration profile {calibration_profile!r}")
    require(cost_basis in ("NET", "GROSS"), f"unsupported cost_basis {cost_basis!r}")
    profile = CALIBRATION_PROFILES[calibration_profile]
    total_reported_p = 0
    total_fees_p = 0
    total_turnover_p = 0
    gap_cost_p = 0
    spread_fallback_p = 0
    impact_drag_p = 0
    use_spread_fallback = fidelity.upper() == "OHLCV"
    gap_bps = int(profile["gap_slippage_extra_bps"])
    fallback_bps = int(profile["half_spread_fallback_bps"])
    impact_tenths = int(profile["impact_y_tenths"])

    for row in sessions:
        net_val = row["net_p"]
        fees_val = row.get("fees_p", 0)
        turn_val = row.get("turnover_p", 0)
        require(_is_strict_int(net_val), "session net_p must be integer paise")
        require(_is_strict_int(fees_val) and fees_val >= 0, "session fees_p must be non-negative integer paise")
        require(_is_strict_int(turn_val) and turn_val >= 0, "session turnover_p must be non-negative integer paise")
        total_reported_p += net_val
        total_fees_p += fees_val
        total_turnover_p += turn_val
        if row.get("is_gap"):
            gap_cost_p += _bps_paise_half_up(turn_val, gap_bps)
        if use_spread_fallback:
            spread_fallback_p += _bps_paise_half_up(turn_val, fallback_bps)
        # Integer impact proxy proportional to Y (tenths) scaled over turnover.
        impact_drag_p += (turn_val * impact_tenths + 50_000) // 100_000

    # Prevent double-counting: NET already includes 1x fees_p; GROSS has 0x deducted.
    if cost_basis == "NET":
        baseline_net_p = total_reported_p
        double_cost_shock_net_p = total_reported_p - total_fees_p
        extra_shock_deducted_p = total_fees_p
    else:
        baseline_net_p = total_reported_p - total_fees_p
        double_cost_shock_net_p = total_reported_p - 2 * total_fees_p
        extra_shock_deducted_p = 2 * total_fees_p

    stressed_profile_net_p = baseline_net_p - gap_cost_p - spread_fallback_p - impact_drag_p
    return {
        "calibration_profile": calibration_profile,
        "calibration_status": profile["status"],
        "observation_kind": profile["observation_kind"],
        "fidelity": fidelity,
        "cost_basis": cost_basis,
        "reported_total_p": total_reported_p,
        "modeled_fees_p": total_fees_p,
        "total_turnover_p": total_turnover_p,
        "extra_shock_deducted_p": extra_shock_deducted_p,
        "modeled_gap_cost_p": gap_cost_p,
        "modeled_spread_fallback_p": spread_fallback_p,
        "modeled_impact_drag_p": impact_drag_p,
        "baseline_net_p": baseline_net_p,
        "stressed_profile_net_p": stressed_profile_net_p,
        "double_cost_shock_net_p": double_cost_shock_net_p,
        "costs_doubled": ["modeled_fees_p"],
    }


def _fmt_f64_csv(values: Sequence[float]) -> str:
    return ",".join(f"{v:.17e}" for v in values)


def _sample_variance(values: Sequence[float]) -> float | None:
    if len(values) < 2:
        return None
    mu = sum(values) / len(values)
    return sum((v - mu) ** 2 for v in values) / (len(values) - 1)


def _base_result(
    outcome: str,
    *,
    receipt: dict[str, object] | None,
    summary: dict[str, object] | None,
    failed_checks: list[str],
    rationale: str,
    validation_methodology: str,
    effective_trials_assumption: str | None,
    sample_counts: dict[str, object] | None = None,
    metrics: dict[str, object] | None = None,
    cost_sensitivity: dict[str, object] | None = None,
    bootstrap: dict[str, object] | None = None,
    limitations: list[str] | None = None,
) -> dict[str, object]:
    identity = (receipt or {}).get("identity") or {}
    spec = identity.get("spec") or {}
    return {
        "outcome": outcome,
        "execution_mode": "SIMULATION_ONLY",
        "authorizes_live_trading": False,
        "guarantees_profitability": False,
        "experiment_id": (receipt or {}).get("experiment_id"),
        "candidate_sha256": (receipt or {}).get("candidate_sha256"),
        "strategy_version": spec.get("strategy_version"),
        "validated_params": spec.get("validated_params"),
        "dataset_hashes": identity.get("splits"),
        "evaluation_criteria": spec.get("evaluation_criteria"),
        "sample_counts": sample_counts or {},
        "logical_trial_evidence": {
            "logical_trial_count": (summary or {}).get("logical_trial_count"),
            "execution_attempt_count": (summary or {}).get("execution_attempt_count"),
            "retry_count": (summary or {}).get("retry_count"),
            "failed_count": (summary or {}).get("failed_count"),
            "rejected_count": (summary or {}).get("rejected_count"),
            "legacy_count": (summary or {}).get("legacy_count"),
        },
        "effective_trials_assumption": effective_trials_assumption or "UNSPECIFIED",
        "metrics": metrics or {},
        "cost_sensitivity": cost_sensitivity or {},
        "calibration_profile": spec.get("calibration_profile"),
        "bootstrap": bootstrap or {},
        "validation_methodology": validation_methodology,
        "failed_checks": failed_checks,
        "rationale": rationale,
        "known_limitations": limitations
        or [
            "SIMULATION_ONLY research outcome; does not authorize live trading or guarantee profitability",
            "V6-14 calibration parameters are UNCALIBRATED / ESTIMATED without empirical L2 market data",
            "NIST StRD NumAcc2-4 remain REQUIRES_PRIMARY_SOURCE_VERIFICATION",
        ],
    }


def qualify_experiment(
    attempt_path: Path,
    registry: Path,
    *,
    sessions: Sequence[dict[str, object]],
    performance_matrix: Sequence[Sequence[float]] | None = None,
    num_pbo_partitions: int = 4,
    trial_sharpes: Sequence[float] | None = None,
    effective_independent_trials: int | None = None,
    effective_trials_assumption: str | None = None,
    expected_candidate_sha256: str | None = None,
    annualization_factor: float | None = None,
    risk_free_rate: float = 0.0,
    benchmark_sr: float = 0.0,
    leakage_checks: dict[str, bool] | None = None,
    validation_methodology: str = "chronological-purged-cpcv-with-v6-17-registry",
    cost_basis: str = "NET",
    development: Path | None = None,
    validation: Path | None = None,
    holdout: Path | None = None,
    engine_path: Path | None = None,
    code_files: dict[str, Path] | None = None,
    math_runner: Callable[[list[str]], list[dict[str, object]]] | None = None,
) -> dict[str, object]:
    """Evaluate a V6-17 schema v2 experiment against preregistered criteria (fail-closed)."""
    attempt_path = Path(attempt_path)
    registry = Path(registry).resolve()
    runner = math_runner if math_runner is not None else (
        lambda cmds: run_math_eval_batch(cmds, executable=engine_path)
    )

    invalid_checks: list[str] = []
    insufficient_checks: list[str] = []
    rejected_checks: list[str] = []

    receipt: dict[str, object] | None = None
    summary: dict[str, object] | None = None

    manifest_file = attempt_path / "manifest.json"
    if manifest_file.is_file():
        try:
            receipt = experiments.read_json(manifest_file, 2 * 1024 * 1024)
        except (ValueError, OSError, json.JSONDecodeError) as error:
            invalid_checks.append(f"MANIFEST_READ_ERROR:{error}")

    if receipt is not None:
        schema = receipt.get("schema")
        if type(schema) is not int or schema != 2:
            invalid_checks.append("LEGACY_OR_UNSUPPORTED_SCHEMA")
        if receipt.get("execution_mode") != "SIMULATION_ONLY":
            invalid_checks.append("NON_SIMULATION_MODE")
        if (
            expected_candidate_sha256 is not None
            and receipt.get("candidate_sha256") != expected_candidate_sha256
        ):
            invalid_checks.append("CANDIDATE_IDENTITY_CONFLICT")

    integrity = experiments.verify_manifest_integrity(
        attempt_path,
        development=development,
        validation=validation,
        holdout=holdout,
        engine_path=engine_path,
        code_files=code_files,
    )
    if not integrity["ok"] or integrity["status"] != "VALID":
        invalid_checks.append(f"INTEGRITY_{integrity['status']}:{','.join(integrity['issues'])}")

    try:
        check_single_touch_holdout_registry(registry)
    except (ValueError, OSError) as error:
        invalid_checks.append(f"HOLDOUT_VIOLATION:{error}")

    try:
        summary = experiments.summarize_registry(registry)
    except (ValueError, OSError, json.JSONDecodeError) as error:
        invalid_checks.append(f"REGISTRY_SUMMARY_ERROR:{error}")

    if leakage_checks:
        for check_name, passed in sorted(leakage_checks.items()):
            if not passed:
                invalid_checks.append(f"LEAKAGE_CHECK_FAILED:{check_name}")

    # Parameter / statistical assumption validation
    if not _is_finite_number(risk_free_rate):
        invalid_checks.append("INVALID_RISK_FREE_RATE")
    if not _is_finite_number(benchmark_sr):
        invalid_checks.append("INVALID_BENCHMARK_SR")
    if annualization_factor is not None and (
        not _is_finite_number(annualization_factor) or float(annualization_factor) <= 0.0
    ):
        invalid_checks.append("INVALID_ANNUALIZATION_FACTOR")

    logical_n = (summary or {}).get("logical_trial_count", 0)
    if summary is not None:
        if logical_n < 1:
            invalid_checks.append("MISSING_LOGICAL_TRIAL_HISTORY")
        if trial_sharpes is None or len(trial_sharpes) < logical_n:
            invalid_checks.append("INCOMPLETE_TRIAL_HISTORY_SHARPES")
        elif any(not _is_finite_number(v) for v in trial_sharpes):
            invalid_checks.append("NON_FINITE_TRIAL_SHARPE")

        if effective_independent_trials is None:
            insufficient_checks.append("MISSING_EFFECTIVE_INDEPENDENT_TRIALS")
        elif not _is_strict_int(effective_independent_trials) or effective_independent_trials < 1:
            invalid_checks.append("INVALID_EFFECTIVE_INDEPENDENT_TRIALS")
        elif effective_independent_trials > logical_n:
            invalid_checks.append("EFFECTIVE_TRIALS_EXCEED_LOGICAL_TRIALS")

    if invalid_checks:
        return _base_result(
            OUTCOME_INVALID_EXPERIMENT,
            receipt=receipt,
            summary=summary,
            failed_checks=invalid_checks,
            rationale="Experiment failed integrity, provenance, leakage, or assumption checks.",
            validation_methodology=validation_methodology,
            effective_trials_assumption=effective_trials_assumption,
        )

    assert receipt is not None and summary is not None
    spec = receipt["identity"]["spec"]
    criteria = spec["evaluation_criteria"]
    cal_profile = spec["calibration_profile"]
    fidelity = spec["data_fidelity"]

    # Aggregate integer-paise session accounting and deterministic bootstrap.
    agg = aggregate(list(sessions))
    daily_nets = [int(r["net_p"]) for r in sessions]
    bootstrap = whole_session_bootstrap(daily_nets, seed=BOOTSTRAP_SEED)
    cost_sens = evaluate_cost_sensitivity(
        sessions, cal_profile, fidelity=fidelity, cost_basis=cost_basis
    )
    sample_counts = {
        "days": agg["days"],
        "trades": agg["trades"],
        "bootstrap_seed": BOOTSTRAP_SEED,
        "bootstrap_resamples": BOOTSTRAP_RESAMPLES,
    }

    min_sessions = criteria.get("min_sessions", 2)
    min_trades = criteria.get("min_trades", 1)
    if agg["days"] < min_sessions:
        insufficient_checks.append(f"MIN_SESSIONS:{agg['days']}<{min_sessions}")
    if agg["trades"] < min_trades:
        insufficient_checks.append(f"MIN_TRADES:{agg['trades']}<{min_trades}")

    # Batch 1: primary sample moments + Sharpe via Rust agents.exe --math-eval.
    returns = [n / CAPITAL for n in daily_nets]
    ann_tok = "NONE" if annualization_factor is None else f"{float(annualization_factor):.17e}"
    batch1_cmds = [
        f"SHARPE S {float(risk_free_rate):.17e} {ann_tok} {_fmt_f64_csv(returns)}",
        f"SKEW {_fmt_f64_csv(returns)}",
        f"RAW_KURT {_fmt_f64_csv(returns)}",
    ]
    b1 = runner(batch1_cmds)
    metrics: dict[str, object] = {
        "sharpe": b1[0],
        "skewness": b1[1],
        "raw_kurtosis": b1[2],
    }

    for key, res in (("SHARPE", b1[0]), ("SKEW", b1[1]), ("RAW_KURT", b1[2])):
        if res["status"] == "ERR":
            invalid_checks.append(f"MATH_ERR_{key}:{res.get('error')}")
        elif res["status"] != "OK":
            insufficient_checks.append(f"UNAVAILABLE_{key}:{res.get('reason')}")

    # Batch 2: PSR, DSR, MinTRL, MinBTL, and optional CSCV PBO in one subprocess.
    if (
        b1[0]["status"] == "OK"
        and b1[1]["status"] == "OK"
        and b1[2]["status"] == "OK"
        and effective_independent_trials is not None
    ):
        sr_hat = float(b1[0]["value"])
        skew = float(b1[1]["value"])
        raw_kurt = float(b1[2]["value"])
        n_obs = len(returns)
        conf = float(criteria.get("confidence_level", 0.95))
        target_sr = float(criteria.get("target_annualized_sr", 1.0))
        trial_var = (
            _sample_variance([float(v) for v in trial_sharpes])
            if trial_sharpes is not None and len(trial_sharpes) >= 2
            else None
        )
        var_tok = "NONE" if trial_var is None else f"{trial_var:.17e}"

        batch2_cmds = [
            f"PSR {sr_hat:.17e} {float(benchmark_sr):.17e} {n_obs} {skew:.17e} {raw_kurt:.17e}",
            f"DSR {sr_hat:.17e} {var_tok} {effective_independent_trials} {n_obs} {skew:.17e} {raw_kurt:.17e}",
            f"MIN_TRL {sr_hat:.17e} {float(benchmark_sr):.17e} {skew:.17e} {raw_kurt:.17e} {conf:.17e}",
            f"MIN_BTL {effective_independent_trials} {target_sr:.17e}",
        ]
        if performance_matrix is not None:
            mat_str = "|".join(_fmt_f64_csv(row) for row in performance_matrix)
            batch2_cmds.append(f"PBO {num_pbo_partitions} {mat_str}")

        b2 = runner(batch2_cmds)
        metrics["psr"] = b2[0]
        metrics["dsr"] = b2[1]
        metrics["min_trl"] = b2[2]
        metrics["min_btl"] = b2[3]

        for key, res in (("PSR", b2[0]), ("DSR", b2[1])):
            if res["status"] == "ERR":
                invalid_checks.append(f"MATH_ERR_{key}:{res.get('error')}")
            elif res["status"] != "OK":
                insufficient_checks.append(f"UNAVAILABLE_{key}:{res.get('reason')}")
            elif key == "PSR" and "min_psr" in criteria and float(res["value"]) < float(criteria["min_psr"]):
                rejected_checks.append(f"PSR_BELOW_MIN:{res['value']:.4f}<{criteria['min_psr']}")
            elif key == "DSR" and "min_dsr" in criteria and float(res["value"]) < float(criteria["min_dsr"]):
                rejected_checks.append(f"DSR_BELOW_MIN:{res['value']:.4f}<{criteria['min_dsr']}")

        if b2[2]["status"] == "OK":
            req_obs = math.ceil(float(b2[2]["value"]))
            if n_obs < req_obs:
                insufficient_checks.append(f"BELOW_MIN_TRL:{n_obs}<{req_obs}")
        elif b2[2]["status"] == "ERR":
            invalid_checks.append(f"MATH_ERR_MIN_TRL:{b2[2].get('error')}")

        if performance_matrix is not None:
            pbo_res = b2[4]
            metrics["pbo"] = pbo_res
            if pbo_res["status"] == "ERR":
                invalid_checks.append(f"MATH_ERR_PBO:{pbo_res.get('error')}")
            elif pbo_res["status"] != "OK_PBO":
                insufficient_checks.append(f"UNAVAILABLE_PBO:{pbo_res.get('reason')}")
            elif "max_pbo" in criteria and float(pbo_res["pbo"]) > float(criteria["max_pbo"]):
                rejected_checks.append(f"PBO_ABOVE_MAX:{pbo_res['pbo']:.4f}>{criteria['max_pbo']}")
        elif "max_pbo" in criteria:
            insufficient_checks.append("MISSING_PBO_MATRIX")
    elif "max_pbo" in criteria and performance_matrix is None:
        insufficient_checks.append("MISSING_PBO_MATRIX")

    # Economic & 2x cost-shock gates (integer paise).
    if criteria.get("require_positive_net") and int(cost_sens["baseline_net_p"]) <= 0:
        rejected_checks.append(f"NON_POSITIVE_NET:{cost_sens['baseline_net_p']}")
    if criteria.get("require_positive_2x_cost_shock") and int(cost_sens["double_cost_shock_net_p"]) <= 0:
        rejected_checks.append(f"NON_POSITIVE_2X_COST_SHOCK:{cost_sens['double_cost_shock_net_p']}")

    # Strict deterministic precedence: INVALID > INSUFFICIENT_EVIDENCE > REJECTED > QUALIFIED.
    if invalid_checks:
        outcome = OUTCOME_INVALID_EXPERIMENT
        rationale = "Invalid statistical domain or estimator error."
        failed = invalid_checks + insufficient_checks + rejected_checks
    elif insufficient_checks:
        outcome = OUTCOME_INSUFFICIENT_EVIDENCE
        rationale = "Insufficient statistical or sample evidence for qualification."
        failed = insufficient_checks + rejected_checks
    elif rejected_checks:
        outcome = OUTCOME_REJECTED
        rationale = "Experiment satisfied integrity checks but failed preregistered criteria."
        failed = rejected_checks
    else:
        outcome = OUTCOME_QUALIFIED
        rationale = "Experiment satisfied all preregistered SIMULATION_ONLY research criteria."
        failed = []

    return _base_result(
        outcome,
        receipt=receipt,
        summary=summary,
        failed_checks=failed,
        rationale=rationale,
        validation_methodology=validation_methodology,
        effective_trials_assumption=effective_trials_assumption,
        sample_counts=sample_counts,
        metrics=metrics,
        cost_sensitivity=cost_sens,
        bootstrap=bootstrap,
    )
