"""QH-02B adversarial oracle-based contract tests for `agents/qualification.py`.

Pure Python stdlib (`unittest`, `fractions`, `mock`, `tempfile`). Every expected value is
derived independently from the source semantics and documented inline; production code is
never invoked to compute an expected value. Run from the repository root with:

    python -B -m unittest discover -s agents -p test_qualification_adversarial.py -v
"""

from __future__ import annotations

import itertools
import json
import math
import subprocess
import tempfile
import unittest
from fractions import Fraction
from pathlib import Path
from unittest import mock

import experiments
import qualification as qual


# ---------------------------------------------------------------------------
# Independent helpers / hand-derived oracles
# ---------------------------------------------------------------------------


def observation(index, start, end, label, feature=None):
    return qual.ObservationInterval(
        index=index,
        start_ms=start,
        end_ms=end,
        label_available_ms=label,
        feature_available_ms=feature,
    )


def disjoint_intervals(indices, *, start_step=1000, span=100, label_offset=100):
    """Intervals whose effective spans [start, max(end,label)] do not touch neighbours."""
    out = []
    for pos, index in enumerate(indices):
        start = pos * start_step
        out.append(observation(index, start, start + span, start + label_offset))
    return out


def half_up_oracle(turnover_p: int, bps: int) -> int:
    """Exact mathematical floor(turnover_p * bps / 10000 + 1/2) for non-negative ints."""
    value = Fraction(turnover_p * bps, 10_000)
    return (2 * value.numerator + value.denominator) // (2 * value.denominator)


def hand_cpcv_paths(n_groups: int, k_test_groups: int):
    combos = list(itertools.combinations(range(n_groups), k_test_groups))
    per_group = []
    for group in range(n_groups):
        per_group.append([idx for idx, combo in enumerate(combos) if group in combo])
    n_paths = (k_test_groups * math.comb(n_groups, k_test_groups)) // n_groups
    return tuple(
        tuple(per_group[group][path_idx] for group in range(n_groups))
        for path_idx in range(n_paths)
    )


def default_criteria():
    return {
        "min_sessions": 4,
        "min_trades": 4,
        "min_psr": 0.90,
        "min_dsr": 0.80,
        "max_pbo": 0.50,
        "require_positive_net": True,
        "require_positive_2x_cost_shock": True,
        "confidence_level": 0.95,
        "target_annualized_sr": 1.0,
    }


def make_spec_v2(criteria=None):
    return {
        "schema": 2,
        "candidate_id": "qh02b-cand",
        "instrument_id": "SYNTHETIC",
        "asset_class": "NSE_CASH_EQUITY",
        "currency": "INR",
        "data_classification": "TOP_OF_BOOK",
        "data_fidelity": "TOP_OF_BOOK",
        "decoder_version": "fixture-v1",
        "clock_precision": "REPORTED_MILLISECONDS",
        "sequence_capability": "UNAVAILABLE",
        "fee_policy": "lab-compatibility",
        "matcher_assumptions": "full-size fixture",
        "model_version": "frozen-lab",
        "quality_omissions": "synthetic, no live depth",
        "session_completeness": "synthetic bounded",
        "session_calendar_version": "synthetic-v1",
        "tick_p": 1,
        "lot_size_shares": 1,
        "price_scale": 100,
        "permission": {
            "classification": "SYNTHETIC",
            "allowed_use": "PRIVATE_OFFLINE_RESEARCH",
            "source": "generated fixture",
            "terms_sha256": "0" * 64,
        },
        "execution_mode": "SIMULATION_ONLY",
        "hypothesis": "QH-02B adversarial fixture",
        "strategy_id": "strat-qh02b",
        "strategy_version": "1.0.0",
        "validated_params": {"lookback": 5},
        "calibration_profile": "BASELINE",
        "cost_assumptions": {"brokerage_bps": 2.0, "stt_bps": 10.0},
        "git_revision": "c" * 40,
        "evaluation_criteria": default_criteria() if criteria is None else dict(criteria),
        "seed_schedule": {"master_seed": 20261219, "purposes": ["bootstrap", "partition"]},
    }


def make_session_rows(nets, *, fees_p=500, turnover_p=100_000, closed=2):
    return [
        {
            "date": f"2026-01-{i + 1:02d}",
            "flat": True,
            "closed": closed,
            "wins": closed if net > 0 else 0,
            "net_p": net,
            "fees_p": fees_p,
            "turnover_p": turnover_p,
            "locked": False,
            "is_gap": False,
        }
        for i, net in enumerate(nets)
    ]


def write_session_csv(folder: Path, name: str, day: int) -> None:
    folder.mkdir(parents=True, exist_ok=True)
    first_ms = day * 86_400_000
    (folder / name).write_text(
        "now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n"
        f"{first_ms},0,100,101,1,1\n",
        encoding="ascii",
    )


def register_completed_attempt(root, *, sessions, criteria=None):
    """Build a valid completed schema v2 validation attempt in an isolated temp tree."""
    root = Path(root)
    dev, val, hold, reg = (
        root / "development",
        root / "validation",
        root / "holdout",
        root / "registry",
    )
    for folder in (dev, val, hold):
        folder.mkdir(parents=True, exist_ok=True)
    for name, day in (("d1.csv", 1), ("d2.csv", 2), ("d3.csv", 3)):
        write_session_csv(dev, name, day)
    write_session_csv(val, "v.csv", 5)
    write_session_csv(hold, "h.csv", 7)
    engine = root / "fake_agents.exe"
    engine.write_bytes(b"FAKE_AGENTS_QH02B")
    code_file = root / "tracked_code.py"
    code_file.write_text("# qh02b fixture\n", encoding="utf-8")
    code_files = {"tracked_code.py": code_file}
    spec = make_spec_v2(criteria)
    attempt = experiments.register_experiment(
        spec, dev, val, hold, reg, "validation", engine_path=engine, code_files=code_files
    )
    logged_rows = [
        {
            "date": row["date"],
            "sha256": "1" * 64,
            "status": "COMPLETE",
            "net_p": row["net_p"],
        }
        for row in sessions
    ]

    def _eval(history, target, tick, on_session=None):
        if on_session is not None:
            for row in logged_rows:
                on_session(row)
        return {
            "mode": "SIMULATION_ONLY",
            "strategy_qualification": "UNQUALIFIED",
            "totals": {
                "agents": {"net_p": sum(r["net_p"] for r in logged_rows)},
                "baseline": {"net_p": 0},
            },
            "sessions": logged_rows,
            "engine_sha256": experiments.file_sha256(engine),
        }

    experiments.execute_attempt(
        attempt, dev, val, hold, evaluator=_eval, engine_path=engine, code_files=code_files
    )
    return {
        "dev": dev,
        "val": val,
        "hold": hold,
        "reg": reg,
        "engine": engine,
        "code_files": code_files,
        "attempt": attempt,
    }


def scripted_runner(responses):
    """Return a deterministic math runner keyed by the command verb."""

    def runner(commands):
        out = []
        for command in commands:
            verb = command.split(" ", 1)[0]
            if verb not in responses:
                raise AssertionError(f"unexpected math command: {command!r}")
            out.append(dict(responses[verb]))
        return out

    return runner


def forbidden_runner(commands):
    raise AssertionError(f"math runner must not be called: {commands!r}")


OK_BATCH1 = {
    "SHARPE": {"status": "OK", "value": 1.0},
    "SKEW": {"status": "OK", "value": 0.0},
    "RAW_KURT": {"status": "OK", "value": 3.0},
}

FULL_OK = {
    **OK_BATCH1,
    "PSR": {"status": "OK", "value": 0.95},
    "DSR": {"status": "OK", "value": 0.90},
    "MIN_TRL": {"status": "OK", "value": 2.0},
    "MIN_BTL": {"status": "OK", "value": 1000.0},
    "PBO": {
        "status": "OK_PBO",
        "pbo": 0.10,
        "prob_oos_loss": 0.10,
        "logit_mean": -1.0,
        "num_splits": 6,
    },
}


def completed_args(env):
    return {
        "development": env["dev"],
        "validation": env["val"],
        "holdout": env["hold"],
        "engine_path": env["engine"],
        "code_files": env["code_files"],
    }


# ---------------------------------------------------------------------------
# 1. Interval validation
# ---------------------------------------------------------------------------


class TestIntervalValidation(unittest.TestCase):
    def test_strict_order_and_valid_bounds_accepted(self):
        valid = [
            observation(0, 0, 10, 10, None),
            observation(4, 11, 20, 25, 11),
            observation(9, 100, 100, 100, 99),
        ]
        self.assertIsNone(qual.validate_chronological_intervals(valid))
        # Single observation is valid; label/end equality is inclusive.
        self.assertIsNone(qual.validate_chronological_intervals([observation(0, 5, 5, 5)]))

    def test_equal_or_descending_starts_and_bad_bounds_rejected(self):
        cases = (
            (
                [observation(0, 0, 10, 10), observation(1, 0, 5, 5)],
                "chronological",
            ),
            (
                [observation(0, 200, 250, 250), observation(1, 100, 150, 150)],
                "chronological",
            ),
            ([observation(0, 10, 9, 10)], "start_ms > end_ms"),
            ([observation(0, 10, 20, 9)], "label_available_ms precedes start_ms"),
        )
        for rows, pattern in cases:
            with self.subTest(pattern=pattern, rows=rows):
                with self.assertRaisesRegex(ValueError, pattern):
                    qual.validate_chronological_intervals(rows)

    def test_booleans_floats_and_non_finite_timestamps_rejected(self):
        rejected = (
            (observation(True, 0, 10, 10), "invalid interval index"),
            (observation(False, 0, 10, 10), "invalid interval index"),
            (observation(-1, 0, 10, 10), "invalid interval index"),
            (observation(0, True, 10, 10), "invalid interval timestamps"),
            (observation(0, 0, False, 10), "invalid interval timestamps"),
            (observation(0, 0.0, 10, 10), "invalid interval timestamps"),
            (observation(0, float("nan"), 10, 10), "invalid interval timestamps"),
            (observation(0, 0, float("inf"), 10), "invalid interval timestamps"),
            (observation(0, 0, 10, True), "invalid label_available_ms"),
            (observation(0, 0, 10, float("nan")), "invalid label_available_ms"),
            (observation(0, 0, 10, 10, True), "invalid feature_available_ms"),
            (observation(0, 0, 10, 10, float("inf")), "invalid feature_available_ms"),
        )
        for row, pattern in rejected:
            with self.subTest(row=row):
                with self.assertRaisesRegex(ValueError, pattern):
                    qual.validate_chronological_intervals([row])

    def test_empty_sequence_rejected_and_sharp_edges(self):
        with self.assertRaisesRegex(ValueError, "empty intervals"):
            qual.validate_chronological_intervals([])
        # Sharp edge (qualification.py:132-136): only start_ms is compared, so intervals
        # that overlap in [start, end] are accepted when the next start strictly increases.
        overlapping = [observation(0, 0, 100, 100), observation(1, 50, 150, 150)]
        self.assertIsNone(qual.validate_chronological_intervals(overlapping))
        # Sharp edge (qualification.py:123-125): negative timestamps are accepted by the
        # validator as long as ordering and inclusivity hold.
        negative = [observation(0, -20, -10, -10), observation(1, -5, 0, 0)]
        self.assertIsNone(qual.validate_chronological_intervals(negative))
        # Sharp edge (qualification.py:126-129): label may mature before end_ms.
        early_label = [observation(0, 0, 100, 50)]
        self.assertIsNone(qual.validate_chronological_intervals(early_label))


# ---------------------------------------------------------------------------
# 2. Walk-forward partitioning
# ---------------------------------------------------------------------------


