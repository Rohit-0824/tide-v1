"""QH-06B deterministic strategy deterioration detection (pure stdlib, SIMULATION_ONLY).

Offline, advisory-only risk intelligence for paper-trading strategy monitoring.
Zero third-party dependencies, zero network access, zero OMS/risk/broker handles.
Every result carries ``mode == "SIMULATION_ONLY"`` and ``advisory_only == True``.

ADVISORY-ONLY LIMITS
--------------------
The ``risk_throttle`` value is a bounded advisory multiplier for the *already
approved* risk budget of a strategy under paper/simulation monitoring. It never
authorizes an order, never bypasses, relaxes, or overrides any OMS/risk limit,
and never unlocks live trading (live trading is permanently disabled). It is a
descriptive, deterministic heuristic built from uncalibrated research
thresholds. It makes **no** statistical-validity, false-alarm-rate,
change-point-location, or probability claims: PH/CUSUM here are deterministic
recursive monitors with hand-chosen drift/threshold parameters, not hypothesis
tests with calibrated error control, and the rule thresholds have not been fit
or validated on any market dataset. Treat alarms as review triggers only.

MATH SPECIFICATION
------------------
Inputs are per-period **net returns as fractions** (``0.01`` == +1%). Integer
paise inputs are converted first (fail-closed):

* Equity: ``r_t = (E_t - E_{t-1}) / E_{t-1}`` for ``t = 1..n-1``; every ``E_t``
  must be a positive integer (paise). At least two points are required.
* PnL: ``E_t = E_{t-1} + pnl_t`` with ``E_0 = starting_equity_paise > 0``;
  ``r_t = pnl_t / E_{t-1}``; every post-period ``E_t`` must stay strictly
  positive. PnL may be zero or negative; starting equity must be positive int.
* Every return ``r`` must satisfy ``r > -1.0`` (a period cannot lose >= 100%).
  Non-finite values (NaN/inf) are rejected everywhere.

Let ``n = len(returns)``, ``W = params.window >= 1``, and let
``K = min(n, W)`` with trailing slice ``tail = returns[n-K:]``:

* Rolling mean return ``mu_roll = (1/K) * sum(tail)`` (computed with
  ``math.fsum`` for a deterministic, correctly rounded sum).
* Rolling win rate ``win_roll = #{r in tail : r > 0} / K``. Ties ``r == 0``
  (including flat/no-trade periods) count as **non-wins**.
* Trailing equity decay: ``v_0 = 1``, ``v_j = v_{j-1} * (1 + tail[j-1])``;
  rolling cumulative return ``= v_K - 1``.
* Rolling max drawdown over the trailing window:
  ``peak_j = max(v_0, ..., v_j)``, ``dd_j = (peak_j - v_j) / peak_j``,
  ``mdd = max_j dd_j`` (``0.0`` if the path never declines). The initial
  ``v_0 = 1`` is part of the peak, so a loss immediately after the window
  start is a drawdown.

EWMA with ``alpha = 2 / (W + 1)``: ``s_1 = x_1`` and
``s_t = alpha * x_t + (1 - alpha) * s_{t-1}`` for ``t >= 2``. It is applied to
the full returns series (``ewma_mean_return``) and to the detection gap series
(``ewma_gap``).

Baseline modes (explicit, deterministic):

* ``EXTERNAL`` (``baseline_returns`` supplied): tail-align both series, i.e.
  take the last ``m = min(n, len(baseline))`` observations of each. Detection
  series ``d_t = r_t - b_t`` for the overlap; reference mean ``mu_ref = 0.0``
  (the baseline absorbs the reference level). ``gap_t = d_t - mu_ref = d_t``.
  Detection count is ``m``. Earlier unmatched baseline observations are
  discarded.
* ``INTERNAL_REFERENCE`` (no baseline): the reference prefix is the first
  ``min(n, baseline_periods)`` returns and ``mu_ref = mean(prefix)`` (in-sample,
  computed with ``math.fsum``). The detection series is
  ``d_t = returns[baseline_periods:]`` (the prefix is excluded from detection,
  so the reference is not tested against itself). Detection count is
  ``max(0, n - baseline_periods)``. ``gap_t = d_t - mu_ref``.

In both modes ``gap_t = d_t - mu_ref`` and ``ewma_gap`` is the EWMA of ``gap``
over the detection series (``None`` only when the detection series is empty).

Change detection over the detection series ``d_1..d_T`` (1-based ``t``):

* Page-Hinkley, lower tail (degradation = drop in mean), drift ``delta >= 0``,
  threshold ``lambda > 0``::

      S_0 = 0, M_0 = 0
      S_t = S_{t-1} + (d_t - mu_ref + delta)
      M_t = max(M_{t-1}, S_t)                 # running maximum including 0
      PH_t = M_t - S_t >= 0                   # alarm statistic
      alarm  <=>  exists t with PH_t >= lambda   # first such t is alarm_period

  Reported: ``page_hinkley_max_statistic = max_t PH_t`` (used as rule
  evidence), ``page_hinkley_final_statistic = PH_T``, and the 1-based
  ``page_hinkley_alarm_period`` (``None`` if never crossed). A stable stream
  ``d_t == mu_ref`` gives increments ``+delta >= 0`` so ``PH_t == 0``.

* CUSUM, lower tail, allowance/drift ``k >= 0``, threshold ``h > 0``::

      C_0 = 0
      C_t = max(0, C_{t-1} + (mu_ref - k - d_t))
      alarm  <=>  exists t with C_t >= h        # first such t is alarm_period

  Reported: ``cusum_max_statistic = max_t C_t`` (rule evidence),
  ``cusum_final_statistic = C_T``, 1-based ``cusum_alarm_period``. A stable
  stream gives increments ``-k <= 0`` so ``C_t == 0``.

Rule table and EXACT comparator semantics (all comparisons are on the final
trailing-window / full-series values described above; ``>=`` and ``<=`` trigger
AT equality, ``<`` does not trigger at equality):

  severity       reason code                     comparator  observed
  -------------  ------------------------------  ----------  ---------------------------
  DETERIORATING  PAGE_HINKLEY_ALARM              >=          page_hinkley_max_statistic
  DETERIORATING  CUSUM_ALARM                     >=          cusum_max_statistic
  DETERIORATING  DRAWDOWN_DETERIORATING          >=          rolling_max_drawdown
  DETERIORATING  ROLLING_MEAN_DETERIORATING      <           rolling_mean_return
  DETERIORATING  WIN_RATE_DETERIORATING          <           rolling_win_rate
  DETERIORATING  EWMA_GAP_DETERIORATING          <=          ewma_gap
  WATCH          DRAWDOWN_WATCH                  >=          rolling_max_drawdown
  WATCH          ROLLING_MEAN_WATCH              <           rolling_mean_return
  WATCH          WIN_RATE_WATCH                  <           rolling_win_rate
  WATCH          EWMA_GAP_WATCH                  <=          ewma_gap

Threshold pairing parameters: ``max_drawdown_watch <= max_drawdown_deteriorating``,
``win_rate_deteriorating <= win_rate_watch``,
``rolling_mean_deteriorating <= rolling_mean_watch``, and
``ewma_gap_deteriorating <= ewma_gap_watch`` (the lower/more-negative threshold
is the stricter one). ``reasons`` lists every triggered DETERIORATING reason
first (in the table order above), then every triggered WATCH reason (same metric
order), so a DETERIORATING result also exposes milder WATCH evidence.

Classification (fail-closed warmup first):

1. Data requirement not met -> ``INSUFFICIENT_DATA``. Warmup rules, checked
   before any rule is evaluated:
   * ``n < min_periods`` -> reason ``INSUFFICIENT_PERIODS``.
   * ``EXTERNAL`` and ``m < min_periods`` -> ``INSUFFICIENT_BASELINE_PERIODS``.
   * ``INTERNAL_REFERENCE`` and ``max(0, n - baseline_periods) < min_periods``
     -> ``INSUFFICIENT_DETECTION_PERIODS``.
   In this state change-detection statistics and ``ewma_gap`` verdict rules are
   NOT evaluated (detection statistics are reported as ``None``; ``ewma_gap``
   is reported only if the detection series is non-empty) and the classification
   is never silently promoted to HEALTHY/WATCH/DETERIORATING.
2. Else if any DETERIORATING rule triggered -> ``DETERIORATING``.
3. Else if any WATCH rule triggered -> ``WATCH``.
4. Else -> ``HEALTHY`` with reason ``NO_DETERIORATION_SIGNAL``
   (``observed = 0`` triggered rules, ``threshold = 0``, comparator ``==``).

Bounded advisory risk throttle (fixed mapping, never metric-tuned):

  classification     severity_rank   risk_throttle
  -----------------  -------------   -------------
  HEALTHY            0               1.0
  INSUFFICIENT_DATA  1               0.5
  WATCH              2               0.25
  DETERIORATING      3               0.0

``risk_throttle`` is clamped to the constants above: it is always in [0, 1].
``severity_rank`` is a total order and the throttle is strictly decreasing in
rank, so a worse classification can never yield a higher throttle than a milder
one. ``INSUFFICIENT_DATA`` sits between HEALTHY and WATCH: an unknown state is
never granted a full advisory budget (fail-closed, 0.5) but is not treated as
evidence of observed decay (which is WATCH, 0.25). ``0.0`` means "advisory
recommendation to pause new risk allocation for this strategy"; it still does
not cancel, place, or authorize any order.

INVARIANTS
----------
* Determinism: identical inputs and parameters produce byte-identical JSON
  (``json.dumps(..., sort_keys=True, allow_nan=False)``); no clocks, randomness,
  environment lookups, or global mutable state.
* ``mode == "SIMULATION_ONLY"``, ``advisory_only is True`` on every report.
* ``classification`` is one of the four states; ``reasons`` is always non-empty.
* ``risk_throttle`` in ``[0.0, 1.0]`` and monotone in ``severity_rank``.
* Fail-closed: insufficient data never yields HEALTHY/WATCH/DETERIORATING;
  malformed inputs/parameters raise typed exceptions before any verdict.
* Pure stdlib (``argparse``, ``json``, ``math``, ``sys``, ``dataclasses``,
  ``collections.abc``, ``pathlib``) and no side effects on import.

FAILURE MODES / VALIDATION ERROR CODES
--------------------------------------
``DeteriorationError`` (base) carries ``.code`` and ``.message``:
``ValidationError`` for input data, ``ParameterError`` for parameters.

* ``EMPTY_STREAM``: empty returns/baseline/equity/pnl sequence.
* ``INVALID_TYPE``: non-sequence container, bool/str/None/float-for-paise etc.
* ``NON_FINITE_VALUE``: NaN/inf in returns or baseline returns.
* ``NUMERIC_OVERFLOW``: a finite input is too large to convert to a float
  (huge integer), or derived arithmetic (equity ratio, rolling equity path,
  EWMA, reference sum, or PH/CUSUM accumulators) exceeds finite float range.
* ``INVALID_RETURN``: return ``<= -1.0`` (non-positive implied equity).
* ``NON_POSITIVE_EQUITY``: equity/starting equity ``<= 0`` or PnL trajectory
  that drives running equity ``<= 0``.
* ``INSUFFICIENT_EQUITY_POINTS``: fewer than two equity points (no return can
  be derived); single-point PnL is allowed (it yields one return).
* ``MISSING_BASELINE_STARTING_EQUITY`` / ``UNEXPECTED_BASELINE_STARTING_EQUITY``
  for inconsistent PnL baseline arguments.
* ``PARAM_TYPE``, ``PARAM_RANGE``, ``PARAM_ORDER``, ``PARAM_UNKNOWN_KEY``:
  bad parameter types, non-finite/out-of-range values, inverted threshold
  pairs, or unknown JSON keys in ``params``.
* CLI: ``INVALID_JSON`` (malformed, duplicate-key, or NaN/Infinity JSON),
  ``INVALID_INPUT_OBJECT`` (root not an object), ``MISSING_FIELD``,
  ``INVALID_ENCODING``, ``INPUT_TOO_LARGE`` (> 1 MiB), ``IO_ERROR``. All map to
  exit code 2.

DELIBERATE SHARP EDGES
----------------------
* Flat/zero returns are non-wins: an all-zero stream has ``win_rate == 0.0``
  and therefore trips the win-rate rules under default thresholds.
* Drawdown starts from the window-start equity ``v_0 = 1``, so a decline at the
  very start of the trailing window counts even without a prior peak inside it.
* ``INTERNAL_REFERENCE`` estimates ``mu_ref`` from the strategy's own early
  returns (in-sample); strong early performance inflates the reference and can
  make later ordinary performance look like decay.
* ``EXTERNAL`` tail alignment silently drops earlier unmatched baseline
  observations; the aligned overlap is reported as the detection count.
* PH/CUSUM report both a max statistic (rule evidence) and a final statistic;
  an alarm can fire on an earlier peak and then partially recover while the
  alarm period remains recorded.

ALTERNATIVES CONSIDERED (and why not chosen)
---------------------------------------------
1. Fixed rolling-window threshold rules only (no sequential detector): simplest
   and easy to explain, but a sustained small drift only becomes visible once
   the whole window is bad, and a single old shock lingers for a full window.
   Tradeoff accepted: rolling rules stay as coarse gates while PH/CUSUM add
   sequential sensitivity; this costs two extra tuned parameters.
2. Page-Hinkley only or CUSUM only: each is deterministic and cheap. PH reacts
   to cumulative drop from the running peak with a drift tolerance; CUSUM is
   reset by positive increments and reacts to sustained negative drift. Using
   both gives redundant but *correlated* signals for different decay shapes;
   tradeoff: two thresholds to tune and correlated alarms that must NOT be
   combined into a pseudo p-value or multiplied as if independent.
3. Bayesian online changepoint detection (BOCPD) / HMM regime switching: would
   output posterior changepoint probabilities, which are easy to misread as
   calibrated certainty and require hazard/prior assumptions plus heavier
   numerics. Rejected to avoid spurious precision and reliance on unvalidated
   priors; also less transparent to audit in offline stdlib code.
4. Sharpe/information-ratio t-tests vs baseline: familiar, but assume
   (roughly) i.i.d. not-too-heavy-tailed returns, are unstable on short windows
   and outliers, and invite unsupported significance claims. Rejected in favor
   of descriptive, deterministic statistics with no p-values.
5. Volatility z-score / ML anomaly detection on returns: needs a nonstationary
   variance model or trained artifacts, adding dependencies, tuning, and
   reproducibility risk for a paper-only advisory feature. Rejected: EWMA gap
   and drawdown give a transparent, dependency-free proxy.
"""

