"""Independent oracle suite for agents/stability_analysis.py (QH-02A).

Pure Python stdlib (unittest, random, math, json, subprocess). Verifies the
Politis-Romano stationary bootstrap index generator, percentile confidence
intervals, out-of-sample stability diagnostics, parameter sensitivity
plateau/cliff classification, deterioration detection, and the JSON CLI
contract. Uses deterministic seeds everywhere; no network, no live trading.
"""

from __future__ import annotations

import contextlib
import io
import json
import math
import random
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

_AGENTS_DIR = str(Path(__file__).resolve().parent)
if _AGENTS_DIR not in sys.path:
    sys.path.insert(0, _AGENTS_DIR)

import stability_analysis as sa

MODULE_PATH = Path(__file__).resolve().with_name("stability_analysis.py")


def _reference_indices(n: int, block_length: float, seed: int) -> list[int]:
    """Independent re-implementation of the circular stationary bootstrap draw."""
    rng = random.Random(seed)
    new_block_probability = 1.0 / block_length
    drawn = [rng.randrange(n)]
    while len(drawn) < n:
        if rng.random() < new_block_probability:
            next_index = rng.randrange(n)
        else:
            next_index = (drawn[-1] + 1) % n
        drawn.append(next_index)
    return drawn


def _reference_mean_ci(
    returns: list[float],
    block_length: float,
    resamples: int,
    seed: int,
    confidence: float,
) -> tuple[float, float, float, float]:
    """Independent reference percentile CI for the mean via stationary bootstrap."""
    rng = random.Random(seed)
    n = len(returns)
    new_block_probability = 1.0 / block_length
    stats: list[float] = []
    for _ in range(resamples):
        indices = [rng.randrange(n)]
        for _ in range(n - 1):
            if rng.random() < new_block_probability:
                indices.append(rng.randrange(n))
            else:
                indices.append((indices[-1] + 1) % n)
        stats.append(math.fsum(returns[i] for i in indices) / n)
    stats.sort()

    def percentile(probability: float) -> float:
        position = probability * (len(stats) - 1)
        lower = math.floor(position)
        upper = math.ceil(position)
        if lower == upper:
            return stats[lower]
        fraction = position - lower
        return stats[lower] + (stats[upper] - stats[lower]) * fraction

    tail = (1.0 - confidence) / 2.0
    return math.fsum(stats) / len(stats), percentile(tail), percentile(1.0 - tail), stats[0]


def _reference_sample_std(values: list[float]) -> float:
    n = len(values)
    mean = math.fsum(values) / n
    return math.sqrt(math.fsum((value - mean) ** 2 for value in values) / (n - 1))


def _run_cli(
    args: list[str],
    *,
    stdin_text: str | None = None,
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, "-B", str(MODULE_PATH), *args],
        input=stdin_text,
        capture_output=True,
        text=True,
        encoding="utf-8",
        timeout=120,
    )


class TestStationaryBootstrapIndices(unittest.TestCase):
    def test_reference_oracle_exact_equality_across_seeds(self) -> None:
        for n, block_length, seed in (
            (1, 1.0, 5),
            (16, 3.0, 99),
            (25, 10.0, 7),
            (37, 1.0, 13),
            (64, 4.0, 12345),
        ):
            with self.subTest(n=n, block_length=block_length, seed=seed):
                observed = sa.stationary_bootstrap_indices(n, block_length, random.Random(seed))
                self.assertEqual(observed, _reference_indices(n, block_length, seed))
                self.assertEqual(len(observed), n)
                self.assertTrue(all(0 <= index < n for index in observed))

    def test_l1_yields_iid_uniform_indices(self) -> None:
        sample_size = 60_000
        buckets = 10
        indices = sa.stationary_bootstrap_indices(sample_size, 1.0, random.Random(20270101))
        counts = [0] * buckets
        for index in indices:
            self.assertTrue(0 <= index < sample_size)
            counts[index % buckets] += 1
        expected = sample_size / buckets
        # Deterministic seed; tolerance is far beyond 5 standard deviations.
        for bucket, count in enumerate(counts):
            with self.subTest(bucket=bucket):
                self.assertLess(abs(count - expected), 300.0)
        contiguous = sum(
            1
            for previous, current in zip(indices, indices[1:])
            if current == (previous + 1) % sample_size
        )
        # With L=1 every transition is a fresh uniform draw: P(contiguous) = 1/sample_size.
        self.assertLess(contiguous / (sample_size - 1), 0.01)

    def test_large_block_length_blocks_are_contiguous_mod_n(self) -> None:
        n = 50
        # L=1e12 makes a new-block jump practically impossible, exposing pure wrap.
        indices = sa.stationary_bootstrap_indices(n, 1e12, random.Random(7))
        for step in range(n):
            self.assertEqual(indices[step], (indices[0] + step) % n)
        # Seed 7 starts at index 20, so the contiguous block wraps past n within n draws.
        self.assertGreater(indices[0], 0)
        self.assertEqual(indices.index(0), n - indices[0])

    def test_geometric_block_continuation_rate_matches_theory(self) -> None:
        n = 150_000
        block_length = 5.0
        indices = sa.stationary_bootstrap_indices(n, block_length, random.Random(99))
        continuations = sum(
            1 for previous, current in zip(indices, indices[1:]) if current == (previous + 1) % n
        )
        rate = continuations / (n - 1)
        # Theoretical continuation probability is 1 - 1/L = 0.8.
        self.assertAlmostEqual(rate, 0.8, delta=0.01)

    def test_same_seed_is_deterministic_and_different_seeds_differ(self) -> None:
        first = sa.stationary_bootstrap_indices(64, 4.0, random.Random(12345))
        second = sa.stationary_bootstrap_indices(64, 4.0, random.Random(12345))
        other = sa.stationary_bootstrap_indices(64, 4.0, random.Random(12346))
        self.assertEqual(first, second)
        self.assertNotEqual(first, other)
        different_length = sa.stationary_bootstrap_indices(64, 1.0, random.Random(12345))
        self.assertNotEqual(first, different_length)

    def test_invalid_arguments_raise_value_error(self) -> None:
        rng = random.Random(1)
        for bad_n in (0, -5, 2.5, "5", None, True):
            with self.subTest(bad_n=bad_n):
                with self.assertRaises(ValueError):
                    sa.stationary_bootstrap_indices(bad_n, 2.0, rng)
        for bad_block in (0.0, -1.0, 0.5, float("inf"), float("nan"), "2", None, False):
            with self.subTest(bad_block=bad_block):
                with self.assertRaises(ValueError):
                    sa.stationary_bootstrap_indices(4, bad_block, random.Random(1))
        for bad_rng in (None, object(), 42, random.Random):
            with self.subTest(bad_rng=bad_rng):
                with self.assertRaises(ValueError):
                    sa.stationary_bootstrap_indices(4, 2.0, bad_rng)

    def test_default_block_length_rule(self) -> None:
        self.assertEqual(sa.default_block_length(1), 1)
        self.assertEqual(sa.default_block_length(8), 2)
        self.assertEqual(sa.default_block_length(27), 3)
        self.assertEqual(sa.default_block_length(64), 4)
        for bad_size in (0, -1, 2.5, True, "8"):
            with self.subTest(bad_size=bad_size):
                with self.assertRaises(ValueError):
                    sa.default_block_length(bad_size)


