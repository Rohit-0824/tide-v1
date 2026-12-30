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
    require(_is_strict_int(purge_ms) and purge_ms >= 0, "invalid purge_ms")
    require(_is_strict_int(embargo_ms) and embargo_ms >= 0, "invalid embargo_ms")
    test_positions = {pos for s, e in test_spans for pos in range(s, e)}
    require(bool(test_positions), f"empty test fold at index {fold_index}")
    test_bounds = []
    for pos in sorted(test_positions):
        test = intervals[pos]
        test_end = max(test.end_ms, test.label_available_ms)
        test_bounds.append((test.start_ms - purge_ms, test_end + purge_ms,
                            test_end, test_end + embargo_ms))

    train_idx: list[int] = []
    purged_idx: list[int] = []
    embargoed_idx: list[int] = []

    for pos, iv in enumerate(intervals):
        if pos in test_positions:
            continue
        iv_start = iv.start_ms
        iv_end = max(iv.end_ms, iv.label_available_ms)
        purged = False
        embargoed = False
        for purge_start, purge_end, test_end, embargo_end in test_bounds:
            # The effective observation and purge windows are both closed.
            if iv_start <= purge_end and iv_end >= purge_start:
                purged = True
                break
            if test_end < iv_start <= embargo_end:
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


def reconstruct_cpcv_paths(
    n_groups: int,
    k_test_groups: int,
    *,
    max_combinations: int = MAX_CPCV_COMBINATIONS,
) -> tuple[tuple[int, ...], ...]:
    """Return canonical CPCV backtest path matrix mapping `(path_idx, group_idx) -> split_idx`.

    Each of the `k * C(N, k) / N` paths assigns every group `0..n_groups-1` to a
    unique split index `0..C(N, k)-1` in which that group is held out for test.
    """
    require(_is_strict_int(max_combinations) and max_combinations >= 1, "invalid max_combinations")
    total = cpcv_combination_count(n_groups, k_test_groups)
    require(total <= max_combinations, f"CPCV combination bound exceeded: {total} > {max_combinations}")
    n_paths = cpcv_path_count(n_groups, k_test_groups)
    per_group_splits: list[list[int]] = [[] for _ in range(n_groups)]
    for split_idx, combo in enumerate(itertools.combinations(range(n_groups), k_test_groups)):
        for group_idx in combo:
            per_group_splits[group_idx].append(split_idx)
    require(
        all(len(splits) == n_paths for splits in per_group_splits),
        "CPCV path reconstruction count mismatch",
    )
    return tuple(
        tuple(per_group_splits[group_idx][path_idx] for group_idx in range(n_groups))
        for path_idx in range(n_paths)
    )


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
        require(bool(holdout_rows), f"holdout attempt {attempt_path.name} missing split hashes")
        for row in holdout_rows:
            sha = row.get("sha256")
            require(isinstance(sha, str) and bool(sha), f"holdout attempt {attempt_path.name} missing sha256")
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
    if line.startswith("OK_BOOLS "):
        raw = line[9:].strip()
        values = [tok == "1" for tok in raw.split(",") if tok]
        return {"status": "OK_BOOLS", "values": values}
    if line.startswith("OK_OPT_USIZE "):
        raw = line[13:].strip()
        return {"status": "OK_OPT_USIZE", "index": None if raw == "NONE" else int(raw)}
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
    timeout_seconds: float | None = None,
) -> list[dict[str, object]]:
    """Invoke compiled Rust `agents.exe --math-eval` once for a batch of commands."""
    if not commands:
        return []
    effective_timeout = float(MATH_EVAL_TIMEOUT_SECONDS)
    if timeout_seconds is not None:
        require(
            _is_finite_number(timeout_seconds) and float(timeout_seconds) > 0.0,
            f"invalid math-eval timeout_seconds: {timeout_seconds!r}",
        )
        effective_timeout = min(float(timeout_seconds), float(MATH_EVAL_TIMEOUT_SECONDS))
    binary = Path(executable) if executable is not None else prebuilt_agent()
    proc = subprocess.run(
        [str(binary), "--math-eval"],
        input="\n".join(commands) + "\n",
        text=True,
        capture_output=True,
        timeout=effective_timeout,
        check=True,
    )
    lines = [ln.strip() for ln in proc.stdout.splitlines() if ln.strip()]
    require(len(lines) == len(commands), f"math-eval count mismatch: {len(lines)} != {len(commands)}")
    return [_parse_math_eval_line(ln) for ln in lines]