from __future__ import annotations

import argparse
import json
import math
import sys
from collections.abc import Mapping, Sequence
from dataclasses import dataclass, fields
from pathlib import Path
from typing import Any

SCHEMA_VERSION = "tide.strategy_deterioration.v1"
MODE = "SIMULATION_ONLY"

ADVISORY_NOTICE = (
    "ADVISORY_ONLY: deterministic SIMULATION_ONLY risk-throttle recommendation; "
    "never authorizes orders, never bypasses or relaxes OMS/risk limits, and "
    "carries no calibrated statistical-validity guarantee."
)

INSUFFICIENT_DATA = "INSUFFICIENT_DATA"
HEALTHY = "HEALTHY"
WATCH = "WATCH"
DETERIORATING = "DETERIORATING"

CLASSIFICATIONS: tuple[str, ...] = (HEALTHY, INSUFFICIENT_DATA, WATCH, DETERIORATING)

# Total severity order (higher = worse). INSUFFICIENT_DATA is fail-closed: never
# a full advisory budget, but not evidence of observed deterioration.
CLASSIFICATION_SEVERITY: dict[str, int] = {
    HEALTHY: 0,
    INSUFFICIENT_DATA: 1,
    WATCH: 2,
    DETERIORATING: 3,
}

# Fixed advisory throttle per classification; strictly decreasing in severity rank.
CLASSIFICATION_THROTTLE: dict[str, float] = {
    HEALTHY: 1.0,
    INSUFFICIENT_DATA: 0.5,
    WATCH: 0.25,
    DETERIORATING: 0.0,
}

