"""Comprehensive tests for agents/portfolio_risk.py (pure Python stdlib).

All oracles are hand-computed or derived independently from first principles.
Deterministic seeded random is used only for the historical-vs-parametric
normal consistency check. No skips, no placeholders.
"""

from __future__ import annotations

import json
import math
import random
import statistics
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import portfolio_risk as pr

SCRIPT = Path(__file__).resolve().with_name("portfolio_risk.py")


class AdvisoryContractTests(unittest.TestCase):
    def test_module_is_permanently_simulation_only_and_advisory(self):
        self.assertTrue(pr.SIMULATION_ONLY)
        self.assertTrue(pr.ADVISORY_ONLY)
        self.assertEqual(pr.PERMANENT_STATUS, "SIMULATION_ONLY")
        doc = pr.__doc__ or ""
        self.assertIn("SIMULATION_ONLY", doc)
        self.assertIn("advisory", doc.lower())
        self.assertIn("NEVER authorizes", doc)


class ExpectedShortfallTests(unittest.TestCase):
    def test_historical_es_hand_example_integer_tail(self):
        returns = [-0.10, -0.05, 0.0, 0.02, 0.04, 0.06, 0.08, 0.10, 0.12, 0.15]
        result = pr.historical_expected_shortfall(returns, 0.8)
        # tail mass = 0.2 * 10 = 2 observations; mean(-0.10, -0.05) = -0.075
        self.assertAlmostEqual(result.expected_shortfall, 0.075, places=12)
        self.assertEqual(result.method, "HISTORICAL")
        self.assertEqual(result.observations, 10)
        self.assertEqual(result.status, "OK")
        self.assertIsNone(result.reason)
        self.assertAlmostEqual(result.tail_mass, 2.0, places=12)
        self.assertEqual(result.tail_count_floor, 2)
        self.assertAlmostEqual(result.tail_fraction, 0.0, places=12)

    def test_historical_es_fractional_tail_definition(self):
        returns = [-0.04, -0.02, 0.0, 0.02, 0.04]
        result = pr.historical_expected_shortfall(returns, 0.7)
        # tail mass = 1.5 -> (x0 + 0.5 * x1) / 1.5 = (-0.04 - 0.01) / 1.5 = -1/30
        self.assertAlmostEqual(result.expected_shortfall, 1.0 / 30.0, places=12)
        self.assertEqual(result.tail_count_floor, 1)
        self.assertAlmostEqual(result.tail_fraction, 0.5, places=12)

    def test_historical_es_single_observation_uses_worst_return(self):
        result = pr.historical_expected_shortfall([-0.03], 0.95)
        self.assertAlmostEqual(result.expected_shortfall, 0.03, places=12)
        self.assertEqual(result.observations, 1)

    def test_historical_es_sorts_input_and_matches_unsorted(self):
        ordered = pr.historical_expected_shortfall([-0.2, -0.02, 0.05, 0.1], 0.75)
        shuffled = pr.historical_expected_shortfall([0.1, -0.2, 0.05, -0.02], 0.75)
        # tail mass = 1 -> mean of worst observation (-0.2) -> loss 0.2
        self.assertAlmostEqual(ordered.expected_shortfall, 0.2, places=12)
        self.assertEqual(ordered.expected_shortfall, shuffled.expected_shortfall)

    def test_historical_es_tail_of_two_of_four(self):
        returns = [-0.2, -0.02, 0.05, 0.1]
        result = pr.historical_expected_shortfall(returns, 0.5)
        self.assertAlmostEqual(result.expected_shortfall, 0.11, places=12)

    def test_historical_es_all_gains_gives_negative_loss(self):
        result = pr.historical_expected_shortfall([0.01, 0.02, 0.03, 0.04], 0.5)
        self.assertAlmostEqual(result.expected_shortfall, -0.015, places=12)

    def test_historical_es_confidence_boundaries_rejected(self):
        for bad in (0.0, 1.0, -0.1, 1.1, float("nan"), float("inf")):
            with self.assertRaises(ValueError, msg=repr(bad)):
                pr.historical_expected_shortfall([0.01, -0.01], bad)
        with self.assertRaises(pr.PortfolioRiskError) as ctx:
            pr.historical_expected_shortfall([0.01], True)
        self.assertEqual(ctx.exception.code, "INVALID_ARGUMENT")
        with self.assertRaises(pr.PortfolioRiskError) as ctx:
            pr.historical_expected_shortfall([0.01], "0.95")
        self.assertEqual(ctx.exception.code, "INVALID_ARGUMENT")

    def test_historical_es_invalid_returns_rejected(self):
        cases = ([], [0.01, float("nan")], [0.01, float("inf")], [-float("inf")], "not-a-list", 42)
        for bad in cases:
            with self.assertRaises(ValueError, msg=repr(bad)):
                pr.historical_expected_shortfall(bad, 0.95)
        with self.assertRaises(pr.PortfolioRiskError) as ctx:
            pr.historical_expected_shortfall([0.01, float("nan")], 0.95)
        self.assertEqual(ctx.exception.code, "NON_FINITE_VALUE")
        with self.assertRaises(pr.PortfolioRiskError) as ctx:
            pr.historical_expected_shortfall([], 0.95)
        self.assertEqual(ctx.exception.code, "INVALID_RETURNS")

    def test_parametric_es_known_constants(self):
        standard = pr.parametric_expected_shortfall(0.0, 1.0, 0.95)
        self.assertAlmostEqual(standard.expected_shortfall, 2.062712807507429, places=9)
        self.assertEqual(standard.method, "PARAMETRIC_NORMAL")
        self.assertEqual(standard.status, "OK")
        shifted = pr.parametric_expected_shortfall(0.01, 0.02, 0.99)
        self.assertAlmostEqual(shifted.expected_shortfall, 0.04330428440691616, places=12)

    def test_parametric_es_matches_independent_oracle(self):
        mu, sigma, confidence = 0.0005, 0.015, 0.975
        # Independent oracle from the lower-tail formula:
        # E[R | R <= q_alpha] = mu - sigma * phi(z_alpha) / alpha
        z_alpha = statistics.NormalDist().inv_cdf(1.0 - confidence)
        phi = math.exp(-0.5 * z_alpha * z_alpha) / math.sqrt(2.0 * math.pi)
        expected_loss = -(mu - sigma * phi / (1.0 - confidence))
        result = pr.parametric_expected_shortfall(mu, sigma, confidence)
        self.assertAlmostEqual(result.expected_shortfall, expected_loss, places=12)

    def test_parametric_es_fail_closed(self):
        with self.assertRaises(pr.PortfolioRiskError) as ctx:
            pr.parametric_expected_shortfall(0.0, 0.0, 0.95)
        self.assertEqual(ctx.exception.code, "ZERO_VARIANCE")
        with self.assertRaises(pr.PortfolioRiskError):
            pr.parametric_expected_shortfall(0.0, -0.01, 0.95)
        with self.assertRaises(pr.PortfolioRiskError):
            pr.parametric_expected_shortfall(float("nan"), 0.01, 0.95)
        with self.assertRaises(pr.PortfolioRiskError):
            pr.parametric_expected_shortfall(0.0, float("inf"), 0.95)
        with self.assertRaises(ValueError):
            pr.parametric_expected_shortfall(0.0, 0.01, 1.0)
        with self.assertRaises(ValueError):
            pr.parametric_expected_shortfall(0.0, 0.01, 0.0)

    def test_historical_and_parametric_agree_on_seeded_normal_data(self):
        rng = random.Random(20261231)
        mu, sigma = 0.0002, 0.02
        returns = [rng.gauss(mu, sigma) for _ in range(20000)]
        historical = pr.historical_expected_shortfall(returns, 0.95).expected_shortfall
        parametric = pr.parametric_expected_shortfall(mu, sigma, 0.95).expected_shortfall
        self.assertGreater(historical, 0.0)
        self.assertLess(abs(historical - parametric) / parametric, 0.08)


