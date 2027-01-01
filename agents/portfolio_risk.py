"""Portfolio and adaptive risk intelligence for Tide V6 (pure Python stdlib).

ADVISORY-ONLY RESEARCH HELPER -- PERMANENTLY ``SIMULATION_ONLY``.

This module produces deterministic, fail-closed analytics intended to be consumed
as advisory inputs by research tooling and dashboards. It:

* NEVER authorizes, places, routes, or modifies orders.
* NEVER bypasses, relaxes, or replaces the authoritative risk engine/limits.
* NEVER touches live trading, broker, credential, ledger, or OMS state.
* Has no network access, no filesystem side effects (other than reading the CLI
  ``--input`` path) and no third-party dependencies.

All functions are deterministic (no randomness, no wall-clock reads) and fail
closed: invalid, non-finite, or undefined inputs raise :class:`PortfolioRiskError`
(a ``ValueError`` subclass carrying a stable ``code``), while computations whose
result is intentionally "unavailable" (e.g. risk contributions under a singular
covariance, non-converged risk budgets) return explicit ``status``/``reason``
codes instead of pretending success.

Sign convention (used consistently everywhere):
    Asset and portfolio *returns* are signed profit/loss fractions, where positive
    values are gains and negative values are losses. "Expected Shortfall" is
    reported as a **positive loss magnitude** (a positive number for a loss), so
    ``expected_shortfall == -tail_mean_return``.

Units: volatility, covariance and returns are in the same (period) units supplied
by the caller. Nothing here annualizes implicitly.
"""

from __future__ import annotations

import argparse
import json
import math
import statistics
import sys
from dataclasses import asdict, dataclass, replace
from pathlib import Path
from typing import Any, Optional, Sequence

__all__ = [
    "ADVISORY_ONLY",
    "PERMANENT_STATUS",
    "SIMULATION_ONLY",
    "PortfolioRiskError",
    "ExpectedShortfallResult",
    "RiskContributionResult",
    "ClusterMerge",
    "HierarchicalRiskParityResult",
    "ConcentrationResult",
    "VolatilityTargetResult",
    "DrawdownAwareResult",
    "RiskBudgetResult",
    "StressScenarioOutcome",
    "StressTestResult",
    "historical_expected_shortfall",
    "parametric_expected_shortfall",
    "portfolio_expected_shortfall",
    "sample_covariance",
    "portfolio_volatility",
    "is_positive_definite",
    "risk_contributions",
    "hierarchical_risk_parity",
    "hrp_from_returns",
    "concentration_metrics",
    "volatility_target_weights",
    "drawdown_aware_weights",
    "risk_budget_weights",
    "stress_test_weights",
    "main",
]

# ---------------------------------------------------------------------------
# Advisory posture (documentation constants; these never change behaviour).
# ---------------------------------------------------------------------------
ADVISORY_ONLY = True
SIMULATION_ONLY = True
PERMANENT_STATUS = "SIMULATION_ONLY"

# ---------------------------------------------------------------------------
# Status / reason codes.
# ---------------------------------------------------------------------------
STATUS_OK = "OK"
STATUS_SINGULAR_COVARIANCE = "SINGULAR_COVARIANCE"
STATUS_NOT_CONVERGED = "NOT_CONVERGED"
STATUS_NON_POSITIVE_RISK_CONTRIBUTION = "NON_POSITIVE_RISK_CONTRIBUTION"

REASON_SINGULAR_COVARIANCE = "COVARIANCE_SINGULAR_OR_NOT_POSITIVE_DEFINITE"
REASON_MAX_ITERATIONS = "MAX_ITERATIONS_EXCEEDED"
REASON_NON_POSITIVE_RC = "NON_POSITIVE_RISK_CONTRIBUTION_DETECTED"
REASON_DRAWDOWN_EXCEEDED = "DRAWDOWN_THRESHOLD_EXCEEDED"
REASON_DRAWDOWN_WITHIN = "DRAWDOWN_WITHIN_THRESHOLD"

# ---------------------------------------------------------------------------
# Error codes (raised via PortfolioRiskError, a ValueError subclass).
# ---------------------------------------------------------------------------
ERR_INVALID_ARGUMENT = "INVALID_ARGUMENT"
ERR_INVALID_PARAMETER = "INVALID_PARAMETER"
ERR_NON_FINITE = "NON_FINITE_VALUE"
ERR_INVALID_CONFIDENCE = "INVALID_CONFIDENCE"
ERR_INVALID_RETURNS = "INVALID_RETURNS"
ERR_INSUFFICIENT_OBSERVATIONS = "INSUFFICIENT_OBSERVATIONS"
ERR_INVALID_COVARIANCE = "INVALID_COVARIANCE"
ERR_DIMENSION_MISMATCH = "DIMENSION_MISMATCH"
ERR_INVALID_WEIGHTS = "INVALID_WEIGHTS"
ERR_ZERO_VARIANCE = "ZERO_VARIANCE"
ERR_NEGATIVE_VARIANCE = "NEGATIVE_VARIANCE"
ERR_INVALID_SCENARIO_MATRIX = "INVALID_SCENARIO_MATRIX"
ERR_INVALID_EQUITY_CURVE = "INVALID_EQUITY_CURVE"
ERR_INVALID_BUDGETS = "INVALID_BUDGETS"
ERR_MALFORMED_SCENARIO = "MALFORMED_SCENARIO"
ERR_INPUT_READ = "INPUT_READ_ERROR"
ERR_INVALID_JSON = "INVALID_JSON"

# ---------------------------------------------------------------------------
# Numeric tolerances (documented, deterministic).
# ---------------------------------------------------------------------------
SYMMETRY_TOLERANCE = 1e-9
CORRELATION_TOLERANCE = 1e-6
ZERO_VARIANCE_TOLERANCE = 1e-12  # relative to the largest diagonal entry
NEGATIVE_VARIANCE_TOLERANCE = 1e-9
DEFAULT_PD_TOLERANCE = 1e-10  # relative to the largest covariance diagonal
DEFAULT_RISK_BUDGET_MAX_ITERATIONS = 1000
DEFAULT_RISK_BUDGET_TOLERANCE = 1e-10
DEFAULT_RISK_BUDGET_DAMPING = 0.5


class PortfolioRiskError(ValueError):
    """Fail-closed validation/computation error with a stable code."""

    def __init__(self, code: str, detail: str) -> None:
        self.code = code
        self.detail = detail
        super().__init__(f"{code}: {detail}")


def _fail(code: str, detail: str) -> None:
    raise PortfolioRiskError(code, detail)


def _is_number(value: Any) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool)


def _finite_number(value: Any, name: str) -> float:
    if not _is_number(value):
        _fail(ERR_INVALID_ARGUMENT, f"{name} must be a real number")
    number = float(value)
    if not math.isfinite(number):
        _fail(ERR_NON_FINITE, f"{name} must be finite")
    return number


def _validate_confidence(confidence: Any) -> float:
    value = _finite_number(confidence, "confidence")
    if not (0.0 < value < 1.0):
        _fail(ERR_INVALID_CONFIDENCE, "confidence must satisfy 0 < confidence < 1")
    return value


def _validate_returns(returns: Any, name: str = "returns") -> list[float]:
    if isinstance(returns, (str, bytes)) or not isinstance(returns, (list, tuple)):
        _fail(ERR_INVALID_RETURNS, f"{name} must be a non-empty sequence")
    if len(returns) == 0:
        _fail(ERR_INVALID_RETURNS, f"{name} must be non-empty")
    return [_finite_number(value, name) for value in returns]


def _validate_weights(weights: Any, name: str = "weights", allow_negative: bool = True) -> list[float]:
    if isinstance(weights, (str, bytes)) or not isinstance(weights, (list, tuple)):
        _fail(ERR_INVALID_WEIGHTS, f"{name} must be a non-empty sequence")
    if len(weights) == 0:
        _fail(ERR_INVALID_WEIGHTS, f"{name} must be non-empty")
    values = [_finite_number(value, name) for value in weights]
    if not allow_negative:
        for value in values:
            if value < 0.0:
                _fail(ERR_INVALID_WEIGHTS, f"{name} must be non-negative")
    return values