MAX_INPUT_BYTES = 1_048_576

_BASELINE_EXTERNAL = "EXTERNAL"
_BASELINE_INTERNAL = "INTERNAL_REFERENCE"

_RETURN_FIELDS = frozenset({"returns"})
_RETURN_OPTIONAL = frozenset({"baseline_returns", "params"})
_EQUITY_FIELDS = frozenset({"equity_paise"})
_EQUITY_OPTIONAL = frozenset({"baseline_equity_paise", "params"})
_PNL_FIELDS = frozenset({"pnl_paise", "starting_equity_paise"})
_PNL_OPTIONAL = frozenset(
    {
        "baseline_pnl_paise",
        "baseline_starting_equity_paise",
        "params",
    }
)


class DeteriorationError(Exception):
    """Typed base error carrying a machine-readable code and message."""

    def __init__(self, code: str, message: str) -> None:
        self.code = code
        self.message = message
        super().__init__(f"{code}: {message}")


class ValidationError(DeteriorationError):
    """Input data violates the fail-closed validation contract."""


class ParameterError(DeteriorationError):
    """Parameters are malformed or outside documented ranges."""


def _is_real_number(value: object) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool)


def _is_int(value: object) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def _require_int_param(name: str, value: object) -> int:
    if not _is_int(value):
        raise ParameterError(
            "PARAM_TYPE",
            f"{name} must be an integer, got {type(value).__name__}",
        )
    return int(value)  # type: ignore[arg-type]


def _require_float_param(name: str, value: object) -> float:
    if not _is_real_number(value):
        raise ParameterError(
            "PARAM_TYPE",
            f"{name} must be a real number, got {type(value).__name__}",
        )
    try:
        result = float(value)  # type: ignore[arg-type]
    except OverflowError:
        raise ParameterError("PARAM_RANGE", f"{name} must be finite") from None
    if not math.isfinite(result):
        raise ParameterError("PARAM_RANGE", f"{name} must be finite")
    return result