class CovarianceAndRiskTests(unittest.TestCase):
    def test_sample_covariance_hand_example(self):
        covariance = pr.sample_covariance([[1, 0], [2, 1], [3, 0], [4, 2]])
        self.assertAlmostEqual(covariance[0][0], 5.0 / 3.0, places=12)
        self.assertAlmostEqual(covariance[1][1], 11.0 / 12.0, places=12)
        self.assertAlmostEqual(covariance[0][1], 5.0 / 6.0, places=12)
        self.assertEqual(covariance[0][1], covariance[1][0])

    def test_sample_covariance_singular_hand_example(self):
        covariance = pr.sample_covariance([[1, 2], [3, 4], [5, 6]])
        for i in range(2):
            for j in range(2):
                self.assertAlmostEqual(covariance[i][j], 4.0, places=12)

    def test_sample_covariance_validation(self):
        with self.assertRaises(pr.PortfolioRiskError) as ctx:
            pr.sample_covariance([])
        self.assertEqual(ctx.exception.code, "INVALID_RETURNS")
        with self.assertRaises(pr.PortfolioRiskError) as ctx:
            pr.sample_covariance([[0.01, 0.02], [0.03]])
        self.assertEqual(ctx.exception.code, "DIMENSION_MISMATCH")
        with self.assertRaises(ValueError):
            pr.sample_covariance([[0.01], [float("nan")]])
        with self.assertRaises(pr.PortfolioRiskError) as ctx:
            pr.sample_covariance([[0.01, 0.02]])
        self.assertEqual(ctx.exception.code, "INSUFFICIENT_OBSERVATIONS")
        with self.assertRaises(ValueError):
            pr.sample_covariance([[], []])
        with self.assertRaises(ValueError):
            pr.sample_covariance("matrix")

    def test_portfolio_volatility_quadratic_oracle_and_contributions(self):
        weights = [0.5, 0.5]
        covariance = [[4.0, 1.0], [1.0, 9.0]]
        self.assertAlmostEqual(
            pr.portfolio_volatility(weights, covariance),
            math.sqrt(3.75),
            places=12,
        )
        result = pr.risk_contributions(weights, covariance)
        # Sigma w = [2.5, 5.0]; component = w_i * (Sigma w)_i = [1.25, 2.5]
        self.assertEqual(result.status, "OK")
        self.assertIsNone(result.reason)
        self.assertTrue(result.available)
        self.assertAlmostEqual(result.variance, 3.75, places=12)
        self.assertAlmostEqual(result.volatility, math.sqrt(3.75), places=12)
        self.assertEqual(result.marginal_contributions, (2.5, 5.0))
        self.assertEqual(result.component_contributions, (1.25, 2.5))
        self.assertAlmostEqual(sum(result.component_contributions), result.variance, places=12)
        self.assertAlmostEqual(result.percent_contributions[0], 1.0 / 3.0, places=12)
        self.assertAlmostEqual(result.percent_contributions[1], 2.0 / 3.0, places=12)
        self.assertAlmostEqual(sum(result.percent_contributions), 1.0, places=12)

    def test_portfolio_volatility_validation_fail_closed(self):
        with self.assertRaises(pr.PortfolioRiskError) as ctx:
            pr.portfolio_volatility([0.5, 0.5], [[4.0, 1.0], [2.0, 9.0]])
        self.assertEqual(ctx.exception.code, "INVALID_COVARIANCE")
        with self.assertRaises(pr.PortfolioRiskError) as ctx:
            pr.portfolio_volatility([0.5, 0.2, 0.3], [[4.0, 1.0], [1.0, 9.0]])
        self.assertEqual(ctx.exception.code, "DIMENSION_MISMATCH")
        with self.assertRaises(pr.PortfolioRiskError) as ctx:
            pr.portfolio_volatility([1.0, -1.0], [[1.0, 2.0], [2.0, 1.0]])
        self.assertEqual(ctx.exception.code, "NEGATIVE_VARIANCE")
        with self.assertRaises(ValueError):
            pr.portfolio_volatility([0.5, float("nan")], [[4.0, 1.0], [1.0, 9.0]])
        with self.assertRaises(ValueError):
            pr.portfolio_volatility([0.5, 0.5], [[4.0, 1.0], [1.0, float("inf")]])

    def test_singular_covariance_risk_contributions_unavailable(self):
        singular = [[1.0, 1.0], [1.0, 1.0]]
        result = pr.risk_contributions([0.5, 0.5], singular)
        self.assertEqual(result.status, "SINGULAR_COVARIANCE")
        self.assertEqual(result.reason, "COVARIANCE_SINGULAR_OR_NOT_POSITIVE_DEFINITE")
        self.assertFalse(result.available)
        self.assertIsNone(result.marginal_contributions)
        self.assertIsNone(result.component_contributions)
        self.assertIsNone(result.percent_contributions)
        self.assertAlmostEqual(result.variance, 1.0, places=12)
        self.assertAlmostEqual(result.volatility, 1.0, places=12)
        self.assertFalse(pr.is_positive_definite(singular))
        self.assertTrue(pr.is_positive_definite([[4.0, 1.0], [1.0, 9.0]]))
        rank_one = [[0.04, 0.02], [0.02, 0.01]]
        self.assertFalse(pr.is_positive_definite(rank_one))
        self.assertEqual(pr.risk_contributions([0.5, 0.5], rank_one).status, "SINGULAR_COVARIANCE")

    def test_risk_contributions_zero_weights_fail_closed(self):
        with self.assertRaises(pr.PortfolioRiskError) as ctx:
            pr.risk_contributions([0.0, 0.0], [[4.0, 1.0], [1.0, 9.0]])
        self.assertEqual(ctx.exception.code, "ZERO_VARIANCE")

    def test_portfolio_expected_shortfall_scenario_matrix(self):
        weights = [0.5, 0.5]
        scenarios = [[-0.10, -0.10], [0.02, 0.04], [0.06, 0.02], [-0.04, 0.0]]
        result = pr.portfolio_expected_shortfall(weights, scenarios, 0.75)
        # portfolio returns: [-0.10, 0.03, 0.04, -0.02]; tail mass 1 -> worst -0.10
        self.assertAlmostEqual(result.expected_shortfall, 0.10, places=12)
        self.assertEqual(result.method, "HISTORICAL_SCENARIO")
        self.assertEqual(result.observations, 4)
        self.assertEqual(result.status, "OK")
        with self.assertRaises(pr.PortfolioRiskError) as ctx:
            pr.portfolio_expected_shortfall(weights, [[-0.1, -0.1, 0.0]], 0.95)
        self.assertEqual(ctx.exception.code, "DIMENSION_MISMATCH")
        with self.assertRaises(ValueError):
            pr.portfolio_expected_shortfall(weights, [], 0.95)
        with self.assertRaises(ValueError):
            pr.portfolio_expected_shortfall(weights, [[-0.1, float("nan")]], 0.95)