def _validate_covariance(covariance: Any, dimension: Optional[int] = None) -> list[list[float]]:
    """Validate a square, finite, symmetric covariance matrix (and symmetrize)."""
    if isinstance(covariance, (str, bytes)) or not isinstance(covariance, (list, tuple)):
        _fail(ERR_INVALID_COVARIANCE, "covariance must be a non-empty square matrix")
    if len(covariance) == 0:
        _fail(ERR_INVALID_COVARIANCE, "covariance must be a non-empty square matrix")
    p = len(covariance)
    if dimension is not None and p != dimension:
        _fail(ERR_DIMENSION_MISMATCH, f"covariance dimension {p} does not match expected {dimension}")
    matrix: list[list[float]] = []
    for row in covariance:
        if isinstance(row, (str, bytes)) or not isinstance(row, (list, tuple)):
            _fail(ERR_INVALID_COVARIANCE, "covariance rows must be sequences")
        if len(row) != p:
            _fail(ERR_INVALID_COVARIANCE, "covariance must be square")
        matrix.append([_finite_number(value, "covariance") for value in row])
    for i in range(p):
        for j in range(i + 1, p):
            a = matrix[i][j]
            b = matrix[j][i]
            scale = max(1.0, abs(a), abs(b))
            if abs(a - b) > SYMMETRY_TOLERANCE * scale:
                _fail(ERR_INVALID_COVARIANCE, "covariance must be symmetric")
            average = 0.5 * (a + b)
            matrix[i][j] = average
            matrix[j][i] = average
        if matrix[i][i] < 0.0:
            _fail(ERR_INVALID_COVARIANCE, "covariance diagonal must be non-negative")
    return matrix


def _require_positive_variances(matrix: Sequence[Sequence[float]]) -> list[float]:
    variances = [matrix[i][i] for i in range(len(matrix))]
    scale = max(variances)
    if scale <= 0.0:
        _fail(ERR_ZERO_VARIANCE, "all asset variances are zero")
    threshold = ZERO_VARIANCE_TOLERANCE * scale
    for index, variance in enumerate(variances):
        if variance <= threshold:
            _fail(ERR_ZERO_VARIANCE, f"asset {index} has zero or near-zero variance")
    return variances


def _cholesky(matrix: Sequence[Sequence[float]], tolerance: float) -> Optional[list[list[float]]]:
    """Return the lower Cholesky factor, or None if not PD within tolerance."""
    p = len(matrix)
    scale = max(matrix[i][i] for i in range(p))
    if scale <= 0.0:
        return None
    threshold = tolerance * scale
    lower = [[0.0] * p for _ in range(p)]
    for i in range(p):
        for j in range(i + 1):
            total = sum(lower[i][k] * lower[j][k] for k in range(j))
            if i == j:
                pivot = matrix[i][i] - total
                if not math.isfinite(pivot) or pivot <= threshold:
                    return None
                lower[i][j] = math.sqrt(pivot)
            else:
                lower[i][j] = (matrix[i][j] - total) / lower[j][j]
    return lower


def _quadratic_form(weights: Sequence[float], matrix: Sequence[Sequence[float]]) -> tuple[float, list[float]]:
    """Return (variance, Sigma @ weights) with fail-closed negative handling."""
    p = len(weights)
    sigma_w = [sum(matrix[i][j] * weights[j] for j in range(p)) for i in range(p)]
    variance = sum(weights[i] * sigma_w[i] for i in range(p))
    scale = max(matrix[i][i] for i in range(p)) * (sum(abs(value) for value in weights) ** 2)
    if variance < 0.0:
        if variance < -NEGATIVE_VARIANCE_TOLERANCE * max(scale, 1e-300):
            _fail(
                ERR_NEGATIVE_VARIANCE,
                "portfolio variance is negative; covariance is not positive semidefinite",
            )
        variance = 0.0
    return variance, sigma_w


# ---------------------------------------------------------------------------
# Normal distribution helpers (stdlib only; statistics.NormalDist + math.erf).
# ---------------------------------------------------------------------------
_NORMAL = statistics.NormalDist()


def _normal_pdf(x: float) -> float:
    return math.exp(-0.5 * x * x) / math.sqrt(2.0 * math.pi)


def _normal_quantile(probability: float) -> float:
    return _NORMAL.inv_cdf(probability)


# ---------------------------------------------------------------------------
# 1. Expected Shortfall (CVaR)
# ---------------------------------------------------------------------------
@dataclass(frozen=True)
class ExpectedShortfallResult:
    """Expected Shortfall reported as a POSITIVE loss magnitude.

    ``method`` is one of ``HISTORICAL``, ``PARAMETRIC_NORMAL`` or
    ``HISTORICAL_SCENARIO``.
    """

    method: str
    confidence: float
    expected_shortfall: float
    status: str = STATUS_OK
    reason: Optional[str] = None
    observations: Optional[int] = None
    tail_mass: Optional[float] = None
    tail_count_floor: Optional[int] = None
    tail_fraction: Optional[float] = None
    standard_quantile: Optional[float] = None
    standard_pdf: Optional[float] = None

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


def historical_expected_shortfall(returns: Any, confidence: Any) -> ExpectedShortfallResult:
    """Historical Expected Shortfall (CVaR) as a fractional-tail average.

    Definition (documented, deterministic):
        Sort the ``n`` returns ascending: ``x_(0) <= ... <= x_(n-1)``.
        Tail mass in observations is ``m = (1 - confidence) * n`` (values within
        ``1e-12`` of an integer are treated as that integer for floating-point
        hygiene). Let ``k = floor(m)`` and ``f = m - k``.

        * If ``k == 0`` (tail mass smaller than one observation), the tail
          mean is the single worst observation ``x_(0)``.
        * If ``f == 0``, the tail mean is ``mean(x_(0..k-1))``.
        * Otherwise the tail mean is the weighted average
          ``(sum(x_(0..k-1)) + f * x_(k)) / (k + f)``, i.e. the fractional
          observation ``x_(k)`` carries weight proportional to ``f``.

        ES (loss magnitude) = ``-tail_mean``. Positive values denote losses.

    Raises ``PortfolioRiskError`` for invalid confidence, empty/non-finite
    returns (``INVALID_CONFIDENCE``, ``INVALID_RETURNS``, ``NON_FINITE_VALUE``).
    At least one finite observation is required.
    """
    c = _validate_confidence(confidence)
    values = _validate_returns(returns, "returns")
    n = len(values)
    tail_mass = (1.0 - c) * n
    nearest = round(tail_mass)
    if abs(tail_mass - nearest) <= 1e-12 * max(1.0, tail_mass):
        floor = int(nearest)
        fraction = 0.0
    else:
        floor = int(math.floor(tail_mass))
        fraction = tail_mass - floor
    ordered = sorted(values)
    if floor <= 0:
        tail_mean = ordered[0]
    elif fraction <= 0.0:
        tail_mean = sum(ordered[:floor]) / floor
    else:
        tail_mean = (sum(ordered[:floor]) + fraction * ordered[floor]) / (floor + fraction)
    return ExpectedShortfallResult(
        method="HISTORICAL",
        confidence=c,
        expected_shortfall=-tail_mean,
        observations=n,
        tail_mass=tail_mass,
        tail_count_floor=floor,
        tail_fraction=fraction,
    )