@dataclass(frozen=True)
class DeteriorationParams:
    """Tunable, validated parameters. All defaults are uncalibrated research choices."""

    window: int = 20
    min_periods: int = 20
    baseline_periods: int = 10
    ewma_gap_watch: float = -0.002
    ewma_gap_deteriorating: float = -0.01
    max_drawdown_watch: float = 0.10
    max_drawdown_deteriorating: float = 0.25
    win_rate_watch: float = 0.45
    win_rate_deteriorating: float = 0.30
    rolling_mean_watch: float = 0.0
    rolling_mean_deteriorating: float = -0.005
    ph_delta: float = 0.0
    ph_threshold: float = 0.10
    cusum_drift: float = 0.0
    cusum_threshold: float = 0.10

    def __post_init__(self) -> None:
        window = _require_int_param("window", self.window)
        min_periods = _require_int_param("min_periods", self.min_periods)
        baseline_periods = _require_int_param("baseline_periods", self.baseline_periods)
        if window < 1:
            raise ParameterError("PARAM_RANGE", "window must be >= 1")
        if min_periods < 1:
            raise ParameterError("PARAM_RANGE", "min_periods must be >= 1")
        if baseline_periods < 1:
            raise ParameterError("PARAM_RANGE", "baseline_periods must be >= 1")

        ewma_gap_watch = _require_float_param("ewma_gap_watch", self.ewma_gap_watch)
        ewma_gap_det = _require_float_param(
            "ewma_gap_deteriorating", self.ewma_gap_deteriorating
        )
        dd_watch = _require_float_param("max_drawdown_watch", self.max_drawdown_watch)
        dd_det = _require_float_param(
            "max_drawdown_deteriorating", self.max_drawdown_deteriorating
        )
        win_watch = _require_float_param("win_rate_watch", self.win_rate_watch)
        win_det = _require_float_param(
            "win_rate_deteriorating", self.win_rate_deteriorating
        )
        mean_watch = _require_float_param("rolling_mean_watch", self.rolling_mean_watch)
        mean_det = _require_float_param(
            "rolling_mean_deteriorating", self.rolling_mean_deteriorating
        )
        ph_delta = _require_float_param("ph_delta", self.ph_delta)
        ph_threshold = _require_float_param("ph_threshold", self.ph_threshold)
        cusum_drift = _require_float_param("cusum_drift", self.cusum_drift)
        cusum_threshold = _require_float_param("cusum_threshold", self.cusum_threshold)

        if ph_delta < 0.0:
            raise ParameterError("PARAM_RANGE", "ph_delta must be >= 0")
        if ph_threshold <= 0.0:
            raise ParameterError("PARAM_RANGE", "ph_threshold must be > 0")
        if cusum_drift < 0.0:
            raise ParameterError("PARAM_RANGE", "cusum_drift must be >= 0")
        if cusum_threshold <= 0.0:
            raise ParameterError("PARAM_RANGE", "cusum_threshold must be > 0")

        for name, value in (
            ("max_drawdown_watch", dd_watch),
            ("max_drawdown_deteriorating", dd_det),
        ):
            if value < 0.0 or value > 1.0:
                raise ParameterError("PARAM_RANGE", f"{name} must be within [0, 1]")
        if dd_watch > dd_det:
            raise ParameterError(
                "PARAM_ORDER",
                "max_drawdown_watch must be <= max_drawdown_deteriorating",
            )

        for name, value in (
            ("win_rate_watch", win_watch),
            ("win_rate_deteriorating", win_det),
        ):
            if value < 0.0 or value > 1.0:
                raise ParameterError("PARAM_RANGE", f"{name} must be within [0, 1]")
        if win_det > win_watch:
            raise ParameterError(
                "PARAM_ORDER",
                "win_rate_deteriorating must be <= win_rate_watch",
            )

        if mean_det > mean_watch:
            raise ParameterError(
                "PARAM_ORDER",
                "rolling_mean_deteriorating must be <= rolling_mean_watch",
            )
        if ewma_gap_det > ewma_gap_watch:
            raise ParameterError(
                "PARAM_ORDER",
                "ewma_gap_deteriorating must be <= ewma_gap_watch",
            )

        # Normalize numeric types so serialized parameters are deterministic.
        object.__setattr__(self, "window", window)
        object.__setattr__(self, "min_periods", min_periods)
        object.__setattr__(self, "baseline_periods", baseline_periods)
        object.__setattr__(self, "ewma_gap_watch", ewma_gap_watch)
        object.__setattr__(self, "ewma_gap_deteriorating", ewma_gap_det)
        object.__setattr__(self, "max_drawdown_watch", dd_watch)
        object.__setattr__(self, "max_drawdown_deteriorating", dd_det)
        object.__setattr__(self, "win_rate_watch", win_watch)
        object.__setattr__(self, "win_rate_deteriorating", win_det)
        object.__setattr__(self, "rolling_mean_watch", mean_watch)
        object.__setattr__(self, "rolling_mean_deteriorating", mean_det)
        object.__setattr__(self, "ph_delta", ph_delta)
        object.__setattr__(self, "ph_threshold", ph_threshold)
        object.__setattr__(self, "cusum_drift", cusum_drift)
        object.__setattr__(self, "cusum_threshold", cusum_threshold)

    @classmethod
    def from_mapping(cls, mapping: object) -> "DeteriorationParams":
        """Build validated parameters from a JSON-style mapping (strict keys)."""
        if not isinstance(mapping, Mapping):
            raise ParameterError("PARAM_TYPE", "'params' must be a mapping/object")
        known = {f.name for f in fields(cls)}
        unknown = sorted(str(k) for k in mapping.keys() if k not in known)
        if unknown:
            raise ParameterError(
                "PARAM_UNKNOWN_KEY",
                f"unknown parameter(s): {', '.join(unknown)}",
            )
        return cls(**dict(mapping))

    def to_dict(self) -> dict[str, Any]:
        return {f.name: getattr(self, f.name) for f in fields(self)}


def _coerce_params(params: object) -> DeteriorationParams:
    if params is None:
        return DeteriorationParams()
    if not isinstance(params, DeteriorationParams):
        raise ParameterError(
            "PARAM_TYPE",
            f"params must be a DeteriorationParams instance, got {type(params).__name__}",
        )
    return params


def _coerce_returns(values: object, name: str) -> list[float]:
    if isinstance(values, (str, bytes, bytearray)) or not isinstance(values, Sequence):
        raise ValidationError(
            "INVALID_TYPE",
            f"{name} must be a sequence of per-period net return fractions",
        )
    if len(values) == 0:
        raise ValidationError("EMPTY_STREAM", f"{name} must not be empty")
    result: list[float] = []
    for index, value in enumerate(values):
        if not _is_real_number(value):
            raise ValidationError(
                "INVALID_TYPE",
                f"{name}[{index}] must be a real number, got {type(value).__name__}",
            )
        try:
            number = float(value)  # type: ignore[arg-type]
        except OverflowError:
            raise ValidationError(
                "NUMERIC_OVERFLOW",
                f"{name}[{index}] is too large to represent as a float",
            ) from None
        if not math.isfinite(number):
            raise ValidationError(
                "NON_FINITE_VALUE", f"{name}[{index}] must be finite"
            )
        if number <= -1.0:
            # Sharp edge: -1.0 would imply zero equity; only > -1.0 is valid.
            raise ValidationError(
                "INVALID_RETURN",
                f"{name}[{index}] must be > -1.0 (got {number!r})",
            )
        result.append(number)
    return result