class HierarchicalRiskParityTests(unittest.TestCase):
    def test_two_asset_uncorrelated_reduces_to_inverse_variance(self):
        covariance = [[0.04, 0.0], [0.0, 0.09]]
        result = pr.hierarchical_risk_parity(covariance)
        self.assertEqual(result.status, "OK")
        self.assertIsNone(result.reason)
        self.assertEqual(result.n_assets, 2)
        # inverse-variance weights: (1/0.04, 1/0.09) normalized -> (9/13, 4/13)
        self.assertAlmostEqual(result.weights[0], 9.0 / 13.0, places=12)
        self.assertAlmostEqual(result.weights[1], 4.0 / 13.0, places=12)
        self.assertAlmostEqual(sum(result.weights), 1.0, places=12)
        self.assertTrue(all(weight >= 0.0 for weight in result.weights))
        self.assertEqual(result.leaf_order, (0, 1))
        self.assertEqual(len(result.merges), 1)
        self.assertEqual(result.merges[0].step, 0)
        self.assertEqual(result.merges[0].left, (0,))
        self.assertEqual(result.merges[0].right, (1,))
        # correlation 0 -> distance sqrt(0.5 * (1 - 0))
        self.assertAlmostEqual(result.merges[0].distance, math.sqrt(0.5), places=12)

    def test_two_asset_correlated_hand_case(self):
        covariance = [[0.04, 0.006], [0.006, 0.09]]
        result = pr.hierarchical_risk_parity(covariance)
        # correlation = 0.006 / sqrt(0.04 * 0.09) = 0.1
        # recursive bisection on two singletons still gives inverse-variance weights
        self.assertAlmostEqual(result.weights[0], 9.0 / 13.0, places=12)
        self.assertAlmostEqual(result.weights[1], 4.0 / 13.0, places=12)
        self.assertAlmostEqual(result.merges[0].distance, math.sqrt(0.45), places=12)

    def test_three_asset_hand_computable_case(self):
        covariance = [
            [0.04, 0.02, 0.0],
            [0.02, 0.09, 0.0],
            [0.0, 0.0, 0.16],
        ]
        result = pr.hierarchical_risk_parity(covariance)
        self.assertEqual(result.status, "OK")
        # correlations: rho_01 = 1/3 -> d = sqrt(1/3); rho_02 = rho_12 = 0 -> sqrt(0.5)
        self.assertEqual(result.merges[0].left, (0,))
        self.assertEqual(result.merges[0].right, (1,))
        self.assertAlmostEqual(result.merges[0].distance, math.sqrt(1.0 / 3.0), places=12)
        self.assertEqual(result.merges[1].left, (0, 1))
        self.assertEqual(result.merges[1].right, (2,))
        self.assertAlmostEqual(result.merges[1].distance, math.sqrt(0.5), places=12)
        self.assertEqual(result.leaf_order, (0, 1, 2))
        # Independent oracle:
        # leaf order (0, 1, 2); recursive bisection splits at floor(3/2) = 1 so
        # the root split is left=[0], right=[1, 2].
        # var({0}) = 0.04; cluster {1,2} inverse-variance weights:
        #   (1/0.09, 1/0.16) normalized -> (0.64, 0.36);
        #   var({1,2}) = 0.64^2*0.09 + 0.36^2*0.16 = 0.0576.
        # root left factor alpha = 1 - 0.04/(0.04 + 0.0576) = 0.0576/0.0976
        #   = 36/61; right side receives 25/61.
        # inner [1, 2] split: alpha = 1 - 0.09/(0.09 + 0.16) = 16/25.
        # weights = (36/61, (25/61)*(16/25), (25/61)*(9/25))
        #         = (36/61, 16/61, 9/61).
        self.assertAlmostEqual(result.weights[0], 36.0 / 61.0, places=12)
        self.assertAlmostEqual(result.weights[1], 16.0 / 61.0, places=12)
        self.assertAlmostEqual(result.weights[2], 9.0 / 61.0, places=12)
        self.assertAlmostEqual(sum(result.weights), 1.0, places=12)
        self.assertTrue(all(weight >= 0.0 for weight in result.weights))

    def test_permutation_invariance_up_to_labels(self):
        covariance = [
            [0.04, 0.02, 0.0],
            [0.02, 0.09, 0.0],
            [0.0, 0.0, 0.16],
        ]
        base = pr.hierarchical_risk_parity(covariance).weights
        permutation = [2, 0, 1]
        permuted = [[covariance[i][j] for j in permutation] for i in permutation]
        weights = pr.hierarchical_risk_parity(permuted).weights
        for new_index, old_index in enumerate(permutation):
            self.assertAlmostEqual(weights[new_index], base[old_index], places=12)

    def test_deterministic_and_normalized(self):
        covariance = [
            [0.04, 0.02, 0.0],
            [0.02, 0.09, 0.0],
            [0.0, 0.0, 0.16],
        ]
        first = pr.hierarchical_risk_parity(covariance)
        second = pr.hierarchical_risk_parity(covariance)
        self.assertEqual(first, second)
        self.assertEqual(first.to_dict(), second.to_dict())
        self.assertAlmostEqual(sum(first.weights), 1.0, places=12)
        self.assertTrue(all(weight >= 0.0 for weight in first.weights))

    def test_single_asset(self):
        result = pr.hierarchical_risk_parity([[0.04]])
        self.assertEqual(result.weights, (1.0,))
        self.assertEqual(result.leaf_order, (0,))
        self.assertEqual(result.merges, ())
        self.assertEqual(result.n_assets, 1)
        self.assertEqual(result.status, "OK")

    def test_collinear_assets_documented_behavior(self):
        # Perfect correlation (rank-1 covariance): distance is 0, still computable.
        covariance = [[0.04, 0.02], [0.02, 0.01]]
        result = pr.hierarchical_risk_parity(covariance)
        self.assertEqual(result.status, "OK")
        self.assertAlmostEqual(result.merges[0].distance, 0.0, places=12)
        # inverse-variance split of variances 0.04 and 0.01 -> (0.2, 0.8)
        self.assertAlmostEqual(result.weights[0], 0.2, places=12)
        self.assertAlmostEqual(result.weights[1], 0.8, places=12)
        self.assertEqual(result.leaf_order, (1, 0))

    def test_zero_variance_fail_closed(self):
        with self.assertRaises(pr.PortfolioRiskError) as ctx:
            pr.hierarchical_risk_parity([[0.04, 0.0], [0.0, 0.0]])
        self.assertEqual(ctx.exception.code, "ZERO_VARIANCE")
        with self.assertRaises(pr.PortfolioRiskError) as ctx:
            pr.hierarchical_risk_parity([[0.0, 0.0], [0.0, 0.0]])
        self.assertEqual(ctx.exception.code, "ZERO_VARIANCE")
        with self.assertRaises(pr.PortfolioRiskError) as ctx:
            pr.hierarchical_risk_parity([[0.04, 0.0], [0.0, -0.01]])
        self.assertEqual(ctx.exception.code, "INVALID_COVARIANCE")

    def test_validation_fail_closed(self):
        with self.assertRaises(pr.PortfolioRiskError) as ctx:
            pr.hierarchical_risk_parity([[0.04, 0.01], [0.0, 0.09]])
        self.assertEqual(ctx.exception.code, "INVALID_COVARIANCE")
        with self.assertRaises(pr.PortfolioRiskError) as ctx:
            pr.hierarchical_risk_parity([[0.04, 0.1], [0.1, 0.09]])
        self.assertEqual(ctx.exception.code, "INVALID_COVARIANCE")
        with self.assertRaises(ValueError):
            pr.hierarchical_risk_parity([[0.04, float("nan")], [float("nan"), 0.09]])
        with self.assertRaises(ValueError):
            pr.hierarchical_risk_parity([])
        with self.assertRaises(pr.PortfolioRiskError) as ctx:
            pr.hierarchical_risk_parity([[0.04, 0.0], [0.0, 0.09]], linkage="average")
        self.assertEqual(ctx.exception.code, "INVALID_PARAMETER")

    def test_hrp_from_returns_matches_covariance_path(self):
        returns = [
            [0.01, 0.02, -0.01],
            [-0.01, 0.0, 0.02],
            [0.02, 0.01, 0.0],
            [-0.02, -0.01, -0.01],
        ]
        covariance = pr.sample_covariance(returns)
        direct = pr.hierarchical_risk_parity(covariance)
        via_returns = pr.hrp_from_returns(returns)
        self.assertEqual(direct.weights, via_returns.weights)
        self.assertEqual(direct.leaf_order, via_returns.leaf_order)
        self.assertEqual(direct.merges, via_returns.merges)
        self.assertAlmostEqual(sum(via_returns.weights), 1.0, places=12)
        self.assertTrue(all(weight >= 0.0 for weight in via_returns.weights))
        with self.assertRaises(pr.PortfolioRiskError) as ctx:
            pr.hrp_from_returns([[0.01, 0.02]])
        self.assertEqual(ctx.exception.code, "INSUFFICIENT_OBSERVATIONS")


