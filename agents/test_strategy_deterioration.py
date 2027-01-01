"""QH-06B strategy deterioration detection test suite (pure stdlib).

Oracle policy: expected values are hand-computed or derived independently
(closed-form rational arithmetic via ``fractions.Fraction``, literal
calculations shown in comments). Tests never call the production function to
compute expectations for itself and never mirror its implementation loops.
"""

from __future__ import annotations

import contextlib
import io
import json
import tempfile
import unittest
from fractions import Fraction
from pathlib import Path

import strategy_deterioration as sd

AGENT_MODULE = "agents/strategy_deterioration.py"


def _loose_params(**overrides: object) -> sd.DeteriorationParams:
    """Params with every rule disabled unless overridden by the test."""
    base: dict[str, object] = {
        "window": 3,
        "min_periods": 2,
        "baseline_periods": 1,
        # Disable drawdown / win-rate / mean / gap rules via unreachable thresholds.
        "ewma_gap_watch": -10.0,
        "ewma_gap_deteriorating": -10.0,
        "max_drawdown_watch": 1.0,
        "max_drawdown_deteriorating": 1.0,
        "win_rate_watch": 0.0,
        "win_rate_deteriorating": 0.0,
        "rolling_mean_watch": -10.0,
        "rolling_mean_deteriorating": -10.0,
        # Disable PH/CUSUM by pushing drift in the non-alarming direction.
        "ph_delta": 10.0,
        "ph_threshold": 1.0,
        "cusum_drift": 10.0,
        "cusum_threshold": 1.0,
    }
    base.update(overrides)
    return sd.DeteriorationParams(**base)  # type: ignore[arg-type]


def _ewma_closed_form(values: list[float], alpha: Fraction) -> float:
    """Independent EWMA oracle using exact rational closed form.

    s_T = d^(T-1) * x_1 + alpha * sum_{k=2..T} d^(T-k) * x_k, d = 1 - alpha.
    """
    a = alpha if isinstance(alpha, Fraction) else Fraction(alpha)
    d = 1 - a
    n = len(values)
    total = (d ** (n - 1)) * Fraction(values[0])
    for k in range(2, n + 1):
        total += a * (d ** (n - k)) * Fraction(values[k - 1])
    return float(total)


def _run_cli(
    argv: list[str], stdin_text: str | None = None
) -> tuple[int, str, str]:
    stdout = io.StringIO()
    stderr = io.StringIO()
    original_stdin = sd.sys.stdin
    if stdin_text is not None:
        sd.sys.stdin = io.StringIO(stdin_text)
    try:
        with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            code = sd.main(argv)
    finally:
        sd.sys.stdin = original_stdin
    return code, stdout.getvalue(), stderr.getvalue()


class TestReturnValidation(unittest.TestCase):
    def test_empty_returns_rejected(self) -> None:
        with self.assertRaises(sd.ValidationError) as ctx:
            sd.analyze_returns([])
        self.assertEqual(ctx.exception.code, "EMPTY_STREAM")

    def test_non_sequence_and_element_types_rejected(self) -> None:
        for bad in ("0.1", b"0.1", {"a": 1}, {0.1}, 42, None):
            with self.subTest(bad=bad):
                with self.assertRaises(sd.ValidationError) as ctx:
                    sd.analyze_returns(bad)
                self.assertEqual(ctx.exception.code, "INVALID_TYPE")
        for element in (None, True, False, "0.1", complex(0.0, 1.0)):
            with self.subTest(element=element):
                with self.assertRaises(sd.ValidationError) as ctx:
                    sd.analyze_returns([0.1, element])
                self.assertEqual(ctx.exception.code, "INVALID_TYPE")

    def test_non_finite_return_values_rejected(self) -> None:
        for bad in (float("nan"), float("inf"), float("-inf")):
            with self.subTest(bad=bad):
                with self.assertRaises(sd.ValidationError) as ctx:
                    sd.analyze_returns([0.1, bad])
                self.assertEqual(ctx.exception.code, "NON_FINITE_VALUE")
                with self.assertRaises(sd.ValidationError) as ctx:
                    sd.analyze_returns([0.1, 0.2], baseline_returns=[0.0, bad])
                self.assertEqual(ctx.exception.code, "NON_FINITE_VALUE")

    def test_return_at_or_below_negative_one_rejected(self) -> None:
        # Sharp edge (agents/strategy_deterioration.py:507): r <= -1.0 would
        # imply zero/negative equity, so it is rejected rather than analyzed.
        for bad in (-1.0, -1.0000001, -2.0):
            with self.subTest(bad=bad):
                with self.assertRaises(sd.ValidationError) as ctx:
                    sd.analyze_returns([bad])
                self.assertEqual(ctx.exception.code, "INVALID_RETURN")
        # Just above -1.0 is valid and analyzed (smallest valid bounded loss).
        report = sd.analyze_returns(
            [-0.999999, 0.0], params=_loose_params(min_periods=1, window=1)
        )
        self.assertIn(report.classification, sd.CLASSIFICATIONS)

    def test_baseline_validation(self) -> None:
        with self.assertRaises(sd.ValidationError) as ctx:
            sd.analyze_returns([0.1], baseline_returns=[])
        self.assertEqual(ctx.exception.code, "EMPTY_STREAM")
        with self.assertRaises(sd.ValidationError) as ctx:
            sd.analyze_returns([0.1], baseline_returns="abc")
        self.assertEqual(ctx.exception.code, "INVALID_TYPE")
        with self.assertRaises(sd.ValidationError) as ctx:
            sd.analyze_returns([0.1], baseline_returns=[-1.0])
        self.assertEqual(ctx.exception.code, "INVALID_RETURN")

    def test_returns_accept_tuple_and_integer_elements(self) -> None:
        report = sd.analyze_returns(
            (0, 1), params=_loose_params(window=1, min_periods=1, baseline_periods=1)
        )
        self.assertEqual(report.metrics["observation_count"], 2)
        self.assertEqual(report.metrics["rolling_mean_return"], 1.0)
        self.assertEqual(report.metrics["rolling_win_rate"], 1.0)
        self.assertEqual(report.metrics["reference_mean"], 0.0)
        self.assertEqual(report.metrics["ewma_gap"], 1.0)
        self.assertEqual(report.classification, sd.HEALTHY)


class TestParameterValidation(unittest.TestCase):
    def test_invalid_integer_parameters(self) -> None:
        for field in ("window", "min_periods", "baseline_periods"):
            for bad in (0, -1, -100):
                with self.subTest(field=field, bad=bad):
                    with self.assertRaises(sd.ParameterError) as ctx:
                        sd.DeteriorationParams(**{field: bad})
                    self.assertEqual(ctx.exception.code, "PARAM_RANGE")
            for bad in (True, 3.0, "3", None):
                with self.subTest(field=field, bad=bad):
                    with self.assertRaises(sd.ParameterError) as ctx:
                        sd.DeteriorationParams(**{field: bad})
                    self.assertEqual(ctx.exception.code, "PARAM_TYPE")

    def test_non_finite_float_parameters_rejected(self) -> None:
        float_fields = (
            "ewma_gap_watch",
            "ewma_gap_deteriorating",
            "max_drawdown_watch",
            "max_drawdown_deteriorating",
            "win_rate_watch",
            "win_rate_deteriorating",
            "rolling_mean_watch",
            "rolling_mean_deteriorating",
            "ph_delta",
            "ph_threshold",
            "cusum_drift",
            "cusum_threshold",
        )
        for field in float_fields:
            for bad in (float("nan"), float("inf"), float("-inf")):
                with self.subTest(field=field, bad=bad):
                    with self.assertRaises(sd.ParameterError) as ctx:
                        sd.DeteriorationParams(**{field: bad})
                    self.assertEqual(ctx.exception.code, "PARAM_RANGE")
            with self.assertRaises(sd.ParameterError) as ctx:
                sd.DeteriorationParams(**{field: True})
            self.assertEqual(ctx.exception.code, "PARAM_TYPE")

    def test_parameter_ranges(self) -> None:
        bad_cases = [
            {"ph_delta": -0.001},
            {"ph_threshold": 0.0},
            {"ph_threshold": -1.0},
            {"cusum_drift": -0.001},
            {"cusum_threshold": 0.0},
            {"cusum_threshold": -1.0},
            {"max_drawdown_watch": -0.01},
            {"max_drawdown_deteriorating": 1.01},
            {"win_rate_watch": -0.01},
            {"win_rate_deteriorating": 1.01},
        ]
        for overrides in bad_cases:
            with self.subTest(overrides=overrides):
                with self.assertRaises(sd.ParameterError) as ctx:
                    sd.DeteriorationParams(**overrides)
                self.assertEqual(ctx.exception.code, "PARAM_RANGE")

    def test_inverted_threshold_pairs_rejected(self) -> None:
        order_cases = [
            {"max_drawdown_watch": 0.5, "max_drawdown_deteriorating": 0.25},
            {"win_rate_watch": 0.2, "win_rate_deteriorating": 0.3},
            {"rolling_mean_watch": -0.01, "rolling_mean_deteriorating": 0.0},
            {"ewma_gap_watch": -0.02, "ewma_gap_deteriorating": -0.01},
        ]
        for overrides in order_cases:
            with self.subTest(overrides=overrides):
                with self.assertRaises(sd.ParameterError) as ctx:
                    sd.DeteriorationParams(**overrides)
                self.assertEqual(ctx.exception.code, "PARAM_ORDER")

    def test_equal_threshold_pairs_allowed_and_boundary_drifts(self) -> None:
        params = sd.DeteriorationParams(
            max_drawdown_watch=0.25,
            max_drawdown_deteriorating=0.25,
            win_rate_watch=0.5,
            win_rate_deteriorating=0.5,
            rolling_mean_watch=0.0,
            rolling_mean_deteriorating=0.0,
            ewma_gap_watch=-0.25,
            ewma_gap_deteriorating=-0.25,
            ph_delta=0.0,
            cusum_drift=0.0,
        )
        self.assertEqual(params.ph_delta, 0.0)
        self.assertEqual(params.cusum_drift, 0.0)

    def test_from_mapping_strict_keys_and_normalization(self) -> None:
        params = sd.DeteriorationParams.from_mapping(
            {"window": 4, "ph_delta": 0, "ph_threshold": 2}
        )
        normalized = params.to_dict()
        self.assertEqual(normalized["window"], 4)
        self.assertIsInstance(normalized["window"], int)
        self.assertEqual(normalized["ph_delta"], 0.0)
        self.assertIsInstance(normalized["ph_delta"], float)
        self.assertEqual(normalized["ph_threshold"], 2.0)

        with self.assertRaises(sd.ParameterError) as ctx:
            sd.DeteriorationParams.from_mapping({"bogus": 1})
        self.assertEqual(ctx.exception.code, "PARAM_UNKNOWN_KEY")
        with self.assertRaises(sd.ParameterError) as ctx:
            sd.DeteriorationParams.from_mapping(5)
        self.assertEqual(ctx.exception.code, "PARAM_TYPE")
        with self.assertRaises(sd.ParameterError) as ctx:
            sd.DeteriorationParams.from_mapping({"window": 3.0})
        self.assertEqual(ctx.exception.code, "PARAM_TYPE")

    def test_analyze_rejects_wrong_params_type(self) -> None:
        for bad in ({}, 3, "params"):
            with self.subTest(bad=bad):
                with self.assertRaises(sd.ParameterError) as ctx:
                    sd.analyze_returns([0.1, 0.2], params=bad)  # type: ignore[arg-type]
                self.assertEqual(ctx.exception.code, "PARAM_TYPE")