def _bps_paise_half_up(turnover_p: int, bps: int) -> int:
    return (turnover_p * bps + 5_000) // 10_000


VALID_FIDELITIES = ("OHLCV", "SYNTHETIC", "TOP_OF_BOOK", "L1", "L2", "L2_DEPTH", "L3")
REQUIRED_CRITERIA_KEYS = (
    "min_sessions",
    "min_trades",
    "min_psr",
    "min_dsr",
    "max_pbo",
    "require_positive_net",
    "require_positive_2x_cost_shock",
    "confidence_level",
    "target_annualized_sr",
)


def _validate_evaluation_criteria(criteria: object) -> list[str]:
    issues: list[str] = []
    if not isinstance(criteria, dict):
        return ["INVALID_CRITERIA_NOT_OBJECT"]
    for key in REQUIRED_CRITERIA_KEYS:
        if key not in criteria:
            issues.append(f"MISSING_CRITERIA_KEY:{key}")
    if issues:
        return issues
    for int_key in ("min_sessions", "min_trades"):
        val = criteria[int_key]
        if not _is_strict_int(val) or val < 1:
            issues.append(f"INVALID_CRITERIA_{int_key.upper()}")
    for prob_key in ("min_psr", "min_dsr", "max_pbo"):
        val = criteria[prob_key]
        if not _is_finite_number(val) or not (0.0 <= float(val) <= 1.0):
            issues.append(f"INVALID_CRITERIA_{prob_key.upper()}")
    conf = criteria["confidence_level"]
    if not _is_finite_number(conf) or not (0.5 < float(conf) < 1.0):
        issues.append("INVALID_CRITERIA_CONFIDENCE_LEVEL")
    tsr = criteria["target_annualized_sr"]
    if not _is_finite_number(tsr) or float(tsr) <= 0.0:
        issues.append("INVALID_CRITERIA_TARGET_ANNUALIZED_SR")
    for bool_key in ("require_positive_net", "require_positive_2x_cost_shock"):
        if type(criteria[bool_key]) is not bool:
            issues.append(f"INVALID_CRITERIA_{bool_key.upper()}")
    return issues