class ConcentrationTests(unittest.TestCase):
    def test_hand_values_three_assets(self):
        result = pr.concentration_metrics([0.5, 0.3, 0.2], top_k=2)
        self.assertAlmostEqual(result.hhi, 0.38, places=12)
        self.assertAlmostEqual(result.effective_n, 1.0 / 0.38, places=12)
        self.assertAlmostEqual(result.max_weight, 0.5, places=12)
        self.assertAlmostEqual(result.top_k_concentration, 0.8, places=12)
        self.assertEqual(result.n_assets, 3)
        self.assertEqual(result.top_k, 2)
        self.assertEqual(result.status, "OK")
        self.assertIsNone(result.reason)

    def test_equal_weights_effective_n(self):
        result = pr.concentration_metrics([0.25, 0.25, 0.25, 0.25])
        self.assertAlmostEqual(result.hhi, 0.25, places=12)
        self.assertAlmostEqual(result.effective_n, 4.0, places=12)
        self.assertAlmostEqual(result.max_weight, 0.25, places=12)
        self.assertAlmostEqual(result.top_k_concentration, 0.75, places=12)

    def test_single_asset(self):
        result = pr.concentration_metrics([1.0])
        self.assertEqual(result.n_assets, 1)
        self.assertAlmostEqual(result.hhi, 1.0, places=12)
        self.assertAlmostEqual(result.effective_n, 1.0, places=12)
        self.assertAlmostEqual(result.max_weight, 1.0, places=12)
        self.assertAlmostEqual(result.top_k_concentration, 1.0, places=12)

    def test_raw_weights_are_normalized(self):
        result = pr.concentration_metrics([2.0, 6.0], top_k=1)
        self.assertAlmostEqual(result.total_weight, 8.0, places=12)
        self.assertAlmostEqual(result.hhi, 0.625, places=12)
        self.assertAlmostEqual(result.effective_n, 1.6, places=12)
        self.assertAlmostEqual(result.max_weight, 0.75, places=12)
        self.assertAlmostEqual(result.top_k_concentration, 0.75, places=12)
        self.assertEqual(result.normalized_weights, (0.25, 0.75))

    def test_invalid_weights_rejected(self):
        cases = (
            [],
            [-0.1, 1.1],
            [0.0, 0.0],
            [0.5, float("nan")],
            [0.5, float("inf")],
            "weights",
        )
        for bad in cases:
            with self.assertRaises(ValueError, msg=repr(bad)):
                pr.concentration_metrics(bad)
        with self.assertRaises(pr.PortfolioRiskError) as ctx:
            pr.concentration_metrics([-0.1, 1.1])
        self.assertEqual(ctx.exception.code, "INVALID_WEIGHTS")
        with self.assertRaises(pr.PortfolioRiskError) as ctx:
            pr.concentration_metrics([0.0, 0.0])
        self.assertEqual(ctx.exception.code, "INVALID_WEIGHTS")
        with self.assertRaises(ValueError):
            pr.concentration_metrics([0.5, 0.5], top_k=0)
        with self.assertRaises(ValueError):
            pr.concentration_metrics([0.5, 0.5], top_k=True)


class VolatilityTargetTests(unittest.TestCase):
    def setUp(self):
        self.covariance = [[0.04, 0.0], [0.0, 0.09]]
        self.base = [0.5, 0.5]

    def test_scaling_hits_target_without_clamping(self):
        realized = math.sqrt(0.25 * 0.04 + 0.25 * 0.09)
        result = pr.volatility_target_weights(self.base, self.covariance, 0.10, 2.0)
        expected_scale = 0.10 / realized
        self.assertEqual(result.status, "OK")
        self.assertAlmostEqual(result.realized_volatility, realized, places=12)
        self.assertAlmostEqual(result.unclamped_scale, expected_scale, places=12)
        self.assertAlmostEqual(result.scale, expected_scale, places=12)
        self.assertFalse(result.clamped)
        self.assertAlmostEqual(result.weights[0], 0.5 * expected_scale, places=12)
        self.assertAlmostEqual(result.weights[1], 0.5 * expected_scale, places=12)
        achieved = pr.portfolio_volatility(list(result.weights), self.covariance)
        self.assertAlmostEqual(achieved, 0.10, places=12)

    def test_upper_leverage_clamp(self):
        result = pr.volatility_target_weights(self.base, self.covariance, 1.0, 2.0)
        self.assertTrue(result.clamped)
        self.assertAlmostEqual(result.scale, 2.0, places=12)
        self.assertAlmostEqual(result.weights[0], 1.0, places=12)
        self.assertAlmostEqual(result.weights[1], 1.0, places=12)
        self.assertEqual(result.max_leverage, 2.0)
        self.assertEqual(result.min_leverage, 0.0)

    def test_lower_leverage_clamp(self):
        result = pr.volatility_target_weights(
            self.base, self.covariance, 0.01, 2.0, min_leverage=0.5
        )
        self.assertTrue(result.clamped)
        self.assertAlmostEqual(result.scale, 0.5, places=12)
        self.assertAlmostEqual(result.weights[0], 0.25, places=12)
        self.assertAlmostEqual(result.weights[1], 0.25, places=12)

    def test_zero_volatility_fail_closed(self):
        with self.assertRaises(pr.PortfolioRiskError) as ctx:
            pr.volatility_target_weights([0.5, 0.5], [[0.0, 0.0], [0.0, 0.0]], 0.1, 2.0)
        self.assertEqual(ctx.exception.code, "ZERO_VARIANCE")
        with self.assertRaises(pr.PortfolioRiskError) as ctx:
            pr.volatility_target_weights([0.0, 0.0], self.covariance, 0.1, 2.0)
        self.assertEqual(ctx.exception.code, "ZERO_VARIANCE")

    def test_validation_fail_closed(self):
        with self.assertRaises(pr.PortfolioRiskError) as ctx:
            pr.volatility_target_weights([-0.5, 1.5], self.covariance, 0.1, 2.0)
        self.assertEqual(ctx.exception.code, "INVALID_WEIGHTS")
        for bad_target in (0.0, -0.1, float("nan"), float("inf")):
            with self.assertRaises(ValueError, msg=repr(bad_target)):
                pr.volatility_target_weights(self.base, self.covariance, bad_target, 2.0)
        with self.assertRaises(ValueError):
            pr.volatility_target_weights(self.base, self.covariance, 0.1, 2.0, min_leverage=-0.1)
        with self.assertRaises(ValueError):
            pr.volatility_target_weights(self.base, self.covariance, 0.1, 1.0, min_leverage=2.0)
        with self.assertRaises(ValueError):
            pr.volatility_target_weights(self.base, self.covariance, 0.1, float("nan"))
        with self.assertRaises(ValueError):
            pr.volatility_target_weights(self.base, [[0.04, 0.0]], 0.1, 2.0)
        with self.assertRaises(ValueError):
            pr.volatility_target_weights([], self.covariance, 0.1, 2.0)