def parametric_expected_shortfall(mean: Any, std_dev: Any, confidence: Any) -> ExpectedShortfallResult:
    """Normal (parametric) Expected Shortfall as a positive loss magnitude.

    For ``R ~ N(mu, sigma^2)`` with ``mu = mean`` and ``sigma = std_dev > 0``,
    let ``alpha = 1 - confidence`` and ``z = Phi^{-1}(confidence)`` (so the
    lower-tail cutoff is ``-z = Phi^{-1}(alpha)``). Using
    ``E[Z | Z <= -z] = -phi(z) / alpha`` the signed tail expected return is
    ``mu - sigma * phi(z) / alpha`` and therefore the **loss magnitude** is::

        ES_loss = -mu + sigma * phi(z) / (1 - confidence)

    where ``phi`` is the standard normal pdf. Example: ``mu=0, sigma=1,
    confidence=0.95`` gives ``ES_loss ~= 2.0627128``.

    Fail closed: ``mean`` must be finite, ``std_dev`` must be finite and
    strictly positive (zero/negative variance is undefined), and
    ``0 < confidence < 1``.
    """
    mu = _finite_number(mean, "mean")
    sigma = _finite_number(std_dev, "std_dev")
    c = _validate_confidence(confidence)
    if sigma <= 0.0:
        _fail(ERR_ZERO_VARIANCE, "std_dev must be positive for parametric expected shortfall")
    z = _normal_quantile(c)
    phi = _normal_pdf(z)
    tail = 1.0 - c
    es_loss = -mu + sigma * phi / tail
    return ExpectedShortfallResult(
        method="PARAMETRIC_NORMAL",
        confidence=c,
        expected_shortfall=es_loss,
        standard_quantile=z,
        standard_pdf=phi,
        tail_mass=tail,
    )


# ---------------------------------------------------------------------------
# 2. Covariance and portfolio risk
# ---------------------------------------------------------------------------
def sample_covariance(returns_matrix: Any) -> list[list[float]]:
    """Sample covariance (n observations x p assets, ``n - 1`` denominator).

    ``returns_matrix`` must be a non-empty rectangular matrix of finite numbers
    with ``n >= 2`` observations and ``p >= 1`` assets. The result is built
    symmetrically (upper triangle computed, lower mirrored). Deterministic.
    """
    if (
        isinstance(returns_matrix, (str, bytes))
        or not isinstance(returns_matrix, (list, tuple))
        or len(returns_matrix) == 0
    ):
        _fail(ERR_INVALID_RETURNS, "returns_matrix must be a non-empty matrix")
    rows: list[list[float]] = []
    width: Optional[int] = None
    for row in returns_matrix:
        if isinstance(row, (str, bytes)) or not isinstance(row, (list, tuple)) or len(row) == 0:
            _fail(ERR_INVALID_RETURNS, "returns_matrix rows must be non-empty sequences")
        if width is None:
            width = len(row)
        elif len(row) != width:
            _fail(ERR_DIMENSION_MISMATCH, "returns_matrix must be rectangular")
        rows.append([_finite_number(value, "returns_matrix") for value in row])
    n = len(rows)
    if n < 2:
        _fail(ERR_INSUFFICIENT_OBSERVATIONS, "sample covariance requires at least two observations")
    p = int(width)  # type: ignore[arg-type]
    means = [sum(rows[t][i] for t in range(n)) / n for i in range(p)]
    covariance = [[0.0] * p for _ in range(p)]
    for i in range(p):
        for j in range(i, p):
            total = sum((rows[t][i] - means[i]) * (rows[t][j] - means[j]) for t in range(n))
            value = total / (n - 1)
            covariance[i][j] = value
            covariance[j][i] = value
    return covariance


def portfolio_volatility(weights: Any, covariance: Any) -> float:
    """Portfolio volatility ``sqrt(w^T Sigma w)``.

    Weights may be any finite real numbers (long/short). Covariance must be a
    finite symmetric square matrix matching the weights. A materially negative
    quadratic form (non-PSD covariance) fails closed with
    ``NEGATIVE_VARIANCE``; tiny negative rounding is clamped to zero.
    """
    w = _validate_weights(weights, "weights", allow_negative=True)
    matrix = _validate_covariance(covariance, dimension=len(w))
    variance, _ = _quadratic_form(w, matrix)
    return math.sqrt(variance)


def is_positive_definite(covariance: Any, tolerance: Any = DEFAULT_PD_TOLERANCE) -> bool:
    """True iff ``covariance`` passes a relative-tolerance Cholesky check."""
    matrix = _validate_covariance(covariance)
    tol = _finite_number(tolerance, "tolerance")
    if tol <= 0.0:
        _fail(ERR_INVALID_PARAMETER, "tolerance must be positive")
    return _cholesky(matrix, tol) is not None


@dataclass(frozen=True)
class RiskContributionResult:
    """Marginal/component risk contributions; unavailable when singular."""

    status: str
    reason: Optional[str]
    available: bool
    variance: Optional[float]
    volatility: Optional[float]
    marginal_contributions: Optional[tuple[float, ...]]
    component_contributions: Optional[tuple[float, ...]]
    percent_contributions: Optional[tuple[float, ...]]
    tolerance: float

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


def risk_contributions(
    weights: Any,
    covariance: Any,
    tolerance: Any = DEFAULT_PD_TOLERANCE,
) -> RiskContributionResult:
    """Euler risk contributions ``w_i * (Sigma w)_i``.

    Marginal risk is ``Sigma w``; component risk is ``w_i * (Sigma w)_i``
    (components sum to the portfolio variance); percent contributions divide by
    the variance. Because marginal/component risk relies on the covariance
    quadratic form being strictly positive definite (inverse-like reasoning),
    the function only reports them when ``covariance`` is positive definite
    under a relative Cholesky tolerance. Otherwise it never pretends
    invertibility: it returns ``status="SINGULAR_COVARIANCE"``,
    ``available=False`` and ``None`` contribution vectors with the still-defined
    variance/volatility.

    The all-zero weight vector (zero variance) fails closed with
    ``ZERO_VARIANCE``.
    """
    w = _validate_weights(weights, "weights", allow_negative=True)
    matrix = _validate_covariance(covariance, dimension=len(w))
    tol = _finite_number(tolerance, "tolerance")
    if tol <= 0.0:
        _fail(ERR_INVALID_PARAMETER, "tolerance must be positive")
    variance, sigma_w = _quadratic_form(w, matrix)
    if variance <= 0.0:
        _fail(ERR_ZERO_VARIANCE, "portfolio variance must be positive for risk contributions")
    volatility = math.sqrt(variance)
    if _cholesky(matrix, tol) is None:
        return RiskContributionResult(
            status=STATUS_SINGULAR_COVARIANCE,
            reason=REASON_SINGULAR_COVARIANCE,
            available=False,
            variance=variance,
            volatility=volatility,
            marginal_contributions=None,
            component_contributions=None,
            percent_contributions=None,
            tolerance=tol,
        )
    marginal = tuple(sigma_w)
    component = tuple(w[i] * sigma_w[i] for i in range(len(w)))
    percent = tuple(value / variance for value in component)
    return RiskContributionResult(
        status=STATUS_OK,
        reason=None,
        available=True,
        variance=variance,
        volatility=volatility,
        marginal_contributions=marginal,
        component_contributions=component,
        percent_contributions=percent,
        tolerance=tol,
    )


def portfolio_expected_shortfall(
    weights: Any,
    scenario_returns: Any,
    confidence: Any,
) -> ExpectedShortfallResult:
    """Historical ES computed on a matrix of asset-return scenarios.

    ``scenario_returns`` is an ``n x p`` matrix of finite asset returns (rows
    are scenarios, columns are assets). Each row is collapsed to a portfolio
    return via ``dot(weights, row)`` and then passed to
    :func:`historical_expected_shortfall` (same documented fractional-tail
    definition and positive-loss sign convention).
    """
    w = _validate_weights(weights, "weights", allow_negative=True)
    p = len(w)
    if (
        isinstance(scenario_returns, (str, bytes))
        or not isinstance(scenario_returns, (list, tuple))
        or len(scenario_returns) == 0
    ):
        _fail(ERR_INVALID_SCENARIO_MATRIX, "scenario_returns must be a non-empty matrix")
    portfolio_returns: list[float] = []
    for row in scenario_returns:
        if isinstance(row, (str, bytes)) or not isinstance(row, (list, tuple)):
            _fail(ERR_INVALID_SCENARIO_MATRIX, "scenario rows must be sequences")
        if len(row) != p:
            _fail(ERR_DIMENSION_MISMATCH, "scenario row length must match weights length")
        values = [_finite_number(value, "scenario_returns") for value in row]
        portfolio_returns.append(sum(w[i] * values[i] for i in range(p)))
    result = historical_expected_shortfall(portfolio_returns, confidence)
    return replace(result, method="HISTORICAL_SCENARIO")