class TestStationaryBootstrapCI(unittest.TestCase):
    def test_constant_returns_yield_exact_zero_width_ci(self) -> None:
        result = sa.stationary_bootstrap_ci([0.01] * 8, resamples=200, seed=11)
        self.assertEqual(result["status"], "OK")
        self.assertEqual(result["point_estimate"], 0.01)
        self.assertEqual(result["ci_lower"], 0.01)
        self.assertEqual(result["ci_upper"], 0.01)
        self.assertEqual(result["bootstrap_standard_error"], 0.0)
        self.assertEqual(result["bootstrap_mean"], 0.01)
        self.assertEqual(result["expected_block_length"], 2.0)
        self.assertEqual(result["method"], "STATIONARY_BOOTSTRAP_PERCENTILE")

    def test_ci_matches_independent_reference_oracle(self) -> None:
        returns = [0.01, -0.02, 0.015, 0.003, -0.004, 0.02, -0.01, 0.007]
        result = sa.stationary_bootstrap_ci(
            returns,
            statistic="mean",
            confidence=0.9,
            resamples=250,
            seed=777,
            expected_block_length=2.0,
        )
        ref_mean, ref_lower, ref_upper, _ = _reference_mean_ci(returns, 2.0, 250, 777, 0.9)
        self.assertAlmostEqual(result["point_estimate"], math.fsum(returns) / len(returns), places=15)
        self.assertAlmostEqual(result["bootstrap_mean"], ref_mean, places=15)
        self.assertAlmostEqual(result["ci_lower"], ref_lower, places=15)
        self.assertAlmostEqual(result["ci_upper"], ref_upper, places=15)
        self.assertLessEqual(result["ci_lower"], result["ci_upper"])
        self.assertLessEqual(result["ci_lower"], result["point_estimate"])
        self.assertGreaterEqual(result["ci_upper"], result["point_estimate"])

    def test_heavy_tailed_non_normal_returns_ci_is_ordered_and_reproducible(self) -> None:
        returns = [0.001] * 18 + [-0.05, 0.04]
        kwargs = dict(statistic="mean", confidence=0.95, resamples=600, seed=42)
        first = sa.stationary_bootstrap_ci(returns, **kwargs)
        second = sa.stationary_bootstrap_ci(returns, **kwargs)
        self.assertEqual(first, second)
        self.assertLessEqual(first["ci_lower"], first["point_estimate"])
        self.assertLessEqual(first["point_estimate"], first["ci_upper"])
        self.assertLess(first["ci_lower"], first["ci_upper"])
        self.assertGreater(first["ci_upper"] - first["ci_lower"], 0.0)
        self.assertTrue(math.isfinite(first["ci_lower"]) and math.isfinite(first["ci_upper"]))

    def test_two_point_sample_ci_brackets_point_estimate(self) -> None:
        returns = [0.0, 1.0] * 5
        result = sa.stationary_bootstrap_ci(
            returns,
            confidence=0.9,
            resamples=2000,
            seed=7,
            expected_block_length=1.0,
        )
        self.assertEqual(result["point_estimate"], 0.5)
        self.assertLess(result["ci_lower"], 0.5)
        self.assertGreater(result["ci_upper"], 0.5)
        self.assertGreater(result["ci_lower"], 0.0)
        self.assertLess(result["ci_upper"], 1.0)

    def test_autocorrelated_series_block_bootstrap_widens_ci(self) -> None:
        generator = random.Random(2026)
        previous = 0.0
        returns = []
        for _ in range(200):
            previous = 0.9 * previous + generator.gauss(0.0, 1.0)
            returns.append(previous)
        iid = sa.stationary_bootstrap_ci(
            returns, resamples=2000, seed=555, expected_block_length=1.0
        )
        blocked = sa.stationary_bootstrap_ci(
            returns, resamples=2000, seed=555, expected_block_length=15.0
        )
        iid_width = iid["ci_upper"] - iid["ci_lower"]
        blocked_width = blocked["ci_upper"] - blocked["ci_lower"]
        self.assertGreater(blocked_width, iid_width)
        self.assertLessEqual(blocked["ci_lower"], blocked["point_estimate"])
        self.assertLessEqual(blocked["point_estimate"], blocked["ci_upper"])

    def test_sharpe_and_median_statistics(self) -> None:
        returns = [0.01, -0.004, 0.008, 0.002, 0.011, -0.002, 0.006, 0.003]
        sharpe = sa.stationary_bootstrap_ci(
            returns, statistic="sharpe", resamples=2000, seed=31
        )
        self.assertEqual(sharpe["statistic"], "sharpe")
        expected_sharpe = (math.fsum(returns) / len(returns)) / _reference_sample_std(returns)
        self.assertAlmostEqual(sharpe["point_estimate"], expected_sharpe, places=12)
        self.assertLessEqual(sharpe["ci_lower"], sharpe["point_estimate"])
        self.assertLessEqual(sharpe["point_estimate"], sharpe["ci_upper"])
        median = sa.stationary_bootstrap_ci(
            returns, statistic="median", resamples=2000, seed=31
        )
        self.assertEqual(median["statistic"], "median")
        self.assertAlmostEqual(median["point_estimate"], 0.0045, places=12)
        self.assertLessEqual(median["ci_lower"], median["ci_upper"])

    def test_custom_callable_statistic(self) -> None:
        returns = [0.01, -0.004, 0.008, 0.002, 0.011, -0.002, 0.006, 0.003]
        result = sa.stationary_bootstrap_ci(
            returns, statistic=lambda values: max(values), resamples=100, seed=9
        )
        self.assertEqual(result["statistic"], "custom")
        self.assertEqual(result["point_estimate"], 0.011)
        self.assertLessEqual(result["ci_lower"], result["point_estimate"])
        with self.assertRaises(ValueError):
            sa.stationary_bootstrap_ci(
                returns, statistic=lambda values: float("nan"), resamples=10, seed=9
            )

    def test_reproducibility_and_invalid_inputs_fail_closed(self) -> None:
        returns = [0.01, -0.004, 0.008, 0.002, 0.011]
        kwargs = dict(resamples=300, seed=2027)
        self.assertEqual(
            sa.stationary_bootstrap_ci(returns, **kwargs),
            sa.stationary_bootstrap_ci(returns, **kwargs),
        )
        invalid_returns = (
            [],
            [float("nan")],
            [0.1, float("inf")],
            [True],
            ["0.1"],
            "abc",
            None,
            [0.1, "x"],
            [0.1, None],
        )
        for bad in invalid_returns:
            with self.subTest(bad_returns=bad):
                with self.assertRaises(ValueError):
                    sa.stationary_bootstrap_ci(bad)
        for bad_confidence in (0.0, 1.0, -0.1, 1.5, float("nan"), "0.9", True, None):
            with self.subTest(bad_confidence=bad_confidence):
                with self.assertRaises(ValueError):
                    sa.stationary_bootstrap_ci(returns, confidence=bad_confidence)
        for bad_resamples in (0, -3, 1.5, True, "10", None):
            with self.subTest(bad_resamples=bad_resamples):
                with self.assertRaises(ValueError):
                    sa.stationary_bootstrap_ci(returns, resamples=bad_resamples)
        for bad_seed in (1.5, "1", None, True):
            with self.subTest(bad_seed=bad_seed):
                with self.assertRaises(ValueError):
                    sa.stationary_bootstrap_ci(returns, seed=bad_seed)
        for bad_block in (0.0, -2.0, 0.5, float("inf"), float("nan"), "2"):
            with self.subTest(bad_block=bad_block):
                with self.assertRaises(ValueError):
                    sa.stationary_bootstrap_ci(returns, expected_block_length=bad_block)
        for bad_statistic in ("variance", 5, "", None):
            with self.subTest(bad_statistic=bad_statistic):
                with self.assertRaises(ValueError):
                    sa.stationary_bootstrap_ci(returns, statistic=bad_statistic)

    def test_result_is_strict_json_serializable(self) -> None:
        result = sa.stationary_bootstrap_ci([0.01, -0.004, 0.008], resamples=50, seed=5)
        text = json.dumps(result, sort_keys=True, allow_nan=False)
        self.assertEqual(json.loads(text), result)


