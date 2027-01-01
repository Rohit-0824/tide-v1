"""Independent-oracle tests for the QH-06C advisory rebalancing planner.

Every expected number in these tests is computed by hand or with exact
``fractions.Fraction`` arithmetic written inside the test file; no expectation
is derived by calling planner functions. ``assert_conservation`` independently
replays cash/shares/fees from the input document and the emitted plan.

Tests are pure standard library, offline, and use temporary directories outside
the repository via ``tempfile``.
"""

from __future__ import annotations

import copy
import io
import json
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from fractions import Fraction
from pathlib import Path
from unittest import mock

import rebalance_planner as rp

ZERO_FEE = {"fixed_paise": 0, "bps": 0}


def make_input(**overrides):
    """Build a minimal valid input document; override fields per test."""
    payload = {
        "schema_version": "rebalance-plan-input-v1",
        "mode": "SIMULATION_ONLY",
        "holdings": {},
        "cash_paise": 0,
        "prices_paise": {},
        "target_weights": {},
        "cash_weight": "1",
        "lot_sizes": {},
        "drift_band": "0",
        "fee_schedule": dict(ZERO_FEE),
    }
    payload.update(overrides)
    return payload


def assert_conservation(test, payload, plan):
    """Independently recompute all identities and structural invariants."""
    test.assertEqual(plan["schema_version"], "rebalance-plan-v1")
    test.assertEqual(plan["mode"], "SIMULATION_ONLY")
    test.assertIs(plan["advisory_only"], True)
    test.assertEqual(plan["execution_authority"], "NONE")
    test.assertEqual(plan["input_schema_version"], "rebalance-plan-input-v1")

    symbols = sorted(payload["target_weights"])
    orders = plan["orders"]
    test.assertEqual([order["symbol"] for order in orders], symbols)
    test.assertEqual(plan["starting_cash_paise"], payload["cash_paise"])

    holdings = payload["holdings"]
    prices = payload.get("prices_paise", {})
    fee_fixed = payload["fee_schedule"]["fixed_paise"]
    fee_bps = payload["fee_schedule"]["bps"]
    equity = plan["portfolio_equity_paise"]
    expected_equity = payload["cash_paise"]
    for symbol in symbols:
        qty = holdings.get(symbol, 0)
        price = prices.get(symbol)
        expected_equity += qty * price if price is not None else 0
    test.assertEqual(equity, expected_equity)

    counts = {"BUY": 0, "SELL": 0, "HOLD": 0, "SKIPPED": 0, "BLOCKED": 0}
    blocked = []
    cash_flow = 0
    fees_total = 0
    for order in orders:
        symbol = order["symbol"]
        action = order["action"]
        test.assertIn(action, counts)
        counts[action] += 1
        reasons = order["reasons"]
        test.assertIsInstance(reasons, list)
        test.assertTrue(all(isinstance(reason, str) for reason in reasons))
        if action in ("BUY", "SELL"):
            test.assertTrue(
                set(reasons)
                <= {"CAPPED_BY_MAX_ORDER_SHARES", "CAPPED_BY_MAX_ORDER_NOTIONAL"}
            )
        else:
            test.assertTrue(reasons, "non-executed order must carry a reason")

        start_qty = holdings.get(symbol, 0)
        price = prices.get(symbol)
        test.assertEqual(order["starting_qty"], start_qty)
        test.assertEqual(order["price_paise"], price)
        test.assertEqual(order["lot_size"], payload["lot_sizes"][symbol])
        expected_start_value = start_qty * price if price is not None else 0
        test.assertEqual(order["starting_value_paise"], expected_start_value)
        test.assertEqual(order["starting_qty"] + order["signed_qty"], order["ending_qty"])
        test.assertGreaterEqual(order["ending_qty"], 0)

        weight = Fraction(order["target_weight"])
        expected_target = (weight.numerator * equity) // weight.denominator
        test.assertEqual(order["target_value_paise"], expected_target)
        cur_weight = Fraction(expected_start_value, equity) if equity > 0 else Fraction(0)
        test.assertEqual(order["current_weight"], str(cur_weight))
        test.assertEqual(order["drift"], str(cur_weight - weight))

        if action in ("BUY", "SELL"):
            qty = abs(order["signed_qty"])
            test.assertGreater(qty, 0)
            test.assertIsNotNone(price)
            if action == "BUY":
                test.assertEqual(order["signed_qty"], qty)
                test.assertEqual(order["ending_qty"], start_qty + qty)
            else:
                test.assertEqual(order["signed_qty"], -qty)
                test.assertEqual(order["ending_qty"], start_qty - qty)
                test.assertLessEqual(qty, start_qty)
            test.assertEqual(qty % order["lot_size"], 0)
            test.assertEqual(order["candidate_qty"], qty)
            notional = qty * price
            fee = fee_fixed + (notional * fee_bps + 9_999) // 10_000
            impact = notional - fee if action == "SELL" else -(notional + fee)
            test.assertEqual(order["candidate_notional_paise"], notional)
            test.assertEqual(order["candidate_fee_paise"], fee)
            test.assertEqual(order["notional_paise"], notional)
            test.assertEqual(order["fee_paise"], fee)
            test.assertEqual(order["cash_impact_paise"], impact)
            cash_flow += impact
            fees_total += fee
        else:
            test.assertEqual(order["signed_qty"], 0)
            test.assertEqual(order["ending_qty"], start_qty)
            test.assertEqual(order["notional_paise"], 0)
            test.assertEqual(order["fee_paise"], 0)
            test.assertEqual(order["cash_impact_paise"], 0)
            if action in ("HOLD", "SKIPPED"):
                test.assertEqual(order["candidate_qty"], 0)
                test.assertEqual(order["candidate_notional_paise"], 0)
                test.assertEqual(order["candidate_fee_paise"], 0)
            else:
                blocked.append({"symbol": symbol, "reasons": list(reasons)})
                candidate = order["candidate_qty"]
                if candidate > 0:
                    test.assertIsNotNone(price)
                    notional = candidate * price
                    test.assertEqual(order["candidate_notional_paise"], notional)
                    test.assertEqual(
                        order["candidate_fee_paise"],
                        fee_fixed + (notional * fee_bps + 9_999) // 10_000,
                    )
                else:
                    test.assertEqual(order["candidate_notional_paise"], 0)
                    test.assertEqual(order["candidate_fee_paise"], 0)

    test.assertEqual(plan["blocked_orders"], blocked)
    test.assertEqual(payload["cash_paise"] + cash_flow, plan["ending_cash_paise"])
    test.assertGreaterEqual(plan["ending_cash_paise"], 0)
    test.assertEqual(plan["total_fees_paise"], fees_total)
    test.assertEqual(sum(order["fee_paise"] for order in orders), fees_total)
    test.assertEqual(
        plan["summary"],
        {
            "symbols": len(symbols),
            "buy": counts["BUY"],
            "sell": counts["SELL"],
            "hold": counts["HOLD"],
            "skipped": counts["SKIPPED"],
            "blocked": counts["BLOCKED"],
        },
    )

    # Independent replay: sells strictly before buys, each step must stay >= 0.
    cash = payload["cash_paise"]
    max_shares = payload.get("max_order_shares")
    max_notional = payload.get("max_order_notional_paise")
    for phase in ("SELL", "BUY"):
        for order in orders:
            if order["action"] != phase:
                continue
            qty = abs(order["signed_qty"])
            notional = qty * order["price_paise"]
            fee = int(order["fee_paise"])
            if phase == "SELL":
                test.assertGreaterEqual(cash + notional - fee, 0)
                cash += notional - fee
            else:
                test.assertGreaterEqual(cash - notional - fee, 0)
                cash -= notional + fee
            if max_shares is not None:
                test.assertLessEqual(qty, max_shares)
            if max_notional is not None:
                test.assertLessEqual(notional, max_notional)
    test.assertEqual(cash, plan["ending_cash_paise"])

    # Canonical deterministic JSON roundtrip.
    text = rp.render_plan_json(plan)
    test.assertEqual(json.loads(text), plan)
    test.assertEqual(text, json.dumps(plan, sort_keys=True, separators=(",", ":")) + "\n")


def _assert_error(test, code, payload, error_type=None):
    with test.assertRaises(rp.RebalanceError) as ctx:
        rp.plan_rebalance(payload)
    test.assertEqual(ctx.exception.code, code)
    test.assertTrue(ctx.exception.message)
    test.assertIn(code, str(ctx.exception))
    if error_type is not None:
        test.assertIsInstance(ctx.exception, error_type)
    return ctx.exception