# ---------------------------------------------------------------------------
# 3. Hierarchical Risk Parity (Lopez de Prado)
# ---------------------------------------------------------------------------
@dataclass(frozen=True)
class ClusterMerge:
    """One deterministic single-linkage agglomerative merge step."""

    step: int
    left: tuple[int, ...]
    right: tuple[int, ...]
    distance: float


@dataclass(frozen=True)
class HierarchicalRiskParityResult:
    """HRP allocation with leaf ordering and cluster-merge evidence."""

    weights: tuple[float, ...]
    leaf_order: tuple[int, ...]
    merges: tuple[ClusterMerge, ...]
    linkage: str
    n_assets: int
    status: str
    reason: Optional[str]

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


class _ClusterNode:
    __slots__ = ("members", "left", "right", "minimum")

    def __init__(
        self,
        members: tuple[int, ...],
        left: Optional["_ClusterNode"] = None,
        right: Optional["_ClusterNode"] = None,
    ) -> None:
        self.members = members
        self.left = left
        self.right = right
        self.minimum = min(members)

    @property
    def is_leaf(self) -> bool:
        return self.left is None and self.right is None


def hierarchical_risk_parity(covariance: Any, linkage: str = "single") -> HierarchicalRiskParityResult:
    """Hierarchical Risk Parity weights from a covariance matrix.

    Method (Lopez de Prado, documented deterministically):

    1. Validate a symmetric finite ``p x p`` covariance matrix; every asset
       must have strictly positive variance (zero/near-zero variance assets
       fail closed with ``ZERO_VARIANCE`` because their correlation is
       undefined).
    2. Correlation ``rho_ij = cov_ij / sqrt(cov_ii * cov_jj)`` (clamped to
       ``[-1, 1]`` within ``CORRELATION_TOLERANCE``; out-of-range correlations
       fail closed as ``INVALID_COVARIANCE``).
    3. Distance ``d_ij = sqrt(0.5 * (1 - rho_ij))``, ``d_ii = 0``.
    4. Deterministic agglomerative clustering with **single linkage**
       (cluster distance = minimum pairwise asset distance). Ties are broken by
       the first pair encountered in the current cluster list, which is kept
       ordered by ascending minimum member index (so ties resolve to the
       lexicographically smallest index pair).
    5. Quasi-diagonalization: recursive dendrogram traversal; at each merge the
       child cluster with smaller inverse-variance cluster variance is emitted
       first, ties broken by smaller minimum member index.
    6. Recursive bisection of the ordered list: split at ``floor(len/2)`` so
       the left half is the first ``floor(len/2)`` items, compute each half's cluster variance ``w^T Sigma w`` using
       inverse-variance weights inside the cluster, and assign
       ``alpha = 1 - var_left / (var_left + var_right)`` to the left half and
       ``1 - alpha`` to the right half (if both variances are zero, split
       ``0.5 / 0.5``). Recursion continues until singletons.
    7. Weights are non-negative and normalized to sum to 1. ``p == 1`` returns
       ``(1.0,)``.

    Result is deterministic and invariant under asset permutations up to the
    corresponding label permutation whenever distances are distinct; exact
    ties are broken by asset index by design.

    ``linkage`` must be ``"single"`` (other methods fail closed).
    """
    if linkage != "single":
        _fail(ERR_INVALID_PARAMETER, "only single linkage is supported")
    matrix = _validate_covariance(covariance)
    p = len(matrix)
    variances = _require_positive_variances(matrix)
    if p == 1:
        return HierarchicalRiskParityResult(
            weights=(1.0,),
            leaf_order=(0,),
            merges=(),
            linkage=linkage,
            n_assets=1,
            status=STATUS_OK,
            reason=None,
        )
    standard_deviation = [math.sqrt(variance) for variance in variances]
    correlation = [[0.0] * p for _ in range(p)]
    distance = [[0.0] * p for _ in range(p)]
    for i in range(p):
        correlation[i][i] = 1.0
        for j in range(i + 1, p):
            ratio = matrix[i][j] / (standard_deviation[i] * standard_deviation[j])
            if ratio > 1.0 + CORRELATION_TOLERANCE or ratio < -1.0 - CORRELATION_TOLERANCE:
                _fail(
                    ERR_INVALID_COVARIANCE,
                    "correlation out of range; covariance is not positive semidefinite",
                )
            ratio = min(1.0, max(-1.0, ratio))
            if abs(abs(ratio) - 1.0) <= 1e-12:
                # Numerical hygiene: correlations indistinguishable from +-1 are
                # snapped so distances of perfectly collinear assets are exactly
                # sqrt(0.5 * (1 - 1)) == 0.
                ratio = 1.0 if ratio > 0.0 else -1.0
            correlation[i][j] = ratio
            correlation[j][i] = ratio
            d = math.sqrt(max(0.0, 0.5 * (1.0 - ratio)))
            distance[i][j] = d
            distance[j][i] = d

    # Single-linkage agglomerative clustering with deterministic tie-breaking.
    max_variance = max(variances)
    negative_threshold = -NEGATIVE_VARIANCE_TOLERANCE * max_variance

    def cluster_variance(indices: Sequence[int]) -> float:
        inverse = [1.0 / matrix[i][i] for i in indices]
        total = sum(inverse)
        local_weights = [value / total for value in inverse]
        value = 0.0
        for a, i in enumerate(indices):
            row = matrix[i]
            for b, j in enumerate(indices):
                value += local_weights[a] * row[j] * local_weights[b]
        if value < negative_threshold:
            _fail(
                ERR_INVALID_COVARIANCE,
                "cluster variance is negative; covariance is not positive semidefinite",
            )
        if value < 0.0:
            value = 0.0
        return value

    nodes = [_ClusterNode((i,)) for i in range(p)]
    merges: list[ClusterMerge] = []
    step = 0
    while len(nodes) > 1:
        best_distance: Optional[float] = None
        best_a = 0
        best_b = 0
        for a in range(len(nodes)):
            members_a = nodes[a].members
            for b in range(a + 1, len(nodes)):
                members_b = nodes[b].members
                candidate = min(distance[i][j] for i in members_a for j in members_b)
                if best_distance is None or candidate < best_distance:
                    best_distance = candidate
                    best_a = a
                    best_b = b
        if best_distance is None:
            _fail(ERR_INVALID_COVARIANCE, "clustering produced no candidate merge pair")
        left_node = nodes[best_a]
        right_node = nodes[best_b]
        merges.append(
            ClusterMerge(
                step=step,
                left=tuple(sorted(left_node.members)),
                right=tuple(sorted(right_node.members)),
                distance=best_distance,
            )
        )
        merged = _ClusterNode(
            tuple(sorted(left_node.members + right_node.members)),
            left=left_node,
            right=right_node,
        )
        nodes[best_a] = merged
        del nodes[best_b]
        step += 1
    root = nodes[0]

    def ordered_leaves(node: _ClusterNode) -> list[int]:
        if node.is_leaf:
            return [node.members[0]]
        if node.left is None or node.right is None:
            _fail(ERR_INVALID_COVARIANCE, "malformed cluster tree")
        left_key = (cluster_variance(node.left.members), node.left.minimum)
        right_key = (cluster_variance(node.right.members), node.right.minimum)
        if left_key <= right_key:
            first, second = node.left, node.right
        else:
            first, second = node.right, node.left
        return ordered_leaves(first) + ordered_leaves(second)

    leaf_order = ordered_leaves(root)
    if sorted(leaf_order) != list(range(p)):
        _fail(ERR_INVALID_COVARIANCE, "internal leaf ordering invariant violated")

    weights = [1.0] * p

    def bisect(indices: Sequence[int]) -> None:
        if len(indices) <= 1:
            return
        middle = len(indices) // 2
        left = indices[:middle]
        right = indices[middle:]
        left_variance = cluster_variance(left)
        right_variance = cluster_variance(right)
        total_variance = left_variance + right_variance
        if total_variance <= 0.0:
            alpha = 0.5
        else:
            alpha = 1.0 - left_variance / total_variance
        alpha = min(1.0, max(0.0, alpha))
        for index in left:
            weights[index] *= alpha
        for index in right:
            weights[index] *= 1.0 - alpha
        bisect(left)
        bisect(right)

    bisect(leaf_order)
    total_weight = sum(weights)
    if total_weight <= 0.0 or not math.isfinite(total_weight):
        _fail(ERR_INVALID_COVARIANCE, "HRP weights did not normalize to a positive total")
    normalized = tuple(weight / total_weight for weight in weights)
    return HierarchicalRiskParityResult(
        weights=normalized,
        leaf_order=tuple(leaf_order),
        merges=tuple(merges),
        linkage=linkage,
        n_assets=p,
        status=STATUS_OK,
        reason=None,
    )


