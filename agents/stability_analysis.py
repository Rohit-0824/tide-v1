"""Advanced statistical qualification diagnostics (QH-02A), pure Python stdlib.

Implements, as deterministic diagnostics only:
- Politis-Romano circular stationary bootstrap indices and percentile CI.
- Out-of-sample fold stability diagnostics with explicit thresholds/reasons.
- Parameter-grid sensitivity diagnostics (plateau vs isolated cliff).
- Strategy deterioration detection (standardized mean shift, lower CUSUM,
  recent drawdown) with explicit numeric evidence.

This module never authorizes or executes trading, never mutates OMS/ledger/risk
state, never contacts the network, and never claims profitability. Invalid or
non-finite inputs fail closed (ValueError); insufficient evidence is reported
as an explicit ``INSUFFICIENT_EVIDENCE`` / ``DEGENERATE`` status, never a pass.
"""

from __future__ import annotations

import argparse
import json
import math
import random
import statistics
import sys
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass, fields
from pathlib import Path
from typing import Any

DEFAULT_SEED = 20261219
DEFAULT_CONFIDENCE = 0.95
DEFAULT_RESAMPLES = 1000
DEFAULT_STATISTIC = "mean"
SUPPORTED_STATISTICS = ("mean", "median", "sharpe")

STATUS_OK = "OK"
STATUS_STABLE = "STABLE"
STATUS_UNSTABLE = "UNSTABLE"
STATUS_INSUFFICIENT_EVIDENCE = "INSUFFICIENT_EVIDENCE"
STATUS_ROBUST_PLATEAU = "ROBUST_PLATEAU"
STATUS_SENSITIVE_CLIFF = "SENSITIVE_CLIFF"
STATUS_DEGENERATE = "DEGENERATE"
STATUS_DETERIORATING = "DETERIORATING"

MAX_INPUT_BYTES = 16 * 1024 * 1024


def _require(condition: bool, message: str) -> None:
    if not condition:
        raise ValueError(message)


def _is_strict_int(value: object) -> bool:
    return type(value) is int


def _is_finite_number(value: object) -> bool:
    return type(value) in (int, float) and math.isfinite(float(value))


def _mean(values: Sequence[float]) -> float:
    return math.fsum(values) / len(values)


def _sample_variance(values: Sequence[float]) -> float:
    count = len(values)
    _require(count >= 2, "sample variance requires at least two observations")
    mean = _mean(values)
    return math.fsum((value - mean) ** 2 for value in values) / (count - 1)


def _sample_stdev(values: Sequence[float]) -> float:
    return math.sqrt(_sample_variance(values))


def _coerce_finite_series(values: object, name: str, *, allow_empty: bool = False) -> list[float]:
    _require(
        isinstance(values, Sequence) and not isinstance(values, (str, bytes, bytearray)),
        f"{name} must be a sequence of finite numbers",
    )
    result: list[float] = []
    for index, value in enumerate(values):
        _require(_is_finite_number(value), f"{name}[{index}] must be a finite number")
        result.append(float(value))
    if not allow_empty:
        _require(bool(result), f"{name} must not be empty")
    return result


def _percentile(ordered_values: Sequence[float], probability: float) -> float:
    """Linear-interpolation percentile on an already sorted non-empty sequence."""
    _require(len(ordered_values) >= 1, "percentile requires at least one value")
    _require(0.0 <= probability <= 1.0, f"percentile probability out of range: {probability!r}")
    count = len(ordered_values)
    if count == 1:
        return float(ordered_values[0])
    position = probability * (count - 1)
    lower_index = math.floor(position)
    upper_index = math.ceil(position)
    if lower_index == upper_index:
        return float(ordered_values[lower_index])
    fraction = position - lower_index
    lower_value = float(ordered_values[lower_index])
    upper_value = float(ordered_values[upper_index])
    return lower_value + (upper_value - lower_value) * fraction


# ---------------------------------------------------------------------------
# 1. Politis-Romano stationary bootstrap
# ---------------------------------------------------------------------------


def default_block_length(sample_size: int) -> int:
    """Politis-Romano rule-of-thumb expected block length ``max(1, n^(1/3))``."""
    _require(
        _is_strict_int(sample_size) and sample_size >= 1,
        f"sample_size must be a positive integer, got {sample_size!r}",
    )
    return max(1, int(round(sample_size ** (1.0 / 3.0))))


def _validate_rng(rng: object) -> None:
    _require(
        not isinstance(rng, type)
        and callable(getattr(rng, "random", None))
        and callable(getattr(rng, "randrange", None)),
        "rng must be an instance providing random() and randrange() (e.g. random.Random)",
    )


def stationary_bootstrap_indices(
    n: int,
    expected_block_length: float,
    rng: random.Random,
) -> list[int]:
    """Draw ``n`` circular stationary-bootstrap indices.

    The first index is uniform on ``range(n)``. Each next index continues the
    current block (advancing by one, wrapping modulo ``n``) with probability
    ``1 - 1/L``, otherwise starts a new block at a uniform index with
    probability ``1/L`` where ``L = expected_block_length``. With ``L = 1`` the
    output is i.i.d. uniform; deterministic for a seeded ``random.Random``.
    """
    _require(_is_strict_int(n) and n >= 1, f"n must be a positive integer, got {n!r}")
    _require(
        _is_finite_number(expected_block_length) and float(expected_block_length) >= 1.0,
        f"expected_block_length must be a finite number >= 1, got {expected_block_length!r}",
    )
    _validate_rng(rng)
    new_block_probability = 1.0 / float(expected_block_length)
    indices = [rng.randrange(n)]
    for _ in range(n - 1):
        if rng.random() < new_block_probability:
            indices.append(rng.randrange(n))
        else:
            indices.append((indices[-1] + 1) % n)
    return indices