class ErrorModelTests(unittest.TestCase):
    def test_hierarchy_and_attributes(self):
        self.assertTrue(issubclass(rp.RebalanceError, ValueError))
        self.assertTrue(issubclass(rp.RebalanceInputError, rp.RebalanceError))
        self.assertTrue(issubclass(rp.RebalanceParameterError, rp.RebalanceError))
        error = rp.RebalanceInputError("SOME_CODE", "some message")
        self.assertEqual(error.code, "SOME_CODE")
        self.assertEqual(error.message, "some message")
        self.assertEqual(str(error), "SOME_CODE: some message")

    def test_rejects_non_mapping_payload(self):
        _assert_error(self, "INVALID_TYPE", [], rp.RebalanceInputError)
        _assert_error(self, "INVALID_TYPE", "{}", rp.RebalanceInputError)
        _assert_error(self, "INVALID_TYPE", None, rp.RebalanceInputError)

    def test_rejects_unknown_top_level_field(self):
        payload = make_input()
        payload["orders"] = []
        _assert_error(self, "UNKNOWN_FIELD", payload, rp.RebalanceInputError)

    def test_requires_every_required_field(self):
        required = (
            "schema_version",
            "mode",
            "holdings",
            "cash_paise",
            "target_weights",
            "lot_sizes",
            "drift_band",
            "fee_schedule",
        )
        for field in required:
            with self.subTest(field=field):
                payload = make_input()
                del payload[field]
                _assert_error(self, "MISSING_FIELD", payload, rp.RebalanceInputError)

    def test_rejects_wrong_schema_version(self):
        payload = make_input(schema_version="rebalance-plan-input-v2")
        _assert_error(self, "SCHEMA_VERSION", payload, rp.RebalanceInputError)

    def test_rejects_non_simulation_mode(self):
        payload = make_input(mode="LIVE")
        _assert_error(self, "MODE", payload, rp.RebalanceInputError)
        payload = make_input(mode="PAPER")
        _assert_error(self, "MODE", payload, rp.RebalanceInputError)

    def test_fee_schedule_strict_schema(self):
        payload = make_input(fee_schedule={"fixed_paise": 0, "bps": 0, "extra": 1})
        _assert_error(self, "UNKNOWN_FIELD", payload, rp.RebalanceInputError)
        payload = make_input(fee_schedule={"fixed_paise": 0})
        _assert_error(self, "MISSING_FIELD", payload, rp.RebalanceInputError)
        payload = make_input(fee_schedule=[0, 0])
        _assert_error(self, "INVALID_TYPE", payload, rp.RebalanceInputError)

    def test_rejects_booleans_where_integers_expected(self):
        cases = [
            make_input(cash_paise=True),
            make_input(
                target_weights={"A": "1"},
                cash_weight="0",
                lot_sizes={"A": 1},
                holdings={"A": True},
            ),
            make_input(
                target_weights={"A": "1"},
                cash_weight="0",
                lot_sizes={"A": 1},
                prices_paise={"A": True},
            ),
            make_input(
                target_weights={"A": "1"},
                cash_weight="0",
                lot_sizes={"A": True},
            ),
            make_input(fee_schedule={"fixed_paise": True, "bps": 0}),
            make_input(fee_schedule={"fixed_paise": 0, "bps": True}),
            make_input(max_order_shares=True),
            make_input(max_order_notional_paise=False),
        ]
        for payload in cases:
            with self.subTest(payload=payload):
                _assert_error(self, "INVALID_TYPE", payload, rp.RebalanceInputError)

    def test_rejects_booleans_and_floats_for_weights(self):
        payload = make_input(drift_band=True)
        _assert_error(self, "WEIGHT_TYPE", payload, rp.RebalanceInputError)
        payload = make_input(
            target_weights={"A": True}, cash_weight="0", lot_sizes={"A": 1}
        )
        _assert_error(self, "WEIGHT_TYPE", payload, rp.RebalanceInputError)
        payload = make_input(drift_band=0.01)
        _assert_error(self, "WEIGHT_TYPE", payload, rp.RebalanceInputError)
        payload = make_input(cash_weight=0.5)
        _assert_error(self, "WEIGHT_TYPE", payload, rp.RebalanceInputError)
        payload = make_input(
            target_weights={"A": 0.5}, cash_weight=0.5, lot_sizes={"A": 1}
        )
        _assert_error(self, "WEIGHT_TYPE", payload, rp.RebalanceInputError)

    def test_rejects_float_or_fraction_where_integer_expected(self):
        cases = [
            make_input(cash_paise=100.0),
            make_input(cash_paise=Fraction(100, 1)),
            make_input(
                target_weights={"A": "1"},
                cash_weight="0",
                lot_sizes={"A": 1},
                prices_paise={"A": 100.0},
            ),
            make_input(
                target_weights={"A": "1"},
                cash_weight="0",
                lot_sizes={"A": 2.0},
            ),
            make_input(fee_schedule={"fixed_paise": 1.5, "bps": 0}),
            make_input(max_order_shares=2.0),
        ]
        for payload in cases:
            with self.subTest(payload=payload):
                _assert_error(self, "INVALID_TYPE", payload, rp.RebalanceInputError)

    def test_rejects_out_of_range_integers(self):
        base = {
            "target_weights": {"A": "1"},
            "cash_weight": "0",
            "lot_sizes": {"A": 1},
            "prices_paise": {"A": 100},
        }
        cases = [
            make_input(cash_paise=-1, **base),
            make_input(holdings={"A": -1}, **base),
            make_input(prices_paise={"A": 0}, target_weights={"A": "1"},
                       cash_weight="0", lot_sizes={"A": 1}),
            make_input(prices_paise={"A": -5}, target_weights={"A": "1"},
                       cash_weight="0", lot_sizes={"A": 1}),
            make_input(lot_sizes={"A": 0}, target_weights={"A": "1"},
                       cash_weight="0", prices_paise={"A": 100}),
            make_input(fee_schedule={"fixed_paise": -1, "bps": 0}),
            make_input(fee_schedule={"fixed_paise": 0, "bps": 10_001}),
            make_input(max_order_shares=-1),
            make_input(max_order_notional_paise=-1),
        ]
        for payload in cases:
            with self.subTest(payload=payload):
                _assert_error(self, "OUT_OF_RANGE", payload, rp.RebalanceParameterError)

    def test_rejects_integers_above_bound(self):
        base = {
            "target_weights": {"A": "1"},
            "cash_weight": "0",
            "lot_sizes": {"A": 1},
            "prices_paise": {"A": 100},
        }
        cases = [
            make_input(cash_paise=10**18 + 1, **base),
            make_input(holdings={"A": 10**18 + 1}, **base),
            make_input(fee_schedule={"fixed_paise": 10**18 + 1, "bps": 0}),
            make_input(max_order_shares=10**18 + 1),
            make_input(max_order_notional_paise=10**18 + 1),
        ]
        for payload in cases:
            with self.subTest(payload=payload):
                _assert_error(self, "OUT_OF_RANGE", payload, rp.RebalanceParameterError)

    def test_rejects_invalid_symbols(self):
        for symbol in ("", "abc", "A B", "A" * 21, "A/B", 5):
            with self.subTest(symbol=symbol):
                payload = make_input(
                    target_weights={symbol: "1"},
                    cash_weight="0",
                    lot_sizes={},
                )
                _assert_error(self, "INVALID_SYMBOL", payload, rp.RebalanceInputError)

    def test_accepts_valid_symbol_shapes(self):
        symbols = ["RELIANCE", "TCS.NS", "NIFTY-50", "0", "A" * 20]
        payload = make_input(
            target_weights={symbol: "0" for symbol in symbols},
            cash_weight="1",
            lot_sizes={symbol: 1 for symbol in symbols},
            cash_paise=500,
        )
        plan = rp.plan_rebalance(payload)
        self.assertEqual([order["symbol"] for order in plan["orders"]], sorted(symbols))
        self.assertEqual(plan["summary"]["hold"], len(symbols))
        assert_conservation(self, payload, plan)

    def test_rejects_unknown_symbols_in_holdings_prices_lots(self):
        base = {
            "target_weights": {"A": "1"},
            "cash_weight": "0",
            "lot_sizes": {"A": 1},
            "prices_paise": {"A": 100},
        }
        payload = make_input(**base)
        payload["holdings"] = {"B": 1}
        _assert_error(self, "UNKNOWN_SYMBOL", payload, rp.RebalanceInputError)
        payload = make_input(**base)
        payload["prices_paise"] = {"A": 100, "B": 100}
        _assert_error(self, "UNKNOWN_SYMBOL", payload, rp.RebalanceInputError)
        payload = make_input(**base)
        payload["lot_sizes"] = {"A": 1, "B": 1}
        _assert_error(self, "UNKNOWN_SYMBOL", payload, rp.RebalanceInputError)

    def test_rejects_missing_lot_size(self):
        payload = make_input(
            target_weights={"A": "1"},
            cash_weight="0",
            lot_sizes={},
            prices_paise={"A": 100},
        )
        _assert_error(self, "MISSING_LOT_SIZE", payload, rp.RebalanceParameterError)

    def test_rejects_missing_price_for_held_symbol(self):
        payload = make_input(
            holdings={"A": 1},
            target_weights={"A": "1"},
            cash_weight="0",
            lot_sizes={"A": 1},
        )
        _assert_error(self, "MISSING_PRICE", payload, rp.RebalanceParameterError)

    def test_rejects_missing_price_for_held_symbol_even_when_weight_zero(self):
        payload = make_input(
            holdings={"A": 1},
            target_weights={"A": "0"},
            cash_weight="1",
            lot_sizes={"A": 1},
        )
        _assert_error(self, "MISSING_PRICE", payload, rp.RebalanceParameterError)

    def test_rejects_non_mapping_nested_maps(self):
        _assert_error(self, "INVALID_TYPE", make_input(holdings=[]))
        _assert_error(self, "INVALID_TYPE", make_input(holdings="A"))
        _assert_error(self, "INVALID_TYPE", make_input(target_weights=[]))
        _assert_error(self, "INVALID_TYPE", make_input(lot_sizes=[]))
        _assert_error(self, "INVALID_TYPE", make_input(prices_paise=None))
        _assert_error(self, "INVALID_TYPE", make_input(prices_paise=[]))

    def test_too_many_symbols(self):
        symbols = [f"S{index:04d}" for index in range(rp.MAX_SYMBOLS + 1)]
        payload = make_input(
            target_weights={symbol: "0" for symbol in symbols},
            cash_weight="1",
            lot_sizes={},
        )
        _assert_error(self, "TOO_MANY_SYMBOLS", payload, rp.RebalanceParameterError)

    def test_max_caps_explicit_null_allowed(self):
        payload = make_input(
            cash_paise=1000,
            target_weights={"A": "1"},
            cash_weight="0",
            lot_sizes={"A": 1},
            prices_paise={"A": 100},
            max_order_shares=None,
            max_order_notional_paise=None,
        )
        plan = rp.plan_rebalance(payload)
        self.assertIsNone(plan["max_order_shares"])
        self.assertIsNone(plan["max_order_notional_paise"])
        self.assertEqual(plan["orders"][0]["action"], "BUY")
        self.assertEqual(plan["orders"][0]["signed_qty"], 10)
        assert_conservation(self, payload, plan)