class TestOOSStability(unittest.TestCase):
    def test_robust_folds_are_stable(self) -> None:
        metrics = [0.012, 0.008, 0.015, 0.011, 0.009]
        result = sa.analyze_oos_stability(metrics)
        self.assertEqual(result["status"], "STABLE")
        self.assertEqual(result["fold_count"], 5)
        self.assertAlmostEqual(result["mean_metric"], 0.011, places=12)
        self.assertAlmostEqual(result["median_metric"], 0.011, places=12)
        self.assertAlmostEqual(result["std_metric"], _reference_sample_std(metrics), places=12)
        self.assertAlmostEqual(result["range_metric"], 0.007, places=12)
        self.assertAlmostEqual(result["worst_fold_metric"], 0.008, places=12)
        self.assertEqual(result["worst_fold_index"], 1)
        self.assertEqual(result["best_fold_index"], 2)
        self.assertEqual(result["positive_fold_fraction"], 1.0)
        self.assertEqual(result["sign_consistency"], 1.0)
        self.assertFalse(result["zero_dispersion"])
        self.assertIn("MEAN_ABOVE_THRESHOLD", result["reasons"])
        self.assertIn("SIGN_CONSISTENT", result["reasons"])
        self.assertNotIn("INSUFFICIENT_FOLDS", result["reasons"])
        self.assertFalse(result["authorizes_live_trading"])

    def test_declining_folds_are_unstable(self) -> None:
        result = sa.analyze_oos_stability([0.02, 0.01, 0.0, -0.01, -0.02])
        self.assertEqual(result["status"], "UNSTABLE")
        self.assertIn("MEAN_NOT_ABOVE_THRESHOLD", result["reasons"])
        self.assertIn("POSITIVE_FOLD_FRACTION_BELOW_THRESHOLD", result["reasons"])
        self.assertAlmostEqual(result["mean_metric"], 0.0, places=12)
        self.assertAlmostEqual(result["positive_fold_fraction"], 0.4, places=12)
        self.assertAlmostEqual(result["worst_fold_metric"], -0.02, places=12)
        self.assertEqual(result["worst_fold_index"], 4)

    def test_insufficient_folds_never_pass(self) -> None:
        result = sa.analyze_oos_stability([0.01, 0.02])
        self.assertEqual(result["status"], "INSUFFICIENT_EVIDENCE")
        self.assertEqual(result["reasons"], ["INSUFFICIENT_FOLDS"])
        self.assertEqual(result["fold_count"], 2)
        self.assertEqual(result["criteria"], {})
        empty = sa.analyze_oos_stability([])
        self.assertEqual(empty["status"], "INSUFFICIENT_EVIDENCE")
        self.assertIsNone(empty["mean_metric"])
        # Configurable minimum: two positive folds can qualify only with explicit threshold.
        relaxed = sa.analyze_oos_stability(
            [0.01, 0.02], config=sa.StabilityConfig(minimum_folds=2)
        )
        self.assertEqual(relaxed["status"], "STABLE")
        self.assertEqual(relaxed["thresholds"]["minimum_folds"], 2)

    def test_zero_dispersion_identical_folds(self) -> None:
        stable = sa.analyze_oos_stability([0.01, 0.01, 0.01, 0.01])
        self.assertEqual(stable["status"], "STABLE")
        self.assertTrue(stable["zero_dispersion"])
        self.assertEqual(stable["std_metric"], 0.0)
        self.assertEqual(stable["range_metric"], 0.0)
        self.assertIn("ZERO_DISPERSION", stable["reasons"])
        flat_negative = sa.analyze_oos_stability([-0.01, -0.01, -0.01])
        self.assertEqual(flat_negative["status"], "UNSTABLE")
        self.assertTrue(flat_negative["zero_dispersion"])
        self.assertIn("MEAN_NOT_ABOVE_THRESHOLD", flat_negative["reasons"])
        flat_zero = sa.analyze_oos_stability([0.0, 0.0, 0.0])
        self.assertEqual(flat_zero["status"], "UNSTABLE")

    def test_degradation_between_in_sample_and_out_of_sample(self) -> None:
        result = sa.analyze_oos_stability(
            [0.005, 0.004, 0.006, 0.005],
            in_sample=[0.02, 0.021, 0.019],
        )
        self.assertEqual(result["status"], "UNSTABLE")
        self.assertAlmostEqual(result["in_sample_mean"], 0.02, places=12)
        self.assertAlmostEqual(result["degradation"], 0.015, places=12)
        self.assertAlmostEqual(result["degradation_fraction"], 0.75, places=12)
        self.assertIn("DEGRADATION_EXCEEDS_LIMIT", result["reasons"])
        relaxed = sa.analyze_oos_stability(
            [0.005, 0.004, 0.006, 0.005],
            in_sample=[0.02, 0.021, 0.019],
            config=sa.StabilityConfig(max_degradation_fraction=0.8),
        )
        self.assertEqual(relaxed["status"], "STABLE")
        self.assertIn("DEGRADATION_WITHIN_LIMIT", relaxed["reasons"])
        benign = sa.analyze_oos_stability(
            [0.009, 0.01, 0.011], in_sample=0.01
        )
        self.assertEqual(benign["status"], "STABLE")
        self.assertAlmostEqual(benign["degradation"], 0.0, places=12)
        self.assertIn("DEGRADATION_WITHIN_LIMIT", benign["reasons"])

    def test_zero_in_sample_mean_guards_ratio_division(self) -> None:
        improving = sa.analyze_oos_stability(
            [0.001, 0.002, 0.003], in_sample=[0.0, 0.0, 0.0]
        )
        self.assertIsNone(improving["degradation_fraction"])
        self.assertEqual(improving["status"], "STABLE")
        self.assertIn("DEGRADATION_BASELINE_ZERO", improving["reasons"])
        worsening = sa.analyze_oos_stability(
            [-0.001, -0.002, -0.003], in_sample=[0.0, 0.0, 0.0]
        )
        self.assertIsNone(worsening["degradation_fraction"])
        self.assertEqual(worsening["status"], "UNSTABLE")
        self.assertIn("DEGRADATION_EXCEEDS_LIMIT", worsening["reasons"])

    def test_fold_records_ordering_timestamps_and_return_series(self) -> None:
        folds = [
            {"fold_index": 2, "metric": 0.01, "timestamp": 300},
            {"fold_index": 0, "metric": 0.02, "timestamp": 100},
            {"fold_index": 1, "metric": 0.015, "timestamp": 200},
        ]
        ordered = sa.analyze_oos_stability(folds)
        self.assertEqual(ordered["fold_indices"], [0, 1, 2])
        self.assertEqual(ordered["metrics"], [0.02, 0.015, 0.01])
        self.assertEqual(ordered["best_fold_index"], 0)
        self.assertEqual(ordered["worst_fold_index"], 2)
        self.assertEqual(ordered["status"], "STABLE")
        returns_folds = [
            {"returns": [0.01, 0.02]},
            {"returns": [0.005, 0.015]},
            {"returns": [0.01, 0.01]},
        ]
        from_returns = sa.analyze_oos_stability(returns_folds)
        for observed, expected in zip(from_returns["metrics"], [0.015, 0.01, 0.01]):
            self.assertAlmostEqual(observed, expected, places=12)
        self.assertEqual(from_returns["status"], "STABLE")
        sharpe_folds = sa.analyze_oos_stability(
            [{"returns": [0.01, 0.02, 0.03]}, {"returns": [0.02, 0.01, 0.03]}],
            statistic="sharpe",
        )
        self.assertEqual(sharpe_folds["fold_count"], 2)
        self.assertEqual(sharpe_folds["status"], "INSUFFICIENT_EVIDENCE")

    def test_worst_fold_criterion_is_configurable(self) -> None:
        folds = [0.03, 0.03, 0.03, -0.001, 0.04]
        lenient = sa.analyze_oos_stability(folds)
        self.assertEqual(lenient["status"], "STABLE")
        strict = sa.analyze_oos_stability(
            folds, config=sa.StabilityConfig(require_positive_worst_fold=True)
        )
        self.assertEqual(strict["status"], "UNSTABLE")
        self.assertIn("WORST_FOLD_BELOW_THRESHOLD", strict["reasons"])

    def test_non_finite_and_malformed_inputs_fail_closed(self) -> None:
        for bad_folds in (
            [0.01, float("nan"), 0.02],
            [0.01, float("inf"), 0.02],
            [{"metric": float("nan")}],
            [True, 0.1, 0.2],
            ["x"],
            [{}],
            [{"returns": []}],
            [{"fold_index": 0, "metric": 0.1}, {"fold_index": 0, "metric": 0.2}],
            [{"fold_index": 1.5, "metric": 0.1}],
            [{"timestamp": 1.0}],
            None,
            "abc",
        ):
            with self.subTest(bad_folds=bad_folds):
                with self.assertRaises(ValueError):
                    sa.analyze_oos_stability(bad_folds)
        with self.assertRaises(ValueError):
            sa.analyze_oos_stability([0.01, 0.02, 0.03], in_sample=[])
        with self.assertRaises(ValueError):
            sa.analyze_oos_stability([0.01, 0.02, 0.03], in_sample=[float("inf")])

    def test_config_validation_and_mapping_roundtrip(self) -> None:
        self.assertEqual(
            sa.StabilityConfig.from_mapping(None).as_dict(),
            sa.StabilityConfig().as_dict(),
        )
        custom = sa.StabilityConfig.from_mapping(
            {"minimum_folds": 4, "min_positive_fraction": 0.5}
        )
        self.assertEqual(custom.minimum_folds, 4)
        self.assertEqual(custom.min_positive_fraction, 0.5)
        result = sa.analyze_oos_stability([0.01, 0.02, 0.03, 0.04], config=custom)
        self.assertEqual(result["thresholds"]["minimum_folds"], 4)
        with self.assertRaises(ValueError):
            sa.StabilityConfig.from_mapping({"unknown_key": 1})
        for bad_kwargs in (
            {"minimum_folds": 1},
            {"minimum_folds": 2.5},
            {"positive_threshold": "0"},
            {"min_positive_fraction": 1.5},
            {"min_sign_consistency": -0.1},
            {"max_degradation_fraction": -1.0},
            {"require_positive_worst_fold": 1},
        ):
            with self.subTest(bad_kwargs=bad_kwargs):
                with self.assertRaises(ValueError):
                    sa.StabilityConfig(**bad_kwargs)

    def test_determinism_and_json_serializable(self) -> None:
        folds = [{"fold_index": 0, "metric": 0.01}, {"fold_index": 1, "metric": 0.02}, {"fold_index": 2, "metric": 0.005}]
        first = sa.analyze_oos_stability(folds)
        second = sa.analyze_oos_stability(folds)
        self.assertEqual(first, second)
        self.assertEqual(json.loads(json.dumps(first, sort_keys=True, allow_nan=False)), first)