def _statistic_mean(values: Sequence[float]) -> float:
    return _mean(values)


def _statistic_median(values: Sequence[float]) -> float:
    return float(statistics.median(values))


def _statistic_sharpe(values: Sequence[float]) -> float:
    """Mean / sample-stdev; zero-variance series yield 0.0 (never inf/nan)."""
    if len(values) < 2:
        return 0.0
    stdev = _sample_stdev(values)
    if stdev == 0.0:
        return 0.0
    return _mean(values) / stdev


def _resolve_statistic(
    statistic: object,
) -> tuple[str, Callable[[Sequence[float]], float]]:
    if callable(statistic):
        return "custom", statistic
    _require(
        isinstance(statistic, str) and statistic in SUPPORTED_STATISTICS,
        f"statistic must be one of {SUPPORTED_STATISTICS} or a callable, got {statistic!r}",
    )
    if statistic == "mean":
        return "mean", _statistic_mean
    if statistic == "median":
        return "median", _statistic_median
    return "sharpe", _statistic_sharpe


def _compute_statistic(
    statistic_fn: Callable[[Sequence[float]], float],
    values: Sequence[float],
    label: str,
) -> float:
    result = statistic_fn(values)
    _require(_is_finite_number(result), f"{label} is not a finite number: {result!r}")
    return float(result)


def stationary_bootstrap_ci(
    returns: Sequence[float],
    *,
    statistic: str | Callable[[Sequence[float]], float] = DEFAULT_STATISTIC,
    confidence: float = DEFAULT_CONFIDENCE,
    resamples: int = DEFAULT_RESAMPLES,
    seed: int = DEFAULT_SEED,
    expected_block_length: float | None = None,
) -> dict[str, Any]:
    """Stationary-bootstrap percentile confidence interval for a return statistic."""
    values = _coerce_finite_series(returns, "returns")
    sample_size = len(values)
    statistic_name, statistic_fn = _resolve_statistic(statistic)
    _require(
        _is_finite_number(confidence) and 0.0 < float(confidence) < 1.0,
        f"confidence must be strictly between 0 and 1, got {confidence!r}",
    )
    _require(
        _is_strict_int(resamples) and resamples >= 1,
        f"resamples must be a positive integer, got {resamples!r}",
    )
    _require(_is_strict_int(seed), f"seed must be an integer, got {seed!r}")
    if expected_block_length is None:
        block_length = float(default_block_length(sample_size))
    else:
        _require(
            _is_finite_number(expected_block_length) and float(expected_block_length) >= 1.0,
            f"expected_block_length must be a finite number >= 1, got {expected_block_length!r}",
        )
        block_length = float(expected_block_length)

    point_estimate = _compute_statistic(statistic_fn, values, "point estimate")
    rng = random.Random(seed)
    bootstrap_stats: list[float] = []
    for _ in range(resamples):
        indices = stationary_bootstrap_indices(sample_size, block_length, rng)
        resampled = [values[index] for index in indices]
        bootstrap_stats.append(_compute_statistic(statistic_fn, resampled, "bootstrap statistic"))
    ordered = sorted(bootstrap_stats)
    tail = (1.0 - float(confidence)) / 2.0
    ci_lower = _percentile(ordered, tail)
    ci_upper = _percentile(ordered, 1.0 - tail)
    bootstrap_mean = _mean(ordered)
    bootstrap_standard_error = _sample_stdev(ordered) if resamples >= 2 else 0.0
    return {
        "status": STATUS_OK,
        "method": "STATIONARY_BOOTSTRAP_PERCENTILE",
        "statistic": statistic_name,
        "sample_size": sample_size,
        "confidence": float(confidence),
        "resamples": resamples,
        "seed": seed,
        "expected_block_length": block_length,
        "point_estimate": point_estimate,
        "ci_lower": ci_lower,
        "ci_upper": ci_upper,
        "bootstrap_mean": bootstrap_mean,
        "bootstrap_standard_error": bootstrap_standard_error,
        "detection_only": True,
        "authorizes_live_trading": False,
    }


# ---------------------------------------------------------------------------
# 2. Out-of-sample stability analysis
# ---------------------------------------------------------------------------


def _config_from_mapping(config_cls: type, mapping: object, label: str) -> Any:
    if mapping is None:
        return config_cls()
    _require(isinstance(mapping, Mapping), f"{label} config must be a JSON object")
    allowed = {field.name for field in fields(config_cls)}
    unknown = sorted(str(key) for key in set(mapping) - allowed)
    _require(not unknown, f"unknown {label} config keys: {unknown}")
    return config_cls(**dict(mapping))