class DrawdownTests(unittest.TestCase):
    def test_within_threshold_unchanged(self):
        result = pr.drawdown_aware_weights([0.6, 0.4], [100.0, 110.0, 105.0, 120.0], 0.05, 0.5)
        self.assertFalse(result.applied)
        self.assertEqual(result.weights, (0.6, 0.4))
        self.assertEqual(result.base_weights, (0.6, 0.4))
        self.assertAlmostEqual(result.cash_weight, 0.0, places=12)
        self.assertAlmostEqual(result.current_drawdown, 0.0, places=12)
        self.assertAlmostEqual(result.max_drawdown_observed, 5.0 / 110.0, places=12)
        self.assertAlmostEqual(result.peak, 120.0, places=12)
        self.assertEqual(result.reason, "DRAWDOWN_WITHIN_THRESHOLD")
        self.assertEqual(result.status, "OK")

    def test_exceed_threshold_scales_by_derisk_factor(self):
        result = pr.drawdown_aware_weights([0.6, 0.4], [100.0, 120.0, 90.0], 0.2, 0.5)
        self.assertTrue(result.applied)
        self.assertAlmostEqual(result.current_drawdown, 0.25, places=12)
        self.assertAlmostEqual(result.max_drawdown_observed, 0.25, places=12)
        self.assertAlmostEqual(result.peak, 120.0, places=12)
        self.assertAlmostEqual(result.weights[0], 0.3, places=12)
        self.assertAlmostEqual(result.weights[1], 0.2, places=12)
        self.assertAlmostEqual(result.cash_weight, 0.5, places=12)
        self.assertAlmostEqual(
            result.weights[0] + result.weights[1] + result.cash_weight, 1.0, places=12
        )
        self.assertEqual(result.reason, "DRAWDOWN_THRESHOLD_EXCEEDED")

    def test_threshold_is_strict_and_new_high_resets_current_drawdown(self):
        boundary = pr.drawdown_aware_weights([0.5, 0.5], [100.0, 80.0], 0.2, 0.5)
        self.assertAlmostEqual(boundary.current_drawdown, 0.2, places=12)
        self.assertFalse(boundary.applied)
        self.assertEqual(boundary.weights, (0.5, 0.5))
        recovered = pr.drawdown_aware_weights([0.5, 0.5], [100.0, 80.0, 120.0], 0.2, 0.5)
        self.assertFalse(recovered.applied)
        self.assertAlmostEqual(recovered.current_drawdown, 0.0, places=12)
        self.assertAlmostEqual(recovered.max_drawdown_observed, 0.2, places=12)
        self.assertAlmostEqual(recovered.peak, 120.0, places=12)

    def test_single_point_equity_curve(self):
        result = pr.drawdown_aware_weights([0.5, 0.5], [100.0], 0.1, 0.5)
        self.assertFalse(result.applied)
        self.assertAlmostEqual(result.current_drawdown, 0.0, places=12)
        self.assertAlmostEqual(result.max_drawdown_observed, 0.0, places=12)
        self.assertAlmostEqual(result.peak, 100.0, places=12)

    def test_equity_curve_validation_fail_closed(self):
        base = [0.5, 0.5]
        bad_curves = (
            [],
            [0.0, 100.0],
            [-5.0, 10.0],
            [100.0, float("nan")],
            [100.0, float("inf")],
            "curve",
            [None],
        )
        for bad in bad_curves:
            with self.assertRaises(pr.PortfolioRiskError, msg=repr(bad)) as ctx:
                pr.drawdown_aware_weights(base, bad, 0.1, 0.5)
            self.assertEqual(ctx.exception.code, "INVALID_EQUITY_CURVE")

    def test_parameter_and_weight_validation_fail_closed(self):
        base = [0.5, 0.5]
        for bad_threshold in (0.0, 1.0, -0.1, 1.5, float("nan")):
            with self.assertRaises(ValueError, msg=repr(bad_threshold)):
                pr.drawdown_aware_weights(base, [100.0, 90.0], bad_threshold, 0.5)
        for bad_factor in (0.0, 1.0, -0.2, 1.2, float("nan")):
            with self.assertRaises(ValueError, msg=repr(bad_factor)):
                pr.drawdown_aware_weights(base, [100.0, 90.0], 0.1, bad_factor)
        with self.assertRaises(pr.PortfolioRiskError) as ctx:
            pr.drawdown_aware_weights([-0.5, 1.5], [100.0, 90.0], 0.1, 0.5)
        self.assertEqual(ctx.exception.code, "INVALID_WEIGHTS")
        with self.assertRaises(pr.PortfolioRiskError) as ctx:
            pr.drawdown_aware_weights([0.0, 0.0], [100.0, 90.0], 0.1, 0.5)
        self.assertEqual(ctx.exception.code, "INVALID_WEIGHTS")