def _coerce_paise_ints(values: object, name: str) -> list[int]:
    if isinstance(values, (str, bytes, bytearray)) or not isinstance(values, Sequence):
        raise ValidationError(
            "INVALID_TYPE", f"{name} must be a sequence of integer paise values"
        )
    if len(values) == 0:
        raise ValidationError("EMPTY_STREAM", f"{name} must not be empty")
    result: list[int] = []
    for index, value in enumerate(values):
        if not _is_int(value):
            raise ValidationError(
                "INVALID_TYPE",
                f"{name}[{index}] must be an integer (paise), got {type(value).__name__}",
            )
        result.append(int(value))  # type: ignore[arg-type]
    return result


def _coerce_positive_equity(value: object, name: str) -> int:
    if not _is_int(value):
        raise ValidationError(
            "INVALID_TYPE",
            f"{name} must be an integer (paise), got {type(value).__name__}",
        )
    amount = int(value)  # type: ignore[arg-type]
    if amount <= 0:
        raise ValidationError("NON_POSITIVE_EQUITY", f"{name} must be > 0 (got {amount})")
    return amount


def returns_from_equity_paise(equity_paise: Sequence[int]) -> list[float]:
    """Convert positive integer-paise equity levels to per-period net returns."""
    equity = _coerce_paise_ints(equity_paise, "equity_paise")
    for index, amount in enumerate(equity):
        if amount <= 0:
            raise ValidationError(
                "NON_POSITIVE_EQUITY",
                f"equity_paise[{index}] must be > 0 (got {amount})",
            )
    if len(equity) < 2:
        raise ValidationError(
            "INSUFFICIENT_EQUITY_POINTS",
            "equity_paise requires at least two points to derive a return",
        )
    derived: list[float] = []
    for index in range(1, len(equity)):
        previous = equity[index - 1]
        try:
            ratio = (equity[index] - previous) / previous
        except OverflowError:
            raise ValidationError(
                "NUMERIC_OVERFLOW",
                f"equity_paise[{index}] return exceeds finite float range",
            ) from None
        if not math.isfinite(ratio):
            raise ValidationError(
                "NUMERIC_OVERFLOW",
                f"equity_paise[{index}] return exceeds finite float range",
            )
        derived.append(ratio)
    return derived


def returns_from_pnl_paise(
    pnl_paise: Sequence[int], starting_equity_paise: int
) -> list[float]:
    """Convert integer-paise period PnL and starting equity to net returns."""
    start = _coerce_positive_equity(starting_equity_paise, "starting_equity_paise")
    pnl = _coerce_paise_ints(pnl_paise, "pnl_paise")
    returns: list[float] = []
    equity = start
    for index, flow in enumerate(pnl):
        try:
            period_return = flow / equity
        except OverflowError:
            raise ValidationError(
                "NUMERIC_OVERFLOW",
                f"pnl_paise[{index}] return exceeds finite float range",
            ) from None
        if not math.isfinite(period_return):
            raise ValidationError(
                "NUMERIC_OVERFLOW",
                f"pnl_paise[{index}] return exceeds finite float range",
            )
        equity += flow
        if equity <= 0:
            raise ValidationError(
                "NON_POSITIVE_EQUITY",
                f"running equity after pnl_paise[{index}] must be > 0 (got {equity})",
            )
        returns.append(period_return)
    return returns


@dataclass(frozen=True)
class Reason:
    """Machine-readable classification reason with explicit evidence values."""

    code: str
    severity: str
    comparator: str | None
    observed: float | int | None
    threshold: float | int | None

    def to_dict(self) -> dict[str, Any]:
        return {
            "code": self.code,
            "severity": self.severity,
            "comparator": self.comparator,
            "observed": self.observed,
            "threshold": self.threshold,
        }


@dataclass(frozen=True)
class DeteriorationReport:
    """Immutable advisory report; ``to_dict()`` is the canonical JSON payload."""

    classification: str
    severity_rank: int
    risk_throttle: float
    reasons: tuple[Reason, ...]
    metrics: Mapping[str, Any]
    parameters: Mapping[str, Any]
    mode: str = MODE
    advisory_only: bool = True
    schema_version: str = SCHEMA_VERSION

    def to_dict(self) -> dict[str, Any]:
        return {
            "schema_version": self.schema_version,
            "mode": MODE,
            "advisory_only": True,
            "advisory_notice": ADVISORY_NOTICE,
            "classification": self.classification,
            "severity_rank": self.severity_rank,
            "risk_throttle": self.risk_throttle,
            "reasons": [reason.to_dict() for reason in self.reasons],
            "metrics": dict(self.metrics),
            "parameters": dict(self.parameters),
        }


def _rolling_stats(tail: list[float]) -> tuple[float, float, float, float]:
    """Return (rolling_mean, win_rate, cumulative_return, max_drawdown)."""
    count = len(tail)
    try:
        total = math.fsum(tail)
    except OverflowError:
        raise ValidationError(
            "NUMERIC_OVERFLOW", "rolling mean sum exceeds finite float range"
        ) from None
    mean = total / count
    wins = sum(1 for value in tail if value > 0.0)  # ties (0.0) are non-wins
    win_rate = wins / count
    value = 1.0
    peak = 1.0
    max_drawdown = 0.0
    for period_return in tail:
        value *= 1.0 + period_return
        if not math.isfinite(value):
            raise ValidationError(
                "NUMERIC_OVERFLOW",
                "rolling equity path exceeds finite float range",
            )
        if value > peak:
            peak = value
        drawdown = (peak - value) / peak
        if drawdown > max_drawdown:
            max_drawdown = drawdown
    return mean, win_rate, value - 1.0, max_drawdown


def _ewma(series: list[float], alpha: float) -> float:
    value = series[0]
    decay = 1.0 - alpha
    for item in series[1:]:
        value = alpha * item + decay * value
        if not math.isfinite(value):
            raise ValidationError(
                "NUMERIC_OVERFLOW", "EWMA statistic exceeds finite float range"
            )
    return value