@dataclass(frozen=True)
class StabilityConfig:
    """Explicit thresholds for out-of-sample stability classification."""

    minimum_folds: int = 3
    positive_threshold: float = 0.0
    min_positive_fraction: float = 0.6
    min_sign_consistency: float = 0.6
    max_degradation_fraction: float = 0.5
    require_positive_worst_fold: bool = False

    def __post_init__(self) -> None:
        _require(
            _is_strict_int(self.minimum_folds) and self.minimum_folds >= 2,
            f"minimum_folds must be an integer >= 2, got {self.minimum_folds!r}",
        )
        _require(
            _is_finite_number(self.positive_threshold),
            f"positive_threshold must be finite, got {self.positive_threshold!r}",
        )
        _require(
            _is_finite_number(self.min_positive_fraction)
            and 0.0 <= float(self.min_positive_fraction) <= 1.0,
            f"min_positive_fraction must be in [0, 1], got {self.min_positive_fraction!r}",
        )
        _require(
            _is_finite_number(self.min_sign_consistency)
            and 0.0 <= float(self.min_sign_consistency) <= 1.0,
            f"min_sign_consistency must be in [0, 1], got {self.min_sign_consistency!r}",
        )
        _require(
            _is_finite_number(self.max_degradation_fraction)
            and float(self.max_degradation_fraction) >= 0.0,
            f"max_degradation_fraction must be finite and >= 0, got {self.max_degradation_fraction!r}",
        )
        _require(
            type(self.require_positive_worst_fold) is bool,
            f"require_positive_worst_fold must be a boolean, got {self.require_positive_worst_fold!r}",
        )

    def as_dict(self) -> dict[str, Any]:
        return {
            "minimum_folds": self.minimum_folds,
            "positive_threshold": float(self.positive_threshold),
            "min_positive_fraction": float(self.min_positive_fraction),
            "min_sign_consistency": float(self.min_sign_consistency),
            "max_degradation_fraction": float(self.max_degradation_fraction),
            "require_positive_worst_fold": bool(self.require_positive_worst_fold),
        }

    @classmethod
    def from_mapping(cls, mapping: object) -> "StabilityConfig":
        return _config_from_mapping(cls, mapping, "stability")


def _normalize_fold_records(
    folds: object,
    *,
    metric_key: str,
    statistic: str,
) -> tuple[list[int], list[float]]:
    _require(isinstance(metric_key, str) and bool(metric_key), "metric_key must be a non-empty string")
    _require(
        isinstance(folds, Sequence) and not isinstance(folds, (str, bytes, bytearray)),
        "folds must be a sequence of fold records",
    )
    records: list[dict[str, Any]] = []
    for position, item in enumerate(folds):
        if _is_finite_number(item):
            records.append({"fold_index": position, "metric": float(item)})
            continue
        if isinstance(item, Mapping):
            raw_index = item.get("fold_index", position)
            _require(
                _is_strict_int(raw_index),
                f"folds[{position}].fold_index must be an integer, got {raw_index!r}",
            )
            if metric_key in item:
                raw_metric = item[metric_key]
                _require(
                    _is_finite_number(raw_metric),
                    f"folds[{position}].{metric_key} must be a finite number, got {raw_metric!r}",
                )
                metric = float(raw_metric)
            elif "returns" in item:
                returns = _coerce_finite_series(item["returns"], f"folds[{position}].returns")
                _, statistic_fn = _resolve_statistic(statistic)
                metric = _compute_statistic(statistic_fn, returns, f"folds[{position}] statistic")
            else:
                raise ValueError(f"folds[{position}] must provide '{metric_key}' or 'returns'")
            timestamp = item.get("timestamp")
            if timestamp is not None:
                _require(
                    isinstance(timestamp, str) or _is_finite_number(timestamp),
                    f"folds[{position}].timestamp must be a finite number or string",
                )
            records.append({"fold_index": raw_index, "metric": metric})
            continue
        raise ValueError(f"folds[{position}] must be a finite number or an object")
    seen: set[int] = set()
    for record in records:
        _require(
            record["fold_index"] not in seen,
            f"duplicate fold_index: {record['fold_index']}",
        )
        seen.add(record["fold_index"])
    records.sort(key=lambda record: record["fold_index"])
    return [record["fold_index"] for record in records], [record["metric"] for record in records]


def _normalize_in_sample(in_sample: object) -> list[float] | None:
    if in_sample is None:
        return None
    if _is_finite_number(in_sample):
        return [float(in_sample)]
    return _coerce_finite_series(in_sample, "in_sample")