class RiskBudgetTests(unittest.TestCase):
    def test_diagonal_equal_budgets_equal_risk_contribution(self):
        covariance = [[0.04, 0.0], [0.0, 0.09]]
        result = pr.risk_budget_weights(covariance, [1.0, 1.0])
        self.assertEqual(result.status, "OK")
        self.assertIsNone(result.reason)
        self.assertTrue(result.converged)
        # inverse-volatility weights: (1/0.2, 1/0.3) normalized -> (0.6, 0.4)
        self.assertAlmostEqual(result.weights[0], 0.6, places=12)
        self.assertAlmostEqual(result.weights[1], 0.4, places=12)
        self.assertAlmostEqual(result.risk_contributions[0], 0.0144, places=12)
        self.assertAlmostEqual(result.risk_contributions[1], 0.0144, places=12)
        self.assertAlmostEqual(result.risk_contribution_shares[0], 0.5, places=12)
        self.assertAlmostEqual(result.risk_contribution_shares[1], 0.5, places=12)
        self.assertLessEqual(result.iterations, 1)
        self.assertAlmostEqual(result.budgets_normalized[0], 0.5, places=12)

    def test_diagonal_unequal_budgets(self):
        covariance = [[0.04, 0.0], [0.0, 0.09]]
        result = pr.risk_budget_weights(covariance, [1.0, 4.0])
        self.assertTrue(result.converged)
        self.assertEqual(result.status, "OK")
        # diagonal solution: w_i proportional to sqrt(budget_i) / sigma_i
        # sqrt(1)/0.2 = 5, sqrt(4)/0.3 = 6.666..., normalized -> (3/7, 4/7)
        self.assertAlmostEqual(result.weights[0], 3.0 / 7.0, places=10)
        self.assertAlmostEqual(result.weights[1], 4.0 / 7.0, places=10)
        self.assertAlmostEqual(result.risk_contribution_shares[0], 0.2, places=9)
        self.assertAlmostEqual(result.risk_contribution_shares[1], 0.8, places=9)

    def test_general_correlated_covariance_converges(self):
        covariance = [
            [0.040, 0.010, 0.008],
            [0.010, 0.090, 0.015],
            [0.008, 0.015, 0.0225],
        ]
        budgets = [0.5, 0.3, 0.2]
        result = pr.risk_budget_weights(covariance, budgets)
        self.assertTrue(result.converged)
        self.assertEqual(result.status, "OK")
        self.assertIsNone(result.reason)
        self.assertLessEqual(result.max_abs_error, 1e-10)
        self.assertAlmostEqual(sum(result.weights), 1.0, places=12)
        self.assertTrue(all(weight >= 0.0 for weight in result.weights))
        for share, target in zip(result.risk_contribution_shares, budgets):
            self.assertAlmostEqual(share, target, places=9)
        variance = pr.portfolio_volatility(result.weights, covariance) ** 2
        self.assertAlmostEqual(sum(result.risk_contributions), variance, places=12)
        self.assertAlmostEqual(sum(result.risk_contribution_shares), 1.0, places=12)

    def test_not_converged_reports_explicit_status(self):
        covariance = [
            [0.040, 0.010, 0.008],
            [0.010, 0.090, 0.015],
            [0.008, 0.015, 0.0225],
        ]
        result = pr.risk_budget_weights(
            covariance, [0.5, 0.3, 0.2], max_iterations=1, tolerance=1e-15
        )
        self.assertFalse(result.converged)
        self.assertEqual(result.status, "NOT_CONVERGED")
        self.assertEqual(result.reason, "MAX_ITERATIONS_EXCEEDED")
        self.assertEqual(result.iterations, 1)
        self.assertGreater(result.max_abs_error, 1e-15)
        self.assertAlmostEqual(sum(result.weights), 1.0, places=12)
        self.assertEqual(len(result.risk_contribution_shares), 3)

    def test_single_asset(self):
        result = pr.risk_budget_weights([[0.04]], [2.5])
        self.assertEqual(result.weights, (1.0,))
        self.assertTrue(result.converged)
        self.assertEqual(result.status, "OK")
        self.assertEqual(result.risk_contributions, (0.04,))
        self.assertEqual(result.risk_contribution_shares, (1.0,))
        self.assertEqual(result.iterations, 0)
        self.assertEqual(result.budgets_normalized, (1.0,))

    def test_zero_budget_asset_stays_zero_weight(self):
        covariance = [[0.04, 0.0], [0.0, 0.09]]
        result = pr.risk_budget_weights(covariance, [1.0, 0.0])
        self.assertTrue(result.converged)
        self.assertEqual(result.status, "OK")
        self.assertAlmostEqual(result.weights[0], 1.0, places=12)
        self.assertAlmostEqual(result.weights[1], 0.0, places=12)
        self.assertAlmostEqual(result.risk_contribution_shares[0], 1.0, places=12)
        self.assertAlmostEqual(result.risk_contribution_shares[1], 0.0, places=12)

    def test_negative_correlation_non_positive_risk_contribution(self):
        covariance = [[1.0, -0.9], [-0.9, 1.0]]
        result = pr.risk_budget_weights(covariance, [1.0, 0.1])
        self.assertFalse(result.converged)
        self.assertEqual(result.status, "NON_POSITIVE_RISK_CONTRIBUTION")
        self.assertEqual(result.reason, "NON_POSITIVE_RISK_CONTRIBUTION_DETECTED")
        self.assertIsNone(result.risk_contributions)
        self.assertIsNone(result.risk_contribution_shares)
        self.assertIsNone(result.max_abs_error)

    def test_invalid_inputs_rejected(self):
        covariance = [[0.04, 0.0], [0.0, 0.09]]
        with self.assertRaises(pr.PortfolioRiskError) as ctx:
            pr.risk_budget_weights(covariance, [-0.1, 1.1])
        self.assertEqual(ctx.exception.code, "INVALID_BUDGETS")
        with self.assertRaises(pr.PortfolioRiskError) as ctx:
            pr.risk_budget_weights(covariance, [0.0, 0.0])
        self.assertEqual(ctx.exception.code, "INVALID_BUDGETS")
        with self.assertRaises(pr.PortfolioRiskError) as ctx:
            pr.risk_budget_weights(covariance, [1.0])
        self.assertEqual(ctx.exception.code, "DIMENSION_MISMATCH")
        with self.assertRaises(ValueError):
            pr.risk_budget_weights(covariance, [float("nan"), 1.0])
        with self.assertRaises(ValueError):
            pr.risk_budget_weights(covariance, "budgets")
        with self.assertRaises(pr.PortfolioRiskError) as ctx:
            pr.risk_budget_weights([[0.04, 0.0], [0.0, 0.0]], [1.0, 1.0])
        self.assertEqual(ctx.exception.code, "ZERO_VARIANCE")
        with self.assertRaises(ValueError):
            pr.risk_budget_weights([[0.04, 0.01], [0.0, 0.09]], [1.0, 1.0])
        with self.assertRaises(ValueError):
            pr.risk_budget_weights(covariance, [1.0, 1.0], max_iterations=0)
        with self.assertRaises(ValueError):
            pr.risk_budget_weights(covariance, [1.0, 1.0], tolerance=0.0)
        with self.assertRaises(ValueError):
            pr.risk_budget_weights(covariance, [1.0, 1.0], damping=0.0)
        with self.assertRaises(ValueError):
            pr.risk_budget_weights(covariance, [1.0, 1.0], damping=1.5)
        with self.assertRaises(ValueError):
            pr.risk_budget_weights(covariance, [1.0, 1.0], damping=float("nan"))