class TestPaiseConversions(unittest.TestCase):
    def test_equity_returns_hand_computed(self) -> None:
        # 1000 -> 1100 is +0.1; 1100 -> 990 is -110/1100 = -0.1.
        returns = sd.returns_from_equity_paise([1000, 1100, 990])
        self.assertEqual(returns, [0.1, -0.1])

    def test_equity_validation(self) -> None:
        with self.assertRaises(sd.ValidationError) as ctx:
            sd.returns_from_equity_paise([])
        self.assertEqual(ctx.exception.code, "EMPTY_STREAM")
        with self.assertRaises(sd.ValidationError) as ctx:
            sd.returns_from_equity_paise("1000")
        self.assertEqual(ctx.exception.code, "INVALID_TYPE")
        with self.assertRaises(sd.ValidationError) as ctx:
            sd.returns_from_equity_paise([1000, 1000.0])
        self.assertEqual(ctx.exception.code, "INVALID_TYPE")
        with self.assertRaises(sd.ValidationError) as ctx:
            sd.returns_from_equity_paise([1000, True])
        self.assertEqual(ctx.exception.code, "INVALID_TYPE")
        with self.assertRaises(sd.ValidationError) as ctx:
            sd.returns_from_equity_paise([1000, 0])
        self.assertEqual(ctx.exception.code, "NON_POSITIVE_EQUITY")
        with self.assertRaises(sd.ValidationError) as ctx:
            sd.returns_from_equity_paise([-1000, 1100])
        self.assertEqual(ctx.exception.code, "NON_POSITIVE_EQUITY")
        with self.assertRaises(sd.ValidationError) as ctx:
            sd.returns_from_equity_paise([1000])
        self.assertEqual(ctx.exception.code, "INSUFFICIENT_EQUITY_POINTS")

    def test_pnl_returns_hand_computed(self) -> None:
        # start=1000: r1=100/1000=0.1, E1=1100; r2=-50/1100, E2=1050;
        # r3=0/1050=0.0.
        returns = sd.returns_from_pnl_paise([100, -50, 0], 1000)
        self.assertEqual(returns[0], 0.1)
        self.assertEqual(returns[1], -50 / 1100)
        self.assertEqual(returns[2], 0.0)

    def test_pnl_validation(self) -> None:
        for bad_start in (0, -5):
            with self.assertRaises(sd.ValidationError) as ctx:
                sd.returns_from_pnl_paise([10], bad_start)
            self.assertEqual(ctx.exception.code, "NON_POSITIVE_EQUITY")
        for bad_start in (1000.0, True, "1000"):
            with self.assertRaises(sd.ValidationError) as ctx:
                sd.returns_from_pnl_paise([10], bad_start)  # type: ignore[arg-type]
            self.assertEqual(ctx.exception.code, "INVALID_TYPE")
        with self.assertRaises(sd.ValidationError) as ctx:
            sd.returns_from_pnl_paise([], 1000)
        self.assertEqual(ctx.exception.code, "EMPTY_STREAM")
        with self.assertRaises(sd.ValidationError) as ctx:
            sd.returns_from_pnl_paise("100", 1000)
        self.assertEqual(ctx.exception.code, "INVALID_TYPE")
        with self.assertRaises(sd.ValidationError) as ctx:
            sd.returns_from_pnl_paise([10.0], 1000)
        self.assertEqual(ctx.exception.code, "INVALID_TYPE")
        with self.assertRaises(sd.ValidationError) as ctx:
            sd.returns_from_pnl_paise([-1000], 1000)
        self.assertEqual(ctx.exception.code, "NON_POSITIVE_EQUITY")
        with self.assertRaises(sd.ValidationError) as ctx:
            sd.returns_from_pnl_paise([-600, -500], 1000)
        self.assertEqual(ctx.exception.code, "NON_POSITIVE_EQUITY")

    def test_analyze_equity_paise_classifies_constant_growth(self) -> None:
        # 10% growth each period: 100000 -> 110000 -> ... -> 161051.
        equity = [100000, 110000, 121000, 133100, 146410, 161051]
        params = _loose_params(
            window=3, min_periods=2, baseline_periods=1, ph_delta=0.0, cusum_drift=0.0
        )
        report = sd.analyze_equity_paise(equity, params=params)
        self.assertEqual(report.classification, sd.HEALTHY)
        self.assertEqual(report.metrics["observation_count"], 5)
        self.assertEqual(report.metrics["detection_observation_count"], 4)
        self.assertAlmostEqual(report.metrics["reference_mean"], 0.1, places=12)
        self.assertAlmostEqual(report.metrics["ewma_gap"], 0.0, places=12)

    def test_analyze_pnl_paise_classifies_positive_pnl(self) -> None:
        # start 100000, +10000 each period -> positive returns near 0.1.
        params = _loose_params(
            window=3, min_periods=2, baseline_periods=1, ph_delta=0.0, cusum_drift=0.0
        )
        report = sd.analyze_pnl_paise(
            [10000, 10000, 10000, 10000], 100000, params=params
        )
        self.assertEqual(report.classification, sd.HEALTHY)
        self.assertEqual(report.metrics["observation_count"], 4)
        self.assertEqual(report.metrics["rolling_win_rate"], 1.0)
        self.assertAlmostEqual(report.metrics["reference_mean"], 0.1, places=12)

    def test_pnl_baseline_starting_equity_contract(self) -> None:
        with self.assertRaises(sd.ValidationError) as ctx:
            sd.analyze_pnl_paise(
                [100], 1000, baseline_pnl_paise=[50], baseline_starting_equity_paise=None
            )
        self.assertEqual(ctx.exception.code, "MISSING_BASELINE_STARTING_EQUITY")
        with self.assertRaises(sd.ValidationError) as ctx:
            sd.analyze_pnl_paise(
                [100], 1000, baseline_starting_equity_paise=1000
            )
        self.assertEqual(ctx.exception.code, "UNEXPECTED_BASELINE_STARTING_EQUITY")
        with self.assertRaises(sd.ValidationError) as ctx:
            sd.analyze_pnl_paise(
                [100],
                1000,
                baseline_pnl_paise=[50],
                baseline_starting_equity_paise=0,
            )
        self.assertEqual(ctx.exception.code, "NON_POSITIVE_EQUITY")