def analyze_oos_stability(
    folds: object,
    *,
    in_sample: object = None,
    config: StabilityConfig | None = None,
    metric_key: str = "metric",
    statistic: str = DEFAULT_STATISTIC,
) -> dict[str, Any]:
    """Out-of-sample fold stability diagnostics with fail-closed status."""
    effective = config if config is not None else StabilityConfig()
    _require(isinstance(effective, StabilityConfig), "config must be a StabilityConfig")
    fold_indices, metrics = _normalize_fold_records(folds, metric_key=metric_key, statistic=statistic)
    fold_count = len(metrics)

    mean_metric: float | None = None
    median_metric: float | None = None
    std_metric: float | None = None
    range_metric: float | None = None
    min_metric: float | None = None
    max_metric: float | None = None
    best_fold_metric: float | None = None
    worst_fold_metric: float | None = None
    best_fold_index: int | None = None
    worst_fold_index: int | None = None
    positive_fraction: float | None = None
    sign_consistency: float | None = None
    zero_dispersion = False

    if fold_count >= 1:
        mean_metric = _mean(metrics)
        median_metric = float(statistics.median(metrics))
        min_metric = min(metrics)
        max_metric = max(metrics)
        range_metric = max_metric - min_metric
        best_position = 0
        worst_position = 0
        for position in range(1, fold_count):
            if metrics[position] > metrics[best_position]:
                best_position = position
            if metrics[position] < metrics[worst_position]:
                worst_position = position
        best_fold_metric = metrics[best_position]
        worst_fold_metric = metrics[worst_position]
        best_fold_index = fold_indices[best_position]
        worst_fold_index = fold_indices[worst_position]
        zero_dispersion = max_metric == min_metric
        std_metric = 0.0 if fold_count < 2 else _sample_stdev(metrics)
        positive_count = sum(1 for value in metrics if value > float(effective.positive_threshold))
        positive_fraction = positive_count / fold_count
        up_count = sum(1 for value in metrics if value > 0.0)
        down_count = sum(1 for value in metrics if value < 0.0)
        flat_count = fold_count - up_count - down_count
        sign_consistency = max(up_count, down_count, flat_count) / fold_count

    in_sample_values = _normalize_in_sample(in_sample)
    in_sample_mean: float | None = None
    degradation: float | None = None
    degradation_fraction: float | None = None
    if in_sample_values is not None:
        in_sample_mean = _mean(in_sample_values)
        if mean_metric is not None:
            degradation = in_sample_mean - mean_metric
            if in_sample_mean != 0.0:
                degradation_fraction = degradation / abs(in_sample_mean)

    reasons: list[str] = []
    criteria: dict[str, bool] = {}
    if fold_count < effective.minimum_folds:
        status = STATUS_INSUFFICIENT_EVIDENCE
        reasons.append("INSUFFICIENT_FOLDS")
    else:
        assert mean_metric is not None
        assert positive_fraction is not None
        assert sign_consistency is not None
        assert worst_fold_metric is not None
        mean_ok = mean_metric > float(effective.positive_threshold)
        criteria["mean_above_threshold"] = mean_ok
        reasons.append("MEAN_ABOVE_THRESHOLD" if mean_ok else "MEAN_NOT_ABOVE_THRESHOLD")

        positive_ok = positive_fraction >= float(effective.min_positive_fraction)
        criteria["positive_fraction_ok"] = positive_ok
        reasons.append(
            "POSITIVE_FOLD_FRACTION_OK"
            if positive_ok
            else "POSITIVE_FOLD_FRACTION_BELOW_THRESHOLD"
        )

        sign_ok = sign_consistency >= float(effective.min_sign_consistency)
        criteria["sign_consistency_ok"] = sign_ok
        reasons.append("SIGN_CONSISTENT" if sign_ok else "SIGN_INCONSISTENT")

        if effective.require_positive_worst_fold:
            worst_ok = worst_fold_metric > float(effective.positive_threshold)
            criteria["worst_fold_ok"] = worst_ok
            reasons.append(
                "WORST_FOLD_ABOVE_THRESHOLD" if worst_ok else "WORST_FOLD_BELOW_THRESHOLD"
            )
        else:
            worst_ok = True
            criteria["worst_fold_ok"] = True

        degradation_ok = True
        if degradation is not None:
            if degradation_fraction is not None:
                degradation_ok = degradation_fraction <= float(effective.max_degradation_fraction)
                reasons.append(
                    "DEGRADATION_WITHIN_LIMIT"
                    if degradation_ok
                    else "DEGRADATION_EXCEEDS_LIMIT"
                )
            else:
                reasons.append("DEGRADATION_BASELINE_ZERO")
                if degradation > 0.0:
                    degradation_ok = False
                    reasons.append("DEGRADATION_EXCEEDS_LIMIT")
            criteria["degradation_ok"] = degradation_ok

        if zero_dispersion:
            reasons.append("ZERO_DISPERSION")

        passed = mean_ok and positive_ok and sign_ok and worst_ok and degradation_ok
        status = STATUS_STABLE if passed else STATUS_UNSTABLE

    return {
        "status": status,
        "reasons": reasons,
        "criteria": criteria,
        "fold_count": fold_count,
        "fold_indices": fold_indices,
        "metrics": metrics,
        "minimum_folds": effective.minimum_folds,
        "mean_metric": mean_metric,
        "median_metric": median_metric,
        "std_metric": std_metric,
        "range_metric": range_metric,
        "min_metric": min_metric,
        "max_metric": max_metric,
        "best_fold_metric": best_fold_metric,
        "best_fold_index": best_fold_index,
        "worst_fold_metric": worst_fold_metric,
        "worst_fold_index": worst_fold_index,
        "positive_fold_fraction": positive_fraction,
        "sign_consistency": sign_consistency,
        "zero_dispersion": zero_dispersion,
        "in_sample_mean": in_sample_mean,
        "degradation": degradation,
        "degradation_fraction": degradation_fraction,
        "thresholds": effective.as_dict(),
        "detection_only": True,
        "authorizes_live_trading": False,
    }