class WeightSemanticsTests(unittest.TestCase):
    def test_rejects_weights_not_summing_to_one(self):
        cases = [
            make_input(
                target_weights={"A": "1/2", "B": "1/2", "C": "1/2"},
                cash_weight="0",
                lot_sizes={"A": 1, "B": 1, "C": 1},
            ),
            make_input(
                target_weights={"A": "1/2"},
                cash_weight="0",
                lot_sizes={"A": 1},
            ),
            make_input(
                target_weights={"A": "1/2"},
                cash_weight="1/4",
                lot_sizes={"A": 1},
            ),
            make_input(target_weights={"A": "0"}, cash_weight="0", lot_sizes={"A": 1}),
            make_input(target_weights={}, cash_weight="0"),
        ]
        for payload in cases:
            with self.subTest(payload=payload):
                _assert_error(self, "WEIGHTS_SUM", payload, rp.RebalanceParameterError)

    def test_accepts_exact_rational_sum_variants(self):
        payload = make_input(
            cash_paise=300,
            target_weights={"A": "1/3", "B": "1/3", "C": "1/3"},
            lot_sizes={"A": 1, "B": 1, "C": 1},
            prices_paise={"A": 100, "B": 100, "C": 100},
        )
        payload.pop("cash_weight")
        plan = rp.plan_rebalance(payload)
        self.assertEqual(plan["cash_weight"], "0")
        self.assertEqual(plan["ending_cash_paise"], 0)
        for order in plan["orders"]:
            self.assertEqual(order["action"], "BUY")
            self.assertEqual(order["signed_qty"], 1)
            self.assertEqual(order["target_value_paise"], 100)
        assert_conservation(self, payload, plan)

    def test_accepts_decimal_strings_summing_to_one(self):
        payload = make_input(
            cash_paise=1000,
            target_weights={"A": "0.1", "B": "0.2", "C": "0.7"},
            cash_weight="0",
            lot_sizes={"A": 1, "B": 1, "C": 1},
            prices_paise={"A": 100, "B": 100, "C": 100},
        )
        plan = rp.plan_rebalance(payload)
        self.assertEqual(plan["orders"][0]["target_value_paise"], 100)
        self.assertEqual(plan["orders"][1]["target_value_paise"], 200)
        self.assertEqual(plan["orders"][2]["target_value_paise"], 700)
        assert_conservation(self, payload, plan)

    def test_fraction_weights_and_integer_weight_accepted(self):
        payload = make_input(
            cash_paise=1000,
            target_weights={"A": Fraction(1, 4), "B": Fraction(3, 4)},
            cash_weight="0",
            lot_sizes={"A": 1, "B": 1},
            prices_paise={"A": 100, "B": 100},
        )
        plan = rp.plan_rebalance(payload)
        self.assertEqual(plan["orders"][0]["target_value_paise"], 250)
        self.assertEqual(plan["orders"][1]["target_value_paise"], 750)
        assert_conservation(self, payload, plan)

        payload = make_input(
            cash_paise=1000,
            target_weights={"A": 1},
            cash_weight=0,
            lot_sizes={"A": 1},
            prices_paise={"A": 100},
            drift_band=0,
        )
        plan = rp.plan_rebalance(payload)
        self.assertEqual(plan["orders"][0]["signed_qty"], 10)
        assert_conservation(self, payload, plan)

    def test_rejects_malformed_weight_strings(self):
        bad = ["01", "+1", ".5", "1.", "1e-1", "1/0", "-0.5", " 0.5", "", "1/2/3", "0.5 "]
        for value in bad:
            with self.subTest(value=value):
                payload = make_input(cash_weight=value)
                _assert_error(self, "WEIGHT_TYPE", payload, rp.RebalanceInputError)

    def test_rejects_oversized_weight_string(self):
        payload = make_input(cash_weight="0." + "0" * 64 + "1")
        _assert_error(self, "WEIGHT_TYPE", payload, rp.RebalanceInputError)

    def test_rejects_negative_weight(self):
        payload = make_input(
            target_weights={"A": Fraction(-1, 1)},
            cash_weight="2",
            lot_sizes={"A": 1},
        )
        _assert_error(self, "WEIGHT_RANGE", payload, rp.RebalanceParameterError)
        payload = make_input(drift_band=Fraction(-1, 10))
        _assert_error(self, "WEIGHT_RANGE", payload, rp.RebalanceParameterError)
        payload = make_input(cash_weight=Fraction(-1, 2))
        _assert_error(self, "WEIGHT_RANGE", payload, rp.RebalanceParameterError)
        # Signed strings are rejected by the non-negative string grammar.
        payload = make_input(drift_band="-1/10")
        _assert_error(self, "WEIGHT_TYPE", payload, rp.RebalanceInputError)

    def test_weight_component_bound(self):
        payload = make_input(
            target_weights={"A": "1"},
            cash_weight=Fraction(10**18 + 1, 1),
            lot_sizes={"A": 1},
        )
        _assert_error(self, "WEIGHT_RANGE", payload, rp.RebalanceParameterError)
        payload = make_input(
            target_weights={"A": "1"},
            cash_weight=Fraction(1, 10**18 + 1),
            lot_sizes={"A": 1},
            drift_band="0",
        )
        _assert_error(self, "WEIGHT_RANGE", payload, rp.RebalanceParameterError)
        # Boundary value 10**18/10**18 == 1 is accepted as exact weight 1.
        payload = make_input(
            target_weights={},
            cash_weight=Fraction(10**18, 10**18),
        )
        plan = rp.plan_rebalance(payload)
        self.assertEqual(plan["cash_weight"], "1")
        assert_conservation(self, payload, plan)


class JsonParsingTests(unittest.TestCase):
    def _valid_json(self):
        return (
            '{"schema_version":"rebalance-plan-input-v1","mode":"SIMULATION_ONLY",'
            '"holdings":{},"cash_paise":1000,'
            '"target_weights":{"A":0.1,"B":0.2},"cash_weight":0.7,'
            '"lot_sizes":{"A":1,"B":1},"prices_paise":{"A":100,"B":100},'
            '"drift_band":0,"fee_schedule":{"fixed_paise":0,"bps":0}}'
        )

    def test_json_numbers_parsed_as_exact_rationals(self):
        plan = rp.plan_from_json(self._valid_json())
        self.assertEqual(plan["orders"][0]["target_weight"], "1/10")
        self.assertEqual(plan["orders"][1]["target_weight"], "1/5")
        self.assertEqual(plan["cash_weight"], "7/10")
        self.assertEqual(plan["orders"][0]["target_value_paise"], 100)
        self.assertEqual(plan["orders"][1]["target_value_paise"], 200)
        self.assertEqual(plan["orders"][0]["signed_qty"], 1)
        self.assertEqual(plan["orders"][1]["signed_qty"], 2)
        self.assertEqual(plan["ending_cash_paise"], 700)
        payload = rp.parse_input_json(self._valid_json())
        assert_conservation(self, payload, plan)

    def test_json_float_sum_fails_closed(self):
        text = self._valid_json().replace('"cash_weight":0.7', '"cash_weight":0.6')
        with self.assertRaises(rp.RebalanceError) as ctx:
            rp.plan_from_json(text)
        self.assertEqual(ctx.exception.code, "WEIGHTS_SUM")

    def test_json_float_in_integer_field_rejected(self):
        text = self._valid_json().replace('"cash_paise":1000', '"cash_paise":1000.0')
        with self.assertRaises(rp.RebalanceError) as ctx:
            rp.plan_from_json(text)
        self.assertEqual(ctx.exception.code, "INVALID_TYPE")

    def test_parse_input_json_rejects_non_str(self):
        with self.assertRaises(rp.RebalanceError) as ctx:
            rp.parse_input_json(b"{}")
        self.assertEqual(ctx.exception.code, "INVALID_TYPE")

    def test_parse_input_bytes_rejects_non_bytes(self):
        with self.assertRaises(rp.RebalanceError) as ctx:
            rp.parse_input_bytes("{}")
        self.assertEqual(ctx.exception.code, "INVALID_TYPE")

    def test_rejects_duplicate_keys_top_level(self):
        text = self._valid_json().replace('"cash_paise":1000', '"cash_paise":1000,"cash_paise":1000')
        with self.assertRaises(rp.RebalanceError) as ctx:
            rp.plan_from_json(text)
        self.assertEqual(ctx.exception.code, "DUPLICATE_KEY")
        self.assertIsInstance(ctx.exception, rp.RebalanceInputError)

    def test_rejects_duplicate_keys_nested_even_if_identical(self):
        text = self._valid_json().replace(
            '"fee_schedule":{"fixed_paise":0,"bps":0}',
            '"fee_schedule":{"fixed_paise":0,"fixed_paise":0,"bps":0}',
        )
        with self.assertRaises(rp.RebalanceError) as ctx:
            rp.plan_from_json(text)
        self.assertEqual(ctx.exception.code, "DUPLICATE_KEY")

    def test_rejects_nan_and_infinity_constants(self):
        for constant in ("NaN", "Infinity", "-Infinity"):
            with self.subTest(constant=constant):
                text = self._valid_json().replace('"cash_paise":1000', f'"cash_paise":{constant}')
                with self.assertRaises(rp.RebalanceError) as ctx:
                    rp.plan_from_json(text)
                self.assertEqual(ctx.exception.code, "NON_FINITE_NUMBER")

    def test_rejects_malformed_json_and_non_object_root(self):
        for text in ("{", "", "not json", '{"a":1', "[]", "123", '"x"', "null"):
            with self.subTest(text=text):
                with self.assertRaises(rp.RebalanceError) as ctx:
                    rp.plan_from_json(text)
                self.assertEqual(ctx.exception.code, "JSON_INVALID")

    def test_rejects_invalid_utf8_bytes(self):
        with self.assertRaises(rp.RebalanceError) as ctx:
            rp.parse_input_bytes(b"\xff\xfe{}")
        self.assertEqual(ctx.exception.code, "JSON_INVALID")

    def test_rejects_surrogate_text(self):
        with self.assertRaises(rp.RebalanceError) as ctx:
            rp.parse_input_json("\ud800")
        self.assertEqual(ctx.exception.code, "JSON_INVALID")

    def test_rejects_oversized_input(self):
        oversized = "{" + " " * rp.MAX_INPUT_BYTES + "}"
        with self.assertRaises(rp.RebalanceError) as ctx:
            rp.parse_input_json(oversized)
        self.assertEqual(ctx.exception.code, "INPUT_TOO_LARGE")
        with self.assertRaises(rp.RebalanceError) as ctx:
            rp.parse_input_bytes(b"{" + b" " * rp.MAX_INPUT_BYTES + b"}")
        self.assertEqual(ctx.exception.code, "INPUT_TOO_LARGE")

    def test_rejects_huge_json_integer_literal(self):
        text = self._valid_json().replace('"cash_paise":1000', '"cash_paise":' + "9" * 100)
        with self.assertRaises(rp.RebalanceError) as ctx:
            rp.plan_from_json(text)
        self.assertEqual(ctx.exception.code, "OUT_OF_RANGE")
        text = self._valid_json().replace('"cash_paise":1000', '"cash_paise":' + "9" * 19)
        with self.assertRaises(rp.RebalanceError) as ctx:
            rp.plan_from_json(text)
        self.assertEqual(ctx.exception.code, "OUT_OF_RANGE")

    def test_rejects_huge_json_exponent(self):
        text = self._valid_json().replace('"cash_weight":0.7', '"cash_weight":1e999999')
        with self.assertRaises(rp.RebalanceError) as ctx:
            rp.plan_from_json(text)
        self.assertEqual(ctx.exception.code, "OUT_OF_RANGE")

    def test_exponent_number_literal_supported_when_bounded(self):
        text = self._valid_json().replace('"drift_band":0', '"drift_band":1e-2')
        plan = rp.plan_from_json(text)
        self.assertEqual(plan["drift_band"], "1/100")
        payload = rp.parse_input_json(text)
        assert_conservation(self, payload, plan)