class TestParameterSensitivity(unittest.TestCase):
    def test_plateau_grid_is_robust_plateau(self) -> None:
        grid = {0.1: 0.45, 0.2: 0.50, 0.3: 0.49, 0.4: 0.47}
        result = sa.analyze_parameter_sensitivity(grid)
        self.assertEqual(result["status"], "ROBUST_PLATEAU")
        self.assertIn("NEIGHBOR_SUPPORTED_PLATEAU", result["reasons"])
        self.assertEqual(result["best_parameter"], 0.2)
        self.assertEqual(result["best_metric"], 0.50)
        self.assertAlmostEqual(result["neighbor_average"], 0.47, places=12)
        self.assertAlmostEqual(result["neighbor_max"], 0.49, places=12)
        self.assertAlmostEqual(result["neighbor_min"], 0.45, places=12)
        self.assertAlmostEqual(result["isolation_gap"], 0.03, places=12)
        self.assertFalse(result["isolated_spike"])
        self.assertFalse(result["best_at_boundary"])
        self.assertAlmostEqual(result["median_metric"], 0.48, places=12)
        self.assertAlmostEqual(result["median_ratio"], (0.50 - 0.48) / 0.48, places=12)

    def test_single_sharp_spike_is_sensitive_cliff(self) -> None:
        grid = {0.1: 0.10, 0.2: 0.12, 0.3: 0.90, 0.4: 0.11, 0.5: 0.09}
        result = sa.analyze_parameter_sensitivity(grid)
        self.assertEqual(result["status"], "SENSITIVE_CLIFF")
        self.assertIn("ISOLATED_PEAK_ABOVE_NEIGHBORS", result["reasons"])
        self.assertIn("LOW_NEIGHBOR_SUPPORT", result["reasons"])
        self.assertEqual(result["best_parameter"], 0.3)
        self.assertAlmostEqual(result["neighbor_average"], 0.115, places=12)
        self.assertAlmostEqual(result["neighbor_max"], 0.12, places=12)
        self.assertAlmostEqual(result["peak_excess_fraction"], (0.90 - 0.12) / 0.90, places=12)
        self.assertAlmostEqual(result["median_metric"], 0.11, places=12)
        self.assertAlmostEqual(result["median_ratio"], (0.90 - 0.11) / 0.11, places=12)
        self.assertTrue(result["isolated_spike"])
        self.assertEqual(result["worst_parameter"], 0.5)

    def test_peak_at_grid_boundary_is_flagged(self) -> None:
        result = sa.analyze_parameter_sensitivity({0.1: 0.1, 0.2: 0.11, 0.3: 0.9})
        self.assertEqual(result["status"], "SENSITIVE_CLIFF")
        self.assertTrue(result["best_at_boundary"])
        self.assertIn("BEST_AT_GRID_BOUNDARY", result["reasons"])

    def test_flat_grid_is_degenerate_with_lowest_parameter_tie_break(self) -> None:
        result = sa.analyze_parameter_sensitivity({0.3: 0.2, 0.1: 0.2, 0.2: 0.2})
        self.assertEqual(result["status"], "DEGENERATE")
        self.assertEqual(result["reasons"], ["FLAT_METRIC_GRID"])
        self.assertEqual(result["best_parameter"], 0.1)
        self.assertEqual(result["worst_parameter"], 0.1)
        self.assertAlmostEqual(result["metric_range"], 0.0, places=12)
        self.assertAlmostEqual(result["isolation_gap"], 0.0, places=12)
        self.assertAlmostEqual(result["peak_excess_fraction"], 0.0, places=12)

    def test_ties_break_to_lowest_parameter(self) -> None:
        result = sa.analyze_parameter_sensitivity({0.2: 0.5, 0.1: 0.5, 0.3: 0.1})
        self.assertEqual(result["best_parameter"], 0.1)
        self.assertEqual(result["best_metric"], 0.5)
        self.assertEqual(result["status"], "ROBUST_PLATEAU")
        self.assertEqual(result["parameters"], [0.1, 0.2, 0.3])
        self.assertEqual(result["metrics"], [0.5, 0.5, 0.1])

    def test_negative_metrics_and_zero_median_guard(self) -> None:
        negative = sa.analyze_parameter_sensitivity({-1.0: -0.5, 0.0: -0.4, 1.0: -0.45})
        self.assertEqual(negative["status"], "ROBUST_PLATEAU")
        self.assertAlmostEqual(negative["peak_excess_fraction"], 0.05 / 0.45, places=12)
        zero_median = sa.analyze_parameter_sensitivity({-0.1: -0.2, 0.0: 0.0, 0.1: 0.2})
        self.assertIsNone(zero_median["median_ratio"])
        self.assertEqual(zero_median["median_metric"], 0.0)
        self.assertEqual(zero_median["best_parameter"], 0.1)
        self.assertEqual(zero_median["status"], "SENSITIVE_CLIFF")

    def test_pair_list_matches_mapping_and_is_deterministic(self) -> None:
        pairs = [(0.1, 0.45), (0.2, 0.50), (0.3, 0.49), (0.4, 0.47)]
        mapping = {0.1: 0.45, 0.2: 0.50, 0.3: 0.49, 0.4: 0.47}
        from_pairs = sa.analyze_parameter_sensitivity(pairs)
        from_mapping = sa.analyze_parameter_sensitivity(mapping)
        self.assertEqual(from_pairs, from_mapping)
        self.assertEqual(from_pairs, sa.analyze_parameter_sensitivity(pairs))
        self.assertEqual(
            json.loads(json.dumps(from_pairs, sort_keys=True, allow_nan=False)), from_pairs
        )

    def test_insufficient_grid_points(self) -> None:
        result = sa.analyze_parameter_sensitivity({0.1: 0.2, 0.2: 0.3})
        self.assertEqual(result["status"], "INSUFFICIENT_EVIDENCE")
        self.assertEqual(result["reasons"], ["INSUFFICIENT_GRID_POINTS"])
        self.assertIsNone(result["neighbor_average"])
        self.assertIsNone(result["peak_excess_fraction"])
        single = sa.analyze_parameter_sensitivity({0.1: 0.2})
        self.assertEqual(single["status"], "INSUFFICIENT_EVIDENCE")

    def test_config_threshold_changes_classification(self) -> None:
        grid = {0.1: 0.10, 0.2: 0.12, 0.3: 0.90, 0.4: 0.11, 0.5: 0.09}
        permissive = sa.analyze_parameter_sensitivity(
            grid, config=sa.SensitivityConfig(spike_relative_threshold=1.5)
        )
        self.assertEqual(permissive["status"], "ROBUST_PLATEAU")
        stricter_points = sa.analyze_parameter_sensitivity(
            grid, config=sa.SensitivityConfig(minimum_grid_points=6)
        )
        self.assertEqual(stricter_points["status"], "INSUFFICIENT_EVIDENCE")
        self.assertEqual(sa.SensitivityConfig.from_mapping(None), sa.SensitivityConfig())
        with self.assertRaises(ValueError):
            sa.SensitivityConfig.from_mapping({"unknown_key": 1})
        for bad_kwargs in (
            {"minimum_grid_points": 1},
            {"flat_tolerance": -1e-9},
            {"spike_relative_threshold": 0.0},
            {"spike_relative_threshold": float("nan")},
        ):
            with self.subTest(bad_kwargs=bad_kwargs):
                with self.assertRaises(ValueError):
                    sa.SensitivityConfig(**bad_kwargs)

    def test_invalid_grid_inputs_fail_closed(self) -> None:
        for bad_grid in (
            {},
            [],
            {"0.1": float("nan")},
            {"0.1": 1.0, "0.2": float("inf")},
            {"abc": 0.5},
            {True: 0.5},
            {"0.1": "0.5"},
            {"0.1": True},
            [(0.1, 1.0), (0.1, 2.0), (0.2, 0.5)],
            [(0.1, 0.5, 0.1)],
            [0.1],
            "abc",
            None,
        ):
            with self.subTest(bad_grid=bad_grid):
                with self.assertRaises(ValueError):
                    sa.analyze_parameter_sensitivity(bad_grid)