# ---------------------------------------------------------------------------
# 3. Parameter sensitivity diagnostics
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class SensitivityConfig:
    """Explicit thresholds for plateau vs isolated-cliff classification."""

    minimum_grid_points: int = 3
    flat_tolerance: float = 1e-12
    spike_relative_threshold: float = 0.35

    def __post_init__(self) -> None:
        _require(
            _is_strict_int(self.minimum_grid_points) and self.minimum_grid_points >= 2,
            f"minimum_grid_points must be an integer >= 2, got {self.minimum_grid_points!r}",
        )
        _require(
            _is_finite_number(self.flat_tolerance) and float(self.flat_tolerance) >= 0.0,
            f"flat_tolerance must be finite and >= 0, got {self.flat_tolerance!r}",
        )
        _require(
            _is_finite_number(self.spike_relative_threshold)
            and float(self.spike_relative_threshold) > 0.0,
            f"spike_relative_threshold must be finite and > 0, got {self.spike_relative_threshold!r}",
        )

    def as_dict(self) -> dict[str, Any]:
        return {
            "minimum_grid_points": self.minimum_grid_points,
            "flat_tolerance": float(self.flat_tolerance),
            "spike_relative_threshold": float(self.spike_relative_threshold),
        }

    @classmethod
    def from_mapping(cls, mapping: object) -> "SensitivityConfig":
        return _config_from_mapping(cls, mapping, "sensitivity")


def _coerce_parameter(value: object, name: str) -> float:
    if type(value) in (int, float):
        number = float(value)
    elif isinstance(value, str):
        try:
            number = float(value)
        except ValueError as error:
            raise ValueError(f"{name} must be numeric, got {value!r}") from error
    else:
        raise ValueError(f"{name} must be numeric, got {value!r}")
    _require(math.isfinite(number), f"{name} must be finite, got {value!r}")
    return number


def _coerce_metric_value(value: object, name: str) -> float:
    _require(
        type(value) in (int, float) and math.isfinite(float(value)),
        f"{name} must be a finite number, got {value!r}",
    )
    return float(value)


def _normalize_grid(grid: object) -> list[tuple[float, float]]:
    pairs: list[tuple[float, float]] = []
    if isinstance(grid, Mapping):
        for raw_parameter, raw_metric in grid.items():
            parameter = _coerce_parameter(raw_parameter, "grid parameter")
            metric = _coerce_metric_value(raw_metric, f"grid metric for parameter {raw_parameter!r}")
            pairs.append((parameter, metric))
    elif isinstance(grid, Sequence) and not isinstance(grid, (str, bytes, bytearray)):
        for position, entry in enumerate(grid):
            _require(
                isinstance(entry, Sequence)
                and not isinstance(entry, (str, bytes, bytearray))
                and len(entry) == 2,
                f"grid[{position}] must be a (parameter, metric) pair",
            )
            parameter = _coerce_parameter(entry[0], f"grid[{position}] parameter")
            metric = _coerce_metric_value(entry[1], f"grid[{position}] metric")
            pairs.append((parameter, metric))
    else:
        raise ValueError(
            "grid must be an object mapping parameter values to metrics or a list of (parameter, metric) pairs"
        )
    _require(bool(pairs), "grid must not be empty")
    pairs.sort(key=lambda pair: pair[0])
    for previous, current in zip(pairs, pairs[1:]):
        _require(previous[0] != current[0], f"duplicate grid parameter: {current[0]!r}")
    return pairs