class PlanMathTests(unittest.TestCase):
    def test_empty_portfolio_cash_weight_one(self):
        payload = make_input(cash_paise=5000, cash_weight="1")
        plan = rp.plan_rebalance(payload)
        self.assertEqual(plan["orders"], [])
        self.assertEqual(plan["blocked_orders"], [])
        self.assertEqual(plan["portfolio_equity_paise"], 5000)
        self.assertEqual(plan["starting_cash_paise"], 5000)
        self.assertEqual(plan["ending_cash_paise"], 5000)
        self.assertEqual(plan["total_fees_paise"], 0)
        self.assertEqual(
            plan["summary"],
            {"symbols": 0, "buy": 0, "sell": 0, "hold": 0, "skipped": 0, "blocked": 0},
        )
        assert_conservation(self, payload, plan)

    def test_basic_full_investment_buy_hand_computed(self):
        payload = make_input(
            cash_paise=1000,
            target_weights={"A": "1"},
            cash_weight="0",
            lot_sizes={"A": 1},
            prices_paise={"A": 100},
        )
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        self.assertEqual(order["action"], "BUY")
        self.assertEqual(order["reasons"], [])
        self.assertEqual(order["starting_qty"], 0)
        self.assertEqual(order["ending_qty"], 10)
        self.assertEqual(order["signed_qty"], 10)
        self.assertEqual(order["lot_size"], 1)
        self.assertEqual(order["target_weight"], "1")
        self.assertEqual(order["target_value_paise"], 1000)
        self.assertEqual(order["current_weight"], "0")
        self.assertEqual(order["drift"], "-1")
        self.assertEqual(order["candidate_qty"], 10)
        self.assertEqual(order["candidate_notional_paise"], 1000)
        self.assertEqual(order["candidate_fee_paise"], 0)
        self.assertEqual(order["notional_paise"], 1000)
        self.assertEqual(order["fee_paise"], 0)
        self.assertEqual(order["cash_impact_paise"], -1000)
        self.assertEqual(plan["ending_cash_paise"], 0)
        self.assertEqual(plan["total_fees_paise"], 0)
        assert_conservation(self, payload, plan)

    def test_partial_sell_hand_computed(self):
        payload = make_input(
            holdings={"A": 10},
            cash_paise=0,
            target_weights={"A": "1/2"},
            cash_weight="1/2",
            lot_sizes={"A": 1},
            prices_paise={"A": 100},
        )
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        self.assertEqual(order["action"], "SELL")
        self.assertEqual(order["reasons"], [])
        self.assertEqual(order["starting_qty"], 10)
        self.assertEqual(order["ending_qty"], 5)
        self.assertEqual(order["signed_qty"], -5)
        self.assertEqual(order["current_weight"], "1")
        self.assertEqual(order["drift"], "1/2")
        self.assertEqual(order["target_value_paise"], 500)
        self.assertEqual(order["notional_paise"], 500)
        self.assertEqual(order["cash_impact_paise"], 500)
        self.assertEqual(plan["portfolio_equity_paise"], 1000)
        self.assertEqual(plan["ending_cash_paise"], 500)
        assert_conservation(self, payload, plan)

    def _band_payload(self, band):
        return make_input(
            holdings={"A": 5},
            cash_paise=500,
            target_weights={"A": "2/5", "B": "2/5"},
            cash_weight="1/5",
            lot_sizes={"A": 1, "B": 1},
            prices_paise={"A": 100, "B": 100},
            drift_band=band,
        )

    def test_drift_band_exact_boundary_is_inside_band(self):
        payload = self._band_payload("1/10")
        plan = rp.plan_rebalance(payload)
        order_a, order_b = plan["orders"]
        self.assertEqual(order_a["symbol"], "A")
        self.assertEqual(order_a["drift"], "1/10")
        self.assertEqual(order_a["action"], "HOLD")
        self.assertEqual(order_a["reasons"], ["DRIFT_WITHIN_BAND"])
        self.assertEqual(order_a["ending_qty"], 5)
        self.assertEqual(order_b["symbol"], "B")
        self.assertEqual(order_b["drift"], "-2/5")
        self.assertEqual(order_b["action"], "BUY")
        self.assertEqual(order_b["signed_qty"], 4)
        self.assertEqual(order_b["notional_paise"], 400)
        self.assertEqual(plan["ending_cash_paise"], 100)
        self.assertEqual(plan["summary"]["hold"], 1)
        self.assertEqual(plan["summary"]["buy"], 1)
        assert_conservation(self, payload, plan)

    def test_drift_band_strictly_exceeded_trades(self):
        payload = self._band_payload("9/100")
        plan = rp.plan_rebalance(payload)
        order_a, order_b = plan["orders"]
        self.assertEqual(order_a["action"], "SELL")
        self.assertEqual(order_a["signed_qty"], -1)
        self.assertEqual(order_a["notional_paise"], 100)
        self.assertEqual(order_a["ending_qty"], 4)
        self.assertEqual(order_b["action"], "BUY")
        self.assertEqual(order_b["signed_qty"], 4)
        self.assertEqual(plan["ending_cash_paise"], 200)
        self.assertEqual(plan["summary"]["sell"], 1)
        self.assertEqual(plan["summary"]["buy"], 1)
        assert_conservation(self, payload, plan)

    def test_drift_band_one_disables_trading(self):
        payload = make_input(
            cash_paise=1000,
            target_weights={"A": "1"},
            cash_weight="0",
            lot_sizes={"A": 1},
            prices_paise={"A": 100},
            drift_band="1",
        )
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        self.assertEqual(order["drift"], "-1")
        self.assertEqual(order["action"], "HOLD")
        self.assertEqual(order["reasons"], ["DRIFT_WITHIN_BAND"])
        self.assertEqual(plan["ending_cash_paise"], 1000)
        assert_conservation(self, payload, plan)

    def test_target_value_floors_half_tie(self):
        payload = make_input(
            cash_paise=1001,
            target_weights={"A": "1/2", "B": "1/2"},
            cash_weight="0",
            lot_sizes={"A": 1, "B": 1},
            prices_paise={"A": 100, "B": 100},
        )
        plan = rp.plan_rebalance(payload)
        order_a, order_b = plan["orders"]
        self.assertEqual(order_a["target_value_paise"], 500)
        self.assertEqual(order_b["target_value_paise"], 500)
        self.assertEqual(order_a["signed_qty"], 5)
        self.assertEqual(order_b["signed_qty"], 5)
        self.assertEqual(plan["ending_cash_paise"], 1)
        assert_conservation(self, payload, plan)

    def test_lot_rounding_toward_zero(self):
        payload = make_input(
            cash_paise=1000,
            target_weights={"A": "1"},
            cash_weight="0",
            lot_sizes={"A": 4},
            prices_paise={"A": 100},
        )
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        self.assertEqual(order["action"], "BUY")
        self.assertEqual(order["candidate_qty"], 8)
        self.assertEqual(order["signed_qty"], 8)
        self.assertEqual(order["notional_paise"], 800)
        self.assertEqual(plan["ending_cash_paise"], 200)
        assert_conservation(self, payload, plan)

    def test_lot_rounding_to_zero_skips(self):
        for lot in (40, 500):
            with self.subTest(lot=lot):
                payload = make_input(
                    cash_paise=1000,
                    target_weights={"A": "1"},
                    cash_weight="0",
                    lot_sizes={"A": lot},
                    prices_paise={"A": 100},
                )
                plan = rp.plan_rebalance(payload)
                order = plan["orders"][0]
                self.assertEqual(order["action"], "SKIPPED")
                self.assertEqual(order["reasons"], ["ROUNDED_TO_ZERO_LOTS"])
                self.assertEqual(order["signed_qty"], 0)
                self.assertEqual(order["candidate_qty"], 0)
                self.assertEqual(order["ending_qty"], 0)
                self.assertEqual(plan["ending_cash_paise"], 1000)
                assert_conservation(self, payload, plan)

    def test_lot_equal_to_share_gap_executes_all(self):
        payload = make_input(
            cash_paise=1000,
            target_weights={"A": "1"},
            cash_weight="0",
            lot_sizes={"A": 10},
            prices_paise={"A": 100},
        )
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        self.assertEqual(order["action"], "BUY")
        self.assertEqual(order["signed_qty"], 10)
        self.assertEqual(plan["ending_cash_paise"], 0)
        assert_conservation(self, payload, plan)

    def test_value_gap_below_one_share_skips(self):
        payload = make_input(
            cash_paise=1000,
            target_weights={"A": "1/2"},
            cash_weight="1/2",
            lot_sizes={"A": 1},
            prices_paise={"A": 600},
        )
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        self.assertEqual(order["target_value_paise"], 500)
        self.assertEqual(order["drift"], "-1/2")
        self.assertEqual(order["action"], "SKIPPED")
        self.assertEqual(order["reasons"], ["VALUE_GAP_BELOW_ONE_SHARE"])
        self.assertEqual(plan["ending_cash_paise"], 1000)
        assert_conservation(self, payload, plan)

    def test_zero_value_gap_from_floor_residual(self):
        payload = make_input(
            holdings={"A": 333},
            cash_paise=667,
            target_weights={"A": "1/3"},
            cash_weight="2/3",
            lot_sizes={"A": 1},
            prices_paise={"A": 1},
        )
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        self.assertEqual(plan["portfolio_equity_paise"], 1000)
        self.assertEqual(order["target_value_paise"], 333)
        self.assertEqual(order["current_weight"], "333/1000")
        self.assertEqual(order["drift"], "-1/3000")
        self.assertEqual(order["action"], "SKIPPED")
        self.assertEqual(order["reasons"], ["ZERO_VALUE_GAP"])
        self.assertEqual(order["ending_qty"], 333)
        self.assertEqual(plan["ending_cash_paise"], 667)
        assert_conservation(self, payload, plan)

    def test_zero_cash_yields_zero_value_gap_skip(self):
        payload = make_input(
            cash_paise=0,
            target_weights={"A": "1"},
            cash_weight="0",
            lot_sizes={"A": 1},
            prices_paise={"A": 100},
        )
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        self.assertEqual(plan["portfolio_equity_paise"], 0)
        self.assertEqual(order["drift"], "-1")
        self.assertEqual(order["target_value_paise"], 0)
        self.assertEqual(order["action"], "SKIPPED")
        self.assertEqual(order["reasons"], ["ZERO_VALUE_GAP"])
        self.assertEqual(plan["ending_cash_paise"], 0)
        assert_conservation(self, payload, plan)

    def test_zero_cash_with_wide_band_holds(self):
        payload = make_input(
            cash_paise=0,
            target_weights={"A": "1"},
            cash_weight="0",
            lot_sizes={"A": 1},
            prices_paise={"A": 100},
            drift_band="1",
        )
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        self.assertEqual(order["action"], "HOLD")
        self.assertEqual(order["reasons"], ["DRIFT_WITHIN_BAND"])
        self.assertEqual(order["drift"], "-1")
        assert_conservation(self, payload, plan)

    def test_sell_lot_rounding_leaves_residual_one_pass(self):
        payload = make_input(
            holdings={"A": 3},
            cash_paise=100,
            target_weights={"A": "0"},
            cash_weight="1",
            lot_sizes={"A": 2},
            prices_paise={"A": 50},
        )
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        self.assertEqual(plan["portfolio_equity_paise"], 250)
        self.assertEqual(order["current_weight"], "3/5")
        self.assertEqual(order["drift"], "3/5")
        self.assertEqual(order["action"], "SELL")
        self.assertEqual(order["signed_qty"], -2)
        self.assertEqual(order["ending_qty"], 1)
        self.assertEqual(order["notional_paise"], 100)
        self.assertEqual(plan["ending_cash_paise"], 200)
        assert_conservation(self, payload, plan)

    def test_target_weight_zero_liquidates_full_holding(self):
        payload = make_input(
            holdings={"A": 2},
            cash_paise=0,
            target_weights={"A": "0"},
            cash_weight="1",
            lot_sizes={"A": 1},
            prices_paise={"A": 100},
        )
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        self.assertEqual(order["action"], "SELL")
        self.assertEqual(order["signed_qty"], -2)
        self.assertEqual(order["ending_qty"], 0)
        self.assertEqual(order["drift"], "1")
        self.assertEqual(plan["ending_cash_paise"], 200)
        assert_conservation(self, payload, plan)

    def test_fee_ceiling_formula_hand_computed(self):
        # 5000 * 25 bps = 12.5 -> ceil 13; fixed 100 -> 113.
        payload = make_input(
            cash_paise=10000,
            target_weights={"A": "1/2"},
            cash_weight="1/2",
            lot_sizes={"A": 1},
            prices_paise={"A": 100},
            fee_schedule={"fixed_paise": 100, "bps": 25},
        )
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        self.assertEqual(order["notional_paise"], 5000)
        self.assertEqual(order["fee_paise"], 113)
        self.assertEqual(order["candidate_fee_paise"], 113)
        self.assertEqual(plan["ending_cash_paise"], 4887)
        self.assertEqual(plan["total_fees_paise"], 113)
        assert_conservation(self, payload, plan)

        # 400 * 25 bps = 1.0 exactly -> fee 101.
        payload = make_input(
            cash_paise=800,
            target_weights={"A": "1/2"},
            cash_weight="1/2",
            lot_sizes={"A": 1},
            prices_paise={"A": 100},
            fee_schedule={"fixed_paise": 100, "bps": 25},
        )
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        self.assertEqual(order["notional_paise"], 400)
        self.assertEqual(order["fee_paise"], 101)
        self.assertEqual(plan["ending_cash_paise"], 299)
        assert_conservation(self, payload, plan)

    def test_buy_exactly_exhausting_cash_with_fee_admitted(self):
        payload = make_input(
            cash_paise=1100,
            target_weights={"A": "10/11"},
            cash_weight="1/11",
            lot_sizes={"A": 1},
            prices_paise={"A": 100},
            fee_schedule={"fixed_paise": 100, "bps": 0},
        )
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        self.assertEqual(plan["portfolio_equity_paise"], 1100)
        self.assertEqual(order["target_value_paise"], 1000)
        self.assertEqual(order["signed_qty"], 10)
        self.assertEqual(order["notional_paise"], 1000)
        self.assertEqual(order["fee_paise"], 100)
        self.assertEqual(order["cash_impact_paise"], -1100)
        self.assertEqual(plan["ending_cash_paise"], 0)
        assert_conservation(self, payload, plan)

    def test_buy_one_paise_short_of_fee_blocked(self):
        payload = make_input(
            cash_paise=1100,
            target_weights={"A": "10/11"},
            cash_weight="1/11",
            lot_sizes={"A": 1},
            prices_paise={"A": 100},
            fee_schedule={"fixed_paise": 101, "bps": 0},
        )
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        self.assertEqual(order["action"], "BLOCKED")
        self.assertEqual(order["reasons"], ["INSUFFICIENT_CASH_FOR_FEE"])
        self.assertEqual(order["candidate_qty"], 10)
        self.assertEqual(order["candidate_notional_paise"], 1000)
        self.assertEqual(order["candidate_fee_paise"], 101)
        self.assertEqual(order["notional_paise"], 0)
        self.assertEqual(order["fee_paise"], 0)
        self.assertEqual(order["ending_qty"], 0)
        self.assertEqual(plan["ending_cash_paise"], 1100)
        self.assertEqual(
            plan["blocked_orders"],
            [{"symbol": "A", "reasons": ["INSUFFICIENT_CASH_FOR_FEE"]}],
        )
        assert_conservation(self, payload, plan)

    def test_buy_insufficient_notional_blocked_after_earlier_buy(self):
        payload = make_input(
            cash_paise=300,
            target_weights={"A": "2/3", "B": "1/3"},
            cash_weight="0",
            lot_sizes={"A": 1, "B": 1},
            prices_paise={"A": 100, "B": 100},
            fee_schedule={"fixed_paise": 60, "bps": 0},
        )
        plan = rp.plan_rebalance(payload)
        order_a, order_b = plan["orders"]
        self.assertEqual(order_a["action"], "BUY")
        self.assertEqual(order_a["signed_qty"], 2)
        self.assertEqual(order_a["fee_paise"], 60)
        self.assertEqual(order_a["cash_impact_paise"], -260)
        self.assertEqual(order_b["action"], "BLOCKED")
        self.assertEqual(order_b["reasons"], ["INSUFFICIENT_CASH"])
        self.assertEqual(order_b["candidate_qty"], 1)
        self.assertEqual(order_b["candidate_notional_paise"], 100)
        self.assertEqual(order_b["candidate_fee_paise"], 60)
        self.assertEqual(order_b["ending_qty"], 0)
        self.assertEqual(plan["ending_cash_paise"], 40)
        self.assertEqual(plan["total_fees_paise"], 60)
        self.assertEqual(
            plan["blocked_orders"],
            [{"symbol": "B", "reasons": ["INSUFFICIENT_CASH"]}],
        )
        assert_conservation(self, payload, plan)

    def test_sell_fee_exceeding_proceeds_blocked_when_cash_short(self):
        payload = make_input(
            holdings={"A": 1},
            cash_paise=399,
            target_weights={"A": "0"},
            cash_weight="1",
            lot_sizes={"A": 1},
            prices_paise={"A": 100},
            fee_schedule={"fixed_paise": 500, "bps": 0},
        )
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        self.assertEqual(plan["portfolio_equity_paise"], 499)
        self.assertEqual(order["current_weight"], "100/499")
        self.assertEqual(order["drift"], "100/499")
        self.assertEqual(order["action"], "BLOCKED")
        self.assertEqual(order["reasons"], ["INSUFFICIENT_CASH_TO_PAY_FEE"])
        self.assertEqual(order["candidate_qty"], 1)
        self.assertEqual(order["candidate_notional_paise"], 100)
        self.assertEqual(order["candidate_fee_paise"], 500)
        self.assertEqual(order["notional_paise"], 0)
        self.assertEqual(order["fee_paise"], 0)
        self.assertEqual(order["ending_qty"], 1)
        self.assertEqual(plan["ending_cash_paise"], 399)
        assert_conservation(self, payload, plan)

    def test_sell_fee_exceeding_proceeds_allowed_when_cash_covers(self):
        payload = make_input(
            holdings={"A": 1},
            cash_paise=400,
            target_weights={"A": "0"},
            cash_weight="1",
            lot_sizes={"A": 1},
            prices_paise={"A": 100},
            fee_schedule={"fixed_paise": 500, "bps": 0},
        )
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        self.assertEqual(plan["portfolio_equity_paise"], 500)
        self.assertEqual(order["drift"], "1/5")
        self.assertEqual(order["action"], "SELL")
        self.assertEqual(order["signed_qty"], -1)
        self.assertEqual(order["notional_paise"], 100)
        self.assertEqual(order["fee_paise"], 500)
        self.assertEqual(order["cash_impact_paise"], -400)
        self.assertEqual(order["ending_qty"], 0)
        self.assertEqual(plan["ending_cash_paise"], 0)
        self.assertEqual(plan["total_fees_paise"], 500)
        assert_conservation(self, payload, plan)

    def test_sells_execute_before_buys_zero_cash_start(self):
        payload = make_input(
            holdings={"A": 10},
            cash_paise=0,
            target_weights={"A": "1/2", "B": "1/2"},
            cash_weight="0",
            lot_sizes={"A": 1, "B": 1},
            prices_paise={"A": 100, "B": 100},
        )
        plan = rp.plan_rebalance(payload)
        order_a, order_b = plan["orders"]
        self.assertEqual(order_a["action"], "SELL")
        self.assertEqual(order_a["signed_qty"], -5)
        self.assertEqual(order_a["notional_paise"], 500)
        self.assertEqual(order_a["ending_qty"], 5)
        self.assertEqual(order_b["action"], "BUY")
        self.assertEqual(order_b["signed_qty"], 5)
        self.assertEqual(order_b["notional_paise"], 500)
        self.assertEqual(order_b["ending_qty"], 5)
        self.assertEqual(plan["ending_cash_paise"], 0)
        self.assertEqual(plan["summary"]["sell"], 1)
        self.assertEqual(plan["summary"]["buy"], 1)
        assert_conservation(self, payload, plan)

    def test_sells_fund_buy_but_fee_shortfall_blocks(self):
        # A sells 5 @100 = 500, fee ceil(500*25/10000)=2 -> cash 498.
        # B target 500, price 249 -> raw 500//249 = 2 shares, notional 498,
        # fee ceil(498*25/10000)=2 -> needs 500 > 498 -> fee shortfall.
        payload = make_input(
            holdings={"A": 10},
            cash_paise=0,
            target_weights={"A": "1/2", "B": "1/2"},
            cash_weight="0",
            lot_sizes={"A": 1, "B": 1},
            prices_paise={"A": 100, "B": 249},
            fee_schedule={"fixed_paise": 0, "bps": 25},
        )
        plan = rp.plan_rebalance(payload)
        order_a, order_b = plan["orders"]
        self.assertEqual(order_a["action"], "SELL")
        self.assertEqual(order_a["notional_paise"], 500)
        self.assertEqual(order_a["fee_paise"], 2)
        self.assertEqual(order_a["cash_impact_paise"], 498)
        self.assertEqual(order_a["ending_qty"], 5)
        self.assertEqual(order_b["action"], "BLOCKED")
        self.assertEqual(order_b["reasons"], ["INSUFFICIENT_CASH_FOR_FEE"])
        self.assertEqual(order_b["candidate_qty"], 2)
        self.assertEqual(order_b["candidate_notional_paise"], 498)
        self.assertEqual(order_b["candidate_fee_paise"], 2)
        self.assertEqual(order_b["ending_qty"], 0)
        self.assertEqual(plan["ending_cash_paise"], 498)
        self.assertEqual(plan["total_fees_paise"], 2)
        assert_conservation(self, payload, plan)

    def test_zero_holding_zero_weight_missing_price_holds_with_null(self):
        payload = make_input(
            cash_paise=500,
            target_weights={"A": "0"},
            cash_weight="1",
            lot_sizes={"A": 1},
            prices_paise={},
            drift_band="0",
        )
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        self.assertIsNone(order["price_paise"])
        self.assertEqual(order["starting_value_paise"], 0)
        self.assertEqual(order["target_value_paise"], 0)
        self.assertEqual(order["current_weight"], "0")
        self.assertEqual(order["drift"], "0")
        self.assertEqual(order["action"], "HOLD")
        self.assertEqual(order["reasons"], ["DRIFT_WITHIN_BAND"])
        self.assertEqual(plan["ending_cash_paise"], 500)
        self.assertEqual(plan["blocked_orders"], [])
        assert_conservation(self, payload, plan)

    def test_missing_price_for_zero_holding_blocks_required_trade(self):
        payload = make_input(
            cash_paise=1000,
            target_weights={"A": "1/2", "B": "1/2"},
            cash_weight="0",
            lot_sizes={"A": 1, "B": 1},
            prices_paise={"A": 100},
        )
        plan = rp.plan_rebalance(payload)
        order_a, order_b = plan["orders"]
        self.assertEqual(order_a["action"], "BUY")
        self.assertEqual(order_a["signed_qty"], 5)
        self.assertEqual(order_a["notional_paise"], 500)
        self.assertEqual(order_b["action"], "BLOCKED")
        self.assertEqual(order_b["reasons"], ["MISSING_PRICE"])
        self.assertIsNone(order_b["price_paise"])
        self.assertEqual(order_b["candidate_qty"], 0)
        self.assertEqual(order_b["candidate_notional_paise"], 0)
        self.assertEqual(order_b["candidate_fee_paise"], 0)
        self.assertEqual(order_b["ending_qty"], 0)
        self.assertEqual(plan["ending_cash_paise"], 500)
        self.assertEqual(
            plan["blocked_orders"],
            [{"symbol": "B", "reasons": ["MISSING_PRICE"]}],
        )
        assert_conservation(self, payload, plan)

    def test_missing_price_with_zero_target_skips_not_blocks(self):
        # Equity is zero, so target value of B is 0 and no price is needed.
        payload = make_input(
            cash_paise=0,
            target_weights={"B": "1/2"},
            cash_weight="1/2",
            lot_sizes={"B": 1},
            prices_paise={},
            drift_band="0",
        )
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        self.assertEqual(order["drift"], "-1/2")
        self.assertEqual(order["target_value_paise"], 0)
        self.assertEqual(order["action"], "SKIPPED")
        self.assertEqual(order["reasons"], ["ZERO_VALUE_GAP"])
        self.assertEqual(plan["blocked_orders"], [])
        assert_conservation(self, payload, plan)

    def test_large_integers_within_bound_are_exact(self):
        payload = make_input(
            cash_paise=10**18,
            target_weights={"A": "1"},
            cash_weight="0",
            lot_sizes={"A": 1},
            prices_paise={"A": 10**15},
        )
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        self.assertEqual(plan["portfolio_equity_paise"], 10**18)
        self.assertEqual(order["target_value_paise"], 10**18)
        self.assertEqual(order["signed_qty"], 1000)
        self.assertEqual(order["notional_paise"], 10**18)
        self.assertEqual(plan["ending_cash_paise"], 0)
        assert_conservation(self, payload, plan)