class TestWalkForwardFolds(unittest.TestCase):
    def test_rolling_walk_forward_hand_windows_and_step_semantics(self):
        indexes = [10, 20, 30, 40, 50, 60, 70]
        ivs = disjoint_intervals(indexes)
        folds = qual.rolling_walk_forward(ivs, train_size=3, test_size=2, step=1)
        # n=7, train_end walks 3,4,5 => 3 folds; windows slide by one observation.
        self.assertEqual(
            [(f.fold_index, f.train_indices, f.test_indices) for f in folds],
            [
                (0, (10, 20, 30), (40, 50)),
                (1, (20, 30, 40), (50, 60)),
                (2, (30, 40, 50), (60, 70)),
            ],
        )
        for fold in folds:
            self.assertEqual(len(fold.train_indices), 3)
            self.assertEqual(len(fold.test_indices), 2)
            self.assertLess(max(fold.train_indices), min(fold.test_indices))
            self.assertFalse(set(fold.train_indices) & set(fold.test_indices))
            self.assertEqual(fold.purged_indices, ())
            self.assertEqual(fold.embargoed_indices, ())

        # Default step equals test_size: n=7, train=3, test=2 => train_end 3,5.
        default_step = qual.rolling_walk_forward(ivs, train_size=3, test_size=2)
        self.assertEqual(
            [(f.train_indices, f.test_indices) for f in default_step],
            [((10, 20, 30), (40, 50)), ((30, 40, 50), (60, 70))],
        )

        # step > test_size leaves gaps in test coverage: n=9, train=2, test=2, step=3.
        gap_ivs = disjoint_intervals(list(range(9)))
        gap_folds = qual.rolling_walk_forward(gap_ivs, train_size=2, test_size=2, step=3)
        self.assertEqual(
            [(f.train_indices, f.test_indices) for f in gap_folds],
            [((0, 1), (2, 3)), ((3, 4), (5, 6))],
        )

        # step < test_size makes test windows overlap across folds; within each fold
        # train still strictly precedes test (causal).
        overlap_ivs = disjoint_intervals(list(range(6)))
        overlap_folds = qual.rolling_walk_forward(
            overlap_ivs, train_size=2, test_size=3, step=1
        )
        self.assertEqual(
            [(f.train_indices, f.test_indices) for f in overlap_folds],
            [((0, 1), (2, 3, 4)), ((1, 2), (3, 4, 5))],
        )
        for fold in overlap_folds:
            self.assertLess(max(fold.train_indices), min(fold.test_indices))

    def test_expanding_walk_forward_hand_windows(self):
        indexes = [10, 20, 30, 40, 50, 60, 70]
        ivs = disjoint_intervals(indexes)
        folds = qual.expanding_walk_forward(ivs, min_train_size=2, test_size=2, step=2)
        # n=7, train_end 2,4 => 2 folds anchored at the first observation.
        self.assertEqual(
            [(f.fold_index, f.train_indices, f.test_indices) for f in folds],
            [
                (0, (10, 20), (30, 40)),
                (1, (10, 20, 30, 40), (50, 60)),
            ],
        )
        self.assertEqual(len(folds[0].train_indices), 2)
        self.assertEqual(len(folds[1].train_indices), 4)
        for fold in folds:
            self.assertEqual(fold.train_indices[0], 10)
            self.assertLess(max(fold.train_indices), min(fold.test_indices))

        # step=None uses test_size: n=8, min_train=3, test=2 => train_end 3,5.
        ivs8 = disjoint_intervals(list(range(8)))
        default_step = qual.expanding_walk_forward(ivs8, min_train_size=3, test_size=2)
        self.assertEqual(
            [(f.train_indices, f.test_indices) for f in default_step],
            [((0, 1, 2), (3, 4)), ((0, 1, 2, 3, 4), (5, 6))],
        )

    def test_walk_forward_rejects_invalid_parameters(self):
        ivs = disjoint_intervals(list(range(4)))
        for kwargs, pattern in (
            ({"train_size": 0, "test_size": 1}, "invalid train_size"),
            ({"train_size": -1, "test_size": 1}, "invalid train_size"),
            ({"train_size": True, "test_size": 1}, "invalid train_size"),
            ({"train_size": 1, "test_size": 0}, "invalid test_size"),
            ({"train_size": 1, "test_size": True}, "invalid test_size"),
            ({"train_size": 1, "test_size": 1, "step": 0}, "invalid step"),
            ({"train_size": 1, "test_size": 1, "step": False}, "invalid step"),
            ({"train_size": 3, "test_size": 2}, "insufficient intervals"),
        ):
            with self.subTest(kwargs=kwargs):
                with self.assertRaisesRegex(ValueError, pattern):
                    qual.rolling_walk_forward(ivs, **kwargs)
        for kwargs, pattern in (
            ({"min_train_size": 0, "test_size": 1}, "invalid min_train_size"),
            ({"min_train_size": True, "test_size": 1}, "invalid min_train_size"),
            ({"min_train_size": 1, "test_size": 0}, "invalid test_size"),
            ({"min_train_size": 1, "test_size": 1, "step": True}, "invalid step"),
            ({"min_train_size": 3, "test_size": 2}, "insufficient intervals"),
        ):
            with self.subTest(expanding=kwargs):
                with self.assertRaisesRegex(ValueError, pattern):
                    qual.expanding_walk_forward(ivs, **kwargs)
        # Validation of intervals happens before parameter checks.
        with self.assertRaisesRegex(ValueError, "empty intervals"):
            qual.rolling_walk_forward([], train_size=0, test_size=0)


# ---------------------------------------------------------------------------
# 3. Purged K-fold / purge builder / group partition
# ---------------------------------------------------------------------------


class TestPurgedKFold(unittest.TestCase):
    def test_partition_groups_hand_oracle(self):
        # divmod(n, g): first `rem` groups receive base+1 positions.
        self.assertEqual(qual._partition_groups(10, 3), [(0, 4), (4, 7), (7, 10)])
        self.assertEqual(qual._partition_groups(7, 3), [(0, 3), (3, 5), (5, 7)])
        self.assertEqual(qual._partition_groups(5, 5), [(0, 1), (1, 2), (2, 3), (3, 4), (4, 5)])
        self.assertEqual(qual._partition_groups(6, 2), [(0, 3), (3, 6)])
        self.assertEqual(qual._partition_groups(8, 3), [(0, 3), (3, 6), (6, 8)])

    def test_purged_k_fold_groups_and_exactly_one_test_membership(self):
        indexes = [10, 20, 30, 40, 50, 60, 70]
        ivs = disjoint_intervals(indexes)
        folds = qual.purged_k_fold(ivs, n_splits=3, purge_ms=0, embargo_ms=0)
        self.assertEqual(len(folds), 3)
        # Re-derive train from complement: groups are [(0,3),(3,5),(5,7)].
        expected = [
            (0, (40, 50, 60, 70), (10, 20, 30)),
            (1, (10, 20, 30, 60, 70), (40, 50)),
            (2, (10, 20, 30, 40, 50), (60, 70)),
        ]
        self.assertEqual(
            [(f.fold_index, f.train_indices, f.test_indices) for f in folds],
            expected,
        )
        seen_tests = []
        for fold in folds:
            self.assertFalse(set(fold.train_indices) & set(fold.test_indices))
            self.assertEqual(fold.purged_indices, ())
            self.assertEqual(fold.embargoed_indices, ())
            self.assertEqual(
                sorted(fold.train_indices + fold.test_indices + fold.purged_indices + fold.embargoed_indices),
                sorted(indexes),
            )
            seen_tests.extend(fold.test_indices)
        # Every sample appears in exactly one test fold.
        self.assertEqual(sorted(seen_tests), sorted(indexes))
        self.assertEqual(len(seen_tests), len(set(seen_tests)))

    def test_purge_builder_closed_windows_and_embargo_boundaries(self):
        # Purge lower boundary: purge window for test pos1 is [1000-100, 1050+100]=[900,1150].
        # pos0 effective end == 900 (inclusive purge_start) => purged.
        # pos2 starts at 1151 (purge_end+1) => train.
        case_a = [
            observation(0, 800, 850, 900),
            observation(1, 1000, 1050, 1050),
            observation(2, 1151, 1200, 1200),
        ]
        fold_a = qual._build_purged_fold(case_a, 0, [(1, 2)], purge_ms=100, embargo_ms=0)
        self.assertEqual(fold_a.test_indices, (1,))
        self.assertEqual(fold_a.purged_indices, (0,))
        self.assertEqual(fold_a.embargoed_indices, ())
        self.assertEqual(fold_a.train_indices, (2,))

        # pos0 effective end = purge_start - 1 = 899 => train.
        case_b = [
            observation(0, 700, 800, 899),
            observation(1, 1000, 1050, 1050),
            observation(2, 1151, 1200, 1200),
        ]
        fold_b = qual._build_purged_fold(case_b, 1, [(1, 2)], purge_ms=100, embargo_ms=0)
        self.assertEqual(fold_b.test_indices, (1,))
        self.assertEqual(fold_b.purged_indices, ())
        self.assertEqual(fold_b.train_indices, (0, 2))

        # test_end uses max(end_ms, label_available_ms): label matures at 2000, not 1050.
        horizon = [
            observation(0, 1500, 1600, 1600),
            observation(1, 1000, 1050, 2000),
            observation(2, 2001, 2100, 2100),
        ]
        fold_h = qual._build_purged_fold(horizon, 0, [(1, 2)], purge_ms=0, embargo_ms=0)
        self.assertEqual(fold_h.purged_indices, (0,))
        self.assertEqual(fold_h.train_indices, (2,))

        # Embargo: test_end == 100 with embargo 50 => window (100, 150] on iv_start.
        test_only = observation(0, 0, 100, 100)
        # start == test_end is in the closed purge window [0, 100] => purged, not embargoed.
        equal_start = [
            test_only,
            observation(1, 100, 100, 100),
            observation(2, 151, 151, 151),
        ]
        fold_equal = qual._build_purged_fold(equal_start, 0, [(0, 1)], 0, 50)
        self.assertEqual(fold_equal.test_indices, (0,))
        self.assertEqual(fold_equal.purged_indices, (1,))
        self.assertEqual(fold_equal.embargoed_indices, ())
        self.assertEqual(fold_equal.train_indices, (2,))

        # start == test_end + embargo (inclusive upper) => embargoed.
        upper_with_train = [
            test_only,
            observation(1, 150, 150, 150),
            observation(2, 151, 151, 151),
        ]
        fold_upper = qual._build_purged_fold(upper_with_train, 0, [(0, 1)], 0, 50)
        self.assertEqual(fold_upper.test_indices, (0,))
        self.assertEqual(fold_upper.purged_indices, ())
        self.assertEqual(fold_upper.embargoed_indices, (1,))
        self.assertEqual(fold_upper.train_indices, (2,))

        # Purge takes precedence over embargo when both match.
        both = [
            test_only,
            observation(1, 120, 120, 120),
            observation(2, 300, 300, 300),
        ]
        # With purge=0 the row at 120 is only inside the embargo (100, 150].
        fold_embargo = qual._build_purged_fold(both, 0, [(0, 1)], 0, 50)
        self.assertEqual(fold_embargo.purged_indices, ())
        self.assertEqual(fold_embargo.embargoed_indices, (1,))
        self.assertEqual(fold_embargo.train_indices, (2,))
        # With purge=100 the purge window expands to [-100, 200] and wins.
        fold_purged = qual._build_purged_fold(both, 0, [(0, 1)], 100, 50)
        self.assertEqual(fold_purged.purged_indices, (1,))
        self.assertEqual(fold_purged.embargoed_indices, ())
        self.assertEqual(fold_purged.train_indices, (2,))

    def test_purged_k_fold_rejects_invalid_arguments(self):
        ivs = disjoint_intervals(list(range(4)))
        for splits, pattern in (
            (1, "invalid n_splits"),
            (0, "invalid n_splits"),
            (-2, "invalid n_splits"),
            (5, "invalid n_splits"),
            (True, "invalid n_splits"),
            (2.0, "invalid n_splits"),
        ):
            with self.subTest(n_splits=splits):
                with self.assertRaisesRegex(ValueError, pattern):
                    qual.purged_k_fold(ivs, n_splits=splits)
        for kwargs, pattern in (
            ({"n_splits": 2, "purge_ms": -1}, "invalid purge_ms"),
            ({"n_splits": 2, "purge_ms": True}, "invalid purge_ms"),
            ({"n_splits": 2, "embargo_ms": -1}, "invalid embargo_ms"),
            ({"n_splits": 2, "embargo_ms": True}, "invalid embargo_ms"),
        ):
            with self.subTest(kwargs=kwargs):
                with self.assertRaisesRegex(ValueError, pattern):
                    qual.purged_k_fold(ivs, **kwargs)
        with self.assertRaisesRegex(ValueError, "empty test fold"):
            qual._build_purged_fold(ivs, 3, [(1, 1)], 0, 0)
        with self.assertRaisesRegex(ValueError, "empty test fold"):
            qual._build_purged_fold(ivs, 3, [], 0, 0)
        with self.assertRaisesRegex(ValueError, "empty train fold"):
            # Purging all non-test rows leaves an empty training fold.
            qual._build_purged_fold(
                [observation(0, 0, 100, 100), observation(1, 200, 300, 300)],
                4,
                [(0, 1)],
                500,
                0,
            )


# ---------------------------------------------------------------------------
# 4. CPCV combinatorics, path reconstruction, lazy fold generation
# ---------------------------------------------------------------------------