def _ewma_alpha(window: int) -> float:
    try:
        return 2.0 / (window + 1.0)
    except OverflowError:
        # For window beyond finite-float range, 2/(window+1) underflows to 0.0.
        return 0.0


def _page_hinkley_lower(
    series: list[float], reference_mean: float, delta: float, threshold: float
) -> dict[str, Any]:
    cumulative = 0.0
    running_max = 0.0
    max_statistic = 0.0
    alarm_period: int | None = None
    for period, item in enumerate(series, start=1):
        cumulative += item - reference_mean + delta
        if not math.isfinite(cumulative):
            raise ValidationError(
                "NUMERIC_OVERFLOW",
                "Page-Hinkley accumulator exceeds finite float range",
            )
        if cumulative > running_max:
            running_max = cumulative
        statistic = running_max - cumulative
        if statistic > max_statistic:
            max_statistic = statistic
        if alarm_period is None and statistic >= threshold:
            alarm_period = period
    final_statistic = running_max - cumulative
    return {
        "max_statistic": max_statistic,
        "final_statistic": final_statistic,
        "alarm_period": alarm_period,
    }


def _cusum_lower(
    series: list[float], reference_mean: float, drift: float, threshold: float
) -> dict[str, Any]:
    cumulative = 0.0
    max_statistic = 0.0
    alarm_period: int | None = None
    for period, item in enumerate(series, start=1):
        cumulative = max(0.0, cumulative + (reference_mean - drift - item))
        if not math.isfinite(cumulative):
            raise ValidationError(
                "NUMERIC_OVERFLOW",
                "CUSUM accumulator exceeds finite float range",
            )
        if cumulative > max_statistic:
            max_statistic = cumulative
        if alarm_period is None and cumulative >= threshold:
            alarm_period = period
    return {
        "max_statistic": max_statistic,
        "final_statistic": cumulative,
        "alarm_period": alarm_period,
    }