def analyze_parameter_sensitivity(
    grid: object,
    *,
    config: SensitivityConfig | None = None,
) -> dict[str, Any]:
    """Classify a parameter grid as robust plateau, sensitive cliff, or degenerate."""
    effective = config if config is not None else SensitivityConfig()
    _require(isinstance(effective, SensitivityConfig), "config must be a SensitivityConfig")
    pairs = _normalize_grid(grid)
    parameters = [parameter for parameter, _ in pairs]
    metrics = [metric for _, metric in pairs]
    grid_size = len(pairs)

    best_position = 0
    worst_position = 0
    for position in range(1, grid_size):
        if metrics[position] > metrics[best_position]:
            best_position = position
        if metrics[position] < metrics[worst_position]:
            worst_position = position
    best_parameter = parameters[best_position]
    best_metric = metrics[best_position]
    worst_parameter = parameters[worst_position]
    worst_metric = metrics[worst_position]
    median_metric = float(statistics.median(metrics))
    metric_range = max(metrics) - min(metrics)
    median_ratio = None if median_metric == 0.0 else (best_metric - median_metric) / abs(median_metric)

    neighbor_average: float | None = None
    neighbor_max: float | None = None
    neighbor_min: float | None = None
    isolation_gap: float | None = None
    isolation_fraction: float | None = None
    peak_excess_fraction: float | None = None
    best_at_boundary = best_position == 0 or best_position == grid_size - 1
    isolated_spike = False
    status: str
    reasons: list[str] = []

    if grid_size < effective.minimum_grid_points:
        status = STATUS_INSUFFICIENT_EVIDENCE
        reasons.append("INSUFFICIENT_GRID_POINTS")
    else:
        neighbor_positions = [
            position
            for position in (best_position - 1, best_position + 1)
            if 0 <= position < grid_size
        ]
        neighbor_metrics = [metrics[position] for position in neighbor_positions]
        neighbor_average = _mean(neighbor_metrics)
        neighbor_max = max(neighbor_metrics)
        neighbor_min = min(neighbor_metrics)
        isolation_gap = best_metric - neighbor_average
        isolation_denominator = max(abs(best_metric), abs(neighbor_average))
        isolation_fraction = (
            isolation_gap / isolation_denominator if isolation_denominator > 0.0 else 0.0
        )
        peak_denominator = max(abs(best_metric), abs(neighbor_max))
        peak_excess_fraction = (
            (best_metric - neighbor_max) / peak_denominator if peak_denominator > 0.0 else 0.0
        )
        isolated_spike = (
            best_metric > neighbor_max
            and peak_excess_fraction > float(effective.spike_relative_threshold)
        )
        if metric_range <= float(effective.flat_tolerance):
            status = STATUS_DEGENERATE
            reasons.append("FLAT_METRIC_GRID")
        elif isolated_spike:
            status = STATUS_SENSITIVE_CLIFF
            reasons.append("ISOLATED_PEAK_ABOVE_NEIGHBORS")
            reasons.append("LOW_NEIGHBOR_SUPPORT")
            if best_at_boundary:
                reasons.append("BEST_AT_GRID_BOUNDARY")
        else:
            status = STATUS_ROBUST_PLATEAU
            reasons.append("NEIGHBOR_SUPPORTED_PLATEAU")
            if best_at_boundary:
                reasons.append("BEST_AT_GRID_BOUNDARY")

    return {
        "status": status,
        "reasons": reasons,
        "grid_size": grid_size,
        "parameters": parameters,
        "metrics": metrics,
        "best_parameter": best_parameter,
        "best_metric": best_metric,
        "worst_parameter": worst_parameter,
        "worst_metric": worst_metric,
        "median_metric": median_metric,
        "metric_range": metric_range,
        "median_ratio": median_ratio,
        "neighbor_average": neighbor_average,
        "neighbor_max": neighbor_max,
        "neighbor_min": neighbor_min,
        "isolation_gap": isolation_gap,
        "isolation_fraction": isolation_fraction,
        "peak_excess_fraction": peak_excess_fraction,
        "best_at_boundary": best_at_boundary,
        "isolated_spike": isolated_spike,
        "thresholds": effective.as_dict(),
        "detection_only": True,
        "authorizes_live_trading": False,
    }


# ---------------------------------------------------------------------------
# 4. Strategy deterioration detection
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class DeteriorationConfig:
    """Explicit windows and thresholds for strategy deterioration detection."""

    baseline_size: int = 60
    recent_size: int = 20
    min_baseline_observations: int = 10
    min_recent_observations: int = 5
    mean_drop_sigma: float = 1.0
    cusum_threshold: float = 3.5
    drawdown_sigma: float = 3.0

    def __post_init__(self) -> None:
        _require(
            _is_strict_int(self.baseline_size) and self.baseline_size >= 1,
            f"baseline_size must be a positive integer, got {self.baseline_size!r}",
        )
        _require(
            _is_strict_int(self.recent_size) and self.recent_size >= 1,
            f"recent_size must be a positive integer, got {self.recent_size!r}",
        )
        _require(
            _is_strict_int(self.min_baseline_observations)
            and self.min_baseline_observations >= 2,
            f"min_baseline_observations must be an integer >= 2, got {self.min_baseline_observations!r}",
        )
        _require(
            _is_strict_int(self.min_recent_observations)
            and self.min_recent_observations >= 1,
            f"min_recent_observations must be a positive integer, got {self.min_recent_observations!r}",
        )
        for name in ("mean_drop_sigma", "cusum_threshold", "drawdown_sigma"):
            value = getattr(self, name)
            _require(
                _is_finite_number(value) and float(value) > 0.0,
                f"{name} must be finite and > 0, got {value!r}",
            )

    def as_dict(self) -> dict[str, Any]:
        return {
            "baseline_size": self.baseline_size,
            "recent_size": self.recent_size,
            "min_baseline_observations": self.min_baseline_observations,
            "min_recent_observations": self.min_recent_observations,
            "mean_drop_sigma": float(self.mean_drop_sigma),
            "cusum_threshold": float(self.cusum_threshold),
            "drawdown_sigma": float(self.drawdown_sigma),
        }

    @classmethod
    def from_mapping(cls, mapping: object) -> "DeteriorationConfig":
        return _config_from_mapping(cls, mapping, "deterioration")