class CapTests(unittest.TestCase):
    def _base(self, **overrides):
        fields = {
            "cash_paise": 10000,
            "target_weights": {"A": "1/2"},
            "cash_weight": "1/2",
            "lot_sizes": {"A": 1},
            "prices_paise": {"A": 100},
        }
        fields.update(overrides)
        return make_input(**fields)

    def test_max_order_shares_exact_boundary_not_capped(self):
        payload = self._base(max_order_shares=50)
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        self.assertEqual(order["action"], "BUY")
        self.assertEqual(order["reasons"], [])
        self.assertEqual(order["candidate_qty"], 50)
        self.assertEqual(order["notional_paise"], 5000)
        self.assertEqual(plan["ending_cash_paise"], 5000)
        assert_conservation(self, payload, plan)

    def test_max_order_shares_below_candidate_caps(self):
        payload = self._base(max_order_shares=49)
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        self.assertEqual(order["action"], "BUY")
        self.assertEqual(order["reasons"], ["CAPPED_BY_MAX_ORDER_SHARES"])
        self.assertEqual(order["candidate_qty"], 49)
        self.assertEqual(order["candidate_notional_paise"], 4900)
        self.assertEqual(order["notional_paise"], 4900)
        self.assertEqual(plan["ending_cash_paise"], 5100)
        assert_conservation(self, payload, plan)

    def test_max_order_shares_cap_floors_to_lot(self):
        payload = self._base(lot_sizes={"A": 4}, max_order_shares=7)
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        # raw: 5000//100 = 50 -> lot qty 48; cap: (7//4)*4 = 4.
        self.assertEqual(order["candidate_qty"], 4)
        self.assertEqual(order["reasons"], ["CAPPED_BY_MAX_ORDER_SHARES"])
        self.assertEqual(order["notional_paise"], 400)
        self.assertEqual(plan["ending_cash_paise"], 9600)
        assert_conservation(self, payload, plan)

        payload = self._base(lot_sizes={"A": 4}, max_order_shares=48)
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        self.assertEqual(order["candidate_qty"], 48)
        self.assertEqual(order["reasons"], [])
        assert_conservation(self, payload, plan)

    def test_max_order_notional_exact_boundary_and_below(self):
        payload = self._base(max_order_notional_paise=5000)
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        self.assertEqual(order["candidate_qty"], 50)
        self.assertEqual(order["reasons"], [])
        assert_conservation(self, payload, plan)

        payload = self._base(max_order_notional_paise=4999)
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        self.assertEqual(order["candidate_qty"], 49)
        self.assertEqual(order["reasons"], ["CAPPED_BY_MAX_ORDER_NOTIONAL"])
        self.assertEqual(order["notional_paise"], 4900)
        assert_conservation(self, payload, plan)

        payload = self._base(max_order_notional_paise=100)
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        self.assertEqual(order["candidate_qty"], 1)
        self.assertEqual(order["reasons"], ["CAPPED_BY_MAX_ORDER_NOTIONAL"])
        self.assertEqual(order["notional_paise"], 100)
        assert_conservation(self, payload, plan)

    def test_both_caps_record_both_reasons_when_both_bind(self):
        payload = self._base(max_order_shares=30, max_order_notional_paise=2000)
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        self.assertEqual(order["candidate_qty"], 20)
        self.assertEqual(
            order["reasons"],
            ["CAPPED_BY_MAX_ORDER_SHARES", "CAPPED_BY_MAX_ORDER_NOTIONAL"],
        )
        self.assertEqual(order["notional_paise"], 2000)
        assert_conservation(self, payload, plan)

        payload = self._base(max_order_shares=30, max_order_notional_paise=3000)
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        self.assertEqual(order["candidate_qty"], 30)
        self.assertEqual(order["reasons"], ["CAPPED_BY_MAX_ORDER_SHARES"])
        assert_conservation(self, payload, plan)

    def test_caps_to_zero_skip_with_reasons(self):
        payload = self._base(max_order_shares=0)
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        self.assertEqual(order["action"], "SKIPPED")
        self.assertEqual(
            order["reasons"], ["CAPPED_TO_ZERO", "CAPPED_BY_MAX_ORDER_SHARES"]
        )
        self.assertEqual(order["candidate_qty"], 0)
        self.assertEqual(plan["ending_cash_paise"], 10000)
        self.assertEqual(plan["blocked_orders"], [])
        assert_conservation(self, payload, plan)

        payload = self._base(max_order_notional_paise=50)
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        self.assertEqual(order["action"], "SKIPPED")
        self.assertEqual(
            order["reasons"], ["CAPPED_TO_ZERO", "CAPPED_BY_MAX_ORDER_NOTIONAL"]
        )
        self.assertEqual(plan["ending_cash_paise"], 10000)
        assert_conservation(self, payload, plan)

    def test_caps_apply_after_lot_rounding_on_sells(self):
        payload = make_input(
            holdings={"A": 10},
            cash_paise=0,
            target_weights={"A": "1/2"},
            cash_weight="1/2",
            lot_sizes={"A": 1},
            prices_paise={"A": 100},
            max_order_shares=2,
        )
        plan = rp.plan_rebalance(payload)
        order = plan["orders"][0]
        self.assertEqual(order["action"], "SELL")
        self.assertEqual(order["candidate_qty"], 2)
        self.assertEqual(order["reasons"], ["CAPPED_BY_MAX_ORDER_SHARES"])
        self.assertEqual(order["signed_qty"], -2)
        self.assertEqual(order["ending_qty"], 8)
        self.assertEqual(order["notional_paise"], 200)
        self.assertEqual(plan["ending_cash_paise"], 200)
        assert_conservation(self, payload, plan)