class TestHandComputedMetrics(unittest.TestCase):
    def test_internal_reference_full_hand_computed(self) -> None:
        # returns = [0.5, 0.5, 0.0, -0.25, -0.5, -0.75]
        # baseline_periods=2 -> prefix [0.5, 0.5] -> mu_ref = 0.5.
        # detection d = [0.0, -0.25, -0.5, -0.75] (T=4).
        # PH increments d - 0.5 + 0.25 = d - 0.25 = [-0.25, -0.5, -0.75, -1.0]
        #   S = [-0.25, -0.75, -1.5, -2.5]; M = 0; PH = [0.25, 0.75, 1.5, 2.5].
        #   First t with PH >= 1.0 is t=3; max = final = 2.5.
        # CUSUM increments 0.5 - 0.25 - d = [0.25, 0.5, 0.75, 1.0]
        #   C = [0.25, 0.75, 1.5, 2.5]; alarm at t=3; max = final = 2.5.
        # EWMA alpha = 2/(3+1) = 0.5.
        #   returns EWMA: 0.5, 0.5, 0.25, 0.0, -0.25, -0.5.
        #   gaps = d - 0.5 = [-0.5, -0.75, -1.0, -1.25]
        #   gap EWMA: -0.5, -0.625, -0.8125, -1.03125.
        # Tail window 3 = [-0.25, -0.5, -0.75]:
        #   mean = -1.5/3 = -0.5; wins = 0 -> win rate 0.0.
        #   path = 1 -> 0.75 -> 0.375 -> 0.09375:
        #   cum return = 0.09375 - 1 = -0.90625; mdd = 1 - 0.09375 = 0.90625.
        params = sd.DeteriorationParams(
            window=3,
            min_periods=2,
            baseline_periods=2,
            ewma_gap_watch=-10.0,
            ewma_gap_deteriorating=-10.0,
            max_drawdown_watch=1.0,
            max_drawdown_deteriorating=1.0,
            win_rate_watch=0.0,
            win_rate_deteriorating=0.0,
            rolling_mean_watch=-10.0,
            rolling_mean_deteriorating=-10.0,
            ph_delta=0.25,
            ph_threshold=1.0,
            cusum_drift=0.25,
            cusum_threshold=1.0,
        )
        report = sd.analyze_returns(
            [0.5, 0.5, 0.0, -0.25, -0.5, -0.75], params=params
        )
        metrics = report.metrics
        self.assertEqual(metrics["observation_count"], 6)
        self.assertEqual(metrics["window"], 3)
        self.assertEqual(metrics["rolling_window_length"], 3)
        self.assertEqual(metrics["rolling_mean_return"], -0.5)
        self.assertEqual(metrics["rolling_win_rate"], 0.0)
        self.assertEqual(metrics["rolling_cumulative_return"], -0.90625)
        self.assertEqual(metrics["rolling_max_drawdown"], 0.90625)
        self.assertEqual(metrics["ewma_alpha"], 0.5)
        self.assertEqual(metrics["ewma_mean_return"], -0.5)
        self.assertEqual(metrics["baseline_mode"], "INTERNAL_REFERENCE")
        self.assertEqual(metrics["detection_observation_count"], 4)
        self.assertEqual(metrics["reference_mean"], 0.5)
        self.assertEqual(metrics["ewma_gap"], -1.03125)
        self.assertEqual(metrics["page_hinkley_max_statistic"], 2.5)
        self.assertEqual(metrics["page_hinkley_final_statistic"], 2.5)
        self.assertEqual(metrics["page_hinkley_alarm_period"], 3)
        self.assertEqual(metrics["cusum_max_statistic"], 2.5)
        self.assertEqual(metrics["cusum_final_statistic"], 2.5)
        self.assertEqual(metrics["cusum_alarm_period"], 3)

        self.assertEqual(report.classification, sd.DETERIORATING)
        self.assertEqual(report.severity_rank, 3)
        self.assertEqual(report.risk_throttle, 0.0)
        self.assertEqual(
            [r.code for r in report.reasons],
            ["PAGE_HINKLEY_ALARM", "CUSUM_ALARM"],
        )
        first = report.reasons[0].to_dict()
        self.assertEqual(
            first,
            {
                "code": "PAGE_HINKLEY_ALARM",
                "severity": "DETERIORATING",
                "comparator": ">=",
                "observed": 2.5,
                "threshold": 1.0,
            },
        )
        self.assertEqual(report.mode, "SIMULATION_ONLY")
        self.assertTrue(report.advisory_only)

    def test_external_baseline_hand_computed(self) -> None:
        # returns = [0.25, 0.5, 0.0], baseline = [0.25, 0.25, 0.25].
        # d = [0.0, 0.25, -0.25], mu_ref = 0.0, gaps identical.
        # alpha = 0.5: ewma_gap: 0.0 -> 0.125 -> -0.0625.
        # returns EWMA: 0.25 -> 0.375 -> 0.1875.
        # tail = all 3: mean = 0.75/3 = 0.25; wins: 0.25, 0.5 (0.0 not a win)
        #   -> 2/3. path 1 -> 1.25 -> 1.875 -> 1.875: cum = 0.875, mdd = 0.
        params = _loose_params(window=3, min_periods=3, baseline_periods=1)
        report = sd.analyze_returns(
            [0.25, 0.5, 0.0],
            baseline_returns=[0.25, 0.25, 0.25],
            params=params,
        )
        metrics = report.metrics
        self.assertEqual(metrics["baseline_mode"], "EXTERNAL")
        self.assertEqual(metrics["detection_observation_count"], 3)
        self.assertEqual(metrics["reference_mean"], 0.0)
        self.assertEqual(metrics["rolling_mean_return"], 0.25)
        self.assertEqual(metrics["rolling_win_rate"], 2 / 3)
        self.assertEqual(metrics["rolling_cumulative_return"], 0.875)
        self.assertEqual(metrics["rolling_max_drawdown"], 0.0)
        self.assertEqual(metrics["ewma_mean_return"], 0.1875)
        self.assertEqual(metrics["ewma_gap"], -0.0625)
        self.assertEqual(metrics["page_hinkley_max_statistic"], 0.0)
        self.assertIsNone(metrics["page_hinkley_alarm_period"])
        self.assertEqual(metrics["cusum_max_statistic"], 0.0)
        self.assertIsNone(metrics["cusum_alarm_period"])
        self.assertEqual(report.classification, sd.HEALTHY)
        self.assertEqual(
            [r.to_dict() for r in report.reasons],
            [
                {
                    "code": "NO_DETERIORATION_SIGNAL",
                    "severity": "HEALTHY",
                    "comparator": "==",
                    "observed": 0,
                    "threshold": 0,
                }
            ],
        )

    def test_external_baseline_tail_alignment(self) -> None:
        # returns = [0.5, 0.5, 0.25, -0.25], baseline = [0.25, 0.0] (length 2).
        # Sharp edge (agents/strategy_deterioration.py:733): tail alignment
        # keeps strategy last 2 = [0.25, -0.25], baseline [0.25, 0.0], so the
        # first two strategy periods are dropped: d = [0.0, -0.25].
        # alpha = 2/(2+1) = 2/3: ewma_gap = (2/3)*(-0.25) + (1/3)*0 = -1/6.
        # Strategy tail (last 2) = [0.25, -0.25]: mean = 0.0; wins = 1 -> 0.5;
        # path 1 -> 1.25 -> 0.9375; cum = -0.0625;
        # mdd = (1.25 - 0.9375)/1.25 = 0.25.
        report = sd.analyze_returns(
            [0.5, 0.5, 0.25, -0.25],
            baseline_returns=[0.25, 0.0],
            params=_loose_params(window=2, min_periods=2),
        )
        metrics = report.metrics
        self.assertEqual(metrics["detection_observation_count"], 2)
        self.assertEqual(metrics["reference_mean"], 0.0)
        self.assertAlmostEqual(metrics["ewma_gap"], -1.0 / 6.0, places=15)
        self.assertEqual(metrics["rolling_mean_return"], 0.0)
        self.assertEqual(metrics["rolling_win_rate"], 0.5)
        self.assertEqual(metrics["rolling_cumulative_return"], -0.0625)
        self.assertEqual(metrics["rolling_max_drawdown"], 0.25)
        self.assertEqual(report.classification, sd.HEALTHY)

    def test_internal_prefix_is_excluded_from_detection(self) -> None:
        # Sharp edge (agents/strategy_deterioration.py:764,765,767): the
        # internal reference prefix is in-sample and excluded from detection.
        report = sd.analyze_returns(
            [0.4, 0.6, 0.0, 0.0],
            params=_loose_params(
                window=2, min_periods=2, baseline_periods=2
            ),
        )
        self.assertEqual(report.metrics["baseline_mode"], "INTERNAL_REFERENCE")
        self.assertEqual(report.metrics["reference_mean"], 0.5)
        self.assertEqual(report.metrics["detection_observation_count"], 2)
        # d = [0.0, 0.0], gap = [-0.5, -0.5], alpha = 2/3.
        self.assertAlmostEqual(
            report.metrics["ewma_gap"],
            _ewma_closed_form([-0.5, -0.5], Fraction(2, 3)),
            places=15,
        )
        # PH/CUSUM rules are disabled via loose drift (ph_delta=10/cusum_drift=10),
        # so gap = -0.5 <= -10 is false -> HEALTHY.
        self.assertEqual(report.metrics["page_hinkley_max_statistic"], 0.0)
        self.assertEqual(report.metrics["cusum_max_statistic"], 0.0)
        self.assertEqual(report.classification, sd.HEALTHY)