def detect_deterioration(
    series: Sequence[float] | None = None,
    *,
    baseline: Sequence[float] | None = None,
    recent: Sequence[float] | None = None,
    config: DeteriorationConfig | None = None,
) -> dict[str, Any]:
    """Detect strategy deterioration from baseline/recent return windows.

    Signals (baseline mean/variance standardized):
    - mean drop: ``(baseline_mean - recent_mean) / baseline_std >= mean_drop_sigma``
    - lower CUSUM: ``-min_prefix_sum((x - baseline_mean) / baseline_std) >= cusum_threshold``
    - recent drawdown of the cumulative-return path divided by ``baseline_std``
      (anchor peak includes the baseline cumulative path).

    Detection only: the result never authorizes or executes any trading action.
    """
    effective = config if config is not None else DeteriorationConfig()
    _require(isinstance(effective, DeteriorationConfig), "config must be a DeteriorationConfig")

    mode: str
    if baseline is not None or recent is not None:
        _require(
            baseline is not None and recent is not None,
            "both baseline and recent windows are required when using window mode",
        )
        mode = "WINDOWS"
        baseline_values = _coerce_finite_series(baseline, "baseline", allow_empty=True)
        recent_values = _coerce_finite_series(recent, "recent", allow_empty=True)
    elif series is not None:
        mode = "SERIES"
        full_series = _coerce_finite_series(series, "series")
        if len(full_series) > effective.recent_size:
            recent_values = full_series[-effective.recent_size :]
            baseline_end = len(full_series) - effective.recent_size
            baseline_start = max(0, baseline_end - effective.baseline_size)
            baseline_values = full_series[baseline_start:baseline_end]
        else:
            recent_values = full_series[-effective.recent_size :]
            baseline_values = []
    else:
        raise ValueError("either series or baseline/recent windows are required")

    baseline_count = len(baseline_values)
    recent_count = len(recent_values)
    baseline_mean = _mean(baseline_values) if baseline_count else None
    recent_mean = _mean(recent_values) if recent_count else None
    recent_std = math.sqrt(_sample_variance(recent_values)) if recent_count >= 2 else None

    baseline_variance: float | None = None
    baseline_std: float | None = None
    baseline_sharpe: float | None = None
    recent_sharpe: float | None = None
    mean_difference: float | None = None
    mean_drop_sigma_value: float | None = None
    standardized_recent: list[float] | None = None
    cumulative_z: float | None = None
    min_cumulative_z: float | None = None
    cusum_lower: float | None = None
    recent_max_drawdown: float | None = None
    drawdown_sigma_value: float | None = None
    signals: dict[str, bool | None] = {"mean_drop": None, "cusum": None, "drawdown": None}
    status: str
    reasons: list[str] = []
    recommendation = "COLLECT_MORE_DATA"

    insufficient_reasons: list[str] = []
    if baseline_count < effective.min_baseline_observations:
        insufficient_reasons.append("INSUFFICIENT_BASELINE_OBSERVATIONS")
    if recent_count < effective.min_recent_observations:
        insufficient_reasons.append("INSUFFICIENT_RECENT_OBSERVATIONS")

    if insufficient_reasons:
        status = STATUS_INSUFFICIENT_EVIDENCE
        reasons.extend(insufficient_reasons)
    else:
        assert baseline_mean is not None
        assert recent_mean is not None
        baseline_variance = _sample_variance(baseline_values)
        baseline_std = math.sqrt(baseline_variance)
        mean_difference = recent_mean - baseline_mean
        if recent_std is not None and recent_std > 0.0:
            recent_sharpe = recent_mean / recent_std
        if baseline_std == 0.0:
            status = STATUS_DEGENERATE
            reasons.append("ZERO_BASELINE_VARIANCE")
            recommendation = "REVIEW_BASELINE_WINDOW"
        else:
            baseline_sharpe = baseline_mean / baseline_std
            mean_drop_sigma_value = (baseline_mean - recent_mean) / baseline_std
            standardized_recent = [
                (value - baseline_mean) / baseline_std for value in recent_values
            ]
            prefix = 0.0
            min_prefix = 0.0
            for z_value in standardized_recent:
                prefix += z_value
                if prefix < min_prefix:
                    min_prefix = prefix
            cumulative_z = prefix
            min_cumulative_z = min_prefix
            cusum_lower = -min_prefix

            cumulative = 0.0
            running_peak = 0.0
            for value in baseline_values:
                cumulative += value
                if cumulative > running_peak:
                    running_peak = cumulative
            recent_max_drawdown = 0.0
            for value in recent_values:
                cumulative += value
                if cumulative > running_peak:
                    running_peak = cumulative
                drawdown = running_peak - cumulative
                if drawdown > recent_max_drawdown:
                    recent_max_drawdown = drawdown
            drawdown_sigma_value = recent_max_drawdown / baseline_std

            mean_drop_triggered = mean_drop_sigma_value >= float(effective.mean_drop_sigma)
            cusum_triggered = cusum_lower >= float(effective.cusum_threshold)
            drawdown_triggered = drawdown_sigma_value >= float(effective.drawdown_sigma)
            signals = {
                "mean_drop": mean_drop_triggered,
                "cusum": cusum_triggered,
                "drawdown": drawdown_triggered,
            }
            if mean_drop_triggered:
                reasons.append("MEAN_DROP_EXCEEDS_THRESHOLD")
            if cusum_triggered:
                reasons.append("CUSUM_LOWER_BREACH")
            if drawdown_triggered:
                reasons.append("RECENT_DRAWDOWN_EXCEEDS_THRESHOLD")
            if mean_drop_triggered or cusum_triggered or drawdown_triggered:
                status = STATUS_DETERIORATING
                recommendation = "SUSPEND_FOR_REVIEW"
            else:
                status = STATUS_STABLE
                reasons.append("ALL_SIGNALS_WITHIN_THRESHOLDS")
                recommendation = "NO_ACTION"

    return {
        "status": status,
        "reasons": reasons,
        "mode": mode,
        "baseline_count": baseline_count,
        "recent_count": recent_count,
        "baseline_mean": baseline_mean,
        "recent_mean": recent_mean,
        "baseline_variance": baseline_variance,
        "baseline_std": baseline_std,
        "recent_std": recent_std,
        "baseline_sharpe": baseline_sharpe,
        "recent_sharpe": recent_sharpe,
        "mean_difference": mean_difference,
        "mean_drop_sigma": mean_drop_sigma_value,
        "standardized_recent": standardized_recent,
        "cumulative_z": cumulative_z,
        "min_cumulative_z": min_cumulative_z,
        "cusum_lower": cusum_lower,
        "recent_max_drawdown": recent_max_drawdown,
        "drawdown_sigma": drawdown_sigma_value,
        "signals": signals,
        "thresholds": effective.as_dict(),
        "recommendation": recommendation,
        "detection_only": True,
        "authorizes_live_trading": False,
    }