class TestDeterioration(unittest.TestCase):
    @staticmethod
    def _baseline() -> list[float]:
        # Deterministic alternating series: 0.009, 0.011 -> mean 0.01.
        return [0.01 + 0.001 * ((i % 2) * 2 - 1) for i in range(40)]

    def test_stable_regime_reports_stable(self) -> None:
        baseline = self._baseline()
        recent = [0.01 + 0.001 * ((i % 2) * 2 - 1) for i in range(10)]
        result = sa.detect_deterioration(baseline=baseline, recent=recent)
        self.assertEqual(result["status"], "STABLE")
        self.assertEqual(result["reasons"], ["ALL_SIGNALS_WITHIN_THRESHOLDS"])
        self.assertEqual(result["mode"], "WINDOWS")
        self.assertEqual(result["baseline_count"], 40)
        self.assertEqual(result["recent_count"], 10)
        self.assertAlmostEqual(result["baseline_mean"], 0.01, places=12)
        self.assertAlmostEqual(result["recent_mean"], 0.01, places=12)
        self.assertAlmostEqual(result["baseline_std"], _reference_sample_std(baseline), places=12)
        self.assertAlmostEqual(result["mean_drop_sigma"], 0.0, places=12)
        self.assertLess(result["cusum_lower"], result["thresholds"]["cusum_threshold"])
        self.assertAlmostEqual(result["recent_max_drawdown"], 0.0, places=12)
        self.assertEqual(
            result["signals"], {"mean_drop": False, "cusum": False, "drawdown": False}
        )
        self.assertEqual(result["recommendation"], "NO_ACTION")
        self.assertFalse(result["authorizes_live_trading"])
        self.assertTrue(result["detection_only"])

    def test_downward_regime_shift_is_deteriorating_with_evidence(self) -> None:
        baseline = self._baseline()
        recent = [-0.03] * 10
        result = sa.detect_deterioration(baseline=baseline, recent=recent)
        self.assertEqual(result["status"], "DETERIORATING")
        self.assertEqual(
            result["reasons"],
            [
                "MEAN_DROP_EXCEEDS_THRESHOLD",
                "CUSUM_LOWER_BREACH",
                "RECENT_DRAWDOWN_EXCEEDS_THRESHOLD",
            ],
        )
        std = _reference_sample_std(baseline)
        self.assertAlmostEqual(result["baseline_std"], std, places=12)
        expected_drop = (0.01 - (-0.03)) / std
        self.assertAlmostEqual(result["mean_drop_sigma"], expected_drop, places=9)
        # Standardized cumulative deviation: 10 observations of -0.04/std.
        self.assertAlmostEqual(result["cusum_lower"], 0.4 / std, places=9)
        self.assertAlmostEqual(result["cumulative_z"], -0.4 / std, places=9)
        self.assertAlmostEqual(result["min_cumulative_z"], -0.4 / std, places=9)
        self.assertEqual(len(result["standardized_recent"]), 10)
        self.assertAlmostEqual(result["standardized_recent"][0], (-0.03 - 0.01) / std, places=9)
        # Cumulative return falls from baseline-end peak 0.4 by 0.3 over the recent window.
        self.assertAlmostEqual(result["recent_max_drawdown"], 0.3, places=9)
        self.assertAlmostEqual(result["drawdown_sigma"], 0.3 / std, places=9)
        self.assertEqual(
            result["signals"], {"mean_drop": True, "cusum": True, "drawdown": True}
        )
        self.assertEqual(result["recommendation"], "SUSPEND_FOR_REVIEW")
        self.assertFalse(result["authorizes_live_trading"])

    def test_cusum_signal_can_trigger_independently(self) -> None:
        baseline = self._baseline()
        recent = [-0.005, -0.005, 0.025, 0.025, 0.025, 0.025]
        config = sa.DeteriorationConfig(
            mean_drop_sigma=1e6, cusum_threshold=3.5, drawdown_sigma=1e6
        )
        result = sa.detect_deterioration(baseline=baseline, recent=recent, config=config)
        self.assertEqual(result["status"], "DETERIORATING")
        self.assertEqual(result["reasons"], ["CUSUM_LOWER_BREACH"])
        self.assertEqual(
            result["signals"], {"mean_drop": False, "cusum": True, "drawdown": False}
        )

    def test_thresholds_are_configurable(self) -> None:
        baseline = self._baseline()
        recent = [-0.03] * 10
        permissive = sa.DeteriorationConfig(
            mean_drop_sigma=1e6, cusum_threshold=1e9, drawdown_sigma=1e9
        )
        result = sa.detect_deterioration(baseline=baseline, recent=recent, config=permissive)
        self.assertEqual(result["status"], "STABLE")
        self.assertEqual(result["reasons"], ["ALL_SIGNALS_WITHIN_THRESHOLDS"])

    def test_insufficient_observations_are_not_a_pass(self) -> None:
        short_series = sa.detect_deterioration([0.01, 0.02, 0.03])
        self.assertEqual(short_series["status"], "INSUFFICIENT_EVIDENCE")
        self.assertEqual(
            short_series["reasons"],
            ["INSUFFICIENT_BASELINE_OBSERVATIONS", "INSUFFICIENT_RECENT_OBSERVATIONS"],
        )
        self.assertIsNone(short_series["standardized_recent"])
        self.assertEqual(short_series["recommendation"], "COLLECT_MORE_DATA")
        baseline_short = sa.detect_deterioration(baseline=[0.01] * 5, recent=[0.01] * 5)
        self.assertEqual(baseline_short["status"], "INSUFFICIENT_EVIDENCE")
        self.assertEqual(baseline_short["reasons"], ["INSUFFICIENT_BASELINE_OBSERVATIONS"])
        recent_short = sa.detect_deterioration(baseline=[0.01] * 20, recent=[0.01])
        self.assertEqual(recent_short["status"], "INSUFFICIENT_EVIDENCE")
        self.assertEqual(recent_short["reasons"], ["INSUFFICIENT_RECENT_OBSERVATIONS"])
        empty_baseline = sa.detect_deterioration(baseline=[], recent=[0.01] * 10)
        self.assertEqual(empty_baseline["reasons"], ["INSUFFICIENT_BASELINE_OBSERVATIONS"])
        empty_recent = sa.detect_deterioration(baseline=[0.01] * 20, recent=[])
        self.assertEqual(empty_recent["reasons"], ["INSUFFICIENT_RECENT_OBSERVATIONS"])
        short_length = sa.detect_deterioration([0.01 + 0.001 * i for i in range(8)])
        self.assertEqual(short_length["status"], "INSUFFICIENT_EVIDENCE")
        self.assertEqual(short_length["reasons"], ["INSUFFICIENT_BASELINE_OBSERVATIONS"])
        self.assertEqual(short_length["baseline_count"], 0)
        self.assertEqual(short_length["recent_count"], 8)

    def test_zero_baseline_variance_is_degenerate_never_divides(self) -> None:
        result = sa.detect_deterioration(baseline=[0.01] * 30, recent=[-0.01] * 10)
        self.assertEqual(result["status"], "DEGENERATE")
        self.assertEqual(result["reasons"], ["ZERO_BASELINE_VARIANCE"])
        self.assertEqual(result["baseline_variance"], 0.0)
        self.assertEqual(result["baseline_std"], 0.0)
        self.assertIsNone(result["standardized_recent"])
        self.assertIsNone(result["cusum_lower"])
        self.assertIsNone(result["mean_drop_sigma"])
        self.assertIsNone(result["drawdown_sigma"])
        self.assertEqual(
            result["signals"], {"mean_drop": None, "cusum": None, "drawdown": None}
        )
        self.assertFalse(result["authorizes_live_trading"])
        text = json.dumps(result, sort_keys=True, allow_nan=False)
        self.assertEqual(json.loads(text), result)

    def test_series_mode_window_split_matches_explicit_windows(self) -> None:
        baseline = self._baseline()
        recent = [0.01 + 0.001 * ((i % 2) * 2 - 1) for i in range(10)]
        config = sa.DeteriorationConfig(baseline_size=40, recent_size=10)
        from_series = sa.detect_deterioration(baseline + recent, config=config)
        explicit = sa.detect_deterioration(baseline=baseline, recent=recent, config=config)
        self.assertEqual(from_series["mode"], "SERIES")
        self.assertEqual(explicit["mode"], "WINDOWS")
        self.assertEqual(from_series["status"], explicit["status"])
        self.assertEqual(from_series["baseline_count"], 40)
        self.assertEqual(from_series["recent_count"], 10)
        self.assertEqual(from_series["baseline_mean"], explicit["baseline_mean"])
        self.assertEqual(from_series["recent_mean"], explicit["recent_mean"])
        self.assertEqual(from_series["cusum_lower"], explicit["cusum_lower"])
        self.assertEqual(from_series["drawdown_sigma"], explicit["drawdown_sigma"])
        # Default split: recent = last 20, baseline = preceding 60.
        long_series = [0.01 + 0.001 * ((i % 2) * 2 - 1) for i in range(100)]
        default_split = sa.detect_deterioration(long_series)
        expected_baseline = long_series[20:80]
        expected_recent = long_series[80:100]
        explicit_default = sa.detect_deterioration(
            baseline=expected_baseline, recent=expected_recent
        )
        self.assertEqual(default_split["baseline_count"], 60)
        self.assertEqual(default_split["recent_count"], 20)
        self.assertEqual(default_split["status"], explicit_default["status"])
        self.assertEqual(default_split["mean_drop_sigma"], explicit_default["mean_drop_sigma"])

    def test_determinism_and_json_serializable(self) -> None:
        baseline = self._baseline()
        recent = [-0.03] * 10
        first = sa.detect_deterioration(baseline=baseline, recent=recent)
        second = sa.detect_deterioration(baseline=baseline, recent=recent)
        self.assertEqual(first, second)
        self.assertEqual(
            json.loads(json.dumps(first, sort_keys=True, allow_nan=False)), first
        )

    def test_invalid_inputs_and_config_fail_closed(self) -> None:
        with self.assertRaises(ValueError):
            sa.detect_deterioration()
        with self.assertRaises(ValueError):
            sa.detect_deterioration(baseline=[0.01] * 20)
        with self.assertRaises(ValueError):
            sa.detect_deterioration(recent=[0.01] * 10)
        with self.assertRaises(ValueError):
            sa.detect_deterioration([])
        with self.assertRaises(ValueError):
            sa.detect_deterioration("abc")
        with self.assertRaises(ValueError):
            sa.detect_deterioration([0.1, float("nan")])
        with self.assertRaises(ValueError):
            sa.detect_deterioration(baseline=[0.1, float("inf")], recent=[0.01] * 5)
        with self.assertRaises(ValueError):
            sa.detect_deterioration(baseline=[0.01] * 20, recent=["x"])
        with self.assertRaises(ValueError):
            sa.detect_deterioration(baseline=[True] * 20, recent=[0.01] * 5)
        for bad_kwargs in (
            {"baseline_size": 0},
            {"recent_size": 0},
            {"min_baseline_observations": 1},
            {"min_recent_observations": 0},
            {"mean_drop_sigma": 0.0},
            {"cusum_threshold": -1.0},
            {"drawdown_sigma": float("nan")},
        ):
            with self.subTest(bad_kwargs=bad_kwargs):
                with self.assertRaises(ValueError):
                    sa.DeteriorationConfig(**bad_kwargs)
        with self.assertRaises(ValueError):
            sa.DeteriorationConfig.from_mapping({"unknown_key": 1})
        config = sa.DeteriorationConfig.from_mapping({"baseline_size": 30, "recent_size": 10})
        self.assertEqual(config.baseline_size, 30)
        self.assertEqual(config.recent_size, 10)
        self.assertEqual(sa.DeteriorationConfig.from_mapping(None), sa.DeteriorationConfig())