class TestBoundarySemantics(unittest.TestCase):
    def test_page_hinkley_equality_triggers_alarm(self) -> None:
        # returns = [0.0, -0.5, -0.5, -0.5, -0.5]: prefix [0.0] -> mu_ref = 0.
        # d = [-0.5]*4; ph_delta=0.25 -> increments -0.25 each.
        # S = [-0.25, -0.5, -0.75, -1.0]; M = 0; PH = [0.25, 0.5, 0.75, 1.0].
        # Sharp edge (agents/strategy_deterioration.py:676): comparator is >=,
        # so PH == 1.0 triggers at t=4, while 1.0000001 does not.
        at = sd.analyze_returns(
            [0.0, -0.5, -0.5, -0.5, -0.5],
            params=_loose_params(
                window=3,
                min_periods=2,
                baseline_periods=1,
                ph_delta=0.25,
                ph_threshold=1.0,
                cusum_drift=10.0,
            ),
        )
        self.assertEqual(at.classification, sd.DETERIORATING)
        self.assertEqual([r.code for r in at.reasons], ["PAGE_HINKLEY_ALARM"])
        self.assertEqual(at.metrics["page_hinkley_max_statistic"], 1.0)
        self.assertEqual(at.metrics["page_hinkley_final_statistic"], 1.0)
        self.assertEqual(at.metrics["page_hinkley_alarm_period"], 4)
        self.assertEqual(at.reasons[0].observed, 1.0)
        self.assertEqual(at.reasons[0].threshold, 1.0)

        below = sd.analyze_returns(
            [0.0, -0.5, -0.5, -0.5, -0.5],
            params=_loose_params(
                window=3,
                min_periods=2,
                baseline_periods=1,
                ph_delta=0.25,
                ph_threshold=1.0000001,
                cusum_drift=10.0,
            ),
        )
        self.assertEqual(below.classification, sd.HEALTHY)
        self.assertEqual(below.metrics["page_hinkley_max_statistic"], 1.0)
        self.assertIsNone(below.metrics["page_hinkley_alarm_period"])

    def test_cusum_equality_triggers_alarm(self) -> None:
        # Same stream, cusum_drift=0.25 -> increments 0.25 each.
        # C = [0.25, 0.5, 0.75, 1.0]; sharp edge
        # (agents/strategy_deterioration.py:696): C == threshold triggers.
        at = sd.analyze_returns(
            [0.0, -0.5, -0.5, -0.5, -0.5],
            params=_loose_params(
                window=3,
                min_periods=2,
                baseline_periods=1,
                ph_delta=10.0,
                cusum_drift=0.25,
                cusum_threshold=1.0,
            ),
        )
        self.assertEqual(at.classification, sd.DETERIORATING)
        self.assertEqual([r.code for r in at.reasons], ["CUSUM_ALARM"])
        self.assertEqual(at.metrics["cusum_max_statistic"], 1.0)
        self.assertEqual(at.metrics["cusum_final_statistic"], 1.0)
        self.assertEqual(at.metrics["cusum_alarm_period"], 4)

        below = sd.analyze_returns(
            [0.0, -0.5, -0.5, -0.5, -0.5],
            params=_loose_params(
                window=3,
                min_periods=2,
                baseline_periods=1,
                ph_delta=10.0,
                cusum_drift=0.25,
                cusum_threshold=1.0000001,
            ),
        )
        self.assertEqual(below.classification, sd.HEALTHY)
        self.assertEqual(below.metrics["cusum_max_statistic"], 1.0)
        self.assertIsNone(below.metrics["cusum_alarm_period"])

    def test_drawdown_threshold_equality_triggers(self) -> None:
        # returns = [0.0, 0.5, 0.0, -0.25], window=2 -> tail [0.0, -0.25].
        # Sharp edge (agents/strategy_deterioration.py:641-642): path and peak
        # both start at 1.0, giving 1.0 -> 1.0 -> 0.75, so mdd = 0.25 exactly.
        returns = [0.0, 0.5, 0.0, -0.25]
        base = dict(window=2, min_periods=2, baseline_periods=1, ph_delta=10.0, cusum_drift=10.0)

        watch_at = sd.analyze_returns(
            returns,
            params=_loose_params(
                **base, max_drawdown_watch=0.25, max_drawdown_deteriorating=0.5
            ),
        )
        self.assertEqual(watch_at.metrics["rolling_max_drawdown"], 0.25)
        self.assertEqual(watch_at.classification, sd.WATCH)
        self.assertEqual([r.code for r in watch_at.reasons], ["DRAWDOWN_WATCH"])
        self.assertEqual(watch_at.risk_throttle, 0.25)

        watch_above = sd.analyze_returns(
            returns,
            params=_loose_params(
                **base, max_drawdown_watch=0.2500001, max_drawdown_deteriorating=0.5
            ),
        )
        self.assertEqual(watch_above.classification, sd.HEALTHY)

        det_at = sd.analyze_returns(
            returns,
            params=_loose_params(
                **base, max_drawdown_watch=0.25, max_drawdown_deteriorating=0.25
            ),
        )
        self.assertEqual(det_at.classification, sd.DETERIORATING)
        # Sharp edge (agents/strategy_deterioration.py:930): DETERIORATING
        # results also expose the milder WATCH evidence.
        self.assertEqual(
            [r.code for r in det_at.reasons],
            ["DRAWDOWN_DETERIORATING", "DRAWDOWN_WATCH"],
        )

        watch_only = sd.analyze_returns(
            returns,
            params=_loose_params(
                **base, max_drawdown_watch=0.1, max_drawdown_deteriorating=0.2500001
            ),
        )
        self.assertEqual(watch_only.classification, sd.WATCH)
        self.assertEqual([r.code for r in watch_only.reasons], ["DRAWDOWN_WATCH"])

    def test_win_rate_strict_less_than_semantics(self) -> None:
        # returns = [0.125, 0.125, 0.125, 0.0, -0.125], window=4:
        # tail [0.125, 0.125, 0.0, -0.125] -> 2 wins of 4 = 0.50.
        # 0.0 is a tie and counts as a non-win (line 639).
        returns = [0.125, 0.125, 0.125, 0.0, -0.125]
        base = dict(window=4, min_periods=2, baseline_periods=1, ph_delta=10.0, cusum_drift=10.0)

        at = sd.analyze_returns(
            returns,
            params=_loose_params(
                **base, win_rate_watch=0.5, win_rate_deteriorating=0.25
            ),
        )
        # Sharp edge (agents/strategy_deterioration.py:906): strict '<' means
        # win_rate == threshold does NOT trigger.
        self.assertEqual(at.metrics["rolling_win_rate"], 0.5)
        self.assertEqual(at.classification, sd.HEALTHY)

        just_below = sd.analyze_returns(
            returns,
            params=_loose_params(
                **base, win_rate_watch=0.5000001, win_rate_deteriorating=0.25
            ),
        )
        self.assertEqual(just_below.classification, sd.WATCH)
        self.assertEqual([r.code for r in just_below.reasons], ["WIN_RATE_WATCH"])

        det = sd.analyze_returns(
            returns,
            params=_loose_params(
                **base, win_rate_watch=0.5000001, win_rate_deteriorating=0.5000001
            ),
        )
        self.assertEqual(det.classification, sd.DETERIORATING)
        self.assertEqual(
            [r.code for r in det.reasons],
            ["WIN_RATE_DETERIORATING", "WIN_RATE_WATCH"],
        )

    def test_rolling_mean_strict_less_than_semantics(self) -> None:
        # returns = [0.5, -0.25, -0.25, -0.25], window=3 -> tail all -0.25:
        # mean = -0.75/3 = -0.25 exactly; wins = 0.
        returns = [0.5, -0.25, -0.25, -0.25]
        base = dict(window=3, min_periods=2, baseline_periods=1, ph_delta=10.0, cusum_drift=10.0)

        at = sd.analyze_returns(
            returns,
            params=_loose_params(
                **base, rolling_mean_watch=-0.25, rolling_mean_deteriorating=-0.25
            ),
        )
        # Sharp edge (agents/strategy_deterioration.py:855,896): strict '<'
        # means mean == threshold does NOT trigger.
        self.assertEqual(at.metrics["rolling_mean_return"], -0.25)
        self.assertEqual(at.classification, sd.HEALTHY)

        watch = sd.analyze_returns(
            returns,
            params=_loose_params(
                **base, rolling_mean_watch=-0.125, rolling_mean_deteriorating=-0.5
            ),
        )
        self.assertEqual(watch.classification, sd.WATCH)
        self.assertEqual([r.code for r in watch.reasons], ["ROLLING_MEAN_WATCH"])

        det = sd.analyze_returns(
            returns,
            params=_loose_params(
                **base, rolling_mean_watch=-0.125, rolling_mean_deteriorating=-0.125
            ),
        )
        self.assertEqual(det.classification, sd.DETERIORATING)
        self.assertEqual(
            [r.code for r in det.reasons],
            ["ROLLING_MEAN_DETERIORATING", "ROLLING_MEAN_WATCH"],
        )

    def test_ewma_gap_less_or_equal_semantics(self) -> None:
        # returns = [-0.25]*4, baseline = [0.0]*4 -> d = gap = [-0.25]*4,
        # alpha = 0.5 -> ewma_gap = -0.25 exactly.
        returns = [-0.25, -0.25, -0.25, -0.25]
        baseline = [0.0, 0.0, 0.0, 0.0]
        base = dict(
            window=3,
            min_periods=2,
            baseline_periods=1,
            ph_delta=10.0,
            cusum_drift=10.0,
            rolling_mean_watch=-10.0,
            rolling_mean_deteriorating=-10.0,
            win_rate_watch=0.0,
            win_rate_deteriorating=0.0,
            max_drawdown_watch=1.0,
            max_drawdown_deteriorating=1.0,
        )

        at = sd.analyze_returns(
            returns,
            baseline_returns=baseline,
            params=_loose_params(
                **base, ewma_gap_watch=-0.25, ewma_gap_deteriorating=-0.5
            ),
        )
        # Sharp edge (agents/strategy_deterioration.py:916): comparator is
        # '<=', so gap == watch threshold triggers at equality.
        self.assertEqual(at.metrics["ewma_gap"], -0.25)
        self.assertEqual(at.classification, sd.WATCH)
        self.assertEqual([r.code for r in at.reasons], ["EWMA_GAP_WATCH"])

        above = sd.analyze_returns(
            returns,
            baseline_returns=baseline,
            params=_loose_params(
                **base, ewma_gap_watch=-0.2500001, ewma_gap_deteriorating=-0.5
            ),
        )
        self.assertEqual(above.classification, sd.HEALTHY)

        det = sd.analyze_returns(
            returns,
            baseline_returns=baseline,
            params=_loose_params(
                **base, ewma_gap_watch=-0.25, ewma_gap_deteriorating=-0.25
            ),
        )
        self.assertEqual(det.classification, sd.DETERIORATING)
        self.assertEqual(
            [r.code for r in det.reasons],
            ["EWMA_GAP_DETERIORATING", "EWMA_GAP_WATCH"],
        )


