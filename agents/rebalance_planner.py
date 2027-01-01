"""Deterministic advisory drift-band rebalancing planner (SIMULATION_ONLY).

This module is a pure, offline, standard-library planner. It converts a
portfolio snapshot plus target weights into an *advisory* trade plan. It has no
order, OMS, broker, or risk authority: it never submits, mutates, or persists
anything except the explicit CLI ``--output`` destination. Every plan is
labelled ``mode="SIMULATION_ONLY"``, ``advisory_only=True`` and
``execution_authority="NONE"``. Repeated calls on the same input, including with
mappings whose keys were inserted in any order, produce byte-identical JSON.

INPUT DOCUMENT (schema ``rebalance-plan-input-v1``)
---------------------------------------------------
A JSON object (or an equivalent Python ``Mapping``) with these fields; unknown
fields at any level are rejected (``UNKNOWN_FIELD``) and missing required
fields are rejected (``MISSING_FIELD``)::

    schema_version           "rebalance-plan-input-v1" (required, exact)
    mode                     "SIMULATION_ONLY" (required, exact)
    holdings                 {symbol: int shares >= 0} (required; may be {})
    cash_paise               int >= 0 (required)
    prices_paise             {symbol: int paise >= 1} (optional; default {})
    target_weights           {symbol: weight >= 0} (required; may be {})
    cash_weight              weight >= 0 (optional; default 0)
    lot_sizes                {symbol: int >= 1} (required; keys == target_weights keys)
    drift_band               weight >= 0 (required)
    fee_schedule             {"fixed_paise": int >= 0, "bps": int in [0, 10000]} (required)
    max_order_shares         int >= 0 or null (optional; default null = unlimited)
    max_order_notional_paise int >= 0 or null (optional; default null = unlimited)

* Symbols are strings of 1-20 characters matching ``^[A-Z0-9][A-Z0-9._-]*$``.
  ``holdings`` and ``prices_paise`` keys must be a subset of ``target_weights``
  keys; ``lot_sizes`` keys must equal ``target_weights`` keys exactly.
  A held symbol (quantity > 0) must have a price (``MISSING_PRICE`` error),
  because portfolio equity needs an exact valuation. A zero-quantity symbol may
  omit its price only when no trade is required; if a trade would be needed the
  order is ``BLOCKED`` with reason ``MISSING_PRICE`` (never silently dropped).
* Weights (``target_weights`` values, ``cash_weight``, ``drift_band``) are exact
  non-negative rationals. Accepted Python values: ``int``, ``str`` matching
  ``^(0|[1-9][0-9]*)(\\.[0-9]+)?$`` or ``^(0|[1-9][0-9]*)/[1-9][0-9]*$``, or
  ``fractions.Fraction``. Binary ``float`` is rejected (``WEIGHT_TYPE``) to
  avoid drift. JSON numeric literals with a fraction/exponent are parsed with
  ``parse_float=Fraction`` so JSON ``0.1`` is exactly 1/10. Weight numerator and
  denominator must each be <= 10**18 (``WEIGHT_RANGE``).
* Weight semantics (fail closed, zero tolerance): ``cash_weight + sum(symbol
  weights) == 1`` exactly as rationals (``WEIGHTS_SUM`` otherwise). There is
  no implicit normalization or tolerance; use ``cash_weight`` (or explicit
  zero-weight symbols) to model cash. A symbol absent from ``target_weights`` is
  unknown (``UNKNOWN_SYMBOL`` in ``holdings``/``prices_paise``/``lot_sizes``).
* Integers: ``bool`` and ``float``/``Fraction`` are rejected where an ``int``
  is expected (``INVALID_TYPE``); values must lie in ``[0, 10**18]`` (lot size
  and price >= 1), otherwise ``OUT_OF_RANGE``. All arithmetic uses exact
  ``Fraction`` / Python ``int`` (arbitrary precision, no overflow); the input
  bound plus a JSON integer literal limit of 64 digits and a JSON exponent
  magnitude limit of 400 are the overflow guards.
* JSON parsing is strict: duplicate object keys at any depth raise
  ``DUPLICATE_KEY``; ``NaN``/``Infinity``/``-Infinity`` raise
  ``NON_FINITE_NUMBER``; the document is bounded to 1,048,576 UTF-8 bytes
  (``INPUT_TOO_LARGE``); the root must be a JSON object.

MATH SPECIFICATION (all money in integer paise, all quantities in whole shares)
------------------------------------------------------------------------------
Let ``s`` range over the sorted symbols of ``target_weights`` and let:
``q_s`` = starting shares, ``P_s`` = price (positive int paise when present),
``w_s`` = target weight (exact Fraction), ``lot_s`` = lot size,
``C`` = starting cash, ``band`` = drift band.

1. Starting valuation. ``V_s = q_s * P_s`` (0 when ``q_s == 0`` and price is
   absent). ``E = C + sum_s V_s`` (portfolio equity, pre-trade, constant for
   the whole pass). Drift does not use post-trade prices; there is no clock,
   randomness, or iterated recomputation.
2. Target value (floor toward zero): ``T_s = floor(w_s * E)`` computed exactly
   as ``(w_s.numerator * E) // w_s.denominator``. Example: ``w=1/3, E=1000``
   gives ``T=333``. ``w=1/2, E=1001`` gives ``T=500`` (floor, not half-up).
3. Current weight and drift: ``cw_s = V_s / E`` as an exact Fraction when
   ``E > 0``, else ``cw_s = 0``. ``drift_s = cw_s - w_s`` (positive = overweight
   -> sell side; negative = underweight -> buy side).
4. Drift band comparator (STRICT, EXCLUSIVE): a rebalance is considered only
   when ``|drift_s| > band``. Equality ``|drift_s| == band`` is inside the band
   and yields ``HOLD`` with reason ``DRIFT_WITHIN_BAND`` (this also covers
   ``drift_s == 0`` with ``band == 0``). ``band >= 1`` disables all trading.
5. Value gap and share gap: ``G_s = |T_s - V_s|``; if ``G_s == 0`` the order is
   ``SKIPPED`` (``ZERO_VALUE_GAP``). If a price is needed but absent, the order
   is ``BLOCKED`` (``MISSING_PRICE``). Otherwise the share gap floors toward
   zero: ``raw_s = G_s // P_s``. If ``raw_s == 0`` -> ``SKIPPED``
   (``VALUE_GAP_BELOW_ONE_SHARE``).
6. Lot rounding (toward zero, whole lots): ``lot_qty_s = (raw_s // lot_s) *
   lot_s``. If zero -> ``SKIPPED`` (``ROUNDED_TO_ZERO_LOTS``).
7. Order caps (global, applied after lot rounding, always re-floored to whole
   lots): if ``max_order_shares`` is set, ``cap1 = (max_order_shares // lot_s)
   * lot_s``; if ``lot_qty_s > cap1`` then ``q_s' = cap1`` and reason
   ``CAPPED_BY_MAX_ORDER_SHARES`` is recorded. If ``max_order_notional_paise``
   is set, ``cap2 = ((max_order_notional_paise // P_s) // lot_s) * lot_s``; if
   the running quantity exceeds ``cap2`` it is reduced to ``cap2`` with reason
   ``CAPPED_BY_MAX_ORDER_NOTIONAL``. Caps are inclusive: a quantity equal to
   the cap is not capped. A cap that reduces the order to zero yields
   ``SKIPPED`` with reasons ``["CAPPED_TO_ZERO", <cap reasons...>]``.
8. Order notional and fee schedule (symmetric for buys and sells):
   ``notional = qty * P_s`` (integer paise, ``qty > 0``).
   ``fee(notional) = fixed_paise + ceil(notional * bps / 10000)`` where ceil of
   non-negative integers is ``(notional * bps + 9999) // 10000``. Example:
   ``fixed=100, bps=25, notional=5000`` -> ``100 + ceil(12.5) = 113``.
9. One-pass execution order: all candidate SELL orders are processed first in
   ascending symbol order, then all candidate BUY orders in ascending symbol
   order. ``cash`` starts at ``C`` and is updated after each admitted order.
   * SELL admitted iff ``cash + notional - fee >= 0``; otherwise ``BLOCKED``
     with reason ``INSUFFICIENT_CASH_TO_PAY_FEE``. A sell whose fee exceeds its
     proceeds is therefore allowed when existing cash covers the shortfall, and
     blocked otherwise. ``cash += notional - fee``. Sells never exceed the
     starting quantity (since ``T_s >= 0`` implies ``raw_s <= q_s``).
   * BUY admitted iff ``cash - notional - fee >= 0``; otherwise ``BLOCKED``
     with ``INSUFFICIENT_CASH`` when ``cash < notional`` or
     ``INSUFFICIENT_CASH_FOR_FEE`` when ``notional <= cash < notional + fee``.
     Partial downsizing to fit cash is NOT performed. ``cash -= notional + fee``.
10. Ending state: ``ending_cash = C + sum(sell notionals) - sum(buy notionals)
    - sum(all admitted fees)``; per symbol ``ending_qty_s = q_s + signed_qty_s``
    with ``signed_qty = +qty`` (BUY), ``-qty`` (SELL), 0 otherwise. Because
    selling is strictly before buying and every admission keeps ``cash >= 0``,
    ``ending_cash >= 0`` always holds.
11. One-pass residual drift: after lot rounding, caps, and cash-blocked orders
    the plan is NOT re-solved. Any residual drift persists and is reported
    through the per-order ``target_value_paise``, ``drift`` and ``ending_qty``
    fields. No iterative rebalancing loop exists.

OUTPUT DOCUMENT (schema ``rebalance-plan-v1``)
----------------------------------------------
Rendered with ``sort_keys=True``, compact separators, ASCII escaping, and
``allow_nan=False``. Top-level keys: ``schema_version``, ``mode``,
``advisory_only`` (``True``), ``execution_authority`` (``"NONE"``),
``input_schema_version``, ``drift_band``, ``cash_weight``, ``fee_schedule``
(``{"fixed_paise", "bps", "rounding": "CEIL_TO_PAISE"}``), ``max_order_shares``,
``max_order_notional_paise``, ``portfolio_equity_paise``,
``starting_cash_paise``, ``ending_cash_paise``, ``total_fees_paise``,
``orders`` (sorted by symbol, one entry per target symbol), ``blocked_orders``
(sorted ``[{"symbol", "reasons"}]`` for every ``BLOCKED`` order), and
``summary`` (counts per action). Rational values are rendered as reduced exact
strings via ``str(Fraction)`` (e.g. ``"1/3"``, ``"-1/3000"``, ``"0"``).

Each ``orders`` entry contains: ``symbol``, ``action`` (one of ``BUY``,
``SELL``, ``HOLD``, ``SKIPPED``, ``BLOCKED``), ``reasons`` (list of reason
codes; empty only for uncapped admitted BUY/SELL), ``starting_qty``,
``ending_qty``, ``signed_qty``, ``price_paise`` (int or null), ``lot_size``,
``starting_value_paise``, ``target_weight``, ``target_value_paise``,
``current_weight``, ``drift``, ``candidate_qty``/``candidate_notional_paise``/
``candidate_fee_paise`` (the intended order after lot rounding and caps but
before cash admission; 0 when there is no candidate), and the EXECUTED values
``notional_paise``, ``fee_paise``, ``cash_impact_paise`` (all 0 unless the
order was admitted).

Reason codes: ``DRIFT_WITHIN_BAND``, ``ZERO_VALUE_GAP``, ``MISSING_PRICE``,
``VALUE_GAP_BELOW_ONE_SHARE``, ``ROUNDED_TO_ZERO_LOTS``, ``CAPPED_TO_ZERO``,
``CAPPED_BY_MAX_ORDER_SHARES``, ``CAPPED_BY_MAX_ORDER_NOTIONAL``,
``INSUFFICIENT_CASH``, ``INSUFFICIENT_CASH_FOR_FEE``,
``INSUFFICIENT_CASH_TO_PAY_FEE``.

INVARIANTS
----------
* Conservation: ``starting_cash + sum(cash_impact) == ending_cash`` and
  ``total_fees == sum(fee_paise)`` and for every symbol
  ``starting_qty + signed_qty == ending_qty >= 0``; ``ending_cash >= 0``.
* Every symbol in ``target_weights`` appears exactly once in ``orders``, in
  ascending order; every ``BLOCKED`` order appears in ``blocked_orders`` with
  the same reasons; no candidate is silently dropped.
* Determinism: output depends only on the input values (not mapping insertion
  order, locale, clock, randomness, or environment).
* Advisory only: no network, no filesystem access except CLI input/output, no
  order submission, no OMS/risk/ledger mutation.

FAILURE MODES AND ERROR CODES
-----------------------------
Invalid input raises ``RebalanceError`` (a ``ValueError`` subclass) carrying
``.code`` and ``.message``; ``RebalanceInputError`` marks malformed documents
and ``RebalanceParameterError`` marks policy/bound violations. Codes:
``JSON_INVALID``, ``DUPLICATE_KEY``, ``NON_FINITE_NUMBER``, ``INPUT_TOO_LARGE``,
``INVALID_TYPE``, ``MISSING_FIELD``, ``UNKNOWN_FIELD``, ``SCHEMA_VERSION``,
``MODE``, ``INVALID_SYMBOL``, ``UNKNOWN_SYMBOL``, ``MISSING_LOT_SIZE``,
``OUT_OF_RANGE``, ``TOO_MANY_SYMBOLS``, ``WEIGHT_TYPE``, ``WEIGHT_RANGE``,
``WEIGHTS_SUM``, ``MISSING_PRICE``; the CLI additionally reports ``IO_ERROR``.
The CLI exits 0 on success, 2 on invalid input (stderr carries a single JSON
line ``{"error":{"code":...,"message":...}}``), and 1 on I/O failure. Malformed
CLI arguments use argparse's exit code 2.

ALTERNATIVES CONSIDERED
-----------------------
1. Exact rational weights vs binary floats. Chosen: exact ``Fraction`` (string/
   int/Fraction API values; JSON numbers parsed exactly). Tradeoff: Python API
   callers must not pass ``float``; in exchange weight sums and drift-band
   boundaries are exact and replayable, eliminating epsilon tolerances.
2. One-pass planner vs iterative re-solver minimizing residual drift. Chosen:
   one-pass with explicit residual reporting. Tradeoff: residual drift remains
   after lots/caps/cash blocks; in exchange the plan is hand-verifiable, O(n log n),
   terminates unconditionally, and has no fee-cycle feedback loops.
3. Exclusive drift band (``|drift| > band``) vs inclusive (``>=``). Chosen:
   exclusive, so the band is a strict tolerance: sitting exactly on the edge is
   a ``HOLD``. Tradeoff: a portfolio exactly at the band does not trade; the
   comparator is pinned by boundary tests.
4. All-or-nothing buy admission vs partial downsizing to fit available cash.
   Chosen: all-or-nothing ``BLOCKED`` with a reason. Tradeoff: a buy that misses
   cash by one paise is dropped rather than resized; in exchange order size
   never depends on a fee-fixpoint search and blocked intent is transparent.
5. Target value floor vs round-half-up. Chosen: floor toward zero. Tradeoff:
   target values allocate slightly less than the exact weight (by < 1 paise);
   in exchange totals never exceed equity and behavior is hand-computable.

REMAINING LIMITATIONS
---------------------
* One symmetric fee schedule; no separate buy/sell rates, taxes, stamp duty,
  exchange charges, or per-symbol overrides.
* Caps are global, not per symbol; no participation, ADV, or liquidity limits.
* Prices are assumed executable; no spread, slippage, market impact, or partial
  fills; no intraday or quote-staleness model.
* Long-only cash equities: no shorting, no margin, no derivatives, no corporate
  actions or lot-size changes between snapshot and execution.
* Single portfolio and single currency; no tax lots, cost basis, or wash-sale
  tracking; no multi-account aggregation.
* The advisory plan carries no cryptographic digest/signature; replay equality
  is verified by deterministic rendering rather than a signed artifact.
* Residual drift after one pass is expected and is not optimized.

USAGE
-----
Python::

    import rebalance_planner as rp
    plan = rp.plan_rebalance(payload)              # payload: Mapping
    plan = rp.plan_from_json(text)                 # strict JSON text
    text = rp.render_plan_json(plan)               # canonical deterministic JSON

CLI::

    python -B agents/rebalance_planner.py plan --input snapshot.json --output plan.json
    python -B agents/rebalance_planner.py plan --input - --output -   # defaults: stdin -> stdout
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from collections.abc import Mapping, Sequence
from fractions import Fraction
from pathlib import Path
from typing import Any

__all__ = [
    "BPS_ROUNDING",
    "EXECUTION_AUTHORITY",
    "FEE_BPS_DENOMINATOR",
    "INPUT_SCHEMA_VERSION",
    "MAX_FEE_BPS",
    "MAX_INPUT_BYTES",
    "MAX_INPUT_INTEGER",
    "MAX_SYMBOLS",
    "MODE",
    "OUTPUT_SCHEMA_VERSION",
    "RebalanceError",
    "RebalanceInputError",
    "RebalanceParameterError",
    "main",
    "parse_input_bytes",
    "parse_input_json",
    "plan_from_json",
    "plan_rebalance",
    "render_plan_json",
]

INPUT_SCHEMA_VERSION = "rebalance-plan-input-v1"
OUTPUT_SCHEMA_VERSION = "rebalance-plan-v1"
MODE = "SIMULATION_ONLY"
EXECUTION_AUTHORITY = "NONE"
BPS_ROUNDING = "CEIL_TO_PAISE"

MAX_INPUT_BYTES = 1024 * 1024
MAX_SYMBOLS = 1024
MAX_INPUT_INTEGER = 10**18
MAX_FEE_BPS = 10_000
MAX_WEIGHT_STRING_LENGTH = 64
MAX_WEIGHT_COMPONENT = 10**18
MAX_JSON_INTEGER_DIGITS = 64
MAX_JSON_NUMBER_LENGTH = 128
MAX_JSON_EXPONENT_MAGNITUDE = 400
FEE_BPS_DENOMINATOR = 10_000

ZERO = Fraction(0)
ONE = Fraction(1)

REQUIRED_FIELDS = (
    "schema_version",
    "mode",
    "holdings",
    "cash_paise",
    "target_weights",
    "lot_sizes",
    "drift_band",
    "fee_schedule",
)
OPTIONAL_FIELDS = (
    "cash_weight",
    "prices_paise",
    "max_order_shares",
    "max_order_notional_paise",
)
FEE_SCHEDULE_FIELDS = ("fixed_paise", "bps")

_SYMBOL_RE = re.compile(r"^[A-Z0-9][A-Z0-9._-]{0,19}$")
_DECIMAL_WEIGHT_RE = re.compile(r"^(?:0|[1-9][0-9]*)(?:\.[0-9]+)?$")
_RATIONAL_WEIGHT_RE = re.compile(r"^(?:0|[1-9][0-9]*)/[1-9][0-9]*$")
_JSON_NUMBER_RE = re.compile(
    r"^(?P<mantissa>-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?)(?:[eE](?P<exponent>[+-]?[0-9]+))?$"
)

ACTION_BUY = "BUY"
ACTION_SELL = "SELL"
ACTION_HOLD = "HOLD"
ACTION_SKIPPED = "SKIPPED"
ACTION_BLOCKED = "BLOCKED"


class RebalanceError(ValueError):
    """Base typed error carrying a stable machine-readable ``code``."""

    def __init__(self, code: str, message: str) -> None:
        super().__init__(f"{code}: {message}")
        self.code = code
        self.message = message


class RebalanceInputError(RebalanceError):
    """Malformed input document: schema, JSON syntax, types, duplicate keys."""


class RebalanceParameterError(RebalanceError):
    """Well-formed input that violates a policy, range, or consistency bound."""


def _short(value: Any, limit: int = 40) -> str:
    text = repr(value)
    return text if len(text) <= limit else text[: limit - 3] + "..."


def _reject_json_constant(token: str) -> Any:
    raise RebalanceInputError(
        "NON_FINITE_NUMBER", f"non-finite JSON constant not allowed: {_short(token)}"
    )


def _parse_json_integer(token: str) -> int:
    if len(token) > MAX_JSON_INTEGER_DIGITS:
        raise RebalanceParameterError(
            "OUT_OF_RANGE",
            f"JSON integer literal exceeds {MAX_JSON_INTEGER_DIGITS} digits",
        )
    return int(token)


def _parse_json_number(token: str) -> Fraction:
    if len(token) > MAX_JSON_NUMBER_LENGTH:
        raise RebalanceParameterError(
            "OUT_OF_RANGE", f"JSON number literal exceeds {MAX_JSON_NUMBER_LENGTH} characters"
        )
    match = _JSON_NUMBER_RE.match(token)
    if match is None:
        raise RebalanceInputError("JSON_INVALID", f"invalid JSON number literal: {_short(token)}")
    exponent = match.group("exponent")
    if exponent is not None and abs(int(exponent)) > MAX_JSON_EXPONENT_MAGNITUDE:
        raise RebalanceParameterError(
            "OUT_OF_RANGE",
            f"JSON number exponent exceeds {MAX_JSON_EXPONENT_MAGNITUDE}",
        )
    try:
        return Fraction(token)
    except (ValueError, ZeroDivisionError) as error:
        raise RebalanceInputError(
            "JSON_INVALID", f"invalid JSON number literal: {_short(token)}"
        ) from error


def _strict_object_pairs(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise RebalanceInputError("DUPLICATE_KEY", f"duplicate JSON object key: {key!r}")
        result[key] = value
    return result


def parse_input_json(text: str) -> dict[str, Any]:
    """Parse strict JSON input text into a mapping (no NaN, no duplicate keys)."""
    if not isinstance(text, str):
        raise RebalanceInputError("INVALID_TYPE", "input text must be a str")
    try:
        encoded = text.encode("utf-8")
    except UnicodeEncodeError as error:
        raise RebalanceInputError(
            "JSON_INVALID", f"input is not valid UTF-8 text: {error}"
        ) from error
    if len(encoded) > MAX_INPUT_BYTES:
        raise RebalanceParameterError(
            "INPUT_TOO_LARGE", f"input exceeds {MAX_INPUT_BYTES} bytes"
        )
    try:
        value = json.loads(
            text,
            parse_float=_parse_json_number,
            parse_int=_parse_json_integer,
            parse_constant=_reject_json_constant,
            object_pairs_hook=_strict_object_pairs,
        )
    except RebalanceError:
        raise
    except RecursionError as error:
        raise RebalanceInputError("JSON_INVALID", "input JSON nesting is too deep") from error
    except (json.JSONDecodeError, ValueError) as error:
        raise RebalanceInputError("JSON_INVALID", f"malformed JSON input: {error}") from error
    if not isinstance(value, dict):
        raise RebalanceInputError("JSON_INVALID", "input JSON root must be an object")
    return value


def parse_input_bytes(data: bytes) -> dict[str, Any]:
    """Parse strict UTF-8 JSON bytes into a mapping with the byte bound enforced."""
    if not isinstance(data, (bytes, bytearray)):
        raise RebalanceInputError("INVALID_TYPE", "input data must be bytes")
    if len(data) > MAX_INPUT_BYTES:
        raise RebalanceParameterError(
            "INPUT_TOO_LARGE", f"input exceeds {MAX_INPUT_BYTES} bytes"
        )
    try:
        text = bytes(data).decode("utf-8")
    except UnicodeDecodeError as error:
        raise RebalanceInputError("JSON_INVALID", f"input is not valid UTF-8: {error}") from error
    return parse_input_json(text)


def _require_mapping(value: Any, field: str) -> Mapping[str, Any]:
    if not isinstance(value, Mapping):
        raise RebalanceInputError(
            "INVALID_TYPE", f"{field} must be a JSON object/mapping, got {type(value).__name__}"
        )
    return value


def _require_int(value: Any, field: str, minimum: int, maximum: int = MAX_INPUT_INTEGER) -> int:
    if isinstance(value, bool) or not isinstance(value, int):
        raise RebalanceInputError(
            "INVALID_TYPE", f"{field} must be an integer, got {type(value).__name__}"
        )
    if value < minimum or value > maximum:
        raise RebalanceParameterError(
            "OUT_OF_RANGE", f"{field} must be in [{minimum}, {maximum}], got {value}"
        )
    return value


def _optional_int(payload: Mapping[str, Any], field: str, minimum: int) -> int | None:
    if field not in payload or payload[field] is None:
        return None
    return _require_int(payload[field], field, minimum)


def _parse_weight(value: Any, field: str) -> Fraction:
    if isinstance(value, bool):
        raise RebalanceInputError("WEIGHT_TYPE", f"{field} must be a rational weight, got bool")
    if isinstance(value, Fraction):
        weight = value
    elif isinstance(value, int):
        weight = Fraction(value, 1)
    elif isinstance(value, str):
        if len(value) > MAX_WEIGHT_STRING_LENGTH:
            raise RebalanceInputError(
                "WEIGHT_TYPE",
                f"{field} weight string exceeds {MAX_WEIGHT_STRING_LENGTH} characters",
            )
        if not (_DECIMAL_WEIGHT_RE.match(value) or _RATIONAL_WEIGHT_RE.match(value)):
            raise RebalanceInputError(
                "WEIGHT_TYPE",
                f"{field} must be an exact non-negative decimal or 'a/b' rational string,"
                f" got {_short(value)}",
            )
        weight = Fraction(value)
    else:
        raise RebalanceInputError(
            "WEIGHT_TYPE",
            f"{field} must be an int, Fraction, or exact decimal/rational string"
            f" (binary floats are rejected), got {type(value).__name__}",
        )
    if weight < ZERO:
        raise RebalanceParameterError(
            "WEIGHT_RANGE", f"{field} must be non-negative, got {weight}"
        )
    if weight.numerator > MAX_WEIGHT_COMPONENT or weight.denominator > MAX_WEIGHT_COMPONENT:
        raise RebalanceParameterError(
            "WEIGHT_RANGE",
            f"{field} rational numerator/denominator exceeds {MAX_WEIGHT_COMPONENT}",
        )
    return weight


def _validate_symbol(value: Any, field: str) -> str:
    if not isinstance(value, str) or not _SYMBOL_RE.match(value):
        raise RebalanceInputError(
            "INVALID_SYMBOL",
            f"{field} contains invalid symbol {_short(value)}; expected 1-20 chars matching"
            " ^[A-Z0-9][A-Z0-9._-]*$",
        )
    return value


def _validated_symbols(raw: Mapping[str, Any], field: str) -> list[str]:
    symbols = [_validate_symbol(key, field) for key in raw]
    symbols.sort()
    return symbols


def _require_exact_keys(raw: Mapping[str, Any], required: tuple[str, ...], field: str) -> None:
    expected = set(required)
    for key in sorted(raw, key=_short):
        if not isinstance(key, str) or key not in expected:
            raise RebalanceInputError(
                "UNKNOWN_FIELD", f"{field} has unexpected field {_short(key)}"
            )
    for key in required:
        if key not in raw:
            raise RebalanceInputError(
                "MISSING_FIELD", f"{field} is missing required field {key!r}"
            )


def _require_top_level_fields(payload: Mapping[str, Any]) -> None:
    allowed = set(REQUIRED_FIELDS) | set(OPTIONAL_FIELDS)
    for key in sorted(payload, key=_short):
        if not isinstance(key, str) or key not in allowed:
            raise RebalanceInputError(
                "UNKNOWN_FIELD", f"input has unexpected field {_short(key)}"
            )
    for key in REQUIRED_FIELDS:
        if key not in payload:
            raise RebalanceInputError(
                "MISSING_FIELD", f"input is missing required field {key!r}"
            )


def _order_fee(notional_paise: int, fixed_paise: int, bps: int) -> int:
    variable = (notional_paise * bps + FEE_BPS_DENOMINATOR - 1) // FEE_BPS_DENOMINATOR
    return fixed_paise + variable


def plan_rebalance(payload: Mapping[str, Any]) -> dict[str, Any]:
    """Validate ``payload`` and return the deterministic advisory plan mapping.

    Raises ``RebalanceError`` subclasses on invalid input. Never performs I/O
    and never mutates ``payload``.
    """
    if not isinstance(payload, Mapping):
        raise RebalanceInputError("INVALID_TYPE", "input payload must be a mapping")
    _require_top_level_fields(payload)
    if payload["schema_version"] != INPUT_SCHEMA_VERSION:
        raise RebalanceInputError(
            "SCHEMA_VERSION", f"schema_version must be {INPUT_SCHEMA_VERSION!r}"
        )
    if payload["mode"] != MODE:
        raise RebalanceInputError("MODE", f"mode must be {MODE!r}")

    target_raw = _require_mapping(payload["target_weights"], "target_weights")
    symbols = _validated_symbols(target_raw, "target_weights")
    if len(symbols) > MAX_SYMBOLS:
        raise RebalanceParameterError(
            "TOO_MANY_SYMBOLS",
            f"target_weights has {len(symbols)} symbols, maximum is {MAX_SYMBOLS}",
        )
    weights = {
        symbol: _parse_weight(target_raw[symbol], f"target_weights[{symbol}]")
        for symbol in symbols
    }

    cash_weight = ZERO
    if "cash_weight" in payload:
        cash_weight = _parse_weight(payload["cash_weight"], "cash_weight")
    weight_sum = cash_weight + sum(weights.values(), ZERO)
    if weight_sum != ONE:
        raise RebalanceParameterError(
            "WEIGHTS_SUM",
            f"target weights plus cash_weight must sum to exactly 1, got {weight_sum}",
        )

    drift_band = _parse_weight(payload["drift_band"], "drift_band")
    cash_paise = _require_int(payload["cash_paise"], "cash_paise", 0)

    fee_schedule = _require_mapping(payload["fee_schedule"], "fee_schedule")
    _require_exact_keys(fee_schedule, FEE_SCHEDULE_FIELDS, "fee_schedule")
    fee_fixed = _require_int(fee_schedule["fixed_paise"], "fee_schedule.fixed_paise", 0)
    fee_bps = _require_int(fee_schedule["bps"], "fee_schedule.bps", 0, MAX_FEE_BPS)

    max_order_shares = _optional_int(payload, "max_order_shares", 0)
    max_order_notional = _optional_int(payload, "max_order_notional_paise", 0)

    symbol_set = set(symbols)
    holdings_raw = _require_mapping(payload["holdings"], "holdings")
    holdings: dict[str, int] = {}
    for symbol in _validated_symbols(holdings_raw, "holdings"):
        if symbol not in symbol_set:
            raise RebalanceInputError(
                "UNKNOWN_SYMBOL", f"holdings contains unknown symbol {symbol!r}"
            )
        holdings[symbol] = _require_int(holdings_raw[symbol], f"holdings[{symbol}]", 0)

    prices_raw = _require_mapping(payload.get("prices_paise", {}), "prices_paise")
    prices: dict[str, int] = {}
    for symbol in _validated_symbols(prices_raw, "prices_paise"):
        if symbol not in symbol_set:
            raise RebalanceInputError(
                "UNKNOWN_SYMBOL", f"prices_paise contains unknown symbol {symbol!r}"
            )
        prices[symbol] = _require_int(prices_raw[symbol], f"prices_paise[{symbol}]", 1)

    lots_raw = _require_mapping(payload["lot_sizes"], "lot_sizes")
    for symbol in _validated_symbols(lots_raw, "lot_sizes"):
        if symbol not in symbol_set:
            raise RebalanceInputError(
                "UNKNOWN_SYMBOL", f"lot_sizes contains unknown symbol {symbol!r}"
            )
    for symbol in symbols:
        if symbol not in lots_raw:
            raise RebalanceParameterError(
                "MISSING_LOT_SIZE", f"lot_sizes is missing symbol {symbol!r}"
            )
    lots: dict[str, int] = {}
    for symbol in symbols:
        lots[symbol] = _require_int(lots_raw[symbol], f"lot_sizes[{symbol}]", 1)

    for symbol in symbols:
        if holdings.get(symbol, 0) > 0 and symbol not in prices:
            raise RebalanceParameterError(
                "MISSING_PRICE", f"prices_paise is missing held symbol {symbol!r}"
            )

    starting_values: dict[str, int] = {}
    for symbol in symbols:
        qty = holdings.get(symbol, 0)
        price = prices.get(symbol)
        starting_values[symbol] = qty * price if price is not None else 0
    equity = cash_paise + sum(starting_values.values())

    records: list[dict[str, Any]] = []
    candidates: list[tuple[dict[str, Any], str]] = []
    for symbol in symbols:
        qty = holdings.get(symbol, 0)
        price = prices.get(symbol)
        weight = weights[symbol]
        lot = lots[symbol]
        current_value = starting_values[symbol]
        target_value = (weight.numerator * equity) // weight.denominator
        current_weight = Fraction(current_value, equity) if equity > 0 else ZERO
        drift = current_weight - weight
        record: dict[str, Any] = {
            "symbol": symbol,
            "action": ACTION_HOLD,
            "reasons": [],
            "starting_qty": qty,
            "ending_qty": qty,
            "signed_qty": 0,
            "price_paise": price,
            "lot_size": lot,
            "starting_value_paise": current_value,
            "target_weight": str(weight),
            "target_value_paise": target_value,
            "current_weight": str(current_weight),
            "drift": str(drift),
            "candidate_qty": 0,
            "candidate_notional_paise": 0,
            "candidate_fee_paise": 0,
            "notional_paise": 0,
            "fee_paise": 0,
            "cash_impact_paise": 0,
        }
        records.append(record)
        if abs(drift) <= drift_band:
            record["action"] = ACTION_HOLD
            record["reasons"] = ["DRIFT_WITHIN_BAND"]
            continue
        direction = ACTION_SELL if drift > 0 else ACTION_BUY
        value_gap = abs(target_value - current_value)
        if value_gap == 0:
            record["action"] = ACTION_SKIPPED
            record["reasons"] = ["ZERO_VALUE_GAP"]
            continue
        if price is None:
            record["action"] = ACTION_BLOCKED
            record["reasons"] = ["MISSING_PRICE"]
            continue
        raw_shares = value_gap // price
        if raw_shares == 0:
            record["action"] = ACTION_SKIPPED
            record["reasons"] = ["VALUE_GAP_BELOW_ONE_SHARE"]
            continue
        lot_qty = (raw_shares // lot) * lot
        if lot_qty == 0:
            record["action"] = ACTION_SKIPPED
            record["reasons"] = ["ROUNDED_TO_ZERO_LOTS"]
            continue
        capped = lot_qty
        cap_reasons: list[str] = []
        if max_order_shares is not None:
            allowed = (max_order_shares // lot) * lot
            if capped > allowed:
                capped = allowed
                cap_reasons.append("CAPPED_BY_MAX_ORDER_SHARES")
        if max_order_notional is not None:
            allowed = ((max_order_notional // price) // lot) * lot
            if capped > allowed:
                capped = allowed
                cap_reasons.append("CAPPED_BY_MAX_ORDER_NOTIONAL")
        if capped <= 0:
            record["action"] = ACTION_SKIPPED
            record["reasons"] = ["CAPPED_TO_ZERO", *cap_reasons]
            continue
        candidate_notional = capped * price
        record["candidate_qty"] = capped
        record["candidate_notional_paise"] = candidate_notional
        record["candidate_fee_paise"] = _order_fee(candidate_notional, fee_fixed, fee_bps)
        record["reasons"] = list(cap_reasons)
        candidates.append((record, direction))

    cash_running = cash_paise
    total_fees = 0
    for phase in (ACTION_SELL, ACTION_BUY):
        for record, direction in candidates:
            if direction != phase:
                continue
            qty = record["candidate_qty"]
            price = record["price_paise"]
            notional = qty * price
            fee = _order_fee(notional, fee_fixed, fee_bps)
            cap_reasons = record["reasons"]
            if phase == ACTION_SELL:
                if cash_running + notional - fee < 0:
                    record["action"] = ACTION_BLOCKED
                    record["reasons"] = [*cap_reasons, "INSUFFICIENT_CASH_TO_PAY_FEE"]
                    continue
                cash_running += notional - fee
                record["action"] = ACTION_SELL
                record["reasons"] = list(cap_reasons)
                record["signed_qty"] = -qty
                record["ending_qty"] = record["starting_qty"] - qty
                record["notional_paise"] = notional
                record["fee_paise"] = fee
                record["cash_impact_paise"] = notional - fee
                total_fees += fee
            else:
                if cash_running < notional:
                    record["action"] = ACTION_BLOCKED
                    record["reasons"] = [*cap_reasons, "INSUFFICIENT_CASH"]
                    continue
                if cash_running < notional + fee:
                    record["action"] = ACTION_BLOCKED
                    record["reasons"] = [*cap_reasons, "INSUFFICIENT_CASH_FOR_FEE"]
                    continue
                cash_running -= notional + fee
                record["action"] = ACTION_BUY
                record["reasons"] = list(cap_reasons)
                record["signed_qty"] = qty
                record["ending_qty"] = record["starting_qty"] + qty
                record["notional_paise"] = notional
                record["fee_paise"] = fee
                record["cash_impact_paise"] = -(notional + fee)
                total_fees += fee

    counts = {
        ACTION_BUY: 0,
        ACTION_SELL: 0,
        ACTION_HOLD: 0,
        ACTION_SKIPPED: 0,
        ACTION_BLOCKED: 0,
    }
    blocked_orders: list[dict[str, Any]] = []
    for record in records:
        counts[record["action"]] += 1
        if record["action"] == ACTION_BLOCKED:
            blocked_orders.append(
                {"symbol": record["symbol"], "reasons": list(record["reasons"])}
            )
    summary = {
        "symbols": len(symbols),
        "buy": counts[ACTION_BUY],
        "sell": counts[ACTION_SELL],
        "hold": counts[ACTION_HOLD],
        "skipped": counts[ACTION_SKIPPED],
        "blocked": counts[ACTION_BLOCKED],
    }
    return {
        "schema_version": OUTPUT_SCHEMA_VERSION,
        "mode": MODE,
        "advisory_only": True,
        "execution_authority": EXECUTION_AUTHORITY,
        "input_schema_version": INPUT_SCHEMA_VERSION,
        "drift_band": str(drift_band),
        "cash_weight": str(cash_weight),
        "fee_schedule": {
            "fixed_paise": fee_fixed,
            "bps": fee_bps,
            "rounding": BPS_ROUNDING,
        },
        "max_order_shares": max_order_shares,
        "max_order_notional_paise": max_order_notional,
        "portfolio_equity_paise": equity,
        "starting_cash_paise": cash_paise,
        "ending_cash_paise": cash_running,
        "total_fees_paise": total_fees,
        "orders": records,
        "blocked_orders": blocked_orders,
        "summary": summary,
    }


def plan_from_json(text: str) -> dict[str, Any]:
    """Strictly parse JSON input text and return the advisory plan."""
    return plan_rebalance(parse_input_json(text))


def render_plan_json(plan: Mapping[str, Any]) -> str:
    """Render a plan as canonical deterministic JSON (sorted keys, newline)."""
    if not isinstance(plan, Mapping):
        raise RebalanceInputError("INVALID_TYPE", "plan must be a mapping")
    try:
        body = json.dumps(
            plan,
            sort_keys=True,
            separators=(",", ":"),
            ensure_ascii=True,
            allow_nan=False,
        )
    except (TypeError, ValueError) as error:
        raise RebalanceInputError(
            "INVALID_TYPE", f"plan is not JSON serializable: {error}"
        ) from error
    return body + "\n"


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="rebalance_planner.py",
        description="Advisory drift-band rebalancing planner (SIMULATION_ONLY, no order authority).",
    )
    subparsers = parser.add_subparsers(dest="command", required=True)
    plan_parser = subparsers.add_parser(
        "plan", help="Build an advisory rebalancing plan from a strict JSON input document."
    )
    plan_parser.add_argument(
        "--input",
        default="-",
        help="Input JSON path, or '-' for stdin (default: '-').",
    )
    plan_parser.add_argument(
        "--output",
        default="-",
        help="Output JSON path, or '-' for stdout (default: '-').",
    )
    return parser


def _read_input_bytes(source: str) -> bytes:
    if source == "-":
        binary = getattr(sys.stdin, "buffer", None)
        if binary is not None:
            return bytes(binary.read(MAX_INPUT_BYTES + 1))
        text = sys.stdin.read(MAX_INPUT_BYTES + 1)
        try:
            return text.encode("utf-8")
        except UnicodeEncodeError as error:
            raise RebalanceInputError(
                "JSON_INVALID", f"stdin is not valid UTF-8 text: {error}"
            ) from error
    with Path(source).open("rb") as stream:
        return stream.read(MAX_INPUT_BYTES + 1)


def _write_output_text(destination: str, text: str) -> None:
    if destination == "-":
        sys.stdout.write(text)
        sys.stdout.flush()
        return
    with Path(destination).open("w", encoding="utf-8", newline="\n") as stream:
        stream.write(text)


def _emit_error(code: str, message: str) -> None:
    payload = {"error": {"code": code, "message": message}}
    sys.stderr.write(
        json.dumps(payload, sort_keys=True, separators=(",", ":"), ensure_ascii=True) + "\n"
    )
    sys.stderr.flush()


def main(argv: Sequence[str] | None = None) -> int:
    """CLI entry point: ``plan --input - --output -``. Returns process exit code."""
    parser = _build_parser()
    args = parser.parse_args(argv)
    if args.command != "plan":  # pragma: no cover - argparse enforces known subcommands
        parser.error(f"unknown command: {args.command}")
    try:
        data = _read_input_bytes(args.input)
        plan = plan_rebalance(parse_input_bytes(data))
        text = render_plan_json(plan)
        _write_output_text(args.output, text)
    except RebalanceError as error:
        _emit_error(error.code, error.message)
        return 2
    except OSError as error:
        _emit_error("IO_ERROR", str(error))
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