class TestCLI(unittest.TestCase):
    def test_module_imports_only_stdlib_without_network(self) -> None:
        source = MODULE_PATH.read_text(encoding="utf-8")
        for forbidden in ("import socket", "import urllib", "import requests", "http.client"):
            self.assertNotIn(forbidden, source)
        self.assertIn("if __name__ == \"__main__\"", source)

    def test_bootstrap_cli_file_roundtrip_and_determinism(self) -> None:
        payload = {
            "returns": [0.01, -0.005, 0.004, 0.002, 0.006],
            "resamples": 200,
            "seed": 123,
            "confidence": 0.9,
            "expected_block_length": 2.0,
        }
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "bootstrap.json"
            path.write_text(json.dumps(payload), encoding="utf-8")
            first = _run_cli(["bootstrap", "--input", str(path)])
            second = _run_cli(["bootstrap", "--input", str(path)])
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertEqual(first.stdout, second.stdout)
        output = json.loads(first.stdout)
        direct = sa.stationary_bootstrap_ci(
            payload["returns"],
            confidence=0.9,
            resamples=200,
            seed=123,
            expected_block_length=2.0,
        )
        self.assertEqual(output, direct)
        self.assertEqual(output["status"], "OK")

    def test_sensitivity_cli_reads_stdin(self) -> None:
        payload = {"grid": {"0.1": 0.45, "0.2": 0.50, "0.3": 0.49, "0.4": 0.47}}
        proc = _run_cli(["sensitivity"], stdin_text=json.dumps(payload))
        self.assertEqual(proc.returncode, 0, proc.stderr)
        output = json.loads(proc.stdout)
        self.assertEqual(output["status"], "ROBUST_PLATEAU")
        self.assertEqual(output["best_parameter"], 0.2)

    def test_deterioration_cli_reads_stdin(self) -> None:
        baseline = [0.01 + 0.001 * ((i % 2) * 2 - 1) for i in range(40)]
        payload = {"baseline": baseline, "recent": [-0.03] * 10}
        proc = _run_cli(["deterioration"], stdin_text=json.dumps(payload))
        self.assertEqual(proc.returncode, 0, proc.stderr)
        output = json.loads(proc.stdout)
        self.assertEqual(output["status"], "DETERIORATING")
        self.assertFalse(output["authorizes_live_trading"])

    def test_main_function_direct_stability_and_error_return_codes(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            stability_path = Path(tmp) / "stability.json"
            stability_path.write_text(
                json.dumps(
                    {
                        "folds": [0.012, 0.008, 0.015],
                        "in_sample": [0.02, 0.021],
                        "config": {"minimum_folds": 3},
                    }
                ),
                encoding="utf-8",
            )
            stdout = io.StringIO()
            stderr = io.StringIO()
            with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                code = sa.main(["stability", "--input", str(stability_path)])
            self.assertEqual(code, 0)
            self.assertEqual(stderr.getvalue(), "")
            output = json.loads(stdout.getvalue())
            self.assertEqual(output["status"], "STABLE")
            self.assertEqual(output["thresholds"]["minimum_folds"], 3)

            bad_path = Path(tmp) / "bad.json"
            bad_path.write_text(json.dumps({"returns": []}), encoding="utf-8")
            stdout = io.StringIO()
            stderr = io.StringIO()
            with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                code = sa.main(["bootstrap", "--input", str(bad_path)])
            self.assertEqual(code, 2)
            self.assertEqual(stdout.getvalue(), "")
            self.assertTrue(stderr.getvalue().startswith("error:"))

            not_json_path = Path(tmp) / "not_json.json"
            not_json_path.write_text("not json", encoding="utf-8")
            stdout = io.StringIO()
            stderr = io.StringIO()
            with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                code = sa.main(["sensitivity", "--input", str(not_json_path)])
            self.assertEqual(code, 2)
            self.assertTrue(stderr.getvalue().startswith("error:"))

    def test_cli_bad_inputs_exit_nonzero(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            cases = {
                "empty_returns": ("bootstrap", {"returns": []}),
                "missing_returns": ("bootstrap", {}),
                "unknown_key": ("bootstrap", {"returns": [0.1, 0.2], "extra": 1}),
                "nan_return": ("bootstrap", {"returns": [0.1, float("nan")]}),
                "missing_grid": ("sensitivity", {}),
                "duplicate_param": (
                    "sensitivity",
                    {"grid": [[0.1, 0.5], [0.1, 0.6], [0.2, 0.4]]},
                ),
                "nan_metric": ("sensitivity", {"grid": {"0.1": float("nan"), "0.2": 0.1}}),
                "no_windows": ("deterioration", {}),
                "bad_config": ("stability", {"folds": [0.1, 0.2, 0.3], "config": {"bogus": 1}}),
            }
            for name, (command, payload) in cases.items():
                with self.subTest(case=name):
                    path = Path(tmp) / f"{name}.json"
                    path.write_text(json.dumps(payload), encoding="utf-8")
                    proc = _run_cli([command, "--input", str(path)])
                    self.assertNotEqual(proc.returncode, 0)
                    self.assertEqual(proc.stdout, "")
                    self.assertTrue(proc.stderr.startswith("error:"), proc.stderr)


if __name__ == "__main__":
    unittest.main()