def analyze_returns(
    returns: Sequence[float],
    *,
    baseline_returns: Sequence[float] | None = None,
    params: DeteriorationParams | None = None,
) -> DeteriorationReport:
    """Analyze per-period net returns (fractions) and emit an advisory report."""
    settings = _coerce_params(params)
    series = _coerce_returns(returns, "returns")
    baseline = (
        None
        if baseline_returns is None
        else _coerce_returns(baseline_returns, "baseline_returns")
    )

    n = len(series)
    window = settings.window  # validated >= 1
    alpha = _ewma_alpha(window)

    rolling_length = min(n, window)
    tail = series[n - rolling_length :]
    rolling_mean, rolling_win_rate, cumulative_return, max_drawdown = _rolling_stats(tail)
    ewma_mean_return = _ewma(series, alpha)

    insufficient: list[Reason] = []
    if baseline is not None:
        baseline_mode = _BASELINE_EXTERNAL
        overlap = min(n, len(baseline))
        strategy_tail = series[n - overlap :]
        baseline_tail = baseline[len(baseline) - overlap :]
        detection_series = [
            left - right for left, right in zip(strategy_tail, baseline_tail)
        ]
        if not all(math.isfinite(item) for item in detection_series):
            raise ValidationError(
                "NUMERIC_OVERFLOW",
                "baseline difference exceeds finite float range",
            )
        reference_mean = 0.0
        detection_count = overlap
        if n < settings.min_periods:
            insufficient.append(
                Reason(
                    "INSUFFICIENT_PERIODS",
                    INSUFFICIENT_DATA,
                    "<",
                    n,
                    settings.min_periods,
                )
            )
        if overlap < settings.min_periods:
            insufficient.append(
                Reason(
                    "INSUFFICIENT_BASELINE_PERIODS",
                    INSUFFICIENT_DATA,
                    "<",
                    overlap,
                    settings.min_periods,
                )
            )
        sufficient = n >= settings.min_periods and overlap >= settings.min_periods
    else:
        baseline_mode = _BASELINE_INTERNAL
        prefix_length = min(n, settings.baseline_periods)
        prefix = series[:prefix_length]
        try:
            reference_mean = math.fsum(prefix) / prefix_length
        except OverflowError:
            raise ValidationError(
                "NUMERIC_OVERFLOW",
                "reference prefix sum exceeds finite float range",
            ) from None
        if n > settings.baseline_periods:
            detection_series = series[settings.baseline_periods :]
        else:
            detection_series = []
        detection_count = len(detection_series)
        if n < settings.min_periods:
            insufficient.append(
                Reason(
                    "INSUFFICIENT_PERIODS",
                    INSUFFICIENT_DATA,
                    "<",
                    n,
                    settings.min_periods,
                )
            )
        if detection_count < settings.min_periods:
            insufficient.append(
                Reason(
                    "INSUFFICIENT_DETECTION_PERIODS",
                    INSUFFICIENT_DATA,
                    "<",
                    detection_count,
                    settings.min_periods,
                )
            )
        sufficient = (
            n >= settings.min_periods and detection_count >= settings.min_periods
        )

    gap_series = [item - reference_mean for item in detection_series]
    if not all(math.isfinite(item) for item in gap_series):
        raise ValidationError(
            "NUMERIC_OVERFLOW", "detection gap exceeds finite float range"
        )
    ewma_gap: float | None = _ewma(gap_series, alpha) if gap_series else None

    ph_max: float | None = None
    ph_final: float | None = None
    ph_alarm_period: int | None = None
    cusum_max: float | None = None
    cusum_final: float | None = None
    cusum_alarm_period: int | None = None

    if sufficient:
        ph_result = _page_hinkley_lower(
            detection_series, reference_mean, settings.ph_delta, settings.ph_threshold
        )
        cusum_result = _cusum_lower(
            detection_series,
            reference_mean,
            settings.cusum_drift,
            settings.cusum_threshold,
        )
        ph_max = ph_result["max_statistic"]
        ph_final = ph_result["final_statistic"]
        ph_alarm_period = ph_result["alarm_period"]
        cusum_max = cusum_result["max_statistic"]
        cusum_final = cusum_result["final_statistic"]
        cusum_alarm_period = cusum_result["alarm_period"]

        deteriorating_reasons: list[Reason] = []
        watch_reasons: list[Reason] = []

        if ph_alarm_period is not None and ph_max is not None:
            deteriorating_reasons.append(
                Reason(
                    "PAGE_HINKLEY_ALARM",
                    DETERIORATING,
                    ">=",
                    ph_max,
                    settings.ph_threshold,
                )
            )
        if cusum_alarm_period is not None and cusum_max is not None:
            deteriorating_reasons.append(
                Reason(
                    "CUSUM_ALARM",
                    DETERIORATING,
                    ">=",
                    cusum_max,
                    settings.cusum_threshold,
                )
            )
        if max_drawdown >= settings.max_drawdown_deteriorating:
            deteriorating_reasons.append(
                Reason(
                    "DRAWDOWN_DETERIORATING",
                    DETERIORATING,
                    ">=",
                    max_drawdown,
                    settings.max_drawdown_deteriorating,
                )
            )
        if rolling_mean < settings.rolling_mean_deteriorating:
            deteriorating_reasons.append(
                Reason(
                    "ROLLING_MEAN_DETERIORATING",
                    DETERIORATING,
                    "<",
                    rolling_mean,
                    settings.rolling_mean_deteriorating,
                )
            )
        if rolling_win_rate < settings.win_rate_deteriorating:
            deteriorating_reasons.append(
                Reason(
                    "WIN_RATE_DETERIORATING",
                    DETERIORATING,
                    "<",
                    rolling_win_rate,
                    settings.win_rate_deteriorating,
                )
            )
        if ewma_gap is not None and ewma_gap <= settings.ewma_gap_deteriorating:
            deteriorating_reasons.append(
                Reason(
                    "EWMA_GAP_DETERIORATING",
                    DETERIORATING,
                    "<=",
                    ewma_gap,
                    settings.ewma_gap_deteriorating,
                )
            )

        if max_drawdown >= settings.max_drawdown_watch:
            watch_reasons.append(
                Reason(
                    "DRAWDOWN_WATCH",
                    WATCH,
                    ">=",
                    max_drawdown,
                    settings.max_drawdown_watch,
                )
            )
        if rolling_mean < settings.rolling_mean_watch:
            watch_reasons.append(
                Reason(
                    "ROLLING_MEAN_WATCH",
                    WATCH,
                    "<",
                    rolling_mean,
                    settings.rolling_mean_watch,
                )
            )
        if rolling_win_rate < settings.win_rate_watch:
            watch_reasons.append(
                Reason(
                    "WIN_RATE_WATCH",
                    WATCH,
                    "<",
                    rolling_win_rate,
                    settings.win_rate_watch,
                )
            )
        if ewma_gap is not None and ewma_gap <= settings.ewma_gap_watch:
            watch_reasons.append(
                Reason(
                    "EWMA_GAP_WATCH",
                    WATCH,
                    "<=",
                    ewma_gap,
                    settings.ewma_gap_watch,
                )
            )

        if deteriorating_reasons:
            classification = DETERIORATING
            # Include milder WATCH evidence alongside deteriorating reasons.
            reasons = tuple(deteriorating_reasons + watch_reasons)
        elif watch_reasons:
            classification = WATCH
            reasons = tuple(watch_reasons)
        else:
            classification = HEALTHY
            reasons = (
                Reason("NO_DETERIORATION_SIGNAL", HEALTHY, "==", 0, 0),
            )
    else:
        classification = INSUFFICIENT_DATA
        reasons = tuple(insufficient)
        if not reasons:  # defensive: sufficient==False always adds a reason
            raise ValidationError(
                "INVALID_STATE", "insufficient-data state without a reason"
            )

    metrics: dict[str, Any] = {
        "observation_count": n,
        "window": window,
        "rolling_window_length": rolling_length,
        "rolling_mean_return": rolling_mean,
        "rolling_win_rate": rolling_win_rate,
        "rolling_cumulative_return": cumulative_return,
        "rolling_max_drawdown": max_drawdown,
        "ewma_alpha": alpha,
        "ewma_mean_return": ewma_mean_return,
        "baseline_mode": baseline_mode,
        "baseline_periods": settings.baseline_periods,
        "detection_observation_count": detection_count,
        "reference_mean": reference_mean,
        "ewma_gap": ewma_gap,
        "page_hinkley_max_statistic": ph_max,
        "page_hinkley_final_statistic": ph_final,
        "page_hinkley_alarm_period": ph_alarm_period,
        "cusum_max_statistic": cusum_max,
        "cusum_final_statistic": cusum_final,
        "cusum_alarm_period": cusum_alarm_period,
    }

    return DeteriorationReport(
        classification=classification,
        severity_rank=CLASSIFICATION_SEVERITY[classification],
        risk_throttle=CLASSIFICATION_THROTTLE[classification],
        reasons=reasons,
        metrics=metrics,
        parameters=settings.to_dict(),
    )


def analyze_equity_paise(
    equity_paise: Sequence[int],
    *,
    baseline_equity_paise: Sequence[int] | None = None,
    params: DeteriorationParams | None = None,
) -> DeteriorationReport:
    """Convert integer-paise equity series to returns and analyze them."""
    settings = _coerce_params(params)
    returns = returns_from_equity_paise(equity_paise)
    baseline_returns = (
        None
        if baseline_equity_paise is None
        else returns_from_equity_paise(baseline_equity_paise)
    )
    return analyze_returns(
        returns, baseline_returns=baseline_returns, params=settings
    )