class TestInsufficientData(unittest.TestCase):
    def test_default_warmup_requires_baseline_plus_min_periods(self) -> None:
        # Defaults: baseline_periods=10, min_periods=20 -> internal detection
        # needs n - 10 >= 20, i.e. n >= 30. Sharp edge
        # (agents/strategy_deterioration.py:774,784,940): 29 observations fail
        # closed, 30 observations are sufficient.
        insufficient = sd.analyze_returns([0.01] * 29)
        self.assertEqual(insufficient.classification, sd.INSUFFICIENT_DATA)
        self.assertEqual(
            [r.code for r in insufficient.reasons], ["INSUFFICIENT_DETECTION_PERIODS"]
        )
        reason = insufficient.reasons[0].to_dict()
        self.assertEqual(
            reason,
            {
                "code": "INSUFFICIENT_DETECTION_PERIODS",
                "severity": "INSUFFICIENT_DATA",
                "comparator": "<",
                "observed": 19,
                "threshold": 20,
            },
        )
        self.assertEqual(insufficient.severity_rank, 1)
        self.assertEqual(insufficient.risk_throttle, 0.5)
        # Detection statistics are not evaluated in the insufficient state.
        self.assertIsNone(insufficient.metrics["page_hinkley_max_statistic"])
        self.assertIsNone(insufficient.metrics["cusum_max_statistic"])
        self.assertIsNone(insufficient.metrics["page_hinkley_alarm_period"])
        self.assertIsNone(insufficient.metrics["cusum_alarm_period"])
        # Rolling metrics and ewma gap are still reported descriptively.
        self.assertEqual(insufficient.metrics["rolling_mean_return"], 0.01)
        self.assertEqual(insufficient.metrics["ewma_gap"], 0.0)
        self.assertEqual(insufficient.metrics["detection_observation_count"], 19)

        sufficient = sd.analyze_returns([0.01] * 30)
        self.assertEqual(sufficient.classification, sd.HEALTHY)
        self.assertEqual(sufficient.metrics["detection_observation_count"], 20)
        self.assertEqual(sufficient.metrics["page_hinkley_max_statistic"], 0.0)

    def test_internal_total_below_min_periods(self) -> None:
        report = sd.analyze_returns([0.5] * 10)
        self.assertEqual(report.classification, sd.INSUFFICIENT_DATA)
        codes = [r.code for r in report.reasons]
        self.assertIn("INSUFFICIENT_PERIODS", codes)
        self.assertIn("INSUFFICIENT_DETECTION_PERIODS", codes)
        period_reason = report.reasons[codes.index("INSUFFICIENT_PERIODS")]
        self.assertEqual(period_reason.observed, 10)
        self.assertEqual(period_reason.threshold, 20)
        # Even strongly positive-looking data never yields HEALTHY when short.
        self.assertEqual(report.risk_throttle, 0.5)

    def test_external_baseline_insufficient_overlap(self) -> None:
        # returns len 4 (>= min_periods 3), baseline len 2 -> overlap m=2 < 3.
        report = sd.analyze_returns(
            [0.25, 0.5, 0.0, 0.25],
            baseline_returns=[0.25, 0.25],
            params=sd.DeteriorationParams(
                window=3,
                min_periods=3,
                baseline_periods=1,
                ph_delta=10.0,
                cusum_drift=10.0,
            ),
        )
        self.assertEqual(report.classification, sd.INSUFFICIENT_DATA)
        self.assertEqual(
            [r.code for r in report.reasons], ["INSUFFICIENT_BASELINE_PERIODS"]
        )
        self.assertEqual(report.reasons[0].observed, 2)
        self.assertEqual(report.reasons[0].threshold, 3)
        self.assertEqual(report.metrics["detection_observation_count"], 2)
        # Tail-aligned overlap: strategy last 2 = [0.0, 0.25], baseline
        # [0.25, 0.25] -> gaps [-0.25, 0.0]; alpha = 0.5 -> ewma = -0.125.
        self.assertEqual(report.metrics["ewma_gap"], -0.125)
        self.assertIsNone(report.metrics["page_hinkley_final_statistic"])
        self.assertIsNone(report.metrics["cusum_final_statistic"])
        self.assertEqual(report.risk_throttle, 0.5)
        self.assertEqual(report.severity_rank, 1)

    def test_external_both_periods_and_baseline_insufficient(self) -> None:
        report = sd.analyze_returns(
            [0.1, 0.2],
            baseline_returns=[0.0, 0.0],
            params=sd.DeteriorationParams(window=2, min_periods=5, baseline_periods=1),
        )
        self.assertEqual(report.classification, sd.INSUFFICIENT_DATA)
        self.assertEqual(
            [r.code for r in report.reasons],
            ["INSUFFICIENT_PERIODS", "INSUFFICIENT_BASELINE_PERIODS"],
        )
        self.assertEqual([r.observed for r in report.reasons], [2, 2])
        self.assertEqual([r.threshold for r in report.reasons], [5, 5])

    def test_internal_no_detection_series_when_baseline_longer(self) -> None:
        # n=2 <= baseline_periods=5 -> detection count 0, ewma_gap None.
        report = sd.analyze_returns(
            [0.25, 0.5],
            params=sd.DeteriorationParams(
                window=2, min_periods=3, baseline_periods=5
            ),
        )
        self.assertEqual(report.classification, sd.INSUFFICIENT_DATA)
        self.assertEqual(report.metrics["detection_observation_count"], 0)
        self.assertIsNone(report.metrics["ewma_gap"])
        self.assertIsNone(report.metrics["page_hinkley_max_statistic"])
        self.assertEqual(
            [r.code for r in report.reasons],
            ["INSUFFICIENT_PERIODS", "INSUFFICIENT_DETECTION_PERIODS"],
        )
        self.assertEqual([r.observed for r in report.reasons], [2, 0])
        self.assertEqual([r.threshold for r in report.reasons], [3, 3])
        # Reference mean computed from the available prefix [0.25, 0.5].
        self.assertEqual(report.metrics["reference_mean"], 0.375)
        self.assertEqual(report.risk_throttle, 0.5)

    def test_insufficient_single_period_never_healthy(self) -> None:
        report = sd.analyze_returns([0.5])
        self.assertEqual(report.classification, sd.INSUFFICIENT_DATA)
        self.assertNotIn(
            report.classification, (sd.HEALTHY, sd.WATCH, sd.DETERIORATING)
        )
        self.assertTrue(report.reasons)
        self.assertEqual(report.risk_throttle, 0.5)
        self.assertEqual(report.metrics["observation_count"], 1)
        self.assertIsNone(report.metrics["ewma_gap"])


class TestDefaultClassifications(unittest.TestCase):
    def test_default_healthy_constant_positive_returns(self) -> None:
        # 30 x +0.01: prefix mean = 0.01; detection d = 0.01 repeated so
        # PH/CUSUM increments are 0 and gap = 0.
        report = sd.analyze_returns([0.01] * 30)
        self.assertEqual(report.classification, sd.HEALTHY)
        self.assertEqual(report.severity_rank, 0)
        self.assertEqual(report.risk_throttle, 1.0)
        self.assertEqual([r.code for r in report.reasons], ["NO_DETERIORATION_SIGNAL"])
        self.assertEqual(report.metrics["rolling_mean_return"], 0.01)
        self.assertEqual(report.metrics["rolling_win_rate"], 1.0)
        self.assertEqual(report.metrics["rolling_max_drawdown"], 0.0)
        self.assertEqual(report.metrics["reference_mean"], 0.01)
        self.assertEqual(report.metrics["ewma_gap"], 0.0)
        self.assertEqual(report.metrics["page_hinkley_max_statistic"], 0.0)
        self.assertEqual(report.metrics["cusum_max_statistic"], 0.0)
        self.assertIsNone(report.metrics["page_hinkley_alarm_period"])
        self.assertIsNone(report.metrics["cusum_alarm_period"])

    def test_default_watch_via_ewma_gap_only(self) -> None:
        # First 10: +0.005 (prefix mean = 0.005). Tail 20 alternating
        # +0.003 / -0.002: win rate 10/20 = 0.5; mean = +0.0005 > 0;
        # path drifts upward -> tiny drawdown. Gaps alternate -0.002/-0.007:
        # PH max / CUSUM max = 10*0.002 + 10*0.007 = 0.09 < 0.10 (no alarm),
        # ewma gap (alpha = 2/21) settles near -0.0045 -> only EWMA_GAP_WATCH.
        returns = [0.005] * 10 + [0.003, -0.002] * 10
        report = sd.analyze_returns(returns)
        self.assertEqual(report.classification, sd.WATCH)
        self.assertEqual(report.severity_rank, 2)
        self.assertEqual(report.risk_throttle, 0.25)
        self.assertEqual([r.code for r in report.reasons], ["EWMA_GAP_WATCH"])
        self.assertEqual(report.metrics["rolling_mean_return"], 0.0005)
        self.assertEqual(report.metrics["rolling_win_rate"], 0.5)
        self.assertEqual(report.metrics["reference_mean"], 0.005)
        self.assertEqual(report.metrics["detection_observation_count"], 20)
        # Independent exact-rational closed-form EWMA over the float gaps.
        gaps = []
        for index in range(10):
            gaps.append(0.003 - 0.005)
            gaps.append(-0.002 - 0.005)
        expected_gap = _ewma_closed_form(gaps, Fraction(2, 21))
        self.assertAlmostEqual(
            report.metrics["ewma_gap"], expected_gap, places=12
        )
        self.assertLessEqual(report.metrics["ewma_gap"], -0.002)
        self.assertGreater(report.metrics["ewma_gap"], -0.01)
        self.assertAlmostEqual(
            report.metrics["page_hinkley_max_statistic"], 0.09, places=12
        )
        self.assertAlmostEqual(
            report.metrics["cusum_max_statistic"], 0.09, places=12
        )
        self.assertIsNone(report.metrics["page_hinkley_alarm_period"])
        self.assertIsNone(report.metrics["cusum_alarm_period"])

    def test_default_deteriorating_constant_negative_returns(self) -> None:
        # 30 x -0.01: reference = -0.01 so gap = 0 and PH/CUSUM = 0; the
        # rolling mean (-0.01 < -0.005) and win rate (0.0 < 0.30) trigger.
        report = sd.analyze_returns([-0.01] * 30)
        self.assertEqual(report.classification, sd.DETERIORATING)
        self.assertEqual(report.severity_rank, 3)
        self.assertEqual(report.risk_throttle, 0.0)
        self.assertEqual(
            [r.code for r in report.reasons],
            [
                "ROLLING_MEAN_DETERIORATING",
                "WIN_RATE_DETERIORATING",
                "DRAWDOWN_WATCH",
                "ROLLING_MEAN_WATCH",
                "WIN_RATE_WATCH",
            ],
        )
        self.assertEqual(report.metrics["rolling_mean_return"], -0.01)
        self.assertEqual(report.metrics["rolling_win_rate"], 0.0)
        # Closed form: path = 0.99^20, peak = 1.0, drawdown = 1 - 0.99^20.
        self.assertAlmostEqual(
            report.metrics["rolling_max_drawdown"], 1.0 - 0.99**20, places=12
        )
        self.assertEqual(report.metrics["ewma_gap"], 0.0)
        self.assertEqual(report.metrics["page_hinkley_max_statistic"], 0.0)
        self.assertEqual(report.metrics["cusum_max_statistic"], 0.0)