def _reconcile_sessions_with_log(
    attempt_path: Path,
    sessions: Sequence[dict[str, object]],
) -> list[str]:
    """Ensure caller-supplied sessions reconcile cleanly with the attempt's durable sessions.jsonl."""
    log_path = attempt_path / "sessions.jsonl"
    if not log_path.is_file():
        return ["MISSING_ATTEMPT_SESSIONS_LOG"]
    try:
        raw_lines = [ln for ln in log_path.read_bytes().splitlines() if ln.strip()]
        log_rows = [json.loads(ln) for ln in raw_lines]
    except (OSError, ValueError, json.JSONDecodeError) as error:
        return [f"SESSIONS_LOG_READ_ERROR:{error}"]
    if not log_rows:
        return ["EMPTY_ATTEMPT_SESSIONS_LOG"]
    if not sessions:
        return []
    # Strict reconciliation: exact session count, exact date sequence, and exact integer net_p
    # parity between caller-supplied sessions and durable attempt_path/sessions.jsonl.
    if len(sessions) != len(log_rows):
        return [f"SESSION_COUNT_MISMATCH:{len(sessions)}!={len(log_rows)}"]
    for idx, (lr, sr) in enumerate(zip(log_rows, sessions)):
        if not isinstance(lr, dict) or not isinstance(sr, dict):
            return [f"INVALID_SESSION_ROW:{idx}"]
        ld, sd = lr.get("date"), sr.get("date")
        if not isinstance(ld, str) or not isinstance(sd, str) or ld != sd:
            return [f"SESSION_DATE_MISMATCH:{sd}!={ld}"]
        agents_obj = lr.get("agents")
        if _is_strict_int(lr.get("net_p")):
            ln = lr["net_p"]
        elif isinstance(agents_obj, dict) and _is_strict_int(agents_obj.get("net_p")):
            ln = agents_obj["net_p"]
        else:
            return [f"MISSING_LOG_NET_P:{ld}"]
        sn = sr.get("net_p")
        if not _is_strict_int(sn) or ln != sn:
            return [f"SESSION_NET_MISMATCH:{sd}"]
    return []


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
    norm_fidelity = str(fidelity).upper()
    require(norm_fidelity in VALID_FIDELITIES, f"unsupported fidelity {fidelity!r}")
    profile = CALIBRATION_PROFILES[calibration_profile]
    total_reported_p = 0
    total_fees_p = 0
    total_turnover_p = 0
    gap_cost_p = 0
    spread_fallback_p = 0
    impact_drag_p = 0
    use_spread_fallback = norm_fidelity == "OHLCV"
    gap_bps = int(profile["gap_slippage_extra_bps"])
    fallback_bps = int(profile["half_spread_fallback_bps"])
    impact_tenths = int(profile["impact_y_tenths"])

    for row in sessions:
        require(isinstance(row, dict), "session row must be an object")
        net_val = row["net_p"]
        fees_val = row.get("fees_p", 0)
        turn_val = row.get("turnover_p", 0)
        is_gap = row.get("is_gap", False)
        require(type(is_gap) is bool, "session is_gap must be bool")
        require(_is_strict_int(net_val), "session net_p must be integer paise")
        require(_is_strict_int(fees_val) and fees_val >= 0, "session fees_p must be non-negative integer paise")
        require(_is_strict_int(turn_val) and turn_val >= 0, "session turnover_p must be non-negative integer paise")
        total_reported_p += net_val
        total_fees_p += fees_val
        total_turnover_p += turn_val
        if is_gap:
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
        "fidelity": norm_fidelity,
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
    allow_precommit_running: bool = False,
    math_timeout_seconds: float | None = None,
) -> dict[str, object]:
    """Evaluate a V6-17 schema v2 experiment against preregistered criteria (fail-closed)."""
    attempt_path = Path(attempt_path)
    registry = Path(registry).resolve()
    runner = math_runner if math_runner is not None else (
        lambda cmds: run_math_eval_batch(
            cmds, executable=engine_path, timeout_seconds=math_timeout_seconds
        )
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
    else:
        allowed_states = ("COMPLETED", "RUNNING") if allow_precommit_running else ("COMPLETED",)
        if integrity.get("state") not in allowed_states:
            invalid_checks.append(f"ATTEMPT_NOT_COMPLETED:{integrity.get('state')}")

    if receipt is not None and not invalid_checks:
        invalid_checks.extend(_reconcile_sessions_with_log(attempt_path, sessions))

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

    if receipt is not None and isinstance(receipt.get("identity"), dict):
        spec_obj = receipt["identity"].get("spec")
        if isinstance(spec_obj, dict):
            invalid_checks.extend(_validate_evaluation_criteria(spec_obj.get("evaluation_criteria")))

    logical_n = (summary or {}).get("logical_trial_count", 0)
    if summary is not None:
        if logical_n < 1:
            invalid_checks.append("MISSING_LOGICAL_TRIAL_HISTORY")
        if trial_sharpes is None or len(trial_sharpes) != logical_n:
            invalid_checks.append("INCOMPLETE_OR_MISMATCHED_TRIAL_HISTORY_SHARPES")
        elif any(not _is_finite_number(v) for v in trial_sharpes):
            invalid_checks.append("NON_FINITE_TRIAL_SHARPE")

        if effective_independent_trials is None:
            insufficient_checks.append("MISSING_EFFECTIVE_INDEPENDENT_TRIALS")
        elif not _is_strict_int(effective_independent_trials) or effective_independent_trials < 1:
            invalid_checks.append("INVALID_EFFECTIVE_INDEPENDENT_TRIALS")
        elif effective_independent_trials > logical_n:
            invalid_checks.append("EFFECTIVE_TRIALS_EXCEED_LOGICAL_TRIALS")

    # Validate performance matrix entries up front so malformed cells fail closed.
    if performance_matrix is not None:
        if not performance_matrix:
            invalid_checks.append("EMPTY_PERFORMANCE_MATRIX")
        else:
            row_len = None
            for r_idx, row in enumerate(performance_matrix):
                if not isinstance(row, Sequence) or isinstance(row, (str, bytes)):
                    invalid_checks.append(f"INVALID_MATRIX_ROW:{r_idx}")
                    break
                if row_len is None:
                    row_len = len(row)
                elif len(row) != row_len:
                    invalid_checks.append("RAGGED_PERFORMANCE_MATRIX")
                    break
                if any(not _is_finite_number(cell) for cell in row):
                    invalid_checks.append(f"NON_FINITE_MATRIX_CELL:{r_idx}")
                    break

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

    # Fail-closed session aggregation and cost sensitivity (zero uncaught exceptions).
    try:
        if not sessions:
            insufficient_checks.append("EMPTY_SESSIONS")
            return _base_result(
                OUTCOME_INSUFFICIENT_EVIDENCE,
                receipt=receipt,
                summary=summary,
                failed_checks=insufficient_checks,
                rationale="No sessions supplied for qualification.",
                validation_methodology=validation_methodology,
                effective_trials_assumption=effective_trials_assumption,
            )
        agg = aggregate(list(sessions))
        daily_nets = [int(r["net_p"]) for r in sessions]
        bootstrap = whole_session_bootstrap(daily_nets, seed=BOOTSTRAP_SEED)
        cost_sens = evaluate_cost_sensitivity(
            sessions, cal_profile, fidelity=fidelity, cost_basis=cost_basis
        )
    except (ValueError, KeyError, TypeError) as error:
        return _base_result(
            OUTCOME_INVALID_EXPERIMENT,
            receipt=receipt,
            summary=summary,
            failed_checks=[f"SESSION_VALIDATION_ERROR:{error}"],
            rationale="Session accounting or cost-sensitivity validation failed.",
            validation_methodology=validation_methodology,
            effective_trials_assumption=effective_trials_assumption,
        )

    sample_counts = {
        "days": agg["days"],
        "trades": agg["trades"],
        "bootstrap_seed": BOOTSTRAP_SEED,
        "bootstrap_resamples": BOOTSTRAP_RESAMPLES,
    }

    min_sessions = criteria["min_sessions"]
    min_trades = criteria["min_trades"]
    if agg["days"] < min_sessions:
        insufficient_checks.append(f"MIN_SESSIONS:{agg['days']}<{min_sessions}")
    if agg["trades"] < min_trades:
        insufficient_checks.append(f"MIN_TRADES:{agg['trades']}<{min_trades}")

    # Batch 1: ALWAYS request unannualized per-session Sharpe for PSR/DSR/MinTRL consistency;
    # optionally request annualized Sharpe separately for reporting only.
    returns = [n / CAPITAL for n in daily_nets]
    batch1_cmds = [
        f"SHARPE S {float(risk_free_rate):.17e} NONE {_fmt_f64_csv(returns)}",
        f"SKEW {_fmt_f64_csv(returns)}",
        f"RAW_KURT {_fmt_f64_csv(returns)}",
    ]
    if annualization_factor is not None:
        batch1_cmds.append(
            f"SHARPE S {float(risk_free_rate):.17e} {float(annualization_factor):.17e} {_fmt_f64_csv(returns)}"
        )
    try:
        b1 = runner(batch1_cmds)
    except (ValueError, OSError, subprocess.CalledProcessError, subprocess.TimeoutExpired) as error:
        return _base_result(
            OUTCOME_INVALID_EXPERIMENT,
            receipt=receipt,
            summary=summary,
            failed_checks=[f"MATH_BRIDGE_ERROR:{error}"],
            rationale="Rust --math-eval batch 1 failed.",
            validation_methodology=validation_methodology,
            effective_trials_assumption=effective_trials_assumption,
            sample_counts=sample_counts,
            cost_sensitivity=cost_sens,
            bootstrap=bootstrap,
        )

    metrics: dict[str, object] = {
        "sharpe": b1[0],
        "skewness": b1[1],
        "raw_kurtosis": b1[2],
    }
    if annualization_factor is not None:
        metrics["sharpe_annualized"] = b1[3]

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
        conf = float(criteria["confidence_level"])
        target_sr = float(criteria["target_annualized_sr"])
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

        try:
            b2 = runner(batch2_cmds)
        except (ValueError, OSError, subprocess.CalledProcessError, subprocess.TimeoutExpired) as error:
            return _base_result(
                OUTCOME_INVALID_EXPERIMENT,
                receipt=receipt,
                summary=summary,
                failed_checks=[f"MATH_BRIDGE_ERROR:{error}"],
                rationale="Rust --math-eval batch 2 failed.",
                validation_methodology=validation_methodology,
                effective_trials_assumption=effective_trials_assumption,
                sample_counts=sample_counts,
                metrics=metrics,
                cost_sensitivity=cost_sens,
                bootstrap=bootstrap,
            )

        metrics["psr"] = b2[0]
        metrics["dsr"] = b2[1]
        metrics["min_trl"] = b2[2]
        metrics["min_btl"] = b2[3]

        for key, res in (("PSR", b2[0]), ("DSR", b2[1])):
            if res["status"] == "ERR":
                invalid_checks.append(f"MATH_ERR_{key}:{res.get('error')}")
            elif res["status"] != "OK":
                insufficient_checks.append(f"UNAVAILABLE_{key}:{res.get('reason')}")
            elif key == "PSR" and float(res["value"]) < float(criteria["min_psr"]):
                rejected_checks.append(f"PSR_BELOW_MIN:{res['value']:.4f}<{criteria['min_psr']}")
            elif key == "DSR" and float(res["value"]) < float(criteria["min_dsr"]):
                rejected_checks.append(f"DSR_BELOW_MIN:{res['value']:.4f}<{criteria['min_dsr']}")

        if b2[2]["status"] == "OK":
            req_obs = math.ceil(float(b2[2]["value"]))
            if n_obs < req_obs:
                insufficient_checks.append(f"BELOW_MIN_TRL:{n_obs}<{req_obs}")
        elif b2[2]["status"] == "ERR":
            invalid_checks.append(f"MATH_ERR_MIN_TRL:{b2[2].get('error')}")
        else:
            # NonPositiveEdge means sr_hat <= benchmark_sr (failing edge), NOT missing data.
            if str(b2[2].get("reason", "")).startswith("NonPositiveEdge"):
                rejected_checks.append("MIN_TRL_NON_POSITIVE_EDGE")
            else:
                insufficient_checks.append(f"UNAVAILABLE_MIN_TRL:{b2[2].get('reason')}")

        if b2[3]["status"] == "ERR":
            invalid_checks.append(f"MATH_ERR_MIN_BTL:{b2[3].get('error')}")

        if performance_matrix is not None:
            pbo_res = b2[4]
            metrics["pbo"] = pbo_res
            if pbo_res["status"] == "ERR":
                invalid_checks.append(f"MATH_ERR_PBO:{pbo_res.get('error')}")
            elif pbo_res["status"] != "OK_PBO":
                insufficient_checks.append(f"UNAVAILABLE_PBO:{pbo_res.get('reason')}")
            elif float(pbo_res["pbo"]) > float(criteria["max_pbo"]):
                rejected_checks.append(f"PBO_ABOVE_MAX:{pbo_res['pbo']:.4f}>{criteria['max_pbo']}")
        else:
            insufficient_checks.append("MISSING_PBO_MATRIX")
    elif performance_matrix is None:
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


def independent_paper_review_gate(
    *,
    holdout_outcome: str,
    stress_passed: bool,
    reviewer_decision: str,
    reviewer_id: str,
) -> dict[str, object]:
    """V6-44 independent paper-only review gate.

    Strictly separates holdout metrics, stress-test status, and reviewer
    decision. Even `APPROVE_PAPER_ONLY` never authorizes live trading.
    """
    decision_norm = reviewer_decision.strip().upper()
    if decision_norm not in {"APPROVE_PAPER_ONLY", "REJECT", "ABSTAIN"}:
        raise ValueError(f"invalid reviewer_decision: {reviewer_decision!r}")
    if not reviewer_id.strip():
        raise ValueError("reviewer_id must be non-empty")

    holdout_ok = holdout_outcome == OUTCOME_QUALIFIED
    approved_paper = holdout_ok and bool(stress_passed) and decision_norm == "APPROVE_PAPER_ONLY"
    final_status = (
        "APPROVE_PAPER_ONLY"
        if approved_paper
        else ("REJECT" if decision_norm == "REJECT" or holdout_outcome == OUTCOME_REJECTED else "ABSTAIN")
    )
    return {
        "classification": "SIMULATION_ONLY",
        "live_trading_authorized": False,
        "holdout_outcome": holdout_outcome,
        "stress_passed": bool(stress_passed),
        "reviewer_decision": decision_norm,
        "reviewer_id": reviewer_id.strip(),
        "final_status": final_status,
    }


def evaluate_advanced_metrics_via_rust(
    returns: Sequence[float],
    *,
    mar: float = 0.0,
    confidence: float = 0.95,
    p_values: Sequence[float] | None = None,
    alpha: float = 0.05,
    drift_delta: float = 0.01,
    drift_threshold: float = 0.5,
    executable: Path | None = None,
    timeout_seconds: float | None = None,
) -> dict[str, object]:
    """Evaluate V6-44 advanced metrics strictly via Rust `agents --math-eval`."""
    ret_csv = ",".join(f"{float(v):.17g}" for v in returns)
    commands = [
        f"SORTINO {float(mar):.17g} {ret_csv}",
        f"NET_PF {ret_csv}",
        f"HIST_VAR {float(confidence):.17g} {ret_csv}",
        f"EXP_SHORTFALL {float(confidence):.17g} {ret_csv}",
        f"PAGE_HINKLEY {float(drift_delta):.17g} {float(drift_threshold):.17g} {ret_csv}",
    ]
    if p_values is not None:
        p_csv = ",".join(f"{float(p):.17g}" for p in p_values)
        commands.append(f"BH_FDR {float(alpha):.17g} {p_csv}")
    results = run_math_eval_batch(
        commands,
        executable=executable,
        timeout_seconds=timeout_seconds,
    )
    out: dict[str, object] = {
        "sortino_ratio": results[0],
        "net_profit_factor": results[1],
        "historical_var": results[2],
        "expected_shortfall": results[3],
        "page_hinkley_drift": results[4],
        "classification": "SIMULATION_ONLY",
    }
    if p_values is not None:
        out["benjamini_hochberg_fdr"] = results[5]
    return out


def evaluate_paper_promotion_gate(
    qualification_result: dict[str, object],
    *,
    stress_passed: bool,
    reviewer_decision: str,
    reviewer_id: str,
) -> dict[str, object]:
    """Route a qualification result dictionary into `independent_paper_review_gate`."""
    outcome = str(qualification_result.get("outcome", OUTCOME_INVALID_EXPERIMENT))
    return independent_paper_review_gate(
        holdout_outcome=outcome,
        stress_passed=stress_passed,
        reviewer_decision=reviewer_decision,
        reviewer_id=reviewer_id,
    )