def analyze_pnl_paise(
    pnl_paise: Sequence[int],
    starting_equity_paise: int,
    *,
    baseline_pnl_paise: Sequence[int] | None = None,
    baseline_starting_equity_paise: int | None = None,
    params: DeteriorationParams | None = None,
) -> DeteriorationReport:
    """Convert integer-paise PnL streams to returns and analyze them."""
    settings = _coerce_params(params)
    returns = returns_from_pnl_paise(pnl_paise, starting_equity_paise)
    if baseline_pnl_paise is None:
        if baseline_starting_equity_paise is not None:
            raise ValidationError(
                "UNEXPECTED_BASELINE_STARTING_EQUITY",
                "baseline_starting_equity_paise supplied without baseline_pnl_paise",
            )
        baseline_returns = None
    else:
        if baseline_starting_equity_paise is None:
            raise ValidationError(
                "MISSING_BASELINE_STARTING_EQUITY",
                "baseline_pnl_paise requires baseline_starting_equity_paise",
            )
        baseline_returns = returns_from_pnl_paise(
            baseline_pnl_paise, baseline_starting_equity_paise
        )
    return analyze_returns(
        returns, baseline_returns=baseline_returns, params=settings
    )


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def _strict_json_pairs(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate JSON key: {key!r}")
        result[key] = value
    return result


def _reject_json_constant(token: str) -> Any:
    raise ValueError(f"non-finite JSON constant not allowed: {token}")


def _loads_strict_json(text: str) -> Any:
    try:
        return json.loads(
            text,
            object_pairs_hook=_strict_json_pairs,
            parse_constant=_reject_json_constant,
        )
    except (ValueError, RecursionError) as exc:
        raise DeteriorationError("INVALID_JSON", str(exc)) from None


def _read_text_source(source: str) -> str:
    if source == "-":
        buffer = getattr(sys.stdin, "buffer", None)
        try:
            if buffer is not None:
                raw = buffer.read(MAX_INPUT_BYTES + 1)
                if len(raw) > MAX_INPUT_BYTES:
                    raise ValidationError(
                        "INPUT_TOO_LARGE",
                        f"stdin exceeds {MAX_INPUT_BYTES} bytes",
                    )
                try:
                    return raw.decode("utf-8")
                except UnicodeDecodeError as exc:
                    raise ValidationError("INVALID_ENCODING", str(exc)) from None
            text = sys.stdin.read(MAX_INPUT_BYTES + 1)
        except OSError as exc:
            raise DeteriorationError("IO_ERROR", f"failed reading stdin: {exc}") from None
        if len(text) > MAX_INPUT_BYTES:
            raise ValidationError(
                "INPUT_TOO_LARGE", f"stdin exceeds {MAX_INPUT_BYTES} bytes"
            )
        if not isinstance(text, str):
            raise ValidationError("INVALID_ENCODING", "stdin did not yield text")
        return text
    path = Path(source)
    try:
        with path.open("rb") as handle:
            raw = handle.read(MAX_INPUT_BYTES + 1)
    except OSError as exc:
        raise DeteriorationError("IO_ERROR", f"failed reading {path}: {exc}") from None
    if len(raw) > MAX_INPUT_BYTES:
        raise ValidationError(
            "INPUT_TOO_LARGE", f"{path} exceeds {MAX_INPUT_BYTES} bytes"
        )
    try:
        return raw.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise ValidationError("INVALID_ENCODING", str(exc)) from None


def _emit_text(text: str, destination: str) -> None:
    if destination == "-":
        sys.stdout.write(text)
        return
    path = Path(destination)
    try:
        with path.open("w", encoding="utf-8", newline="\n") as handle:
            handle.write(text)
    except OSError as exc:
        raise DeteriorationError(
            "IO_ERROR", f"failed writing {path}: {exc}"
        ) from None


def _reject_unknown_payload_keys(
    payload: Mapping[str, Any], allowed: frozenset[str]
) -> None:
    unknown = sorted(str(key) for key in payload.keys() if key not in allowed)
    if unknown:
        raise ValidationError(
            "UNKNOWN_FIELD", f"unknown input field(s): {', '.join(unknown)}"
        )


def _require_payload_field(payload: Mapping[str, Any], key: str) -> Any:
    if key not in payload:
        raise ValidationError("MISSING_FIELD", f"input JSON must contain {key!r}")
    return payload[key]


def _params_from_payload(value: Any) -> DeteriorationParams:
    if value is None:
        return DeteriorationParams()
    return DeteriorationParams.from_mapping(value)


def _report_from_payload(command: str, payload: Any) -> DeteriorationReport:
    if not isinstance(payload, Mapping):
        raise ValidationError(
            "INVALID_INPUT_OBJECT", "input JSON root must be an object"
        )
    if command == "returns":
        _reject_unknown_payload_keys(payload, _RETURN_FIELDS | _RETURN_OPTIONAL)
        returns = _require_payload_field(payload, "returns")
        params = _params_from_payload(payload.get("params"))
        return analyze_returns(
            returns,
            baseline_returns=payload.get("baseline_returns"),
            params=params,
        )
    if command == "equity":
        _reject_unknown_payload_keys(payload, _EQUITY_FIELDS | _EQUITY_OPTIONAL)
        equity = _require_payload_field(payload, "equity_paise")
        params = _params_from_payload(payload.get("params"))
        return analyze_equity_paise(
            equity,
            baseline_equity_paise=payload.get("baseline_equity_paise"),
            params=params,
        )
    if command == "pnl":
        _reject_unknown_payload_keys(payload, _PNL_FIELDS | _PNL_OPTIONAL)
        pnl = _require_payload_field(payload, "pnl_paise")
        starting = _require_payload_field(payload, "starting_equity_paise")
        params = _params_from_payload(payload.get("params"))
        return analyze_pnl_paise(
            pnl,
            starting,
            baseline_pnl_paise=payload.get("baseline_pnl_paise"),
            baseline_starting_equity_paise=payload.get(
                "baseline_starting_equity_paise"
            ),
            params=params,
        )
    raise ValidationError("INVALID_COMMAND", f"unknown command: {command!r}")


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="strategy_deterioration.py",
        description=(
            "QH-06B deterministic strategy deterioration detection and advisory "
            "SIMULATION_ONLY risk-throttle recommendation."
        ),
    )
    subparsers = parser.add_subparsers(dest="command", required=True)
    specifications = (
        ("returns", "Analyze per-period net return fractions."),
        ("equity", "Analyze integer-paise equity levels."),
        ("pnl", "Analyze integer-paise per-period PnL with starting equity."),
    )
    for name, help_text in specifications:
        sub = subparsers.add_parser(name, help=help_text)
        sub.add_argument(
            "--input",
            default="-",
            help="JSON input path, or '-' to read stdin (default: stdin).",
        )
        sub.add_argument(
            "--output",
            default="-",
            help="JSON output path, or '-' to write stdout (default: stdout).",
        )
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    """CLI entry point. Returns 0 on success, 2 on invalid input."""
    parser = _build_parser()
    args = parser.parse_args(argv)
    try:
        text = _read_text_source(args.input)
        payload = _loads_strict_json(text)
        report = _report_from_payload(args.command, payload)
        output_text = (
            json.dumps(report.to_dict(), sort_keys=True, indent=2, allow_nan=False)
            + "\n"
        )
        _emit_text(output_text, args.output)
    except DeteriorationError as exc:
        print(f"error: {exc.code}: {exc.message}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":  # pragma: no cover
    raise SystemExit(main())