def hrp_from_returns(returns_matrix: Any, linkage: str = "single") -> HierarchicalRiskParityResult:
    """Convenience wrapper: sample covariance from ``n x p`` returns then HRP.

    Requires at least 2 observations and 1 asset (rectangular, finite).
    """
    covariance = sample_covariance(returns_matrix)
    return hierarchical_risk_parity(covariance, linkage=linkage)


# ---------------------------------------------------------------------------
# 4. Concentration risk
# ---------------------------------------------------------------------------
@dataclass(frozen=True)
class ConcentrationResult:
    """Concentration metrics computed on weights normalized to sum to 1."""

    n_assets: int
    total_weight: float
    normalized_weights: tuple[float, ...]
    hhi: float
    effective_n: float
    max_weight: float
    top_k: int
    top_k_concentration: float
    status: str
    reason: Optional[str]

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


def concentration_metrics(weights: Any, top_k: int = 3) -> ConcentrationResult:
    """Herfindahl-Hirschman Index and related concentration measures.

    Weights must be finite, non-negative, non-empty, with a strictly positive
    total; they are normalized to sum to 1 (the raw total is reported as
    ``total_weight``). Metrics:

    * ``hhi = sum(w_i^2)`` in ``(0, 1]``
    * ``effective_n = 1 / hhi`` (inverse participation; ``N`` for equal weights)
    * ``max_weight`` largest normalized weight
    * ``top_k_concentration`` sum of the largest ``min(top_k, n)`` normalized
      weights

    A single asset (``N == 1``) yields ``hhi == effective_n == max_weight ==
    top_k_concentration == 1``.
    """
    values = _validate_weights(weights, "weights", allow_negative=False)
    if not isinstance(top_k, int) or isinstance(top_k, bool) or top_k < 1:
        _fail(ERR_INVALID_PARAMETER, "top_k must be a positive integer")
    total = sum(values)
    if not math.isfinite(total) or total <= 0.0:
        _fail(ERR_INVALID_WEIGHTS, "weights must sum to a positive finite value")
    normalized = tuple(value / total for value in values)
    hhi = sum(weight * weight for weight in normalized)
    if hhi <= 0.0:
        _fail(ERR_INVALID_WEIGHTS, "weights produced a non-positive HHI")
    effective_n = 1.0 / hhi
    max_weight = max(normalized)
    effective_k = min(top_k, len(normalized))
    top_k_concentration = sum(sorted(normalized, reverse=True)[:effective_k])
    return ConcentrationResult(
        n_assets=len(normalized),
        total_weight=total,
        normalized_weights=normalized,
        hhi=hhi,
        effective_n=effective_n,
        max_weight=max_weight,
        top_k=top_k,
        top_k_concentration=top_k_concentration,
        status=STATUS_OK,
        reason=None,
    )


# ---------------------------------------------------------------------------
# 5. Volatility targeting
# ---------------------------------------------------------------------------
@dataclass(frozen=True)
class VolatilityTargetResult:
    """Scaled weights plus leverage evidence."""

    weights: tuple[float, ...]
    base_weights: tuple[float, ...]
    realized_volatility: float
    target_volatility: float
    unclamped_scale: float
    scale: float
    clamped: bool
    min_leverage: float
    max_leverage: float
    status: str
    reason: Optional[str]

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


def volatility_target_weights(
    base_weights: Any,
    covariance: Any,
    target_volatility: Any,
    max_leverage: Any,
    min_leverage: Any = 0.0,
) -> VolatilityTargetResult:
    """Volatility-targeted scaling of a non-negative base allocation.

    ``k = target_volatility / realized_volatility`` where realized volatility is
    ``sqrt(base^T Sigma base)``; ``k`` is clamped to
    ``[min_leverage, max_leverage]`` and the output is ``weights = k * base``.

    Leverage bounds are hard clamps (``0 <= min_leverage <= max_leverage``):
    leverage above ``max_leverage`` is never produced, and exposure is never
    driven below ``min_leverage`` (default 0.0). Because the base allocation
    must be finite, non-negative and non-zero, the scaled weights are never
    negative. Zero/undefined realized volatility (e.g. all-zero base, zero
    covariance) fails closed with ``ZERO_VARIANCE``. ``target_volatility`` must
    be finite and strictly positive. The output is advisory only and never
    authorizes orders or bypasses risk limits.
    """
    base = _validate_weights(base_weights, "base_weights", allow_negative=False)
    matrix = _validate_covariance(covariance, dimension=len(base))
    target = _finite_number(target_volatility, "target_volatility")
    if target <= 0.0:
        _fail(ERR_INVALID_PARAMETER, "target_volatility must be positive")
    maximum = _finite_number(max_leverage, "max_leverage")
    minimum = _finite_number(min_leverage, "min_leverage")
    if minimum < 0.0:
        _fail(ERR_INVALID_PARAMETER, "min_leverage must be non-negative")
    if maximum < minimum:
        _fail(ERR_INVALID_PARAMETER, "max_leverage must be >= min_leverage")
    variance, _ = _quadratic_form(base, matrix)
    realized = math.sqrt(variance)
    if realized <= 0.0:
        _fail(ERR_ZERO_VARIANCE, "ZERO_REALIZED_VOLATILITY: realized volatility is zero; leverage undefined")
    unclamped = target / realized
    scale = min(max(unclamped, minimum), maximum)
    clamped = abs(scale - unclamped) > 1e-12
    weights = tuple(scale * weight for weight in base)
    return VolatilityTargetResult(
        weights=weights,
        base_weights=tuple(base),
        realized_volatility=realized,
        target_volatility=target,
        unclamped_scale=unclamped,
        scale=scale,
        clamped=clamped,
        min_leverage=minimum,
        max_leverage=maximum,
        status=STATUS_OK,
        reason=None,
    )


# ---------------------------------------------------------------------------
# 6. Drawdown-aware allocation
# ---------------------------------------------------------------------------
@dataclass(frozen=True)
class DrawdownAwareResult:
    """Post-derisk weights, residual cash weight and drawdown evidence."""

    weights: tuple[float, ...]
    base_weights: tuple[float, ...]
    cash_weight: float
    applied: bool
    peak: float
    current_drawdown: float
    max_drawdown_observed: float
    threshold: float
    derisk_factor: float
    status: str
    reason: str

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