class DeterminismTests(unittest.TestCase):
    def _scenario(self):
        return {
            "schema_version": "rebalance-plan-input-v1",
            "mode": "SIMULATION_ONLY",
            "holdings": {"A": 10, "C": 4},
            "cash_paise": 500,
            "prices_paise": {"A": 100, "B": 100, "C": 50, "D": 400},
            "target_weights": {
                "A": "1/5",
                "B": "1/5",
                "C": "1/5",
                "D": "1/5",
                "E": "1/10",
                "F": "0",
            },
            "cash_weight": "1/10",
            "lot_sizes": {"A": 3, "B": 1, "C": 2, "D": 1, "E": 1, "F": 1},
            "drift_band": "1/100",
            "fee_schedule": {"fixed_paise": 10, "bps": 10},
            "max_order_shares": 5,
            "max_order_notional_paise": None,
        }

    def test_input_mapping_order_does_not_change_output(self):
        forward = self._scenario()
        reverse = {
            key: (
                dict(reversed(list(value.items())))
                if isinstance(value, dict)
                else value
            )
            for key, value in reversed(list(forward.items()))
        }
        plan_forward = rp.plan_rebalance(forward)
        plan_reverse = rp.plan_rebalance(reverse)
        self.assertEqual(plan_forward, plan_reverse)
        self.assertEqual(
            rp.render_plan_json(plan_forward), rp.render_plan_json(plan_reverse)
        )

    def test_repeated_runs_are_byte_identical(self):
        payload = self._scenario()
        rendered = [rp.render_plan_json(rp.plan_rebalance(payload)) for _ in range(5)]
        self.assertEqual(len(set(rendered)), 1)
        self.assertTrue(rendered[0].endswith("\n"))
        self.assertEqual(
            rendered[0], json.dumps(json.loads(rendered[0]), sort_keys=True,
                                    separators=(",", ":")) + "\n"
        )

    def test_input_payload_not_mutated(self):
        payload = self._scenario()
        snapshot = copy.deepcopy(payload)
        rp.plan_rebalance(payload)
        self.assertEqual(payload, snapshot)

    def test_complex_scenario_hand_computed_and_conserved(self):
        payload = self._scenario()
        plan = rp.plan_rebalance(payload)
        # Equity = 500 + 10*100 + 4*50 = 1700.
        self.assertEqual(plan["portfolio_equity_paise"], 1700)
        orders = {order["symbol"]: order for order in plan["orders"]}
        self.assertEqual([order["symbol"] for order in plan["orders"]],
                         ["A", "B", "C", "D", "E", "F"])
        # A: target 340, value 1000, gap 660 -> 6 shares; lot 3 -> 6; cap 5 -> 3.
        self.assertEqual(orders["A"]["action"], "SELL")
        self.assertEqual(orders["A"]["reasons"], ["CAPPED_BY_MAX_ORDER_SHARES"])
        self.assertEqual(orders["A"]["candidate_qty"], 3)
        self.assertEqual(orders["A"]["notional_paise"], 300)
        self.assertEqual(orders["A"]["fee_paise"], 11)
        self.assertEqual(orders["A"]["ending_qty"], 7)
        # B: target 340, gap 340 -> 3 shares; fee 11.
        self.assertEqual(orders["B"]["action"], "BUY")
        self.assertEqual(orders["B"]["signed_qty"], 3)
        self.assertEqual(orders["B"]["notional_paise"], 300)
        self.assertEqual(orders["B"]["fee_paise"], 11)
        self.assertEqual(orders["B"]["ending_qty"], 3)
        # C: target 340, value 200, gap 140 -> 2 shares @50; lot 2 -> 2; fee 11.
        self.assertEqual(orders["C"]["action"], "BUY")
        self.assertEqual(orders["C"]["signed_qty"], 2)
        self.assertEqual(orders["C"]["notional_paise"], 100)
        self.assertEqual(orders["C"]["fee_paise"], 11)
        self.assertEqual(orders["C"]["ending_qty"], 6)
        # D: target 340, gap 340, price 400 -> below one share.
        self.assertEqual(orders["D"]["action"], "SKIPPED")
        self.assertEqual(orders["D"]["reasons"], ["VALUE_GAP_BELOW_ONE_SHARE"])
        # E: target 170, gap 170, no price -> blocked missing price.
        self.assertEqual(orders["E"]["action"], "BLOCKED")
        self.assertEqual(orders["E"]["reasons"], ["MISSING_PRICE"])
        # F: weight 0, no holding, drift 0 within band -> hold.
        self.assertEqual(orders["F"]["action"], "HOLD")
        self.assertEqual(orders["F"]["reasons"], ["DRIFT_WITHIN_BAND"])
        self.assertEqual(plan["ending_cash_paise"], 367)
        self.assertEqual(plan["total_fees_paise"], 33)
        self.assertEqual(
            plan["blocked_orders"],
            [{"symbol": "E", "reasons": ["MISSING_PRICE"]}],
        )
        self.assertEqual(
            plan["summary"],
            {"symbols": 6, "buy": 2, "sell": 1, "hold": 1, "skipped": 1, "blocked": 1},
        )
        assert_conservation(self, payload, plan)

    def test_advisory_flags_and_canonical_render(self):
        payload = make_input(cash_paise=123, cash_weight="1")
        plan = rp.plan_rebalance(payload)
        self.assertEqual(plan["schema_version"], "rebalance-plan-v1")
        self.assertEqual(plan["mode"], "SIMULATION_ONLY")
        self.assertTrue(plan["advisory_only"])
        self.assertEqual(plan["execution_authority"], "NONE")
        self.assertEqual(
            plan["fee_schedule"],
            {"fixed_paise": 0, "bps": 0, "rounding": "CEIL_TO_PAISE"},
        )
        text = rp.render_plan_json(plan)
        self.assertIn('"advisory_only":true', text)
        self.assertIn('"execution_authority":"NONE"', text)
        self.assertIn('"mode":"SIMULATION_ONLY"', text)
        self.assertTrue(text.startswith('{"advisory_only":true,'))
        self.assertTrue(text.endswith("}\n"))
        with self.assertRaises(rp.RebalanceError) as ctx:
            rp.render_plan_json([])
        self.assertEqual(ctx.exception.code, "INVALID_TYPE")