class TestCPCV(unittest.TestCase):
    def test_combinatorial_counts_match_math_comb_oracle(self):
        cases = (
            (6, 2, 15, 5),
            (6, 3, 20, 10),
            (5, 2, 10, 4),
            (4, 1, 4, 1),
            (4, 3, 4, 3),
            (7, 2, 21, 6),
            (8, 4, 70, 35),
            (10, 5, 252, 126),
        )
        for n_groups, k, combos, paths in cases:
            with self.subTest(n_groups=n_groups, k=k):
                self.assertEqual(
                    qual.cpcv_combination_count(n_groups, k),
                    math.comb(n_groups, k),
                )
                self.assertEqual(qual.cpcv_combination_count(n_groups, k), combos)
                # Hand formula: paths = k * C(N, k) // N.
                self.assertEqual(
                    qual.cpcv_path_count(n_groups, k),
                    (k * math.comb(n_groups, k)) // n_groups,
                )
                self.assertEqual(qual.cpcv_path_count(n_groups, k), paths)

        for args, pattern in (
            ((1, 1), "invalid n_groups"),
            ((0, 1), "invalid n_groups"),
            ((-2, 1), "invalid n_groups"),
            ((True, 1), "invalid n_groups"),
            ((4, 0), "invalid k_test_groups"),
            ((4, -1), "invalid k_test_groups"),
            ((4, 4), "invalid k_test_groups"),
            ((4, 5), "invalid k_test_groups"),
            ((4, True), "invalid k_test_groups"),
            ((4, 1.0), "invalid k_test_groups"),
        ):
            with self.subTest(args=args):
                with self.assertRaisesRegex(ValueError, pattern):
                    qual.cpcv_combination_count(*args)
                with self.assertRaisesRegex(ValueError, pattern):
                    qual.cpcv_path_count(*args)

    def test_reconstruct_cpcv_paths_hand_oracle_and_bijection(self):
        # Independent hand matrices: combinations in itertools order.
        # (4,2) combos: 0:(0,1) 1:(0,2) 2:(0,3) 3:(1,2) 4:(1,3) 5:(2,3)
        # group splits -> g0:[0,1,2] g1:[0,3,4] g2:[1,3,5] g3:[2,4,5]
        self.assertEqual(
            qual.reconstruct_cpcv_paths(4, 2),
            ((0, 0, 1, 2), (1, 3, 3, 4), (2, 4, 5, 5)),
        )
        # (6,2) canonical matrix verified row by row from itertools.combinations(range(6),2).
        self.assertEqual(
            qual.reconstruct_cpcv_paths(6, 2),
            (
                (0, 0, 1, 2, 3, 4),
                (1, 5, 5, 6, 7, 8),
                (2, 6, 9, 9, 10, 11),
                (3, 7, 10, 12, 12, 13),
                (4, 8, 11, 13, 14, 14),
            ),
        )
        self.assertEqual(qual.reconstruct_cpcv_paths(5, 1), ((0, 1, 2, 3, 4),))
        self.assertEqual(qual.reconstruct_cpcv_paths(4, 1), ((0, 1, 2, 3),))

        for n_groups in range(2, 8):
            for k in range(1, n_groups):
                with self.subTest(n_groups=n_groups, k=k):
                    combos = list(itertools.combinations(range(n_groups), k))
                    paths = qual.reconstruct_cpcv_paths(n_groups, k)
                    expected = hand_cpcv_paths(n_groups, k)
                    self.assertEqual(paths, expected)
                    self.assertEqual(len(paths), qual.cpcv_path_count(n_groups, k))
                    split_counts = [0] * len(combos)
                    for path in paths:
                        self.assertEqual(len(path), n_groups)
                        for group_idx, split_idx in enumerate(path):
                            self.assertIn(group_idx, combos[split_idx])
                            split_counts[split_idx] += 1
                    # Every (split, held-out group) incidence appears exactly once.
                    self.assertEqual(split_counts, [k] * len(combos))

        with self.assertRaisesRegex(ValueError, "invalid max_combinations"):
            qual.reconstruct_cpcv_paths(4, 2, max_combinations=0)
        with self.assertRaisesRegex(ValueError, "invalid max_combinations"):
            qual.reconstruct_cpcv_paths(4, 2, max_combinations=True)
        with self.assertRaisesRegex(ValueError, "combination bound exceeded"):
            qual.reconstruct_cpcv_paths(4, 2, max_combinations=5)
        self.assertEqual(
            qual.reconstruct_cpcv_paths(4, 2, max_combinations=6),
            hand_cpcv_paths(4, 2),
        )

    def test_iter_cpcv_fold_ranges_and_rejections(self):
        indexes = [100, 200, 300, 400, 500, 600, 700, 800]
        ivs = disjoint_intervals(indexes)
        generator = qual.iter_cpcv(ivs, n_groups=4, k_test_groups=2, purge_ms=0, embargo_ms=0)
        # iter_cpcv is a generator: validation is deferred until first iteration.
        self.assertTrue(hasattr(generator, "__next__"))
        folds = list(generator)
        # Groups of 8 into 4: [(0,2),(2,4),(4,6),(6,8)]; combos order (0,1),(0,2),
        # (0,3),(1,2),(1,3),(2,3).
        expected = [
            (0, (500, 600, 700, 800), (100, 200, 300, 400)),
            (1, (300, 400, 700, 800), (100, 200, 500, 600)),
            (2, (300, 400, 500, 600), (100, 200, 700, 800)),
            (3, (100, 200, 700, 800), (300, 400, 500, 600)),
            (4, (100, 200, 500, 600), (300, 400, 700, 800)),
            (5, (100, 200, 300, 400), (500, 600, 700, 800)),
        ]
        self.assertEqual(
            [(f.fold_index, f.train_indices, f.test_indices) for f in folds],
            expected,
        )
        test_counts = {index: 0 for index in indexes}
        for fold in folds:
            self.assertEqual(len(fold.test_indices), 4)
            self.assertFalse(set(fold.train_indices) & set(fold.test_indices))
            self.assertEqual(list(fold.test_indices), sorted(fold.test_indices))
            for index in fold.test_indices:
                test_counts[index] += 1
        # Each sample is tested in C(n_groups - 1, k - 1) = C(3,1) = 3 splits.
        self.assertEqual(test_counts, {index: 3 for index in indexes})

        # Generator defers errors until iteration.
        lazy_invalid = qual.iter_cpcv(ivs, n_groups=1, k_test_groups=1)
        with self.assertRaisesRegex(ValueError, "invalid n_groups"):
            next(lazy_invalid)
        for kwargs, pattern in (
            ({"n_groups": 9, "k_test_groups": 1}, "n_groups exceeds interval count"),
            ({"n_groups": 4, "k_test_groups": 0}, "invalid k_test_groups"),
            ({"n_groups": 4, "k_test_groups": 4}, "invalid k_test_groups"),
            ({"n_groups": 4, "k_test_groups": True}, "invalid k_test_groups"),
            ({"n_groups": 4, "k_test_groups": 2, "purge_ms": -1}, "invalid purge_ms"),
            ({"n_groups": 4, "k_test_groups": 2, "purge_ms": True}, "invalid purge_ms"),
            ({"n_groups": 4, "k_test_groups": 2, "embargo_ms": -1}, "invalid embargo_ms"),
            ({"n_groups": 4, "k_test_groups": 2, "embargo_ms": True}, "invalid embargo_ms"),
            ({"n_groups": 4, "k_test_groups": 2, "max_combinations": 0}, "invalid max_combinations"),
            ({"n_groups": 4, "k_test_groups": 2, "max_combinations": True}, "invalid max_combinations"),
            ({"n_groups": 4, "k_test_groups": 2, "max_combinations": 5}, "combination bound exceeded"),
        ):
            with self.subTest(kwargs=kwargs):
                with self.assertRaisesRegex(ValueError, pattern):
                    list(qual.iter_cpcv(ivs, **kwargs))
        self.assertEqual(
            len(list(qual.iter_cpcv(ivs, n_groups=4, k_test_groups=2, max_combinations=6))),
            6,
        )


# ---------------------------------------------------------------------------
# 5. Availability / leakage validators
# ---------------------------------------------------------------------------


class TestAvailabilityValidators(unittest.TestCase):
    def test_feature_and_label_availability_boundaries(self):
        self.assertIsNone(qual.validate_feature_availability([], []))
        self.assertIsNone(qual.validate_feature_availability([1000, 2000], [1000, 2000]))
        self.assertIsNone(qual.validate_feature_availability([0, 1999], [1000, 2000]))
        with self.assertRaisesRegex(ValueError, "feature/decision length mismatch"):
            qual.validate_feature_availability([1], [1, 2])
        with self.assertRaisesRegex(ValueError, "feature leakage at index 1"):
            qual.validate_feature_availability([1000, 2001], [1000, 2000])
        for avail, dec in ((True, 1), (1, False), (1.0, 2), (float("nan"), 2), ("1", 2)):
            with self.subTest(avail=avail, dec=dec):
                with self.assertRaisesRegex(ValueError, "timestamps must be integers"):
                    qual.validate_feature_availability([avail], [dec])

        self.assertIsNone(qual.validate_label_availability([], cutoff_ms=10))
        self.assertIsNone(qual.validate_label_availability([0, 10], cutoff_ms=10))
        with self.assertRaisesRegex(ValueError, "label leakage at index 1"):
            qual.validate_label_availability([10, 11], cutoff_ms=10)
        with self.assertRaisesRegex(ValueError, "cutoff_ms must be integer"):
            qual.validate_label_availability([], cutoff_ms=True)
        for bad in (True, 1.0, float("inf"), "1"):
            with self.subTest(bad=bad):
                with self.assertRaisesRegex(ValueError, "label timestamp must be integer"):
                    qual.validate_label_availability([bad], cutoff_ms=10)

    def test_warmup_preprocessing_and_parameter_selection(self):
        self.assertIsNone(
            qual.validate_warmup_boundary(warmup_count=5, available_history_count=5)
        )
        self.assertIsNone(
            qual.validate_warmup_boundary(warmup_count=0, available_history_count=0)
        )
        self.assertIsNone(
            qual.validate_warmup_boundary(
                warmup_count=5, available_history_count=10, future_rows_used=0
            )
        )
        with self.assertRaisesRegex(ValueError, "insufficient warmup history: need 10, have 5"):
            qual.validate_warmup_boundary(warmup_count=10, available_history_count=5)
        with self.assertRaisesRegex(ValueError, "future warmup rows used: 1"):
            qual.validate_warmup_boundary(
                warmup_count=5, available_history_count=10, future_rows_used=1
            )
        # The future-rows check runs before the history-sufficiency check.
        with self.assertRaisesRegex(ValueError, "future warmup rows used: 2"):
            qual.validate_warmup_boundary(
                warmup_count=10, available_history_count=0, future_rows_used=2
            )
        for kwargs, pattern in (
            ({"warmup_count": -1, "available_history_count": 0}, "invalid warmup_count"),
            ({"warmup_count": True, "available_history_count": 0}, "invalid warmup_count"),
            ({"warmup_count": 0, "available_history_count": -1}, "invalid available_history_count"),
            ({"warmup_count": 0, "available_history_count": False}, "invalid available_history_count"),
            ({"warmup_count": 0, "available_history_count": 0, "future_rows_used": -1}, "invalid future_rows_used"),
            ({"warmup_count": 0, "available_history_count": 0, "future_rows_used": True}, "invalid future_rows_used"),
        ):
            with self.subTest(kwargs=kwargs):
                with self.assertRaisesRegex(ValueError, pattern):
                    qual.validate_warmup_boundary(**kwargs)

        self.assertIsNone(qual.validate_preprocessing_fit([], train_end_ms=0))
        self.assertIsNone(qual.validate_preprocessing_fit([0, 5000], train_end_ms=5000))
        with self.assertRaisesRegex(ValueError, "preprocessing leakage at index 1: 5001 > 5000"):
            qual.validate_preprocessing_fit([0, 5001], train_end_ms=5000)
        with self.assertRaisesRegex(ValueError, "train_end_ms must be integer"):
            qual.validate_preprocessing_fit([], train_end_ms=True)
        for bad in (True, 1.0, float("nan"), "1"):
            with self.subTest(fit=bad):
                with self.assertRaisesRegex(ValueError, "fit timestamp must be integer"):
                    qual.validate_preprocessing_fit([bad], train_end_ms=10)

        self.assertIsNone(qual.validate_parameter_selection([]))
        self.assertIsNone(
            qual.validate_parameter_selection(
                ["development", "train", "validation", " Validation ", "\tTRAIN\n"]
            )
        )
        for split in ("test", "holdout", "", "dev", "validation-test", None, 1):
            with self.subTest(split=split):
                with self.assertRaisesRegex(ValueError, "unauthorized parameter selection"):
                    qual.validate_parameter_selection([split])
        # A bare string is iterated character-by-character and fails closed.
        with self.assertRaisesRegex(ValueError, "parameter selection on split 't'"):
            qual.validate_parameter_selection("train")