def drawdown_aware_weights(
    base_weights: Any,
    equity_curve: Any,
    max_drawdown: Any,
    derisk_factor: Any,
) -> DrawdownAwareResult:
    """Scale risky exposure when the current peak-to-trough drawdown breaches a threshold.

    Definitions (deterministic, single pass):
        ``peak_t = max(equity_0..equity_t)``;
        ``drawdown_t = (peak_t - equity_t) / peak_t``;
        ``current_drawdown`` is ``drawdown`` at the final observation;
        ``max_drawdown_observed`` is ``max_t drawdown_t``.

    If ``current_drawdown > max_drawdown`` (strictly greater) then risky weights
    become ``derisk_factor * base_weights`` (``0 < derisk_factor < 1``) and the
    freed exposure is reported as ``cash_weight = total_base * (1 -
    derisk_factor)`` (no renormalization). Otherwise weights are unchanged and
    ``cash_weight == 0``. ``reason`` records ``DRAWDOWN_THRESHOLD_EXCEEDED`` or
    ``DRAWDOWN_WITHIN_THRESHOLD`` and ``applied`` mirrors the decision.

    Fail closed on empty/non-finite/non-positive equity curves
    (``INVALID_EQUITY_CURVE``), thresholds outside ``(0, 1)``, derisk factors
    outside ``(0, 1)``, or invalid base weights. The residual cash weight is
    advisory bookkeeping only; it never routes or authorizes anything.
    """
    base = _validate_weights(base_weights, "base_weights", allow_negative=False)
    base_total = sum(base)
    if not math.isfinite(base_total) or base_total <= 0.0:
        _fail(ERR_INVALID_WEIGHTS, "base_weights must sum to a positive finite value")
    if (
        isinstance(equity_curve, (str, bytes))
        or not isinstance(equity_curve, (list, tuple))
        or len(equity_curve) == 0
    ):
        _fail(ERR_INVALID_EQUITY_CURVE, "equity_curve must be a non-empty sequence")
    equity: list[float] = []
    for value in equity_curve:
        if not _is_number(value) or not math.isfinite(float(value)):
            _fail(ERR_INVALID_EQUITY_CURVE, "equity_curve values must be finite numbers")
        number = float(value)
        if number <= 0.0:
            _fail(ERR_INVALID_EQUITY_CURVE, "equity_curve values must be positive")
        equity.append(number)
    threshold = _finite_number(max_drawdown, "max_drawdown")
    if not (0.0 < threshold < 1.0):
        _fail(ERR_INVALID_PARAMETER, "max_drawdown must satisfy 0 < max_drawdown < 1")
    factor = _finite_number(derisk_factor, "derisk_factor")
    if not (0.0 < factor < 1.0):
        _fail(ERR_INVALID_PARAMETER, "derisk_factor must satisfy 0 < derisk_factor < 1")
    peak = equity[0]
    max_observed = 0.0
    current = 0.0
    for number in equity:
        if number > peak:
            peak = number
        drawdown = (peak - number) / peak
        if drawdown > max_observed:
            max_observed = drawdown
        current = drawdown
    applied = current > threshold
    if applied:
        weights = tuple(weight * factor for weight in base)
        cash_weight = base_total * (1.0 - factor)
        reason = REASON_DRAWDOWN_EXCEEDED
    else:
        weights = tuple(base)
        cash_weight = 0.0
        reason = REASON_DRAWDOWN_WITHIN
    return DrawdownAwareResult(
        weights=weights,
        base_weights=tuple(base),
        cash_weight=cash_weight,
        applied=applied,
        peak=peak,
        current_drawdown=current,
        max_drawdown_observed=max_observed,
        threshold=threshold,
        derisk_factor=factor,
        status=STATUS_OK,
        reason=reason,
    )


# ---------------------------------------------------------------------------
# 7. Risk-budget allocation
# ---------------------------------------------------------------------------
@dataclass(frozen=True)
class RiskBudgetResult:
    """Risk-budgeting outcome with explicit convergence evidence."""

    weights: tuple[float, ...]
    budgets_normalized: tuple[float, ...]
    risk_contributions: Optional[tuple[float, ...]]
    risk_contribution_shares: Optional[tuple[float, ...]]
    iterations: int
    converged: bool
    max_abs_error: Optional[float]
    tolerance: float
    max_iterations: int
    status: str
    reason: Optional[str]

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


def risk_budget_weights(
    covariance: Any,
    budgets: Any,
    max_iterations: Any = DEFAULT_RISK_BUDGET_MAX_ITERATIONS,
    tolerance: Any = DEFAULT_RISK_BUDGET_TOLERANCE,
    damping: Any = DEFAULT_RISK_BUDGET_DAMPING,
) -> RiskBudgetResult:
    """Long-only weights whose risk contributions match budget shares.

    Method (documented, deterministic, fixed iteration count):

    1. Budgets must be finite, non-negative, length ``p`` and sum to a positive
       value; they are normalized to ``b_i`` summing to 1. Every covariance
       diagonal must be strictly positive (zero-variance assets fail closed
       with ``ZERO_VARIANCE``).
    2. Initial (inverse-volatility) baseline ``w_i proportional to b_i /
       sigma_i``, normalized to sum to 1.
    3. Each iteration computes component risk contributions
       ``RC_i = w_i * (Sigma w)_i`` (summing to portfolio variance) and shares
       ``share_i = RC_i / variance``. If all positive-budget assets have
       positive contributions, the maximum absolute share error
       ``max_i |share_i - b_i|`` is checked; convergence requires
       ``<= tolerance``.
    4. Otherwise weights update multiplicatively by
       ``w_i <- w_i * (b_i / share_i) ** damping`` (``0 < damping <= 1``,
       default 0.5) and are renormalized to sum to 1. Zero-budget assets stay
       at zero weight.

    Explicit status codes:

    * ``OK`` + ``converged=True``: solution met ``tolerance`` within
      ``max_iterations``.
    * ``NOT_CONVERGED`` + ``reason=MAX_ITERATIONS_EXCEEDED``: iteration budget
      exhausted; reported weights are the last iterate and are NOT certified.
    * ``NON_POSITIVE_RISK_CONTRIBUTION``: a positive-budget asset produced a
      non-positive risk contribution (possible with strongly negative
      correlations); budgeting is abandoned rather than mis-scaled.

    ``p == 1`` returns weight ``(1.0,)`` immediately. Advisory only.
    """
    matrix = _validate_covariance(covariance)
    p = len(matrix)
    if isinstance(budgets, (str, bytes)) or not isinstance(budgets, (list, tuple)):
        _fail(ERR_INVALID_BUDGETS, "budgets must be a non-empty sequence")
    if len(budgets) == 0:
        _fail(ERR_INVALID_BUDGETS, "budgets must be non-empty")
    if len(budgets) != p:
        _fail(ERR_DIMENSION_MISMATCH, "budgets length must equal asset count")
    values = [_finite_number(value, "budgets") for value in budgets]
    if any(value < 0.0 for value in values):
        _fail(ERR_INVALID_BUDGETS, "budgets must be non-negative")
    total_budget = sum(values)
    if not math.isfinite(total_budget) or total_budget <= 0.0:
        _fail(ERR_INVALID_BUDGETS, "budgets must sum to a positive finite value")
    normalized = tuple(value / total_budget for value in values)
    if not isinstance(max_iterations, int) or isinstance(max_iterations, bool) or max_iterations < 1:
        _fail(ERR_INVALID_PARAMETER, "max_iterations must be a positive integer")
    tol = _finite_number(tolerance, "tolerance")
    if tol <= 0.0:
        _fail(ERR_INVALID_PARAMETER, "tolerance must be positive")
    damp = _finite_number(damping, "damping")
    if not (0.0 < damp <= 1.0):
        _fail(ERR_INVALID_PARAMETER, "damping must satisfy 0 < damping <= 1")
    variances = _require_positive_variances(matrix)
    if p == 1:
        return RiskBudgetResult(
            weights=(1.0,),
            budgets_normalized=(1.0,),
            risk_contributions=(matrix[0][0],),
            risk_contribution_shares=(1.0,),
            iterations=0,
            converged=True,
            max_abs_error=0.0,
            tolerance=tol,
            max_iterations=max_iterations,
            status=STATUS_OK,
            reason=None,
        )
    raw = [normalized[i] / math.sqrt(variances[i]) for i in range(p)]
    raw_total = sum(raw)
    if raw_total <= 0.0:
        _fail(ERR_INVALID_BUDGETS, "inverse-volatility baseline is degenerate")
    weights = [value / raw_total for value in raw]

    for iteration in range(max_iterations + 1):
        margins = [sum(matrix[i][j] * weights[j] for j in range(p)) for i in range(p)]
        contributions = [weights[i] * margins[i] for i in range(p)]
        variance = sum(contributions)
        if variance <= 0.0 or any(
            contributions[i] <= 0.0 for i in range(p) if normalized[i] > 0.0
        ):
            return RiskBudgetResult(
                weights=tuple(weights),
                budgets_normalized=normalized,
                risk_contributions=None,
                risk_contribution_shares=None,
                iterations=iteration,
                converged=False,
                max_abs_error=None,
                tolerance=tol,
                max_iterations=max_iterations,
                status=STATUS_NON_POSITIVE_RISK_CONTRIBUTION,
                reason=REASON_NON_POSITIVE_RC,
            )
        shares = [contributions[i] / variance for i in range(p)]
        max_error = max(abs(shares[i] - normalized[i]) for i in range(p))
        if max_error <= tol:
            return RiskBudgetResult(
                weights=tuple(weights),
                budgets_normalized=normalized,
                risk_contributions=tuple(contributions),
                risk_contribution_shares=tuple(shares),
                iterations=iteration,
                converged=True,
                max_abs_error=max_error,
                tolerance=tol,
                max_iterations=max_iterations,
                status=STATUS_OK,
                reason=None,
            )
        if iteration == max_iterations:
            return RiskBudgetResult(
                weights=tuple(weights),
                budgets_normalized=normalized,
                risk_contributions=tuple(contributions),
                risk_contribution_shares=tuple(shares),
                iterations=iteration,
                converged=False,
                max_abs_error=max_error,
                tolerance=tol,
                max_iterations=max_iterations,
                status=STATUS_NOT_CONVERGED,
                reason=REASON_MAX_ITERATIONS,
            )
        updated: list[float] = []
        for i in range(p):
            if normalized[i] <= 0.0 or shares[i] <= 0.0:
                updated.append(0.0)
            else:
                updated.append(weights[i] * ((normalized[i] / shares[i]) ** damp))
        updated_total = sum(updated)
        if updated_total <= 0.0 or not math.isfinite(updated_total):
            return RiskBudgetResult(
                weights=tuple(weights),
                budgets_normalized=normalized,
                risk_contributions=None,
                risk_contribution_shares=None,
                iterations=iteration,
                converged=False,
                max_abs_error=None,
                tolerance=tol,
                max_iterations=max_iterations,
                status=STATUS_NON_POSITIVE_RISK_CONTRIBUTION,
                reason=REASON_NON_POSITIVE_RC,
            )
        weights = [value / updated_total for value in updated]
    # Unreachable: the loop always returns on the final iteration.
    _fail(ERR_INVALID_ARGUMENT, "risk budget iteration loop terminated unexpectedly")