class _BinaryStdin:
    def __init__(self, data: bytes) -> None:
        self.buffer = io.BytesIO(data)


class CliTests(unittest.TestCase):
    def _json_text(self):
        return json.dumps(
            {
                "schema_version": "rebalance-plan-input-v1",
                "mode": "SIMULATION_ONLY",
                "holdings": {"A": 10},
                "cash_paise": 500,
                "prices_paise": {"A": 100, "B": 100},
                "target_weights": {"A": "1/2", "B": "1/2"},
                "cash_weight": "0",
                "lot_sizes": {"A": 1, "B": 1},
                "drift_band": "0",
                "fee_schedule": {"fixed_paise": 0, "bps": 0},
            }
        )

    def _run_cli(self, argv, stdin_bytes=None):
        stdout = io.StringIO()
        stderr = io.StringIO()
        stdin_patch = (
            mock.patch.object(sys, "stdin", _BinaryStdin(stdin_bytes))
            if stdin_bytes is not None
            else mock.patch.object(sys, "stdin", _BinaryStdin(b""))
        )
        with redirect_stdout(stdout), redirect_stderr(stderr), stdin_patch:
            code = rp.main(argv)
        return code, stdout.getvalue(), stderr.getvalue()

    def test_stdin_stdout_roundtrip_defaults(self):
        text = self._json_text()
        code, out, err = self._run_cli(["plan"], stdin_bytes=text.encode("utf-8"))
        self.assertEqual(code, 0)
        self.assertEqual(err, "")
        expected = rp.plan_from_json(text)
        self.assertEqual(json.loads(out), expected)
        self.assertEqual(out, rp.render_plan_json(expected))
        plan = json.loads(out)
        self.assertEqual(plan["ending_cash_paise"], 0)
        # Equity = 500 + 10*100 = 1500; each target 750.
        # A: gap 250 -> 2 shares sold (200); cash 700. B: gap 750 -> 7 shares.
        self.assertEqual(
            [(order["symbol"], order["action"], order["signed_qty"])
             for order in plan["orders"]],
            [("A", "SELL", -2), ("B", "BUY", 7)],
        )

    def test_text_stdin_fallback_supported(self):
        text = self._json_text()
        stdout = io.StringIO()
        stderr = io.StringIO()
        with (
            redirect_stdout(stdout),
            redirect_stderr(stderr),
            mock.patch.object(sys, "stdin", io.StringIO(text)),
        ):
            code = rp.main(["plan", "--input", "-", "--output", "-"])
        self.assertEqual(code, 0)
        self.assertEqual(stderr.getvalue(), "")
        self.assertEqual(json.loads(stdout.getvalue()), rp.plan_from_json(text))

    def test_file_input_and_output_roundtrip(self):
        with tempfile.TemporaryDirectory() as directory:
            input_path = Path(directory) / "input.json"
            output_path = Path(directory) / "plan.json"
            input_path.write_text(self._json_text(), encoding="utf-8")
            code, out, err = self._run_cli(
                ["plan", "--input", str(input_path), "--output", str(output_path)]
            )
            self.assertEqual(code, 0)
            self.assertEqual(out, "")
            self.assertEqual(err, "")
            written = output_path.read_text(encoding="utf-8")
            self.assertEqual(written, rp.render_plan_json(rp.plan_from_json(
                self._json_text()
            )))
            self.assertEqual(json.loads(written)["mode"], "SIMULATION_ONLY")

    def test_file_input_stdout_output(self):
        with tempfile.TemporaryDirectory() as directory:
            input_path = Path(directory) / "input.json"
            input_path.write_text(self._json_text(), encoding="utf-8")
            code, out, err = self._run_cli(
                ["plan", "--input", str(input_path), "--output", "-"]
            )
            self.assertEqual(code, 0)
            self.assertEqual(err, "")
            self.assertEqual(json.loads(out), rp.plan_from_json(self._json_text()))

    def test_cli_invalid_json_exit_2(self):
        code, out, err = self._run_cli(["plan"], stdin_bytes=b"{not json")
        self.assertEqual(code, 2)
        self.assertEqual(out, "")
        error = json.loads(err)
        self.assertEqual(error["error"]["code"], "JSON_INVALID")
        self.assertTrue(error["error"]["message"])

    def test_cli_duplicate_key_exit_2(self):
        text = self._json_text().replace(
            '"cash_paise": 500', '"cash_paise": 500, "cash_paise": 500'
        )
        code, out, err = self._run_cli(["plan"], stdin_bytes=text.encode("utf-8"))
        self.assertEqual(code, 2)
        self.assertEqual(out, "")
        self.assertEqual(json.loads(err)["error"]["code"], "DUPLICATE_KEY")

    def test_cli_non_finite_constant_exit_2(self):
        text = self._json_text().replace('"cash_paise": 500', '"cash_paise": NaN')
        code, out, err = self._run_cli(["plan"], stdin_bytes=text.encode("utf-8"))
        self.assertEqual(code, 2)
        self.assertEqual(out, "")
        self.assertEqual(json.loads(err)["error"]["code"], "NON_FINITE_NUMBER")

    def test_cli_validation_error_exit_2(self):
        text = self._json_text().replace('"cash_weight": "0"', '"cash_weight": "1/4"')
        code, out, err = self._run_cli(["plan"], stdin_bytes=text.encode("utf-8"))
        self.assertEqual(code, 2)
        self.assertEqual(out, "")
        self.assertEqual(json.loads(err)["error"]["code"], "WEIGHTS_SUM")

    def test_cli_bad_utf8_exit_2(self):
        code, out, err = self._run_cli(["plan"], stdin_bytes=b"\xff\xfe{}")
        self.assertEqual(code, 2)
        self.assertEqual(out, "")
        self.assertEqual(json.loads(err)["error"]["code"], "JSON_INVALID")

    def test_cli_non_object_root_exit_2(self):
        code, out, err = self._run_cli(["plan"], stdin_bytes=b"[]")
        self.assertEqual(code, 2)
        self.assertEqual(out, "")
        self.assertEqual(json.loads(err)["error"]["code"], "JSON_INVALID")

    def test_cli_missing_input_file_exit_1(self):
        with tempfile.TemporaryDirectory() as directory:
            missing = Path(directory) / "missing.json"
            code, out, err = self._run_cli(["plan", "--input", str(missing)])
            self.assertEqual(code, 1)
            self.assertEqual(out, "")
            self.assertEqual(json.loads(err)["error"]["code"], "IO_ERROR")

    def test_cli_unwritable_output_exit_1(self):
        with tempfile.TemporaryDirectory() as directory:
            input_path = Path(directory) / "input.json"
            input_path.write_text(self._json_text(), encoding="utf-8")
            bad_output = Path(directory) / "no_such_dir" / "plan.json"
            code, out, err = self._run_cli(
                ["plan", "--input", str(input_path), "--output", str(bad_output)]
            )
            self.assertEqual(code, 1)
            self.assertEqual(out, "")
            self.assertEqual(json.loads(err)["error"]["code"], "IO_ERROR")

    def test_cli_oversized_input_exit_2(self):
        with tempfile.TemporaryDirectory() as directory:
            input_path = Path(directory) / "huge.json"
            input_path.write_bytes(b"{" + b" " * rp.MAX_INPUT_BYTES + b"}")
            code, out, err = self._run_cli(["plan", "--input", str(input_path)])
            self.assertEqual(code, 2)
            self.assertEqual(out, "")
            self.assertEqual(json.loads(err)["error"]["code"], "INPUT_TOO_LARGE")

    def test_cli_repeated_runs_identical_files(self):
        with tempfile.TemporaryDirectory() as directory:
            input_path = Path(directory) / "input.json"
            input_path.write_text(self._json_text(), encoding="utf-8")
            first = Path(directory) / "plan1.json"
            second = Path(directory) / "plan2.json"
            code1, _, _ = self._run_cli(
                ["plan", "--input", str(input_path), "--output", str(first)]
            )
            code2, _, _ = self._run_cli(
                ["plan", "--input", str(input_path), "--output", str(second)]
            )
            self.assertEqual((code1, code2), (0, 0))
            self.assertEqual(first.read_bytes(), second.read_bytes())

    def test_cli_argparse_errors_exit_2(self):
        for argv in ([], ["plan", "--unknown-flag"], ["bogus"]):
            with self.subTest(argv=argv):
                stdout = io.StringIO()
                stderr = io.StringIO()
                with (
                    redirect_stdout(stdout),
                    redirect_stderr(stderr),
                    self.assertRaises(SystemExit) as ctx,
                ):
                    rp.main(argv)
                self.assertEqual(ctx.exception.code, 2)
                self.assertEqual(stdout.getvalue(), "")
                self.assertNotEqual(stderr.getvalue(), "")


if __name__ == "__main__":
    unittest.main()