# ---------------------------------------------------------------------------
# 6. Holdout registry single-touch
# ---------------------------------------------------------------------------


class TestHoldoutRegistry(unittest.TestCase):
    def _write_attempt(self, registry: Path, name: str, payload=None, raw=None):
        attempt = registry / name
        attempt.mkdir(parents=True)
        manifest = attempt / "manifest.json"
        if raw is not None:
            manifest.write_text(raw, encoding="utf-8")
        else:
            manifest.write_text(json.dumps(payload), encoding="utf-8")
        return attempt

    def test_single_touch_holdout_registry_accepts_and_rejects(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            counter = itertools.count()

            def fresh_registry():
                path = root / f"registry-{next(counter)}"
                path.mkdir()
                return path

            def holdout_payload(rows, stage="holdout"):
                return {
                    "schema": 2,
                    "stage": stage,
                    "identity": {"splits": {"holdout": rows}},
                }

            # Fresh registry: unique holdout hashes accepted; non-holdout stages ignored.
            registry = fresh_registry()
            self._write_attempt(
                registry,
                "attempt-000001",
                holdout_payload([{"date": "2026-01-01", "sha256": "a" * 64}]),
            )
            self._write_attempt(
                registry,
                "attempt-000002",
                holdout_payload([{"date": "2026-01-01", "sha256": "a" * 64}], stage="validation"),
            )
            self._write_attempt(
                registry,
                "attempt-000003",
                holdout_payload(
                    [
                        {"date": "2026-01-02", "sha256": "b" * 64},
                        {"date": "2026-01-03", "sha256": "c" * 64},
                    ]
                ),
            )
            self.assertIsNone(qual.check_single_touch_holdout_registry(registry))

            # Duplicate holdout hash across two holdout attempts rejected.
            registry = fresh_registry()
            self._write_attempt(
                registry,
                "attempt-000001",
                holdout_payload([{"date": "2026-01-01", "sha256": "a" * 64}]),
            )
            self._write_attempt(
                registry,
                "attempt-000002",
                holdout_payload([{"date": "2026-01-02", "sha256": "a" * 64}]),
            )
            with self.assertRaisesRegex(ValueError, "accessed multiple times"):
                qual.check_single_touch_holdout_registry(registry)

            # Duplicate hash within a single holdout attempt is also rejected.
            registry = fresh_registry()
            self._write_attempt(
                registry,
                "attempt-000001",
                holdout_payload(
                    [
                        {"date": "2026-01-01", "sha256": "d" * 64},
                        {"date": "2026-01-02", "sha256": "d" * 64},
                    ]
                ),
            )
            with self.assertRaisesRegex(ValueError, "accessed multiple times"):
                qual.check_single_touch_holdout_registry(registry)

            # Missing holdout rows / missing sha256 rejected.
            for rows, pattern in (
                ([], "missing split hashes"),
                ("absent", "missing split hashes"),
                ([{"date": "2026-01-01"}], "missing sha256"),
                ([{"date": "2026-01-01", "sha256": ""}], "missing sha256"),
                ([{"date": "2026-01-01", "sha256": 123}], "missing sha256"),
            ):
                with self.subTest(rows=rows):
                    registry = fresh_registry()
                    if rows == "absent":
                        payload = {"schema": 2, "stage": "holdout", "identity": {"splits": {}}}
                    else:
                        payload = holdout_payload(rows)
                    self._write_attempt(registry, "attempt-000001", payload)
                    with self.assertRaisesRegex(ValueError, pattern):
                        qual.check_single_touch_holdout_registry(registry)

            # Malformed JSON manifest propagates as JSONDecodeError (ValueError).
            registry = fresh_registry()
            self._write_attempt(registry, "attempt-000001", raw="{not valid json")
            with self.assertRaises(ValueError):
                qual.check_single_touch_holdout_registry(registry)

            # Non-finite JSON constants are rejected by experiments.read_json.
            registry = fresh_registry()
            self._write_attempt(
                registry,
                "attempt-000001",
                raw='{"schema":2,"stage":"holdout","identity":{"splits":{"holdout":NaN}}}',
            )
            with self.assertRaisesRegex(ValueError, "non-finite JSON constant"):
                qual.check_single_touch_holdout_registry(registry)

            # Non-directory registry entry is rejected.
            registry = fresh_registry()
            (registry / "attempt-000001").write_text("not a directory", encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "invalid registry attempt path"):
                qual.check_single_touch_holdout_registry(registry)

            # Sharp edge (qualification.py:424-425): a non-object holdout row raises
            # AttributeError instead of a fail-closed ValueError.
            registry = fresh_registry()
            self._write_attempt(
                registry,
                "attempt-000001",
                holdout_payload(["not-an-object"]),
            )
            with self.assertRaises(AttributeError):
                qual.check_single_touch_holdout_registry(registry)


# ---------------------------------------------------------------------------
# 7. Paise half-up rounding and cost sensitivity
# ---------------------------------------------------------------------------


class TestCostSensitivity(unittest.TestCase):
    def test_bps_paise_half_up_ties_extremes_and_fraction_oracle(self):
        explicit = (
            (0, 5000, 0),
            (1, 5000, 1),      # 0.5 paise rounds half up to 1
            (1, 4999, 0),      # 0.4999 paise rounds down
            (3, 5000, 2),      # 1.5 -> 2
            (2, 2500, 1),      # 5000/10000 = 0.5 -> 1
            (4999, 1, 0),
            (5000, 1, 1),      # 0.5 -> 1
            (5001, 1, 1),
            (9999, 1, 1),
            (100_000, 50, 500),
            (100_000, 25, 250),
            (50_000, 25, 125),
            (150_000, 10, 150),
            (15_000, 3, 5),    # 45000/10000 = 4.5 -> 5
            (14_999, 3, 4),
        )
        for turnover, bps, expected in explicit:
            with self.subTest(turnover=turnover, bps=bps):
                actual = qual._bps_paise_half_up(turnover, bps)
                self.assertIs(type(actual), int)
                self.assertEqual(actual, expected)
                self.assertEqual(actual, half_up_oracle(turnover, bps))

        # Cross-check the exact Fraction half-up oracle across a deterministic grid.
        turnovers = (0, 1, 2, 3, 7, 49, 50, 51, 99, 100, 101, 9_999, 10_000, 12_345, 100_000, 250_000)
        bps_values = (0, 1, 2, 3, 5, 10, 25, 49, 50, 100, 4999, 5000, 150_000)
        for turnover in turnovers:
            for bps in bps_values:
                self.assertEqual(
                    qual._bps_paise_half_up(turnover, bps),
                    half_up_oracle(turnover, bps),
                )

        # Overflow-scale integers stay exact Python ints with no float drift.
        huge = 10**30
        self.assertEqual(qual._bps_paise_half_up(huge, 50), 5 * 10**27)
        self.assertEqual(qual._bps_paise_half_up(huge, 25), 25 * 10**26)
        self.assertEqual(qual._bps_paise_half_up(huge, 150_000), 15 * huge)
        self.assertEqual(half_up_oracle(huge, 150_000), 15 * huge)

    def test_evaluate_cost_sensitivity_hand_oracle_and_no_double_count(self):
        sessions = [
            {"net_p": 10_000, "fees_p": 400, "turnover_p": 100_000, "is_gap": True},
            {"net_p": 5_000, "fees_p": 100, "turnover_p": 50_000, "is_gap": False},
        ]
        expected_keys = {
            "calibration_profile",
            "calibration_status",
            "observation_kind",
            "fidelity",
            "cost_basis",
            "reported_total_p",
            "modeled_fees_p",
            "total_turnover_p",
            "extra_shock_deducted_p",
            "modeled_gap_cost_p",
            "modeled_spread_fallback_p",
            "modeled_impact_drag_p",
            "baseline_net_p",
            "stressed_profile_net_p",
            "double_cost_shock_net_p",
            "costs_doubled",
        }

        # STRESSED / OHLCV / NET hand-derived:
        # reported=15000 fees=500 turnover=150000
        # gap=half_up(100000,50)=500; fallback=half_up(100000,25)+half_up(50000,25)=375
        # impact=(100000*15+50000)//100000 + (50000*15+50000)//100000 = 15+8=23
        stressed = qual.evaluate_cost_sensitivity(
            sessions, "STRESSED", fidelity="OHLCV", cost_basis="NET"
        )
        self.assertEqual(set(stressed), expected_keys)
        self.assertEqual(stressed["calibration_profile"], "STRESSED")
        self.assertEqual(stressed["calibration_status"], "UNCALIBRATED")
        self.assertEqual(stressed["observation_kind"], "ESTIMATED")
        self.assertEqual(stressed["fidelity"], "OHLCV")
        self.assertEqual(stressed["cost_basis"], "NET")
        self.assertEqual(stressed["reported_total_p"], 15_000)
        self.assertEqual(stressed["modeled_fees_p"], 500)
        self.assertEqual(stressed["total_turnover_p"], 150_000)
        self.assertEqual(stressed["extra_shock_deducted_p"], 500)
        self.assertEqual(stressed["modeled_gap_cost_p"], 500)
        self.assertEqual(stressed["modeled_spread_fallback_p"], 375)
        self.assertEqual(stressed["modeled_impact_drag_p"], 23)
        self.assertEqual(stressed["baseline_net_p"], 15_000)
        self.assertEqual(stressed["stressed_profile_net_p"], 14_102)
        self.assertEqual(stressed["double_cost_shock_net_p"], 14_500)
        self.assertEqual(stressed["costs_doubled"], ["modeled_fees_p"])

        # BASELINE / TOP_OF_BOOK / NET: gap=0, no fallback, impact=(5)+(3)=8.
        baseline = qual.evaluate_cost_sensitivity(
            sessions, "BASELINE", fidelity="TOP_OF_BOOK", cost_basis="NET"
        )
        self.assertEqual(baseline["modeled_gap_cost_p"], 0)
        self.assertEqual(baseline["modeled_spread_fallback_p"], 0)
        self.assertEqual(baseline["modeled_impact_drag_p"], 8)
        self.assertEqual(baseline["baseline_net_p"], 15_000)
        self.assertEqual(baseline["stressed_profile_net_p"], 14_992)
        self.assertEqual(baseline["double_cost_shock_net_p"], 14_500)
        self.assertEqual(baseline["extra_shock_deducted_p"], 500)
        # Defaults equal explicit TOP_OF_BOOK/NET.
        defaulted = qual.evaluate_cost_sensitivity(sessions, "BASELINE")
        self.assertEqual(defaulted, baseline)

        # CONSERVATIVE / TOP_OF_BOOK / NET: gap=half_up(100000,10)=100; impact 8+4=12.
        conservative = qual.evaluate_cost_sensitivity(
            sessions, "CONSERVATIVE", fidelity="TOP_OF_BOOK", cost_basis="NET"
        )
        self.assertEqual(conservative["modeled_gap_cost_p"], 100)
        self.assertEqual(conservative["modeled_impact_drag_p"], 12)
        self.assertEqual(conservative["stressed_profile_net_p"], 14_888)

        # STRESSED / TOP_OF_BOOK / NET: gap 500, impact 15+8=23 => 14477.
        stressed_top = qual.evaluate_cost_sensitivity(
            sessions, "STRESSED", fidelity="TOP_OF_BOOK", cost_basis="NET"
        )
        self.assertEqual(stressed_top["modeled_gap_cost_p"], 500)
        self.assertEqual(stressed_top["modeled_impact_drag_p"], 23)
        self.assertEqual(stressed_top["stressed_profile_net_p"], 14_477)
        self.assertGreater(baseline["stressed_profile_net_p"], conservative["stressed_profile_net_p"])
        self.assertGreater(conservative["stressed_profile_net_p"], stressed_top["stressed_profile_net_p"])
        self.assertGreater(stressed_top["stressed_profile_net_p"], stressed["stressed_profile_net_p"])

        # CONSERVATIVE / TOP_OF_BOOK / GROSS:
        # baseline=15000-500=14500; double=15000-1000=14000; extra=1000
        # gap=100; impact 8+4=12; stressed=14500-100-12=14388.
        gross = qual.evaluate_cost_sensitivity(
            sessions, "CONSERVATIVE", fidelity="TOP_OF_BOOK", cost_basis="GROSS"
        )
        self.assertEqual(gross["baseline_net_p"], 14_500)
        self.assertEqual(gross["double_cost_shock_net_p"], 14_000)
        self.assertEqual(gross["extra_shock_deducted_p"], 1_000)
        self.assertEqual(gross["modeled_gap_cost_p"], 100)
        self.assertEqual(gross["modeled_impact_drag_p"], 12)
        self.assertEqual(gross["stressed_profile_net_p"], 14_388)
        # NET/GROSS no-double-count identities.
        for net_view, gross_view in ((baseline, gross), (stressed, gross)):
            self.assertEqual(
                net_view["baseline_net_p"] - net_view["double_cost_shock_net_p"],
                net_view["extra_shock_deducted_p"],
            )
        self.assertEqual(gross["baseline_net_p"] - gross["double_cost_shock_net_p"], 500)
        self.assertEqual(gross["extra_shock_deducted_p"], 2 * gross["modeled_fees_p"])

        # Lowercase fidelity is normalized to OHLCV and applies fallback.
        lowered = qual.evaluate_cost_sensitivity(
            sessions, "STRESSED", fidelity="ohlcv", cost_basis="NET"
        )
        self.assertEqual(lowered["fidelity"], "OHLCV")
        self.assertEqual(lowered, stressed)

        # Missing optional keys default to zero; impact/gap/fallback stay zero.
        minimal = qual.evaluate_cost_sensitivity(
            [{"net_p": 100}], "STRESSED", fidelity="OHLCV", cost_basis="NET"
        )
        self.assertEqual(minimal["reported_total_p"], 100)
        self.assertEqual(minimal["modeled_fees_p"], 0)
        self.assertEqual(minimal["total_turnover_p"], 0)
        self.assertEqual(minimal["modeled_gap_cost_p"], 0)
        self.assertEqual(minimal["modeled_spread_fallback_p"], 0)
        self.assertEqual(minimal["modeled_impact_drag_p"], 0)
        self.assertEqual(minimal["baseline_net_p"], 100)
        self.assertEqual(minimal["stressed_profile_net_p"], 100)
        self.assertEqual(minimal["double_cost_shock_net_p"], 100)

        # Empty session list returns zero totals without error.
        empty = qual.evaluate_cost_sensitivity([], "STRESSED", fidelity="OHLCV", cost_basis="GROSS")
        self.assertEqual(empty["reported_total_p"], 0)
        self.assertEqual(empty["baseline_net_p"], 0)
        self.assertEqual(empty["double_cost_shock_net_p"], 0)
        self.assertEqual(empty["stressed_profile_net_p"], 0)

        # Overflow-scale integer session arithmetic stays exact.
        huge = 10**30
        huge_result = qual.evaluate_cost_sensitivity(
            [{"net_p": huge, "fees_p": 10**29, "turnover_p": huge, "is_gap": True}],
            "STRESSED",
            fidelity="OHLCV",
            cost_basis="NET",
        )
        self.assertEqual(huge_result["modeled_gap_cost_p"], 5 * 10**27)
        self.assertEqual(huge_result["modeled_spread_fallback_p"], 25 * 10**26)
        self.assertEqual(huge_result["modeled_impact_drag_p"], 15 * 10**25)
        self.assertEqual(huge_result["baseline_net_p"], huge)
        self.assertEqual(huge_result["double_cost_shock_net_p"], 9 * 10**29)
        self.assertEqual(
            huge_result["stressed_profile_net_p"],
            huge - 5 * 10**27 - 25 * 10**26 - 15 * 10**25,
        )
        for value in huge_result.values():
            if isinstance(value, int):
                self.assertIs(type(value), int)

    def test_evaluate_cost_sensitivity_fail_closed(self):
        sessions = [{"net_p": 100}]
        for profile in ("AGGRESSIVE", "baseline", ""):
            with self.subTest(profile=profile):
                with self.assertRaisesRegex(ValueError, "unknown calibration profile"):
                    qual.evaluate_cost_sensitivity(sessions, profile)
        for basis in ("net", "CASH", "", None):
            with self.subTest(basis=basis):
                with self.assertRaisesRegex(ValueError, "unsupported cost_basis"):
                    qual.evaluate_cost_sensitivity(sessions, "BASELINE", cost_basis=basis)
        for fidelity in ("TOB", "", None, 123):
            with self.subTest(fidelity=fidelity):
                with self.assertRaisesRegex(ValueError, "unsupported fidelity"):
                    qual.evaluate_cost_sensitivity(sessions, "BASELINE", fidelity=fidelity)

        row_cases = (
            (["not-a-dict"], ValueError, "session row must be an object"),
            ({"fees_p": 0}, KeyError, None),
            ({"net_p": 1.0}, ValueError, "net_p must be integer paise"),
            ({"net_p": True}, ValueError, "net_p must be integer paise"),
            ({"net_p": 1, "fees_p": -1}, ValueError, "fees_p must be non-negative integer paise"),
            ({"net_p": 1, "fees_p": True}, ValueError, "fees_p must be non-negative integer paise"),
            ({"net_p": 1, "fees_p": 1.0}, ValueError, "fees_p must be non-negative integer paise"),
            ({"net_p": 1, "turnover_p": -1}, ValueError, "turnover_p must be non-negative integer paise"),
            ({"net_p": 1, "turnover_p": True}, ValueError, "turnover_p must be non-negative integer paise"),
            ({"net_p": 1, "turnover_p": 1.0}, ValueError, "turnover_p must be non-negative integer paise"),
            ({"net_p": 1, "is_gap": 1}, ValueError, "session is_gap must be bool"),
            ({"net_p": 1, "is_gap": None}, ValueError, "session is_gap must be bool"),
            ({"net_p": 1, "is_gap": "false"}, ValueError, "session is_gap must be bool"),
        )
        for row, exc, pattern in row_cases:
            with self.subTest(row=row):
                if pattern is None:
                    with self.assertRaises(exc):
                        qual.evaluate_cost_sensitivity([row], "BASELINE")
                else:
                    with self.assertRaisesRegex(exc, pattern):
                        qual.evaluate_cost_sensitivity([row], "BASELINE")


# ---------------------------------------------------------------------------
# 8. Promotion gates and qualify_experiment fail-closed behavior
# ---------------------------------------------------------------------------


class TestPromotionGates(unittest.TestCase):
    def test_independent_paper_review_gate_truth_table(self):
        cases = (
            ("QUALIFIED", True, "APPROVE_PAPER_ONLY", "APPROVE_PAPER_ONLY"),
            ("QUALIFIED", False, "APPROVE_PAPER_ONLY", "ABSTAIN"),
            ("QUALIFIED", True, "ABSTAIN", "ABSTAIN"),
            ("QUALIFIED", False, "REJECT", "REJECT"),
            ("INSUFFICIENT_EVIDENCE", True, "APPROVE_PAPER_ONLY", "ABSTAIN"),
            ("INVALID_EXPERIMENT", True, "APPROVE_PAPER_ONLY", "ABSTAIN"),
            ("REJECTED", True, "APPROVE_PAPER_ONLY", "REJECT"),
            ("REJECTED", False, "ABSTAIN", "REJECT"),
            ("INSUFFICIENT_EVIDENCE", False, "REJECT", "REJECT"),
            ("INSUFFICIENT_EVIDENCE", True, "ABSTAIN", "ABSTAIN"),
            ("UNKNOWN_OUTCOME", True, "APPROVE_PAPER_ONLY", "ABSTAIN"),
        )
        for outcome, stress, decision, expected_status in cases:
            with self.subTest(outcome=outcome, stress=stress, decision=decision):
                result = qual.independent_paper_review_gate(
                    holdout_outcome=outcome,
                    stress_passed=stress,
                    reviewer_decision=decision,
                    reviewer_id="reviewer-1",
                )
                self.assertEqual(result["final_status"], expected_status)
                self.assertEqual(result["classification"], "SIMULATION_ONLY")
                self.assertFalse(result["live_trading_authorized"])
                self.assertEqual(result["holdout_outcome"], outcome)
                self.assertIs(result["stress_passed"], stress)
                self.assertEqual(result["reviewer_decision"], decision)
                self.assertEqual(result["reviewer_id"], "reviewer-1")
                self.assertEqual(
                    set(result),
                    {
                        "classification",
                        "live_trading_authorized",
                        "holdout_outcome",
                        "stress_passed",
                        "reviewer_decision",
                        "reviewer_id",
                        "final_status",
                    },
                )

        # Normalization of whitespace/case on decision and reviewer id.
        normalized = qual.independent_paper_review_gate(
            holdout_outcome="QUALIFIED",
            stress_passed=True,
            reviewer_decision="  approve_paper_only  ",
            reviewer_id="  reviewer-7  ",
        )
        self.assertEqual(normalized["final_status"], "APPROVE_PAPER_ONLY")
        self.assertEqual(normalized["reviewer_decision"], "APPROVE_PAPER_ONLY")
        self.assertEqual(normalized["reviewer_id"], "reviewer-7")
        for decision in ("reject", " AbStAiN "):
            with self.subTest(decision=decision):
                res = qual.independent_paper_review_gate(
                    holdout_outcome="QUALIFIED",
                    stress_passed=True,
                    reviewer_decision=decision,
                    reviewer_id="r",
                )
                self.assertEqual(res["final_status"], "REJECT" if decision == "reject" else "ABSTAIN")

        for bad_decision in ("APPROVE", "MAYBE", "", "APPROVE_LIVE"):
            with self.subTest(bad_decision=bad_decision):
                with self.assertRaisesRegex(ValueError, "invalid reviewer_decision"):
                    qual.independent_paper_review_gate(
                        holdout_outcome="QUALIFIED",
                        stress_passed=True,
                        reviewer_decision=bad_decision,
                        reviewer_id="r",
                    )
        for bad_id in ("", "   ", "\t"):
            with self.subTest(bad_id=bad_id):
                with self.assertRaisesRegex(ValueError, "reviewer_id must be non-empty"):
                    qual.independent_paper_review_gate(
                        holdout_outcome="QUALIFIED",
                        stress_passed=True,
                        reviewer_decision="APPROVE_PAPER_ONLY",
                        reviewer_id=bad_id,
                    )

    def test_paper_promotion_gate_routes_outcome_fail_closed(self):
        cases = (
            ({"outcome": "QUALIFIED"}, True, "APPROVE_PAPER_ONLY", "APPROVE_PAPER_ONLY", "QUALIFIED"),
            ({"outcome": "QUALIFIED"}, False, "APPROVE_PAPER_ONLY", "ABSTAIN", "QUALIFIED"),
            ({"outcome": "REJECTED"}, True, "APPROVE_PAPER_ONLY", "REJECT", "REJECTED"),
            ({"outcome": "INSUFFICIENT_EVIDENCE"}, True, "APPROVE_PAPER_ONLY", "ABSTAIN", "INSUFFICIENT_EVIDENCE"),
            ({"outcome": "INVALID_EXPERIMENT"}, True, "APPROVE_PAPER_ONLY", "ABSTAIN", "INVALID_EXPERIMENT"),
            ({}, True, "APPROVE_PAPER_ONLY", "ABSTAIN", "INVALID_EXPERIMENT"),
            ({"outcome": None}, True, "APPROVE_PAPER_ONLY", "ABSTAIN", "None"),
        )
        for result_dict, stress, decision, expected_status, expected_outcome in cases:
            with self.subTest(result_dict=result_dict, stress=stress):
                before = dict(result_dict)
                res = qual.evaluate_paper_promotion_gate(
                    result_dict,
                    stress_passed=stress,
                    reviewer_decision=decision,
                    reviewer_id="reviewer-2",
                )
                self.assertEqual(res["final_status"], expected_status)
                self.assertEqual(res["holdout_outcome"], expected_outcome)
                self.assertEqual(res["classification"], "SIMULATION_ONLY")
                self.assertFalse(res["live_trading_authorized"])
                self.assertEqual(result_dict, before)
        with self.assertRaisesRegex(ValueError, "invalid reviewer_decision"):
            qual.evaluate_paper_promotion_gate(
                {"outcome": "QUALIFIED"},
                stress_passed=True,
                reviewer_decision="PROMOTE_LIVE",
                reviewer_id="r",
            )


class TestQualificationFailClosed(unittest.TestCase):
    def test_qualify_experiment_missing_invalid_manifest_and_parameters(self):
        sessions = make_session_rows([10_000, 11_000, 9_000, 12_000])
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            registry = root / "registry"
            registry.mkdir()
            attempt_missing = root / "attempt-missing"

            kwargs = {
                "sessions": sessions,
                "trial_sharpes": [1.0],
                "effective_independent_trials": 1,
                "math_runner": forbidden_runner,
                "risk_free_rate": float("nan"),
                "benchmark_sr": float("inf"),
                "annualization_factor": 0.0,
                "leakage_checks": {"beta": False, "alpha": True},
            }
            first = qual.qualify_experiment(attempt_missing, registry, **kwargs)
            second = qual.qualify_experiment(attempt_missing, registry, **kwargs)
            self.assertEqual(first, second)
            self.assertEqual(first["outcome"], qual.OUTCOME_INVALID_EXPERIMENT)
            self.assertEqual(first["execution_mode"], "SIMULATION_ONLY")
            self.assertFalse(first["authorizes_live_trading"])
            self.assertFalse(first["guarantees_profitability"])
            # Exact fail-closed ordering derived from qualify_experiment lines 761-863.
            self.assertEqual(
                first["failed_checks"],
                [
                    "INTEGRITY_MISSING_ARTIFACT:MISSING_MANIFEST",
                    "LEAKAGE_CHECK_FAILED:beta",
                    "INVALID_RISK_FREE_RATE",
                    "INVALID_BENCHMARK_SR",
                    "INVALID_ANNUALIZATION_FACTOR",
                    "MISSING_LOGICAL_TRIAL_HISTORY",
                    "INCOMPLETE_OR_MISMATCHED_TRIAL_HISTORY_SHARPES",
                    "EFFECTIVE_TRIALS_EXCEED_LOGICAL_TRIALS",
                ],
            )

            # Malformed manifest JSON fails closed before any math runner invocation.
            garbled = root / "attempt-garbled"
            garbled.mkdir()
            (garbled / "manifest.json").write_text("{not valid json", encoding="utf-8")
            bad = qual.qualify_experiment(
                garbled,
                registry,
                sessions=[],
                trial_sharpes=None,
                math_runner=forbidden_runner,
            )
            self.assertEqual(bad["outcome"], qual.OUTCOME_INVALID_EXPERIMENT)
            self.assertTrue(
                any(check.startswith("MANIFEST_READ_ERROR:") for check in bad["failed_checks"])
            )
            self.assertTrue(
                any(check.startswith("INTEGRITY_CORRUPTED:") for check in bad["failed_checks"])
            )

            # Schema=1 legacy manifest can never qualify.
            legacy = root / "attempt-legacy"
            legacy.mkdir()
            (legacy / "manifest.json").write_text(
                json.dumps({"schema": 1, "candidate_sha256": "a" * 64, "stage": "validation"}),
                encoding="utf-8",
            )
            legacy_res = qual.qualify_experiment(
                legacy,
                registry,
                sessions=[],
                trial_sharpes=[],
                effective_independent_trials=1,
                math_runner=forbidden_runner,
            )
            self.assertEqual(legacy_res["outcome"], qual.OUTCOME_INVALID_EXPERIMENT)
            self.assertIn("LEGACY_OR_UNSUPPORTED_SCHEMA", legacy_res["failed_checks"])

            # Receipt identity / execution-mode checks precede integrity checks.
            fake = root / "attempt-fake"
            fake.mkdir()
            receipt = {
                "schema": 2,
                "execution_mode": "SIMULATION_ONLY",
                "candidate_sha256": "a" * 64,
                "stage": "validation",
            }
            (fake / "manifest.json").write_text(json.dumps(receipt), encoding="utf-8")
            conflict = qual.qualify_experiment(
                fake,
                registry,
                sessions=[],
                trial_sharpes=None,
                expected_candidate_sha256="b" * 64,
                math_runner=forbidden_runner,
            )
            self.assertEqual(conflict["outcome"], qual.OUTCOME_INVALID_EXPERIMENT)
            self.assertEqual(conflict["failed_checks"][0], "CANDIDATE_IDENTITY_CONFLICT")

            live = root / "attempt-live"
            live.mkdir()
            receipt_live = dict(receipt, execution_mode="LIVE_TRADING")
            (live / "manifest.json").write_text(json.dumps(receipt_live), encoding="utf-8")
            live_res = qual.qualify_experiment(
                live,
                registry,
                sessions=[],
                trial_sharpes=None,
                math_runner=forbidden_runner,
            )
            self.assertEqual(live_res["outcome"], qual.OUTCOME_INVALID_EXPERIMENT)
            self.assertEqual(live_res["failed_checks"][0], "NON_SIMULATION_MODE")

    def test_qualify_experiment_fails_closed_before_math_on_bad_trial_history(self):
        sessions = make_session_rows([10_000, 11_000, 9_000, 12_000])
        with tempfile.TemporaryDirectory() as tmp:
            env = register_completed_attempt(tmp, sessions=sessions)
            base = {
                "sessions": sessions,
                "math_runner": forbidden_runner,
                **completed_args(env),
            }

            cases = (
                ({"trial_sharpes": None, "effective_independent_trials": 1},
                 "INCOMPLETE_OR_MISMATCHED_TRIAL_HISTORY_SHARPES"),
                ({"trial_sharpes": [1.0, 2.0], "effective_independent_trials": 1},
                 "INCOMPLETE_OR_MISMATCHED_TRIAL_HISTORY_SHARPES"),
                ({"trial_sharpes": [float("nan")], "effective_independent_trials": 1},
                 "NON_FINITE_TRIAL_SHARPE"),
                ({"trial_sharpes": [float("inf")], "effective_independent_trials": 1},
                 "NON_FINITE_TRIAL_SHARPE"),
                ({"trial_sharpes": [True], "effective_independent_trials": 1},
                 "NON_FINITE_TRIAL_SHARPE"),
                ({"trial_sharpes": [1.0], "effective_independent_trials": 2},
                 "EFFECTIVE_TRIALS_EXCEED_LOGICAL_TRIALS"),
                ({"trial_sharpes": [1.0], "effective_independent_trials": 0},
                 "INVALID_EFFECTIVE_INDEPENDENT_TRIALS"),
                ({"trial_sharpes": [1.0], "effective_independent_trials": True},
                 "INVALID_EFFECTIVE_INDEPENDENT_TRIALS"),
            )
            for kwargs, expected_check in cases:
                with self.subTest(expected_check=expected_check, kwargs=kwargs):
                    res = qual.qualify_experiment(env["attempt"], env["reg"], **base, **kwargs)
                    self.assertEqual(res["outcome"], qual.OUTCOME_INVALID_EXPERIMENT)
                    self.assertEqual(res["failed_checks"], [expected_check])
                    self.assertEqual(res["execution_mode"], "SIMULATION_ONLY")
                    self.assertFalse(res["authorizes_live_trading"])

            # Missing effective trials cannot promote; deterministic output.
            kwargs = {
                "sessions": sessions,
                "trial_sharpes": [1.0],
                "math_runner": scripted_runner(OK_BATCH1),
                **completed_args(env),
            }
            first = qual.qualify_experiment(env["attempt"], env["reg"], **kwargs)
            second = qual.qualify_experiment(env["attempt"], env["reg"], **kwargs)
            self.assertEqual(first, second)
            self.assertEqual(first["outcome"], qual.OUTCOME_INSUFFICIENT_EVIDENCE)
            self.assertEqual(
                first["failed_checks"],
                ["MISSING_EFFECTIVE_INDEPENDENT_TRIALS", "MISSING_PBO_MATRIX"],
            )
            self.assertEqual(first["execution_mode"], "SIMULATION_ONLY")
            self.assertFalse(first["authorizes_live_trading"])
            self.assertFalse(first["guarantees_profitability"])

    def test_qualify_experiment_insufficient_evidence_and_math_status(self):
        sessions = make_session_rows([10_000, 11_000, 9_000, 12_000])
        with tempfile.TemporaryDirectory() as tmp:
            env = register_completed_attempt(tmp, sessions=sessions)
            base = {
                "sessions": sessions,
                "trial_sharpes": [1.0],
                "effective_independent_trials": 1,
                **completed_args(env),
            }

            # UNAVAIL on Sharpe never promotes and keeps exact insufficient ordering.
            unavail = scripted_runner(
                {
                    "SHARPE": {"status": "UNAVAIL", "reason": "ZeroVariance"},
                    "SKEW": {"status": "OK", "value": 0.0},
                    "RAW_KURT": {"status": "OK", "value": 3.0},
                }
            )
            res_unavail = qual.qualify_experiment(
                env["attempt"], env["reg"], **{**base, "math_runner": unavail}
            )
            self.assertEqual(res_unavail["outcome"], qual.OUTCOME_INSUFFICIENT_EVIDENCE)
            self.assertEqual(
                res_unavail["failed_checks"],
                ["UNAVAILABLE_SHARPE:ZeroVariance", "MISSING_PBO_MATRIX"],
            )
            self.assertEqual(res_unavail["execution_mode"], "SIMULATION_ONLY")

            # ERR on Sharpe fails closed as INVALID_EXPERIMENT.
            err = scripted_runner(
                {
                    "SHARPE": {"status": "ERR", "error": "InvalidParameter:raw_kurtosis"},
                    "SKEW": {"status": "OK", "value": 0.0},
                    "RAW_KURT": {"status": "OK", "value": 3.0},
                }
            )
            res_err = qual.qualify_experiment(
                env["attempt"], env["reg"], **{**base, "math_runner": err}
            )
            self.assertEqual(res_err["outcome"], qual.OUTCOME_INVALID_EXPERIMENT)
            self.assertEqual(
                res_err["failed_checks"],
                ["MATH_ERR_SHARPE:InvalidParameter:raw_kurtosis", "MISSING_PBO_MATRIX"],
            )

            # A missing/absent math executable raises OSError -> MATH_BRIDGE_ERROR.
            calls = []

            def raise_missing(commands):
                calls.append(list(commands))
                raise OSError("missing agents binary")

            bridge = qual.qualify_experiment(
                env["attempt"], env["reg"], **{**base, "math_runner": raise_missing}
            )
            self.assertEqual(len(calls), 1)
            self.assertEqual(bridge["outcome"], qual.OUTCOME_INVALID_EXPERIMENT)
            self.assertEqual(
                bridge["failed_checks"], ["MATH_BRIDGE_ERROR:missing agents binary"]
            )
            self.assertEqual(bridge["sample_counts"]["days"], 4)
            self.assertEqual(bridge["bootstrap"]["seed"], 20261219)
            self.assertEqual(bridge["cost_sensitivity"]["calibration_profile"], "BASELINE")
            self.assertEqual(bridge["execution_mode"], "SIMULATION_ONLY")

            # Empty sessions abstain before any math runner call.
            empty = qual.qualify_experiment(
                env["attempt"],
                env["reg"],
                **{**base, "sessions": [], "math_runner": forbidden_runner},
            )
            self.assertEqual(empty["outcome"], qual.OUTCOME_INSUFFICIENT_EVIDENCE)
            self.assertEqual(empty["failed_checks"], ["EMPTY_SESSIONS"])
            self.assertEqual(empty["execution_mode"], "SIMULATION_ONLY")

        # Insufficient sample count (2 sessions < min_sessions=4) with complete evidence
        # still abstains rather than promoting.
        with tempfile.TemporaryDirectory() as tmp:
            few = make_session_rows([10_000, 12_000])
            env_few = register_completed_attempt(tmp, sessions=few)
            res_few = qual.qualify_experiment(
                env_few["attempt"],
                env_few["reg"],
                sessions=few,
                performance_matrix=[[0.1, 0.2], [0.3, 0.4]],
                trial_sharpes=[1.0],
                effective_independent_trials=1,
                math_runner=scripted_runner(FULL_OK),
                **completed_args(env_few),
            )
            self.assertEqual(res_few["outcome"], qual.OUTCOME_INSUFFICIENT_EVIDENCE)
            self.assertEqual(res_few["failed_checks"], ["MIN_SESSIONS:2<4"])
            self.assertEqual(res_few["sample_counts"]["days"], 2)
            self.assertEqual(res_few["execution_mode"], "SIMULATION_ONLY")

    def test_qualify_experiment_invalid_spec_criteria(self):
        sessions = make_session_rows([10_000, 11_000, 9_000, 12_000])
        criteria = default_criteria()
        criteria["min_sessions"] = 0
        with tempfile.TemporaryDirectory() as tmp:
            env = register_completed_attempt(tmp, sessions=sessions, criteria=criteria)
            res = qual.qualify_experiment(
                env["attempt"],
                env["reg"],
                sessions=sessions,
                trial_sharpes=[1.0],
                effective_independent_trials=1,
                math_runner=forbidden_runner,
                **completed_args(env),
            )
            self.assertEqual(res["outcome"], qual.OUTCOME_INVALID_EXPERIMENT)
            self.assertEqual(res["failed_checks"], ["INVALID_CRITERIA_MIN_SESSIONS"])
            self.assertEqual(res["execution_mode"], "SIMULATION_ONLY")
            self.assertFalse(res["authorizes_live_trading"])


# ---------------------------------------------------------------------------
# 9. Math-eval parsing, batch execution, reconciliation, variance
# ---------------------------------------------------------------------------


class TestMathEvalBatch(unittest.TestCase):
    def test_parse_math_eval_line_contracts_and_sharp_edges(self):
        self.assertEqual(
            qual._parse_math_eval_line("OK_PBO 0.25:junk 0.5:junk 1.0:junk 6"),
            {
                "status": "OK_PBO",
                "pbo": 0.25,
                "prob_oos_loss": 0.5,
                "logit_mean": 1.0,
                "num_splits": 6,
            },
        )
        self.assertEqual(
            qual._parse_math_eval_line("OK_PBO 0.25 0.5 1.0 6"),
            {
                "status": "OK_PBO",
                "pbo": 0.25,
                "prob_oos_loss": 0.5,
                "logit_mean": 1.0,
                "num_splits": 6,
            },
        )
        for malformed in (
            "OK_PBO 0.25 0.5 1.0",
            "OK_PBO 0.25 0.5 1.0 6 7",
            "OK_PBO",
        ):
            with self.subTest(malformed=malformed):
                with self.assertRaisesRegex(ValueError, "malformed OK_PBO response|unexpected"):
                    qual._parse_math_eval_line(malformed)
        with self.assertRaises(ValueError):
            qual._parse_math_eval_line("OK_PBO 0.25 0.5 1.0 six")

        self.assertEqual(
            qual._parse_math_eval_line("OK_BOOLS 1,0,1,"),
            {"status": "OK_BOOLS", "values": [True, False, True]},
        )
        self.assertEqual(
            qual._parse_math_eval_line("OK_BOOLS "),
            {"status": "OK_BOOLS", "values": []},
        )
        # Sharp edge (qualification.py:445-448): any token other than "1" becomes False.
        self.assertEqual(
            qual._parse_math_eval_line("OK_BOOLS 1,2,true,0"),
            {"status": "OK_BOOLS", "values": [True, False, False, False]},
        )

        self.assertEqual(
            qual._parse_math_eval_line("OK_OPT_USIZE NONE"),
            {"status": "OK_OPT_USIZE", "index": None},
        )
        self.assertEqual(
            qual._parse_math_eval_line("OK_OPT_USIZE 17"),
            {"status": "OK_OPT_USIZE", "index": 17},
        )
        # Sharp edge (qualification.py:449-451): the usize branch accepts negative and
        # unbounded integers without validation.
        self.assertEqual(
            qual._parse_math_eval_line("OK_OPT_USIZE -1"),
            {"status": "OK_OPT_USIZE", "index": -1},
        )
        huge_index = int("9" * 40)
        self.assertEqual(
            qual._parse_math_eval_line(f"OK_OPT_USIZE {huge_index}"),
            {"status": "OK_OPT_USIZE", "index": huge_index},
        )
        with self.assertRaises(ValueError):
            qual._parse_math_eval_line("OK_OPT_USIZE none")

        self.assertEqual(
            qual._parse_math_eval_line("OK 3.5:ignored"),
            {"status": "OK", "value": 3.5},
        )
        self.assertEqual(
            qual._parse_math_eval_line("OK 1e3"),
            {"status": "OK", "value": 1000.0},
        )
        # Sharp edge (qualification.py:452-454): non-finite tokens are accepted by the
        # low-level parser instead of failing closed.
        self.assertTrue(math.isnan(qual._parse_math_eval_line("OK nan")["value"]))
        self.assertTrue(math.isinf(qual._parse_math_eval_line("OK inf")["value"]))
        self.assertTrue(math.isinf(qual._parse_math_eval_line("OK 1e999")["value"]))
        self.assertTrue(
            math.isnan(qual._parse_math_eval_line("OK_PBO nan: 0.5: 1.0: 6")["pbo"])
        )

        self.assertEqual(
            qual._parse_math_eval_line("UNAVAIL ZeroVariance"),
            {"status": "UNAVAIL", "reason": "ZeroVariance"},
        )
        self.assertEqual(
            qual._parse_math_eval_line("ERR InvalidParameter:raw_kurtosis"),
            {"status": "ERR", "error": "InvalidParameter:raw_kurtosis"},
        )
        for unexpected in (
            "",
            "garbage",
            "OK",
            " OK 1.0",
            "ok 1.0",
            "OK_PBO",
            "OK_BOOLS",
        ):
            with self.subTest(unexpected=unexpected):
                with self.assertRaisesRegex(ValueError, "unexpected math-eval output"):
                    qual._parse_math_eval_line(unexpected)

    def test_run_math_eval_batch_subprocess_contract_and_validation(self):
        binary = Path("fake_math_eval.exe")

        # Empty batch short-circuits before timeout validation or spawning.
        with mock.patch.object(qual.subprocess, "run", side_effect=AssertionError("spawned")):
            self.assertEqual(
                qual.run_math_eval_batch(
                    [], executable=binary, timeout_seconds=0
                ),
                [],
            )

        def fake_run(stdout):
            return subprocess.CompletedProcess(
                args=[], returncode=0, stdout=stdout, stderr=""
            )

        with mock.patch.object(
            qual.subprocess, "run", return_value=fake_run("OK 1.5\nOK 2.5\n")
        ) as run_mock:
            result = qual.run_math_eval_batch(["CMD_A", "CMD_B"], executable=binary)
            self.assertEqual(
                result,
                [
                    {"status": "OK", "value": 1.5},
                    {"status": "OK", "value": 2.5},
                ],
            )
            args, kwargs = run_mock.call_args
            self.assertEqual(args, ([str(binary), "--math-eval"],))
            self.assertEqual(
                kwargs,
                {
                    "input": "CMD_A\nCMD_B\n",
                    "text": True,
                    "capture_output": True,
                    "timeout": 60.0,
                    "check": True,
                },
            )

        # Timeout is min(requested, 60) and validated as positive finite number.
        for requested, expected_timeout in (
            (12.5, 12.5),
            (60, 60.0),
            (120, 60.0),
            (0.001, 0.001),
        ):
            with self.subTest(requested=requested):
                with mock.patch.object(
                    qual.subprocess, "run", return_value=fake_run("OK 1.0\n")
                ) as run_mock:
                    qual.run_math_eval_batch(
                        ["A"], executable=binary, timeout_seconds=requested
                    )
                    _, kwargs = run_mock.call_args
                    self.assertEqual(kwargs["timeout"], expected_timeout)

        for bad_timeout in (0, -1, -0.0, float("nan"), float("inf"), True, False, "10"):
            with self.subTest(bad_timeout=bad_timeout):
                with mock.patch.object(
                    qual.subprocess, "run", return_value=fake_run("OK 1.0\n")
                ) as run_mock:
                    with self.assertRaisesRegex(ValueError, "invalid math-eval timeout_seconds"):
                        qual.run_math_eval_batch(
                            ["A"], executable=binary, timeout_seconds=bad_timeout
                        )
                    run_mock.assert_not_called()

        # Blank lines and surrounding whitespace are stripped before count/parse.
        with mock.patch.object(
            qual.subprocess, "run",
            return_value=fake_run("  \n OK 1.0 \n\n OK 2.0\t\n"),
        ):
            self.assertEqual(
                qual.run_math_eval_batch(["A", "B"], executable=binary),
                [{"status": "OK", "value": 1.0}, {"status": "OK", "value": 2.0}],
            )

        # Subprocess failures propagate from run_math_eval_batch (caller decides).
        with mock.patch.object(
            qual.subprocess,
            "run",
            side_effect=subprocess.TimeoutExpired(cmd=["x"], timeout=1),
        ):
            with self.assertRaises(subprocess.TimeoutExpired):
                qual.run_math_eval_batch(["A"], executable=binary)

        # Absent executable raises OSError/FileNotFoundError without producing results.
        with tempfile.TemporaryDirectory() as tmp:
            missing = Path(tmp) / "missing_agents.exe"
            with self.assertRaises(OSError):
                qual.run_math_eval_batch(["OK 1.0"], executable=missing)

    def test_run_math_eval_batch_parsing_fail_closed(self):
        binary = Path("fake_math_eval.exe")

        def run_with_stdout(stdout, commands):
            with mock.patch.object(
                qual.subprocess,
                "run",
                return_value=subprocess.CompletedProcess(
                    args=[], returncode=0, stdout=stdout, stderr=""
                ),
            ):
                return qual.run_math_eval_batch(commands, executable=binary)

        for stdout, commands, pattern in (
            ("OK 1.0\nOK 2.0\n", ["A"], "math-eval count mismatch: 2 != 1"),
            ("", ["A"], "math-eval count mismatch: 0 != 1"),
            ("OK_PBO 0.1 0.2\n", ["A"], "malformed OK_PBO response"),
            ("OK\n", ["A"], "unexpected math-eval output"),
            ("OK_PBO 0.1\n", ["A"], "malformed OK_PBO response"),
        ):
            with self.subTest(stdout=stdout):
                with self.assertRaisesRegex(ValueError, pattern):
                    run_with_stdout(stdout, commands)

    def test_advanced_metrics_via_rust_offline_contract(self):
        binary = Path("fake_math_eval.exe")
        stdout_five = "OK 1.5\nOK 2.5\nOK 3.5\nOK 4.5\nOK 5.5\n"
        with mock.patch.object(
            qual.subprocess,
            "run",
            return_value=subprocess.CompletedProcess(
                args=[], returncode=0, stdout=stdout_five, stderr=""
            ),
        ) as run_mock:
            out = qual.evaluate_advanced_metrics_via_rust(
                [0.01, 0.02],
                mar=0.1,
                confidence=0.9,
                executable=binary,
            )
            args, kwargs = run_mock.call_args
            self.assertEqual(args, ([str(binary), "--math-eval"],))
            commands = kwargs["input"].rstrip("\n").split("\n")
            self.assertEqual(len(commands), 5)
            self.assertEqual(
                [cmd.split(" ", 1)[0] for cmd in commands],
                ["SORTINO", "NET_PF", "HIST_VAR", "EXP_SHORTFALL", "PAGE_HINKLEY"],
            )
            self.assertEqual(float(commands[0].split(" ")[1]), 0.1)
            self.assertEqual(float(commands[2].split(" ")[1]), 0.9)
            self.assertEqual(float(commands[3].split(" ")[1]), 0.9)
            self.assertEqual(kwargs["timeout"], 60.0)
            self.assertEqual(out["sortino_ratio"], {"status": "OK", "value": 1.5})
            self.assertEqual(out["net_profit_factor"], {"status": "OK", "value": 2.5})
            self.assertEqual(out["historical_var"], {"status": "OK", "value": 3.5})
            self.assertEqual(out["expected_shortfall"], {"status": "OK", "value": 4.5})
            self.assertEqual(out["page_hinkley_drift"], {"status": "OK", "value": 5.5})
            self.assertEqual(out["classification"], "SIMULATION_ONLY")
            self.assertNotIn("benjamini_hochberg_fdr", out)

        # Adding p_values adds the BH_FDR command and result.
        stdout_six = stdout_five + "OK 6.5\n"
        with mock.patch.object(
            qual.subprocess,
            "run",
            return_value=subprocess.CompletedProcess(
                args=[], returncode=0, stdout=stdout_six, stderr=""
            ),
        ) as run_mock:
            out = qual.evaluate_advanced_metrics_via_rust(
                [0.01, 0.02],
                p_values=[0.01, 0.5],
                alpha=0.05,
                executable=binary,
                timeout_seconds=5,
            )
            _, kwargs = run_mock.call_args
            commands = kwargs["input"].rstrip("\n").split("\n")
            self.assertEqual(len(commands), 6)
            self.assertEqual(commands[5].split(" ", 1)[0], "BH_FDR")
            self.assertEqual(float(commands[5].split(" ")[1]), 0.05)
            self.assertEqual(kwargs["timeout"], 5.0)
            self.assertEqual(
                out["benjamini_hochberg_fdr"], {"status": "OK", "value": 6.5}
            )
            self.assertEqual(out["classification"], "SIMULATION_ONLY")

        # Absent binary path raises OSError (documented offline error path).
        with tempfile.TemporaryDirectory() as tmp:
            missing = Path(tmp) / "missing_agents.exe"
            with self.assertRaises(OSError):
                qual.evaluate_advanced_metrics_via_rust([0.01], executable=missing)
            with self.assertRaisesRegex(ValueError, "invalid math-eval timeout_seconds"):
                qual.evaluate_advanced_metrics_via_rust(
                    [0.01], executable=missing, timeout_seconds=0
                )


class TestSessionReconciliation(unittest.TestCase):
    def test_reconcile_sessions_with_log_contracts(self):
        with tempfile.TemporaryDirectory() as tmp:
            attempt = Path(tmp) / "attempt-0001"
            attempt.mkdir()
            log = attempt / "sessions.jsonl"
            row = {"date": "2026-01-01", "net_p": 100}
            sessions = [{"date": "2026-01-01", "net_p": 100}]

            def write_text(content: str):
                log.write_text(content, encoding="utf-8")

            def write_rows(rows):
                write_text("".join(json.dumps(r) + "\n" for r in rows))

            # Missing log beats empty-session shortcut.
            if log.exists():
                log.unlink()
            self.assertEqual(
                qual._reconcile_sessions_with_log(attempt, sessions),
                ["MISSING_ATTEMPT_SESSIONS_LOG"],
            )
            self.assertEqual(
                qual._reconcile_sessions_with_log(attempt, []),
                ["MISSING_ATTEMPT_SESSIONS_LOG"],
            )

            # Malformed JSON and invalid UTF-8 bytes report read errors.
            write_text("{not json\n")
            res = qual._reconcile_sessions_with_log(attempt, sessions)
            self.assertEqual(len(res), 1)
            self.assertTrue(res[0].startswith("SESSIONS_LOG_READ_ERROR:"))
            log.write_bytes(b"\xff\xfe\n")
            res = qual._reconcile_sessions_with_log(attempt, sessions)
            self.assertEqual(len(res), 1)
            self.assertTrue(res[0].startswith("SESSIONS_LOG_READ_ERROR:"))

            # Empty / whitespace-only logs.
            write_text("")
            self.assertEqual(
                qual._reconcile_sessions_with_log(attempt, sessions),
                ["EMPTY_ATTEMPT_SESSIONS_LOG"],
            )
            write_text(" \n\t\n")
            self.assertEqual(
                qual._reconcile_sessions_with_log(attempt, sessions),
                ["EMPTY_ATTEMPT_SESSIONS_LOG"],
            )

            write_rows([row])
            # Empty caller sessions skip strict comparison even with non-empty log.
            self.assertEqual(qual._reconcile_sessions_with_log(attempt, []), [])
            # Exact match passes.
            self.assertEqual(qual._reconcile_sessions_with_log(attempt, [dict(sessions[0])]), [])
            # Count mismatch.
            self.assertEqual(
                qual._reconcile_sessions_with_log(
                    attempt,
                    [{"date": "2026-01-01", "net_p": 100}, {"date": "2026-01-02", "net_p": 0}],
                ),
                ["SESSION_COUNT_MISMATCH:2!=1"],
            )
            # Date mismatch (including non-string date formatting).
            self.assertEqual(
                qual._reconcile_sessions_with_log(
                    attempt, [{"date": "2026-01-02", "net_p": 100}]
                ),
                ["SESSION_DATE_MISMATCH:2026-01-02!=2026-01-01"],
            )
            write_rows([{"date": 20260101, "net_p": 100}])
            self.assertEqual(
                qual._reconcile_sessions_with_log(attempt, [sessions[0]]),
                ["SESSION_DATE_MISMATCH:2026-01-01!=20260101"],
            )

            # Missing log net_p, bool rejection, nested agents fallback, type mismatch.
            write_rows([{"date": "2026-01-01"}])
            self.assertEqual(
                qual._reconcile_sessions_with_log(attempt, [sessions[0]]),
                ["MISSING_LOG_NET_P:2026-01-01"],
            )
            write_rows([{"date": "2026-01-01", "net_p": True}])
            self.assertEqual(
                qual._reconcile_sessions_with_log(attempt, [sessions[0]]),
                ["MISSING_LOG_NET_P:2026-01-01"],
            )
            write_rows([{"date": "2026-01-01", "agents": {"net_p": 100}}])
            self.assertEqual(qual._reconcile_sessions_with_log(attempt, [sessions[0]]), [])
            # Top-level non-strict int (float) falls back to agents.net_p.
            write_rows([{"date": "2026-01-01", "net_p": 100.0, "agents": {"net_p": 100}}])
            self.assertEqual(qual._reconcile_sessions_with_log(attempt, [sessions[0]]), [])
            # Session net_p must be strict int matching log net_p.
            write_rows([row])
            self.assertEqual(
                qual._reconcile_sessions_with_log(
                    attempt, [{"date": "2026-01-01", "net_p": 101}]
                ),
                ["SESSION_NET_MISMATCH:2026-01-01"],
            )
            self.assertEqual(
                qual._reconcile_sessions_with_log(
                    attempt, [{"date": "2026-01-01", "net_p": 100.0}]
                ),
                ["SESSION_NET_MISMATCH:2026-01-01"],
            )
            self.assertEqual(
                qual._reconcile_sessions_with_log(
                    attempt, [{"date": "2026-01-01", "net_p": True}]
                ),
                ["SESSION_NET_MISMATCH:2026-01-01"],
            )

            # Non-object rows in log or caller sessions report INVALID_SESSION_ROW.
            write_text("123\n")
            self.assertEqual(
                qual._reconcile_sessions_with_log(attempt, [sessions[0]]),
                ["INVALID_SESSION_ROW:0"],
            )
            write_rows([row])
            self.assertEqual(
                qual._reconcile_sessions_with_log(attempt, [42]),
                ["INVALID_SESSION_ROW:0"],
            )

            # Order matters: reversed caller sequence fails date parity at index 0.
            write_rows(
                [
                    {"date": "2026-01-01", "net_p": 100},
                    {"date": "2026-01-02", "net_p": -50},
                ]
            )
            self.assertEqual(
                qual._reconcile_sessions_with_log(
                    attempt,
                    [
                        {"date": "2026-01-02", "net_p": -50},
                        {"date": "2026-01-01", "net_p": 100},
                    ],
                ),
                ["SESSION_DATE_MISMATCH:2026-01-02!=2026-01-01"],
            )


class TestCriteriaAndVariance(unittest.TestCase):
    def test_validate_evaluation_criteria_exact_issue_order(self):
        self.assertEqual(
            qual._validate_evaluation_criteria(None),
            ["INVALID_CRITERIA_NOT_OBJECT"],
        )
        for bad in ([], "criteria", 1):
            with self.subTest(bad=bad):
                self.assertEqual(
                    qual._validate_evaluation_criteria(bad),
                    ["INVALID_CRITERIA_NOT_OBJECT"],
                )
        self.assertEqual(
            qual._validate_evaluation_criteria({}),
            [
                "MISSING_CRITERIA_KEY:min_sessions",
                "MISSING_CRITERIA_KEY:min_trades",
                "MISSING_CRITERIA_KEY:min_psr",
                "MISSING_CRITERIA_KEY:min_dsr",
                "MISSING_CRITERIA_KEY:max_pbo",
                "MISSING_CRITERIA_KEY:require_positive_net",
                "MISSING_CRITERIA_KEY:require_positive_2x_cost_shock",
                "MISSING_CRITERIA_KEY:confidence_level",
                "MISSING_CRITERIA_KEY:target_annualized_sr",
            ],
        )
        # Any missing key returns early before value validation.
        partial = default_criteria()
        partial.pop("confidence_level")
        partial["min_sessions"] = 0
        self.assertEqual(
            qual._validate_evaluation_criteria(partial),
            ["MISSING_CRITERIA_KEY:confidence_level"],
        )

        broken = {
            "min_sessions": 0,
            "min_trades": True,
            "min_psr": 1.5,
            "min_dsr": -0.1,
            "max_pbo": float("nan"),
            "require_positive_net": 1,
            "require_positive_2x_cost_shock": "true",
            "confidence_level": 0.5,
            "target_annualized_sr": 0.0,
        }
        self.assertEqual(
            qual._validate_evaluation_criteria(broken),
            [
                "INVALID_CRITERIA_MIN_SESSIONS",
                "INVALID_CRITERIA_MIN_TRADES",
                "INVALID_CRITERIA_MIN_PSR",
                "INVALID_CRITERIA_MIN_DSR",
                "INVALID_CRITERIA_MAX_PBO",
                "INVALID_CRITERIA_CONFIDENCE_LEVEL",
                "INVALID_CRITERIA_TARGET_ANNUALIZED_SR",
                "INVALID_CRITERIA_REQUIRE_POSITIVE_NET",
                "INVALID_CRITERIA_REQUIRE_POSITIVE_2X_COST_SHOCK",
            ],
        )

    def test_validate_evaluation_criteria_boundaries_and_overflow_edge(self):
        boundary = {
            "min_sessions": 1,
            "min_trades": 1,
            "min_psr": 0.0,
            "min_dsr": 1.0,
            "max_pbo": 0,
            "require_positive_net": True,
            "require_positive_2x_cost_shock": False,
            "confidence_level": 0.5000001,
            "target_annualized_sr": 1e-12,
        }
        self.assertEqual(qual._validate_evaluation_criteria(boundary), [])

        invalid_overrides = (
            ("min_sessions", True, "INVALID_CRITERIA_MIN_SESSIONS"),
            ("min_sessions", 1.0, "INVALID_CRITERIA_MIN_SESSIONS"),
            ("min_trades", 0, "INVALID_CRITERIA_MIN_TRADES"),
            ("min_psr", float("inf"), "INVALID_CRITERIA_MIN_PSR"),
            ("min_dsr", True, "INVALID_CRITERIA_MIN_DSR"),
            ("max_pbo", 1.0000001, "INVALID_CRITERIA_MAX_PBO"),
            ("confidence_level", 0.5, "INVALID_CRITERIA_CONFIDENCE_LEVEL"),
            ("confidence_level", 1.0, "INVALID_CRITERIA_CONFIDENCE_LEVEL"),
            ("confidence_level", True, "INVALID_CRITERIA_CONFIDENCE_LEVEL"),
            ("target_annualized_sr", 0.0, "INVALID_CRITERIA_TARGET_ANNUALIZED_SR"),
            ("target_annualized_sr", -1.0, "INVALID_CRITERIA_TARGET_ANNUALIZED_SR"),
            ("target_annualized_sr", float("nan"), "INVALID_CRITERIA_TARGET_ANNUALIZED_SR"),
            ("require_positive_net", 0, "INVALID_CRITERIA_REQUIRE_POSITIVE_NET"),
            ("require_positive_2x_cost_shock", 1,
             "INVALID_CRITERIA_REQUIRE_POSITIVE_2X_COST_SHOCK"),
        )
        for key, value, issue in invalid_overrides:
            with self.subTest(key=key, value=value):
                criteria = dict(boundary)
                criteria[key] = value
                self.assertEqual(qual._validate_evaluation_criteria(criteria), [issue])

        # _is_strict_int / _is_finite_number primitive contracts.
        for value, expected in (
            (0, True),
            (-1, True),
            (True, False),
            (False, False),
            (0.0, False),
            ("1", False),
            (None, False),
        ):
            with self.subTest(strict_int=value):
                self.assertIs(qual._is_strict_int(value), expected)
        for value, expected in (
            (0, True),
            (1.5, True),
            (float("inf"), False),
            (float("nan"), False),
            (True, False),
            ("1", False),
            (None, False),
        ):
            with self.subTest(finite=value):
                self.assertIs(qual._is_finite_number(value), expected)

        # Sharp edge (qualification.py:113-114): float(huge_int) raises OverflowError
        # instead of returning a fail-closed ValueError/issue string.
        with self.assertRaises(OverflowError):
            qual._is_finite_number(10**400)
        overflow = dict(boundary)
        overflow["max_pbo"] = 10**400
        with self.assertRaises(OverflowError):
            qual._validate_evaluation_criteria(overflow)

    def test_sample_variance_hand_oracle(self):
        self.assertIsNone(qual._sample_variance([]))
        self.assertIsNone(qual._sample_variance([7.0]))
        # [2,4,6]: mean 4; squared deviations 4+0+4=8; /2 = 4.0.
        self.assertEqual(qual._sample_variance([2.0, 4.0, 6.0]), 4.0)
        # [0,10,11]: mean 7; squared deviations 49+9+16=74; /2 = 37.0.
        self.assertEqual(qual._sample_variance([0.0, 10.0, 11.0]), 37.0)
        self.assertEqual(qual._sample_variance([10.0, 20.0]), 50.0)
        self.assertEqual(qual._sample_variance([5.0, 5.0, 5.0]), 0.0)
        # [1,2,3,4]: mean 2.5; sum squared = 5.0; /3 = 5/3 exactly rounded.
        self.assertEqual(qual._sample_variance([1.0, 2.0, 3.0, 4.0]), 5.0 / 3.0)
        self.assertEqual(qual._sample_variance((1.0, 3.0)), 2.0)
        variance = qual._sample_variance([1.0, 2.0, 3.0, 4.0])
        self.assertIsInstance(variance, float)


if __name__ == "__main__":
    unittest.main()