# ---------------------------------------------------------------------------
# 8. Stress testing
# ---------------------------------------------------------------------------
SUPPORTED_STRESS_TYPES = ("uniform_shock", "vector_shock", "correlation_to_one")


@dataclass(frozen=True)
class StressScenarioOutcome:
    """Loss estimate for one named deterministic stress scenario."""

    name: str
    scenario_type: str
    portfolio_return: float
    loss: float
    stressed_volatility: Optional[float]

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


@dataclass(frozen=True)
class StressTestResult:
    """Per-scenario stress outcomes plus the worst-case loss."""

    weights: tuple[float, ...]
    scenarios: tuple[StressScenarioOutcome, ...]
    worst_case_scenario: str
    worst_case_loss: float
    status: str
    reason: Optional[str]

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


def _scenario_finite(value: Any, field_name: str, scenario_name: str) -> float:
    if not _is_number(value) or not math.isfinite(float(value)):
        _fail(
            ERR_MALFORMED_SCENARIO,
            f"scenario {scenario_name!r} field {field_name!r} must be a finite number",
        )
    return float(value)


def stress_test_weights(weights: Any, covariance: Any, scenarios: Any) -> StressTestResult:
    """Apply named deterministic stress scenarios to a portfolio.

    Inputs:
        ``weights``: finite asset weights (length ``p``).
        ``covariance``: finite symmetric ``p x p`` covariance used for
            dimension validation and for the ``correlation_to_one`` scenario.
        ``scenarios``: non-empty sequence of scenario dicts, each with a
            non-empty string ``name`` and a ``type`` in:

            * ``"uniform_shock"``: requires ``shock`` (finite asset return
              shock applied to every asset). ``portfolio_return = shock *
              sum(weights)``; ``loss = -portfolio_return``.
            * ``"vector_shock"``: requires ``shocks`` (finite sequence of
              length ``p``). ``portfolio_return = dot(weights, shocks)``;
              ``loss = -portfolio_return``.
            * ``"correlation_to_one"``: replaces every off-diagonal covariance
              entry with the sign-preserving maximum magnitude
              ``sign(cov_ij) * sqrt(cov_ii * cov_jj)`` (zero stays zero) and
              computes the stressed portfolio volatility. Optional
              ``confidence`` (default 0.95) and ``mean_shock`` (default 0.0,
              applied uniformly to asset returns) produce a parametric normal
              ES loss: ``loss = parametric ES loss(mean = mean_shock *
              sum(weights), std = stressed_volatility, confidence)`` and
              ``portfolio_return`` holds that scenario drift. ``loss`` is a
              positive loss magnitude.
            * ``weights`` may be long/short; ``loss`` is signed for shock
              scenarios (a negative loss is a gain).

    Malformed scenarios (missing/unknown fields, wrong lengths, non-finite
    values, unknown type, non-empty check) fail closed with
    ``MALFORMED_SCENARIO``. ``worst_case_scenario``/``worst_case_loss`` pick the
    scenario with the largest ``loss`` (first in input order on ties).
    Advisory only.
    """
    w = _validate_weights(weights, "weights", allow_negative=True)
    p = len(w)
    matrix = _validate_covariance(covariance, dimension=p)
    if isinstance(scenarios, (str, bytes)) or not isinstance(scenarios, (list, tuple)):
        _fail(ERR_MALFORMED_SCENARIO, "scenarios must be a non-empty sequence")
    if len(scenarios) == 0:
        _fail(ERR_MALFORMED_SCENARIO, "scenarios must be non-empty")
    weight_total = sum(w)
    outcomes: list[StressScenarioOutcome] = []
    for index, scenario in enumerate(scenarios):
        if not isinstance(scenario, dict):
            _fail(ERR_MALFORMED_SCENARIO, f"scenario {index} must be an object")
        name = scenario.get("name")
        if not isinstance(name, str) or not name.strip():
            _fail(ERR_MALFORMED_SCENARIO, f"scenario {index} requires a non-empty string name")
        kind = scenario.get("type")
        if not isinstance(kind, str) or kind not in SUPPORTED_STRESS_TYPES:
            _fail(ERR_MALFORMED_SCENARIO, f"scenario {name!r} has unsupported or missing type")
        if kind == "uniform_shock":
            if "shock" not in scenario:
                _fail(ERR_MALFORMED_SCENARIO, f"scenario {name!r} requires field 'shock'")
            shock = _scenario_finite(scenario["shock"], "shock", name)
            portfolio_return = shock * weight_total
            outcomes.append(
                StressScenarioOutcome(
                    name=name,
                    scenario_type=kind,
                    portfolio_return=portfolio_return,
                    loss=-portfolio_return,
                    stressed_volatility=None,
                )
            )
        elif kind == "vector_shock":
            shocks = scenario.get("shocks")
            if isinstance(shocks, (str, bytes)) or not isinstance(shocks, (list, tuple)):
                _fail(ERR_MALFORMED_SCENARIO, f"scenario {name!r} requires sequence field 'shocks'")
            if len(shocks) != p:
                _fail(
                    ERR_MALFORMED_SCENARIO,
                    f"scenario {name!r} shocks length {len(shocks)} does not match {p} assets",
                )
            shock_values = [_scenario_finite(value, "shocks", name) for value in shocks]
            portfolio_return = sum(w[i] * shock_values[i] for i in range(p))
            outcomes.append(
                StressScenarioOutcome(
                    name=name,
                    scenario_type=kind,
                    portfolio_return=portfolio_return,
                    loss=-portfolio_return,
                    stressed_volatility=None,
                )
            )
        else:  # correlation_to_one
            confidence = scenario.get("confidence", 0.95)
            if not _is_number(confidence) or not math.isfinite(float(confidence)):
                _fail(ERR_MALFORMED_SCENARIO, f"scenario {name!r} confidence must be a finite number")
            confidence_value = float(confidence)
            if not (0.0 < confidence_value < 1.0):
                _fail(ERR_MALFORMED_SCENARIO, f"scenario {name!r} confidence must satisfy 0 < c < 1")
            mean_shock = _scenario_finite(scenario.get("mean_shock", 0.0), "mean_shock", name)
            stressed = [[0.0] * p for _ in range(p)]
            for i in range(p):
                stressed[i][i] = matrix[i][i]
                for j in range(i + 1, p):
                    value = matrix[i][j]
                    if value > 0.0:
                        sign = 1.0
                    elif value < 0.0:
                        sign = -1.0
                    else:
                        sign = 0.0
                    magnitude = math.sqrt(max(0.0, matrix[i][i]) * max(0.0, matrix[j][j]))
                    entry = sign * magnitude
                    stressed[i][j] = entry
                    stressed[j][i] = entry
            validation = _validate_covariance(stressed, dimension=p)
            stressed_variance, _ = _quadratic_form(w, validation)
            stressed_volatility = math.sqrt(stressed_variance)
            if stressed_volatility <= 0.0:
                _fail(ERR_ZERO_VARIANCE, f"scenario {name!r} stressed volatility is zero")
            mean_portfolio = mean_shock * weight_total
            es_result = parametric_expected_shortfall(mean_portfolio, stressed_volatility, confidence_value)
            outcomes.append(
                StressScenarioOutcome(
                    name=name,
                    scenario_type=kind,
                    portfolio_return=mean_portfolio,
                    loss=es_result.expected_shortfall,
                    stressed_volatility=stressed_volatility,
                )
            )
    worst = outcomes[0]
    for outcome in outcomes[1:]:
        if outcome.loss > worst.loss:
            worst = outcome
    return StressTestResult(
        weights=tuple(w),
        scenarios=tuple(outcomes),
        worst_case_scenario=worst.name,
        worst_case_loss=worst.loss,
        status=STATUS_OK,
        reason=None,
    )