class TestEdgeCases(unittest.TestCase):
    def test_all_zero_stream_sharp_edge(self) -> None:
        # Sharp edge (agents/strategy_deterioration.py:639): ties r == 0 are
        # non-wins, so all-zero streams have win rate 0.0 and trip the default
        # win-rate rules even though nothing "decayed".
        default_report = sd.analyze_returns([0.0] * 30)
        self.assertEqual(default_report.classification, sd.DETERIORATING)
        self.assertEqual(
            [r.code for r in default_report.reasons],
            ["WIN_RATE_DETERIORATING", "WIN_RATE_WATCH"],
        )
        self.assertEqual(default_report.metrics["rolling_mean_return"], 0.0)
        self.assertEqual(default_report.metrics["rolling_win_rate"], 0.0)
        self.assertEqual(default_report.metrics["rolling_max_drawdown"], 0.0)
        self.assertEqual(default_report.metrics["page_hinkley_max_statistic"], 0.0)
        self.assertEqual(default_report.metrics["cusum_max_statistic"], 0.0)
        self.assertEqual(default_report.metrics["ewma_gap"], 0.0)

        # With win-rate rules disabled, all zeros is a stable HEALTHY stream
        # (zero variance, PH/CUSUM increments exactly 0).
        loose_report = sd.analyze_returns(
            [0.0] * 6,
            params=_loose_params(ph_delta=0.0, cusum_drift=0.0, min_periods=2),
        )
        self.assertEqual(loose_report.classification, sd.HEALTHY)
        self.assertEqual(loose_report.metrics["rolling_win_rate"], 0.0)
        self.assertEqual(loose_report.metrics["page_hinkley_max_statistic"], 0.0)
        self.assertEqual(loose_report.metrics["page_hinkley_final_statistic"], 0.0)
        self.assertEqual(loose_report.metrics["cusum_max_statistic"], 0.0)
        self.assertEqual(loose_report.metrics["cusum_final_statistic"], 0.0)
        self.assertIsNone(loose_report.metrics["page_hinkley_alarm_period"])

    def test_constant_positive_tied_stream_zero_variance(self) -> None:
        # returns = [0.125]*6 with baseline_periods=2 -> mu_ref = 0.125.
        # d = [0.125]*4 -> increments exactly 0 -> PH = CUSUM = 0.
        params = _loose_params(
            window=3,
            min_periods=2,
            baseline_periods=2,
            ph_delta=0.0,
            ph_threshold=1.0,
            cusum_drift=0.0,
            cusum_threshold=1.0,
        )
        report = sd.analyze_returns([0.125] * 6, params=params)
        self.assertEqual(report.classification, sd.HEALTHY)
        self.assertEqual(report.metrics["rolling_mean_return"], 0.125)
        self.assertEqual(report.metrics["rolling_win_rate"], 1.0)
        self.assertEqual(report.metrics["rolling_max_drawdown"], 0.0)
        self.assertEqual(report.metrics["reference_mean"], 0.125)
        self.assertEqual(report.metrics["ewma_gap"], 0.0)
        self.assertEqual(report.metrics["page_hinkley_max_statistic"], 0.0)
        self.assertEqual(report.metrics["page_hinkley_final_statistic"], 0.0)
        self.assertEqual(report.metrics["cusum_max_statistic"], 0.0)
        self.assertEqual(report.metrics["cusum_final_statistic"], 0.0)
        self.assertIsNone(report.metrics["page_hinkley_alarm_period"])
        self.assertIsNone(report.metrics["cusum_alarm_period"])

    def test_monotone_increasing_stream_is_healthy_with_zero_stats(self) -> None:
        # returns = [0.0625*i for i in 1..12], baseline_periods=2:
        # mu_ref = mean(0.0625, 0.125) = 0.09375; d strictly above mu_ref.
        # PH increments d - mu_ref > 0 -> S rising, PH = 0.
        # CUSUM increments mu_ref - d < 0 -> C = 0.
        params = _loose_params(
            window=3,
            min_periods=2,
            baseline_periods=2,
            ph_delta=0.0,
            ph_threshold=1.0,
            cusum_drift=0.0,
            cusum_threshold=1.0,
        )
        returns = [0.0625 * i for i in range(1, 13)]
        report = sd.analyze_returns(returns, params=params)
        self.assertEqual(report.classification, sd.HEALTHY)
        self.assertEqual(report.metrics["page_hinkley_max_statistic"], 0.0)
        self.assertEqual(report.metrics["cusum_max_statistic"], 0.0)
        self.assertIsNone(report.metrics["page_hinkley_alarm_period"])
        self.assertEqual(report.metrics["rolling_max_drawdown"], 0.0)
        self.assertEqual(report.metrics["rolling_win_rate"], 1.0)

    def test_monotone_decreasing_stream_hand_computed(self) -> None:
        # returns = [0.5, 0.375, 0.25, 0.125, 0.0, -0.125, -0.25, -0.375]
        # baseline_periods=2 -> mu_ref = (0.5+0.375)/2 = 0.4375.
        # d = [0.25, 0.125, 0.0, -0.125, -0.25, -0.375].
        # PH increments d - 0.4375 = [-0.1875, -0.3125, -0.4375, -0.5625,
        #   -0.6875, -0.8125]; cumulative PH = [0.1875, 0.5, 0.9375, 1.5,
        #   2.1875, 3.0]; alarm (>= 0.5) at t=2; max = final = 3.0.
        # CUSUM increments 0.4375 - d = mirror: [0.1875, 0.3125, 0.4375,
        #   0.5625, 0.6875, 0.8125]; C = [0.1875, 0.5, 0.9375, 1.5, 2.1875,
        #   3.0]; alarm at t=2.
        # Tail window 3 = [-0.125, -0.25, -0.375]:
        #   mean = -0.75/3 = -0.25; wins = 0; path 0.875*0.75*0.625 =
        #   0.41015625 -> cum = -0.58984375; mdd = 1 - 0.41015625 = 0.58984375.
        params = _loose_params(
            window=3,
            min_periods=2,
            baseline_periods=2,
            ph_delta=0.0,
            ph_threshold=0.5,
            cusum_drift=0.0,
            cusum_threshold=0.5,
        )
        returns = [0.5, 0.375, 0.25, 0.125, 0.0, -0.125, -0.25, -0.375]
        report = sd.analyze_returns(returns, params=params)
        self.assertEqual(report.classification, sd.DETERIORATING)
        self.assertEqual(
            [r.code for r in report.reasons],
            ["PAGE_HINKLEY_ALARM", "CUSUM_ALARM"],
        )
        self.assertEqual(report.metrics["page_hinkley_max_statistic"], 3.0)
        self.assertEqual(report.metrics["page_hinkley_final_statistic"], 3.0)
        self.assertEqual(report.metrics["page_hinkley_alarm_period"], 2)
        self.assertEqual(report.metrics["cusum_max_statistic"], 3.0)
        self.assertEqual(report.metrics["cusum_final_statistic"], 3.0)
        self.assertEqual(report.metrics["cusum_alarm_period"], 2)
        self.assertEqual(report.metrics["rolling_mean_return"], -0.25)
        self.assertEqual(report.metrics["rolling_win_rate"], 0.0)
        self.assertEqual(report.metrics["rolling_cumulative_return"], -0.58984375)
        self.assertEqual(report.metrics["rolling_max_drawdown"], 0.58984375)
        self.assertEqual(report.risk_throttle, 0.0)

    def test_single_period_shock_classified_deteriorating(self) -> None:
        # 29 x +0.01 followed by one -0.5 shock.
        # Tail window 20: 19 wins (+0.01) and the shock -> win rate 0.95
        # (no win-rate trigger); rolling mean = (0.19 - 0.5)/20 = -0.0155.
        # Drawdown from peak 1.01^19 to 0.5 * peak is exactly 0.5.
        returns = [0.01] * 29 + [-0.5]
        report = sd.analyze_returns(returns)
        self.assertEqual(report.classification, sd.DETERIORATING)
        self.assertEqual(report.risk_throttle, 0.0)
        codes = [r.code for r in report.reasons]
        for expected in (
            "PAGE_HINKLEY_ALARM",
            "CUSUM_ALARM",
            "DRAWDOWN_DETERIORATING",
            "ROLLING_MEAN_DETERIORATING",
            "EWMA_GAP_DETERIORATING",
        ):
            self.assertIn(expected, codes)
        self.assertEqual(report.metrics["rolling_mean_return"], -0.0155)
        self.assertEqual(report.metrics["rolling_win_rate"], 0.95)
        self.assertAlmostEqual(
            report.metrics["rolling_max_drawdown"], 0.5, places=12
        )

    def test_external_identical_streams_have_zero_gap(self) -> None:
        returns = [0.0625] * 6
        params = _loose_params(
            window=3,
            min_periods=2,
            baseline_periods=1,
            ph_delta=0.0,
            ph_threshold=1.0,
            cusum_drift=0.0,
            cusum_threshold=1.0,
        )
        report = sd.analyze_returns(
            returns, baseline_returns=list(returns), params=params
        )
        self.assertEqual(report.classification, sd.HEALTHY)
        self.assertEqual(report.metrics["baseline_mode"], "EXTERNAL")
        self.assertEqual(report.metrics["detection_observation_count"], 6)
        self.assertEqual(report.metrics["ewma_gap"], 0.0)
        self.assertEqual(report.metrics["page_hinkley_max_statistic"], 0.0)
        self.assertEqual(report.metrics["cusum_max_statistic"], 0.0)
        self.assertEqual(report.metrics["rolling_mean_return"], 0.0625)
        self.assertEqual(report.metrics["rolling_win_rate"], 1.0)
        self.assertEqual(report.metrics["rolling_max_drawdown"], 0.0)

    def test_alarm_recovery_keeps_alarm_period_with_lower_final_statistic(self) -> None:
        # Sharp edge (agents/strategy_deterioration.py:674,930): evidence uses
        # the max statistic and the first alarm period, even when PH recovers.
        # returns = [0.0, -0.5, -0.5, -0.5, 0.25, 0.25, 0.25, 0.25],
        # mu_ref = 0, ph_delta = 0, threshold = 0.5.
        # d = [-0.5, -0.5, -0.5, 0.25, 0.25, 0.25, 0.25]
        # S = [-0.5, -1.0, -1.5, -1.25, -1.0, -0.75, -0.5]; M = 0
        # PH = [0.5, 1.0, 1.5, 1.25, 1.0, 0.75, 0.5]
        # max = 1.5, final = 0.5, first alarm period = 1.
        params = _loose_params(
            window=3,
            min_periods=2,
            baseline_periods=1,
            ph_delta=0.0,
            ph_threshold=0.5,
            cusum_drift=10.0,
        )
        report = sd.analyze_returns(
            [0.0, -0.5, -0.5, -0.5, 0.25, 0.25, 0.25, 0.25], params=params
        )
        self.assertEqual(report.classification, sd.DETERIORATING)
        self.assertEqual(report.metrics["page_hinkley_max_statistic"], 1.5)
        self.assertEqual(report.metrics["page_hinkley_final_statistic"], 0.5)
        self.assertEqual(report.metrics["page_hinkley_alarm_period"], 1)
        self.assertEqual(len(report.reasons), 1)
        self.assertEqual(report.reasons[0].code, "PAGE_HINKLEY_ALARM")
        self.assertEqual(report.reasons[0].observed, 1.5)
        self.assertEqual(report.reasons[0].threshold, 0.5)

    def test_ewma_alpha_derived_from_window(self) -> None:
        # window=1 -> alpha = 2/2 = 1.0 (last value only);
        # window=3 -> 0.5; window=9 -> 0.2.
        self.assertEqual(sd.DeteriorationParams(window=1).window, 1)
        report = sd.analyze_returns(
            [0.25, 0.5, -0.25, 0.125],
            baseline_returns=[0.0, 0.0, 0.0, 0.0],
            params=_loose_params(window=1, min_periods=2),
        )
        self.assertEqual(report.metrics["ewma_alpha"], 1.0)
        self.assertEqual(report.metrics["ewma_mean_return"], 0.125)
        self.assertEqual(report.metrics["ewma_gap"], 0.125)
        self.assertEqual(report.metrics["rolling_window_length"], 1)
        self.assertEqual(report.metrics["rolling_mean_return"], 0.125)
        self.assertEqual(report.metrics["rolling_win_rate"], 1.0)
        self.assertEqual(report.metrics["rolling_max_drawdown"], 0.0)

        three = sd.analyze_returns(
            [0.25, 0.5, -0.25],
            baseline_returns=[0.0, 0.0, 0.0],
            params=_loose_params(window=3, min_periods=2),
        )
        self.assertEqual(three.metrics["ewma_alpha"], 0.5)
        # EWMA of [0.25, 0.5, -0.25]: 0.25 -> 0.375 -> 0.0625.
        self.assertEqual(three.metrics["ewma_mean_return"], 0.0625)
        self.assertEqual(three.metrics["ewma_gap"], 0.0625)

        nine = sd.DeteriorationParams(window=9)
        self.assertAlmostEqual(2.0 / (nine.window + 1.0), 0.2, places=15)