class StressTests(unittest.TestCase):
    def setUp(self):
        self.weights = [0.5, 0.3, 0.2]
        self.covariance = [
            [0.04, 0.01, 0.0],
            [0.01, 0.09, 0.02],
            [0.0, 0.02, 0.16],
        ]

    def test_hand_computed_scenario_losses(self):
        scenarios = [
            {"name": "uniform_crash", "type": "uniform_shock", "shock": -0.2},
            {"name": "vector", "type": "vector_shock", "shocks": [-0.1, -0.2, 0.05]},
            {"name": "corr_one", "type": "correlation_to_one", "confidence": 0.95},
        ]
        result = pr.stress_test_weights(self.weights, self.covariance, scenarios)
        self.assertEqual(result.status, "OK")
        self.assertIsNone(result.reason)
        self.assertEqual(len(result.scenarios), 3)
        by_name = {outcome.name: outcome for outcome in result.scenarios}

        uniform = by_name["uniform_crash"]
        self.assertEqual(uniform.scenario_type, "uniform_shock")
        self.assertAlmostEqual(uniform.portfolio_return, -0.2, places=12)
        self.assertAlmostEqual(uniform.loss, 0.2, places=12)
        self.assertIsNone(uniform.stressed_volatility)

        vector = by_name["vector"]
        # 0.5*(-0.1) + 0.3*(-0.2) + 0.2*0.05 = -0.05 - 0.06 + 0.01 = -0.10
        self.assertAlmostEqual(vector.portfolio_return, -0.10, places=12)
        self.assertAlmostEqual(vector.loss, 0.10, places=12)

        corr = by_name["corr_one"]
        # off-diagonals become sign(cov_ij) * sqrt(diag_i * diag_j):
        # cov01' = 0.06, cov02' = 0, cov12' = 0.12
        # w^T Sigma' w = 0.5*0.038 + 0.3*0.081 + 0.2*0.068 = 0.0569
        stressed_covariance = [
            [0.04, 0.06, 0.0],
            [0.06, 0.09, 0.12],
            [0.0, 0.12, 0.16],
        ]
        expected_volatility = math.sqrt(0.0569)
        self.assertAlmostEqual(
            pr.portfolio_volatility(self.weights, stressed_covariance),
            expected_volatility,
            places=12,
        )
        self.assertAlmostEqual(corr.stressed_volatility, expected_volatility, places=12)
        self.assertAlmostEqual(corr.portfolio_return, 0.0, places=12)
        z = statistics.NormalDist().inv_cdf(0.95)
        phi = math.exp(-0.5 * z * z) / math.sqrt(2.0 * math.pi)
        expected_loss = expected_volatility * phi / 0.05
        self.assertAlmostEqual(corr.loss, expected_loss, places=10)
        self.assertEqual(result.worst_case_scenario, "corr_one")
        self.assertAlmostEqual(result.worst_case_loss, expected_loss, places=10)

    def test_sign_preserving_negative_correlation(self):
        covariance = [[0.04, -0.01], [-0.01, 0.09]]
        weights = [0.5, 0.5]
        scenario = [{"name": "corr_one", "type": "correlation_to_one", "confidence": 0.95}]
        result = pr.stress_test_weights(weights, covariance, scenario)
        # stressed off-diagonal = -sqrt(0.04 * 0.09) = -0.06
        # variance = 0.25*0.04 + 2*0.25*(-0.06) + 0.25*0.09 = 0.0025 -> vol 0.05
        outcome = result.scenarios[0]
        self.assertAlmostEqual(outcome.stressed_volatility, 0.05, places=12)
        self.assertAlmostEqual(outcome.loss, 0.05 * 2.062712807507429, places=8)

    def test_gain_scenario_reports_negative_loss(self):
        scenario = [{"name": "rally", "type": "uniform_shock", "shock": 0.1}]
        result = pr.stress_test_weights([1.0, 0.0], [[0.04, 0.0], [0.0, 0.09]], scenario)
        self.assertAlmostEqual(result.scenarios[0].portfolio_return, 0.1, places=12)
        self.assertAlmostEqual(result.scenarios[0].loss, -0.1, places=12)
        self.assertEqual(result.worst_case_scenario, "rally")
        self.assertAlmostEqual(result.worst_case_loss, -0.1, places=12)

    def test_correlation_scenario_uses_mean_shock_drift(self):
        covariance = [[0.04, 0.0], [0.0, 0.09]]
        weights = [0.5, 0.5]
        scenario = [
            {
                "name": "corr_drift",
                "type": "correlation_to_one",
                "confidence": 0.95,
                "mean_shock": -0.1,
            }
        ]
        result = pr.stress_test_weights(weights, covariance, scenario)
        stressed_volatility = math.sqrt(0.25 * 0.04 + 0.25 * 0.09)
        expected_mean = -0.1
        expected_loss = -expected_mean + stressed_volatility * 2.062712807507429
        self.assertAlmostEqual(result.scenarios[0].portfolio_return, expected_mean, places=12)
        self.assertAlmostEqual(result.scenarios[0].loss, expected_loss, places=8)

    def test_malformed_scenarios_rejected(self):
        covariance = [[0.04, 0.0], [0.0, 0.09]]
        weights = [0.5, 0.5]
        cases = [
            [],
            "not-a-list",
            [42],
            [{"type": "uniform_shock", "shock": -0.1}],
            [{"name": "  ", "type": "uniform_shock", "shock": -0.1}],
            [{"name": "x", "type": "unknown", "shock": -0.1}],
            [{"name": "x", "shock": -0.1}],
            [{"name": "x", "type": "uniform_shock"}],
            [{"name": "x", "type": "uniform_shock", "shock": float("nan")}],
            [{"name": "x", "type": "uniform_shock", "shock": "big"}],
            [{"name": "x", "type": "vector_shock", "shocks": [-0.1]}],
            [{"name": "x", "type": "vector_shock", "shocks": [-0.1, float("inf")]}],
            [{"name": "x", "type": "vector_shock", "shocks": "short"}],
            [{"name": "x", "type": "correlation_to_one", "confidence": 1.0}],
            [{"name": "x", "type": "correlation_to_one", "confidence": float("nan")}],
            [{"name": "x", "type": "correlation_to_one", "mean_shock": float("nan")}],
        ]
        for bad in cases:
            with self.assertRaises(pr.PortfolioRiskError, msg=repr(bad)) as ctx:
                pr.stress_test_weights(weights, covariance, bad)
            self.assertEqual(ctx.exception.code, "MALFORMED_SCENARIO", msg=repr(bad))

    def test_weight_and_covariance_validation(self):
        valid_scenario = [{"name": "x", "type": "uniform_shock", "shock": -0.1}]
        with self.assertRaises(ValueError):
            pr.stress_test_weights([0.5], [[0.04, 0.0], [0.0, 0.09]], valid_scenario)
        with self.assertRaises(ValueError):
            pr.stress_test_weights([0.5, 0.5], [[0.04, 0.01], [0.0, 0.09]], valid_scenario)
        with self.assertRaises(ValueError):
            pr.stress_test_weights([], [[0.04, 0.0], [0.0, 0.09]], valid_scenario)
        with self.assertRaises(ValueError):
            pr.stress_test_weights([0.5, float("nan")], [[0.04, 0.0], [0.0, 0.09]], valid_scenario)