# ---------------------------------------------------------------------------
# 9. CLI (deterministic JSON in / deterministic JSON out)
# ---------------------------------------------------------------------------
COMMAND_NAMES = (
    "historical-es",
    "parametric-es",
    "portfolio-es",
    "covariance",
    "portfolio-volatility",
    "risk-contributions",
    "hrp",
    "concentration",
    "vol-target",
    "drawdown",
    "risk-budget",
    "stress",
)


def _require_field(payload: dict[str, Any], key: str) -> Any:
    if key not in payload:
        _fail(ERR_INVALID_ARGUMENT, f"missing input field: {key}")
    return payload[key]


def _dispatch(command: str, payload: Any) -> dict[str, Any]:
    if not isinstance(payload, dict):
        _fail(ERR_INVALID_ARGUMENT, "input JSON must be an object")
    if command == "historical-es":
        result = historical_expected_shortfall(
            _require_field(payload, "returns"),
            _require_field(payload, "confidence"),
        )
        return result.to_dict()
    if command == "parametric-es":
        result = parametric_expected_shortfall(
            _require_field(payload, "mean"),
            _require_field(payload, "std_dev"),
            _require_field(payload, "confidence"),
        )
        return result.to_dict()
    if command == "portfolio-es":
        result = portfolio_expected_shortfall(
            _require_field(payload, "weights"),
            _require_field(payload, "scenarios"),
            _require_field(payload, "confidence"),
        )
        return result.to_dict()
    if command == "covariance":
        returns_matrix = _require_field(payload, "returns")
        covariance = sample_covariance(returns_matrix)
        return {
            "status": STATUS_OK,
            "observations": len(returns_matrix),
            "assets": len(covariance),
            "covariance": covariance,
        }
    if command == "portfolio-volatility":
        weights = _require_field(payload, "weights")
        covariance = _require_field(payload, "covariance")
        volatility = portfolio_volatility(weights, covariance)
        return {"status": STATUS_OK, "volatility": volatility, "variance": volatility * volatility}
    if command == "risk-contributions":
        result = risk_contributions(
            _require_field(payload, "weights"),
            _require_field(payload, "covariance"),
        )
        return result.to_dict()
    if command == "hrp":
        has_returns = "returns" in payload
        has_covariance = "covariance" in payload
        if has_returns == has_covariance:
            _fail(ERR_INVALID_ARGUMENT, "provide exactly one of 'returns' or 'covariance'")
        if has_returns:
            result = hrp_from_returns(payload["returns"])
        else:
            result = hierarchical_risk_parity(payload["covariance"])
        return result.to_dict()
    if command == "concentration":
        result = concentration_metrics(
            _require_field(payload, "weights"),
            payload.get("top_k", 3),
        )
        return result.to_dict()
    if command == "vol-target":
        result = volatility_target_weights(
            _require_field(payload, "base_weights"),
            _require_field(payload, "covariance"),
            _require_field(payload, "target_volatility"),
            _require_field(payload, "max_leverage"),
            payload.get("min_leverage", 0.0),
        )
        return result.to_dict()
    if command == "drawdown":
        result = drawdown_aware_weights(
            _require_field(payload, "base_weights"),
            _require_field(payload, "equity_curve"),
            _require_field(payload, "max_drawdown"),
            _require_field(payload, "derisk_factor"),
        )
        return result.to_dict()
    if command == "risk-budget":
        result = risk_budget_weights(
            _require_field(payload, "covariance"),
            _require_field(payload, "budgets"),
            payload.get("max_iterations", DEFAULT_RISK_BUDGET_MAX_ITERATIONS),
            payload.get("tolerance", DEFAULT_RISK_BUDGET_TOLERANCE),
            payload.get("damping", DEFAULT_RISK_BUDGET_DAMPING),
        )
        return result.to_dict()
    if command == "stress":
        result = stress_test_weights(
            _require_field(payload, "weights"),
            _require_field(payload, "covariance"),
            _require_field(payload, "scenarios"),
        )
        return result.to_dict()
    _fail(ERR_INVALID_ARGUMENT, f"unknown command: {command}")


def _read_payload(input_path: str) -> Any:
    if input_path == "-":
        raw = sys.stdin.read()
    else:
        try:
            raw = Path(input_path).read_text(encoding="utf-8")
        except OSError as exc:
            raise PortfolioRiskError(ERR_INPUT_READ, f"cannot read input: {exc}") from exc
    try:
        return json.loads(raw)
    except json.JSONDecodeError as exc:
        raise PortfolioRiskError(ERR_INVALID_JSON, f"invalid JSON input: {exc}") from exc


def _write_error(code: str, detail: str) -> None:
    sys.stderr.write(
        json.dumps({"status": "ERROR", "code": code, "detail": detail}, sort_keys=True) + "\n"
    )


def main(argv: Optional[Sequence[str]] = None) -> int:
    """CLI entry point. Reads JSON from ``--input`` (path or ``-`` for stdin).

    All computations are advisory-only (``SIMULATION_ONLY``). Prints
    deterministic JSON to stdout and returns 0 on success. Invalid input,
    malformed JSON, missing fields, or unreadable files print a JSON error to
    stderr and return 2 (nonzero).
    """
    parser = argparse.ArgumentParser(
        prog="portfolio_risk.py",
        description="Advisory portfolio and risk analytics (pure stdlib, SIMULATION_ONLY).",
    )
    parser.add_argument("command", choices=COMMAND_NAMES, help="computation to run")
    parser.add_argument(
        "--input",
        default="-",
        help="path to JSON input file, or '-' to read JSON from stdin (default)",
    )
    args = parser.parse_args(argv)
    try:
        payload = _read_payload(args.input)
        output = _dispatch(args.command, payload)
        text = json.dumps(output, sort_keys=True, indent=2, allow_nan=False)
    except PortfolioRiskError as exc:
        _write_error(exc.code, exc.detail)
        return 2
    except (ValueError, KeyError, TypeError, OSError) as exc:
        _write_error("INVALID_INPUT", str(exc))
        return 2
    sys.stdout.write(text + "\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