# ---------------------------------------------------------------------------
# 5. CLI and deterministic JSON contract
# ---------------------------------------------------------------------------

_BOOTSTRAP_KEYS = {"returns", "statistic", "confidence", "resamples", "seed", "expected_block_length"}
_STABILITY_KEYS = {"folds", "in_sample", "config", "metric_key", "statistic"}
_SENSITIVITY_KEYS = {"grid", "config"}
_DETERIORATION_KEYS = {"series", "baseline", "recent", "config"}


def _check_keys(payload: Mapping[str, Any], allowed: set[str], command: str) -> None:
    unknown = sorted(str(key) for key in set(payload) - allowed)
    _require(not unknown, f"unknown {command} input keys: {unknown}")


def _read_payload(input_path: str | None) -> dict[str, Any]:
    if input_path is None or input_path == "-":
        raw = sys.stdin.read(MAX_INPUT_BYTES)
    else:
        raw = Path(input_path).read_text(encoding="utf-8")
    try:
        payload = json.loads(raw)
    except json.JSONDecodeError as error:
        raise ValueError(f"invalid JSON input: {error}") from error
    _require(isinstance(payload, dict), "input JSON must be an object")
    return payload


def _dispatch(command: str, payload: Mapping[str, Any]) -> dict[str, Any]:
    if command == "bootstrap":
        _check_keys(payload, _BOOTSTRAP_KEYS, command)
        _require("returns" in payload, "bootstrap input requires 'returns'")
        return stationary_bootstrap_ci(
            payload["returns"],
            statistic=payload.get("statistic", DEFAULT_STATISTIC),
            confidence=payload.get("confidence", DEFAULT_CONFIDENCE),
            resamples=payload.get("resamples", DEFAULT_RESAMPLES),
            seed=payload.get("seed", DEFAULT_SEED),
            expected_block_length=payload.get("expected_block_length"),
        )
    if command == "stability":
        _check_keys(payload, _STABILITY_KEYS, command)
        _require("folds" in payload, "stability input requires 'folds'")
        return analyze_oos_stability(
            payload["folds"],
            in_sample=payload.get("in_sample"),
            config=StabilityConfig.from_mapping(payload.get("config")),
            metric_key=payload.get("metric_key", "metric"),
            statistic=payload.get("statistic", DEFAULT_STATISTIC),
        )
    if command == "sensitivity":
        _check_keys(payload, _SENSITIVITY_KEYS, command)
        _require("grid" in payload, "sensitivity input requires 'grid'")
        return analyze_parameter_sensitivity(
            payload["grid"],
            config=SensitivityConfig.from_mapping(payload.get("config")),
        )
    if command == "deterioration":
        _check_keys(payload, _DETERIORATION_KEYS, command)
        return detect_deterioration(
            payload.get("series"),
            baseline=payload.get("baseline"),
            recent=payload.get("recent"),
            config=DeteriorationConfig.from_mapping(payload.get("config")),
        )
    raise ValueError(f"unknown command: {command!r}")


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        prog="stability_analysis",
        description="QH-02A advanced statistical qualification diagnostics (JSON in/out).",
    )
    subparsers = parser.add_subparsers(dest="command", required=True)
    for command, help_text in (
        ("bootstrap", "Stationary-bootstrap percentile CI for a return statistic."),
        ("stability", "Out-of-sample fold stability diagnostics."),
        ("sensitivity", "Parameter-grid plateau/cliff sensitivity diagnostics."),
        ("deterioration", "Strategy deterioration detection diagnostics."),
    ):
        subparser = subparsers.add_parser(command, help=help_text)
        subparser.add_argument(
            "--input",
            default=None,
            help="Path to JSON input file (default: read JSON from stdin).",
        )
    args = parser.parse_args(argv)
    try:
        payload = _read_payload(args.input)
        result = _dispatch(args.command, payload)
        output = json.dumps(result, sort_keys=True, allow_nan=False)
    except (ValueError, OSError, TypeError, KeyError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 2
    print(output)
    return 0


if __name__ == "__main__":  # pragma: no cover
    raise SystemExit(main())