class CliTests(unittest.TestCase):
    def _run_cli(self, args, stdin_text=None):
        return subprocess.run(
            [sys.executable, "-B", str(SCRIPT), *args],
            input=stdin_text,
            capture_output=True,
            text=True,
            check=False,
        )

    def _write_input(self, directory, payload):
        path = Path(directory) / "input.json"
        path.write_text(json.dumps(payload), encoding="utf-8")
        return path

    def test_historical_es_roundtrip(self):
        payload = {"returns": [-0.10, -0.05, 0.0, 0.02, 0.04], "confidence": 0.8}
        with tempfile.TemporaryDirectory() as temporary:
            path = self._write_input(temporary, payload)
            completed = self._run_cli(["historical-es", "--input", str(path)])
        self.assertEqual(completed.returncode, 0, msg=completed.stderr)
        output = json.loads(completed.stdout)
        self.assertEqual(output["status"], "OK")
        self.assertEqual(output["method"], "HISTORICAL")
        self.assertEqual(output["observations"], 5)
        # tail mass = 0.2 * 5 = 1 -> worst return -0.10 -> loss 0.10
        self.assertAlmostEqual(output["expected_shortfall"], 0.10, places=12)

    def test_hrp_roundtrip_from_covariance_and_stdin_returns(self):
        covariance = [[0.04, 0.0], [0.0, 0.09]]
        with tempfile.TemporaryDirectory() as temporary:
            path = self._write_input(temporary, {"covariance": covariance})
            completed = self._run_cli(["hrp", "--input", str(path)])
        self.assertEqual(completed.returncode, 0, msg=completed.stderr)
        output = json.loads(completed.stdout)
        self.assertAlmostEqual(output["weights"][0], 9.0 / 13.0, places=12)
        self.assertAlmostEqual(output["weights"][1], 4.0 / 13.0, places=12)
        self.assertEqual(output["leaf_order"], [0, 1])
        self.assertEqual(output["status"], "OK")

        returns_payload = {"returns": [[0.01, 0.0], [-0.01, 0.01], [0.02, -0.01], [-0.02, 0.0]]}
        completed = self._run_cli(["hrp"], stdin_text=json.dumps(returns_payload))
        self.assertEqual(completed.returncode, 0, msg=completed.stderr)
        output = json.loads(completed.stdout)
        self.assertAlmostEqual(sum(output["weights"]), 1.0, places=12)
        self.assertEqual(output["n_assets"], 2)

    def test_multiple_commands_roundtrip(self):
        cases = [
            (
                "parametric-es",
                {"mean": 0.0, "std_dev": 1.0, "confidence": 0.95},
                lambda p: self.assertAlmostEqual(p["expected_shortfall"], 2.062712807507429, places=9),
            ),
            (
                "portfolio-es",
                {
                    "weights": [0.5, 0.5],
                    "scenarios": [[-0.10, -0.10], [0.02, 0.04]],
                    "confidence": 0.5,
                },
                lambda p: self.assertAlmostEqual(p["expected_shortfall"], 0.10, places=12),
            ),
            (
                "covariance",
                {"returns": [[1, 0], [2, 1], [3, 0], [4, 2]]},
                lambda p: self.assertAlmostEqual(p["covariance"][0][1], 5.0 / 6.0, places=12),
            ),
            (
                "portfolio-volatility",
                {"weights": [0.5, 0.5], "covariance": [[4.0, 1.0], [1.0, 9.0]]},
                lambda p: self.assertAlmostEqual(p["volatility"], math.sqrt(3.75), places=12),
            ),
            (
                "risk-contributions",
                {"weights": [0.5, 0.5], "covariance": [[1.0, 1.0], [1.0, 1.0]]},
                lambda p: self.assertEqual(p["status"], "SINGULAR_COVARIANCE"),
            ),
            (
                "concentration",
                {"weights": [0.5, 0.3, 0.2], "top_k": 2},
                lambda p: self.assertAlmostEqual(p["hhi"], 0.38, places=12),
            ),
            (
                "vol-target",
                {
                    "base_weights": [0.5, 0.5],
                    "covariance": [[0.04, 0.0], [0.0, 0.09]],
                    "target_volatility": 0.1,
                    "max_leverage": 2.0,
                },
                lambda p: self.assertFalse(p["clamped"]),
            ),
            (
                "drawdown",
                {
                    "base_weights": [0.6, 0.4],
                    "equity_curve": [100.0, 120.0, 90.0],
                    "max_drawdown": 0.2,
                    "derisk_factor": 0.5,
                },
                lambda p: (
                    self.assertTrue(p["applied"]),
                    self.assertAlmostEqual(p["cash_weight"], 0.5, places=12),
                ),
            ),
            (
                "risk-budget",
                {"covariance": [[0.04, 0.0], [0.0, 0.09]], "budgets": [1.0, 1.0]},
                lambda p: (
                    self.assertTrue(p["converged"]),
                    self.assertAlmostEqual(p["weights"][0], 0.6, places=12),
                ),
            ),
            (
                "stress",
                {
                    "weights": [0.5, 0.5],
                    "covariance": [[0.04, 0.0], [0.0, 0.09]],
                    "scenarios": [{"name": "u", "type": "uniform_shock", "shock": -0.2}],
                },
                lambda p: (
                    self.assertAlmostEqual(p["worst_case_loss"], 0.2, places=12),
                    self.assertEqual(p["worst_case_scenario"], "u"),
                ),
            ),
        ]
        for command, payload, check in cases:
            with self.subTest(command=command), tempfile.TemporaryDirectory() as temporary:
                path = self._write_input(temporary, payload)
                completed = self._run_cli([command, "--input", str(path)])
                self.assertEqual(completed.returncode, 0, msg=f"{command}: {completed.stderr}")
                check(json.loads(completed.stdout))

    def test_invalid_input_returns_nonzero_exit(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            bad_json = directory / "bad.json"
            bad_json.write_text("{not valid json", encoding="utf-8")
            completed = self._run_cli(["historical-es", "--input", str(bad_json)])
            self.assertNotEqual(completed.returncode, 0)
            self.assertEqual(completed.stdout, "")
            error = json.loads(completed.stderr)
            self.assertEqual(error["status"], "ERROR")
            self.assertEqual(error["code"], "INVALID_JSON")

            invalid_confidence = self._write_input(
                temporary, {"returns": [0.01, 0.02], "confidence": 1.0}
            )
            completed = self._run_cli(["historical-es", "--input", str(invalid_confidence)])
            self.assertNotEqual(completed.returncode, 0)
            self.assertEqual(json.loads(completed.stderr)["code"], "INVALID_CONFIDENCE")

            missing_field = self._write_input(temporary, {"returns": [0.01, 0.02]})
            completed = self._run_cli(["historical-es", "--input", str(missing_field)])
            self.assertNotEqual(completed.returncode, 0)
            self.assertEqual(json.loads(completed.stderr)["code"], "INVALID_ARGUMENT")

            completed = self._run_cli(
                ["historical-es", "--input", str(directory / "missing.json")]
            )
            self.assertNotEqual(completed.returncode, 0)
            self.assertEqual(json.loads(completed.stderr)["code"], "INPUT_READ_ERROR")

            completed = self._run_cli(
                ["hrp"], stdin_text=json.dumps({"covariance": [[0.04, 0.0], [0.0, 0.0]]})
            )
            self.assertNotEqual(completed.returncode, 0)
            self.assertEqual(json.loads(completed.stderr)["code"], "ZERO_VARIANCE")

            completed = self._run_cli(["hrp"], stdin_text=json.dumps({"returns": [[0.01]]}))
            self.assertNotEqual(completed.returncode, 0)
            self.assertEqual(json.loads(completed.stderr)["code"], "INSUFFICIENT_OBSERVATIONS")

            completed = self._run_cli(["bogus-command"], stdin_text="{}")
            self.assertNotEqual(completed.returncode, 0)

            completed = self._run_cli(
                ["hrp"], stdin_text=json.dumps({"returns": [[0.01, 0.02]], "covariance": [[1.0]]})
            )
            self.assertNotEqual(completed.returncode, 0)
            self.assertEqual(json.loads(completed.stderr)["code"], "INVALID_ARGUMENT")


if __name__ == "__main__":
    unittest.main()