class TestNumericOverflowHardening(unittest.TestCase):
    def test_huge_integer_conversions_and_param_raise_typed_errors(self) -> None:
        huge = 10**400
        with self.assertRaises(sd.ValidationError) as ctx:
            sd.analyze_returns([huge])
        self.assertEqual(ctx.exception.code, "NUMERIC_OVERFLOW")
        with self.assertRaises(sd.ValidationError) as ctx:
            sd.analyze_returns([0.1, 0.2], baseline_returns=[huge])
        self.assertEqual(ctx.exception.code, "NUMERIC_OVERFLOW")
        with self.assertRaises(sd.ParameterError) as ctx:
            sd.DeteriorationParams(ewma_gap_watch=huge)
        self.assertEqual(ctx.exception.code, "PARAM_RANGE")
        with self.assertRaises(sd.ValidationError) as ctx:
            sd.returns_from_equity_paise([1, huge])
        self.assertEqual(ctx.exception.code, "NUMERIC_OVERFLOW")
        with self.assertRaises(sd.ValidationError) as ctx:
            sd.returns_from_pnl_paise([huge], 1)
        self.assertEqual(ctx.exception.code, "NUMERIC_OVERFLOW")

    def test_rolling_sum_and_path_overflow_fail_closed(self) -> None:
        params = sd.DeteriorationParams(window=2, min_periods=1, baseline_periods=1)
        # math.fsum([1e308, 1e308]) overflows.
        with self.assertRaises(sd.ValidationError) as ctx:
            sd.analyze_returns([1e308, 1e308], params=params)
        self.assertEqual(ctx.exception.code, "NUMERIC_OVERFLOW")
        # fsum is finite (2e300) but the compounded path 1 -> 1e300 -> overflow.
        with self.assertRaises(sd.ValidationError) as ctx:
            sd.analyze_returns([1e300, 1e300], params=params)
        self.assertEqual(ctx.exception.code, "NUMERIC_OVERFLOW")
        # window=1 keeps rolling/path finite, isolating the prefix fsum overflow.
        reference_params = sd.DeteriorationParams(
            window=1, min_periods=1, baseline_periods=2
        )
        with self.assertRaises(sd.ValidationError) as ctx:
            sd.analyze_returns([1e308, 1e308], params=reference_params)
        self.assertEqual(ctx.exception.code, "NUMERIC_OVERFLOW")

    def test_page_hinkley_accumulator_overflow_fail_closed(self) -> None:
        max_f = 1.7976931348623157e308
        params = sd.DeteriorationParams(window=1, min_periods=1, baseline_periods=1)
        with self.assertRaises(sd.ValidationError) as ctx:
            sd.analyze_returns(
                [max_f, max_f],
                baseline_returns=[0.0, 0.0],
                params=params,
            )
        self.assertEqual(ctx.exception.code, "NUMERIC_OVERFLOW")

    def test_cusum_accumulator_overflow_fail_closed(self) -> None:
        # Internal reference [1.7e308] makes CUSUM accumulate ~1.7e308 twice.
        # ph_delta=1e308 keeps the PH accumulator finite first.
        params = sd.DeteriorationParams(
            window=2,
            min_periods=2,
            baseline_periods=1,
            ph_delta=1e308,
        )
        with self.assertRaises(sd.ValidationError) as ctx:
            sd.analyze_returns([1.7e308, -0.5, -0.5], params=params)
        self.assertEqual(ctx.exception.code, "NUMERIC_OVERFLOW")

    def test_huge_integer_window_alpha_underflows_and_cli_roundtrip(self) -> None:
        huge = 10**400
        params = sd.DeteriorationParams(
            window=huge, min_periods=1, baseline_periods=1
        )
        self.assertEqual(params.window, huge)
        report = sd.analyze_returns([0.1, 0.2], params=params)
        self.assertEqual(report.metrics["window"], huge)
        self.assertEqual(report.metrics["ewma_alpha"], 0.0)
        self.assertEqual(report.metrics["rolling_window_length"], 2)
        self.assertEqual(report.metrics["ewma_mean_return"], 0.1)
        self.assertAlmostEqual(report.metrics["ewma_gap"], 0.1, places=15)
        self.assertEqual(report.classification, sd.HEALTHY)
        payload = json.dumps(report.to_dict(), sort_keys=True, allow_nan=False)
        self.assertEqual(json.loads(payload)["parameters"]["window"], huge)

        code, out, err = _run_cli(
            ["returns"],
            stdin_text=json.dumps(
                {
                    "returns": [0.1, 0.2],
                    "params": {
                        "window": huge,
                        "min_periods": 1,
                        "baseline_periods": 1,
                    },
                }
            ),
        )
        self.assertEqual((code, err), (0, ""))
        self.assertEqual(json.loads(out)["metrics"]["ewma_alpha"], 0.0)

    def test_extreme_finite_single_return_stays_finite_for_json(self) -> None:
        report = sd.analyze_returns(
            [1e300],
            params=sd.DeteriorationParams(window=1, min_periods=1, baseline_periods=1),
        )
        self.assertEqual(report.classification, sd.INSUFFICIENT_DATA)
        self.assertEqual(report.metrics["rolling_cumulative_return"], 1e300)
        self.assertEqual(report.metrics["rolling_max_drawdown"], 0.0)
        json.dumps(report.to_dict(), sort_keys=True, allow_nan=False)

    def test_cli_numeric_overflow_exit_2_with_code(self) -> None:
        code, out, err = _run_cli(
            ["returns"],
            stdin_text='{"returns": [1e308, 1e308], "params": {"window": 2, "min_periods": 1, "baseline_periods": 1}}',
        )
        self.assertEqual((code, out), (2, ""))
        self.assertIn("NUMERIC_OVERFLOW", err)

        huge_payload = '{"returns": [' + "1" + "0" * 400 + "]}"
        code, out, err = _run_cli(["returns"], stdin_text=huge_payload)
        self.assertEqual((code, out), (2, ""))
        self.assertIn("NUMERIC_OVERFLOW", err)


class TestThrottleMonotonicityAndDeterminism(unittest.TestCase):
    def _representative_reports(self) -> dict[str, sd.DeteriorationReport]:
        return {
            sd.HEALTHY: sd.analyze_returns([0.01] * 30),
            sd.INSUFFICIENT_DATA: sd.analyze_returns([0.01] * 10),
            sd.WATCH: sd.analyze_returns([0.005] * 10 + [0.003, -0.002] * 10),
            sd.DETERIORATING: sd.analyze_returns([-0.01] * 30),
        }

    def test_classification_constants_and_throttle_table(self) -> None:
        self.assertEqual(
            set(sd.CLASSIFICATIONS),
            {"INSUFFICIENT_DATA", "HEALTHY", "WATCH", "DETERIORATING"},
        )
        self.assertEqual(
            sd.CLASSIFICATION_SEVERITY,
            {
                "HEALTHY": 0,
                "INSUFFICIENT_DATA": 1,
                "WATCH": 2,
                "DETERIORATING": 3,
            },
        )
        self.assertEqual(
            sd.CLASSIFICATION_THROTTLE,
            {
                "HEALTHY": 1.0,
                "INSUFFICIENT_DATA": 0.5,
                "WATCH": 0.25,
                "DETERIORATING": 0.0,
            },
        )
        for value in sd.CLASSIFICATION_THROTTLE.values():
            self.assertGreaterEqual(value, 0.0)
            self.assertLessEqual(value, 1.0)

    def test_throttle_is_strictly_monotone_in_severity_rank(self) -> None:
        ordered = sorted(
            sd.CLASSIFICATION_SEVERITY.items(), key=lambda item: item[1]
        )
        for worse_index in range(len(ordered)):
            for milder_index in range(worse_index + 1, len(ordered)):
                worse = ordered[worse_index][0]
                milder = ordered[milder_index][0]
                self.assertLess(
                    sd.CLASSIFICATION_THROTTLE[milder],
                    sd.CLASSIFICATION_THROTTLE[worse],
                    msg=f"{worse} must not throttle higher than {milder}",
                )

        reports = self._representative_reports()
        by_rank = sorted(reports.values(), key=lambda rep: rep.severity_rank)
        self.assertEqual(
            [rep.classification for rep in by_rank],
            [sd.HEALTHY, sd.INSUFFICIENT_DATA, sd.WATCH, sd.DETERIORATING],
        )
        for mild_index in range(len(by_rank)):
            for worse_index in range(mild_index + 1, len(by_rank)):
                milder, worse = by_rank[mild_index], by_rank[worse_index]
                # Worse classification (higher rank) has strictly lower throttle.
                self.assertLess(worse.risk_throttle, milder.risk_throttle)
                self.assertGreater(worse.severity_rank, milder.severity_rank)

    def test_report_invariants_and_simulation_only_mode(self) -> None:
        for report in self._representative_reports().values():
            payload = report.to_dict()
            self.assertEqual(report.mode, "SIMULATION_ONLY")
            self.assertEqual(payload["mode"], "SIMULATION_ONLY")
            self.assertTrue(report.advisory_only)
            self.assertTrue(payload["advisory_only"])
            self.assertIn("ADVISORY_ONLY", payload["advisory_notice"])
            self.assertEqual(payload["schema_version"], "tide.strategy_deterioration.v1")
            self.assertIn(report.classification, sd.CLASSIFICATIONS)
            self.assertEqual(
                report.severity_rank, sd.CLASSIFICATION_SEVERITY[report.classification]
            )
            self.assertEqual(
                report.risk_throttle,
                sd.CLASSIFICATION_THROTTLE[report.classification],
            )
            self.assertGreaterEqual(report.risk_throttle, 0.0)
            self.assertLessEqual(report.risk_throttle, 1.0)
            self.assertTrue(report.reasons)
            self.assertEqual(
                payload["reasons"], [r.to_dict() for r in report.reasons]
            )
            # JSON serialization must never need NaN/Infinity.
            json.dumps(payload, sort_keys=True, allow_nan=False)

    def test_deterministic_replay_identical_payload_and_json(self) -> None:
        returns = [0.5, 0.5, 0.0, -0.25, -0.5, -0.75]
        params = sd.DeteriorationParams(
            window=3,
            min_periods=2,
            baseline_periods=2,
            ph_delta=0.25,
            ph_threshold=1.0,
            cusum_drift=0.25,
            cusum_threshold=1.0,
        )
        first = sd.analyze_returns(returns, params=params)
        second = sd.analyze_returns(tuple(returns), params=params)
        self.assertEqual(first.to_dict(), second.to_dict())
        self.assertEqual(
            json.dumps(first.to_dict(), sort_keys=True, allow_nan=False),
            json.dumps(second.to_dict(), sort_keys=True, allow_nan=False),
        )
        self.assertEqual(first.metrics, second.metrics)
        self.assertEqual(first.reasons, second.reasons)

    def test_baseline_none_equals_omitted(self) -> None:
        left = sd.analyze_returns([0.01] * 30, baseline_returns=None)
        right = sd.analyze_returns([0.01] * 30)
        self.assertEqual(left.to_dict(), right.to_dict())


class TestCLI(unittest.TestCase):
    def test_returns_roundtrip_file_stdin_and_replay(self) -> None:
        payload = {
            "returns": [0.5, 0.5, 0.0, -0.25, -0.5, -0.75],
            "params": {
                "window": 3,
                "min_periods": 2,
                "baseline_periods": 2,
                "ph_delta": 0.25,
                "ph_threshold": 1.0,
                "cusum_drift": 0.25,
                "cusum_threshold": 1.0,
                "ewma_gap_watch": -10.0,
                "ewma_gap_deteriorating": -10.0,
                "max_drawdown_watch": 1.0,
                "max_drawdown_deteriorating": 1.0,
                "win_rate_watch": 0.0,
                "win_rate_deteriorating": 0.0,
                "rolling_mean_watch": -10.0,
                "rolling_mean_deteriorating": -10.0,
            },
        }
        text = json.dumps(payload)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "returns_input.json"
            path.write_text(text, encoding="utf-8")
            code1, out1, err1 = _run_cli(["returns", "--input", str(path)])
            code2, out2, err2 = _run_cli(["returns", "--input", str(path)])
            code3, out3, err3 = _run_cli(["returns"], stdin_text=text)
        self.assertEqual((code1, err1), (0, ""))
        self.assertEqual((code2, err2), (0, ""))
        self.assertEqual((code3, err3), (0, ""))
        self.assertEqual(out1, out2)
        self.assertEqual(out1, out3)
        parsed = json.loads(out1)
        self.assertEqual(parsed["mode"], "SIMULATION_ONLY")
        self.assertEqual(parsed["classification"], "DETERIORATING")
        self.assertEqual(parsed["risk_throttle"], 0.0)
        self.assertEqual(
            [r["code"] for r in parsed["reasons"]],
            ["PAGE_HINKLEY_ALARM", "CUSUM_ALARM"],
        )
        # Output text is canonical: sorted keys + trailing newline.
        self.assertTrue(out1.endswith("\n"))
        self.assertEqual(
            parsed,
            json.loads(
                json.dumps(parsed, sort_keys=True, indent=2, allow_nan=False) + "\n"
            ),
        )

    def test_equity_and_pnl_roundtrip_parity(self) -> None:
        equity_payload = {
            "equity_paise": [100000, 110000, 121000, 133100, 146410],
            "params": {
                "window": 3,
                "min_periods": 2,
                "baseline_periods": 1,
                "ph_delta": 0.0,
                "cusum_drift": 0.0,
            },
        }
        code, out, err = _run_cli(["equity"], stdin_text=json.dumps(equity_payload))
        self.assertEqual((code, err), (0, ""))
        self.assertEqual(
            json.loads(out),
            sd.analyze_equity_paise(
                equity_payload["equity_paise"],
                params=sd.DeteriorationParams(**equity_payload["params"]),
            ).to_dict(),
        )

        pnl_payload = {
            "pnl_paise": [10000, -5000, 2500, 0],
            "starting_equity_paise": 100000,
            "baseline_pnl_paise": [5000, 5000, 5000],
            "baseline_starting_equity_paise": 100000,
            "params": {"window": 2, "min_periods": 1, "baseline_periods": 1},
        }
        code, out, err = _run_cli(["pnl"], stdin_text=json.dumps(pnl_payload))
        self.assertEqual((code, err), (0, ""))
        expected = sd.analyze_pnl_paise(
            pnl_payload["pnl_paise"],
            pnl_payload["starting_equity_paise"],
            baseline_pnl_paise=pnl_payload["baseline_pnl_paise"],
            baseline_starting_equity_paise=pnl_payload[
                "baseline_starting_equity_paise"
            ],
            params=sd.DeteriorationParams(**pnl_payload["params"]),
        ).to_dict()
        self.assertEqual(json.loads(out), expected)
        self.assertEqual(json.loads(out)["mode"], "SIMULATION_ONLY")

    def test_output_file_matches_stdout(self) -> None:
        payload = {"returns": [0.01] * 30}
        text = json.dumps(payload)
        _, stdout_text, _ = _run_cli(["returns"], stdin_text=text)
        with tempfile.TemporaryDirectory() as tmp:
            target = Path(tmp) / "report.json"
            code, out, err = _run_cli(
                ["returns", "--output", str(target)], stdin_text=text
            )
            self.assertEqual((code, err, out), (0, "", ""))
            file_text = target.read_text(encoding="utf-8")
        self.assertEqual(file_text, stdout_text)
        self.assertEqual(json.loads(file_text)["classification"], "HEALTHY")

    def test_stdin_buffer_branch(self) -> None:
        class _BufStdin:
            def __init__(self, raw: bytes) -> None:
                self.buffer = io.BytesIO(raw)

        payload = b'{"returns": [0.01, 0.01, 0.02]}'
        stdout = io.StringIO()
        stderr = io.StringIO()
        original = sd.sys.stdin
        sd.sys.stdin = _BufStdin(payload)
        try:
            with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(
                stderr
            ):
                code = sd.main(
                    ["returns"],
                )
        finally:
            sd.sys.stdin = original
        self.assertEqual(code, 0)
        self.assertEqual(stderr.getvalue(), "")
        self.assertEqual(
            json.loads(stdout.getvalue())["classification"], "INSUFFICIENT_DATA"
        )

    def test_invalid_inputs_exit_2_with_codes(self) -> None:
        cases = [
            ("returns", "{", "INVALID_JSON"),
            ("returns", '{"returns": [NaN]}', "INVALID_JSON"),
            ("returns", '{"returns": [Infinity]}', "INVALID_JSON"),
            ("returns", '{"returns": [0.1], "returns": [0.2]}', "INVALID_JSON"),
            ("returns", "[0.1, 0.2]", "INVALID_INPUT_OBJECT"),
            ("returns", "{}", "MISSING_FIELD"),
            ("returns", '{"returns": [0.1], "extra": 1}', "UNKNOWN_FIELD"),
            ("returns", '{"returns": []}', "EMPTY_STREAM"),
            ("returns", '{"returns": [-1.0]}', "INVALID_RETURN"),
            ("returns", '{"returns": [0.1], "params": 5}', "PARAM_TYPE"),
            (
                "returns",
                '{"returns": [0.1], "params": {"bogus": 1}}',
                "PARAM_UNKNOWN_KEY",
            ),
            (
                "returns",
                '{"returns": [0.1], "params": {"window": 0}}',
                "PARAM_RANGE",
            ),
            (
                "returns",
                '{"returns": [0.1], "params": {"win_rate_watch": 0.1, '
                '"win_rate_deteriorating": 0.9}}',
                "PARAM_ORDER",
            ),
            (
                "pnl",
                '{"pnl_paise": [-1000], "starting_equity_paise": 1000}',
                "NON_POSITIVE_EQUITY",
            ),
            ("pnl", '{"pnl_paise": [100]}', "MISSING_FIELD"),
            ("equity", '{"equity_paise": [1000, 0]}', "NON_POSITIVE_EQUITY"),
        ]
        for command, text, expected_code in cases:
            with self.subTest(command=command, text=text):
                code, out, err = _run_cli([command], stdin_text=text)
                self.assertEqual(code, 2)
                self.assertEqual(out, "")
                self.assertIn(expected_code, err)

    def test_cli_io_and_encoding_errors_exit_2(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            code, out, err = _run_cli(
                ["returns", "--input", str(root / "missing.json")]
            )
            self.assertEqual((code, out), (2, ""))
            self.assertIn("IO_ERROR", err)

            bad_utf8 = root / "bad.json"
            bad_utf8.write_bytes(b"\xff\xfe\x00")
            code, out, err = _run_cli(["returns", "--input", str(bad_utf8)])
            self.assertEqual((code, out), (2, ""))
            self.assertIn("INVALID_ENCODING", err)

            ok = root / "ok.json"
            ok.write_text('{"returns": [0.01]}', encoding="utf-8")
            code, out, err = _run_cli(
                ["returns", "--input", str(ok), "--output", str(root / "no_dir" / "x.json")]
            )
            self.assertEqual((code, out), (2, ""))
            self.assertIn("IO_ERROR", err)

    def test_cli_input_too_large_exit_2(self) -> None:
        oversized = " " * (sd.MAX_INPUT_BYTES + 1)
        code, out, err = _run_cli(["returns"], stdin_text=oversized)
        self.assertEqual((code, out), (2, ""))
        self.assertIn("INPUT_TOO_LARGE", err)

    def test_cli_argparse_errors_exit_2(self) -> None:
        for argv in ([], ["bogus"]):
            stderr = io.StringIO()
            with self.subTest(argv=argv):
                with contextlib.redirect_stderr(stderr):
                    with self.assertRaises(SystemExit) as ctx:
                        sd.main(argv)
                self.assertEqual(ctx.exception.code, 2)


if __name__ == "__main__":  # pragma: no cover
    unittest.main()
