"""Comprehensive V6-18 Statistical Qualification tests (pure Python stdlib).

Covers all 44 §13 categories: temporal partitioning (1-8), leakage prevention (9-14),
experiment integrity (15-21), statistical correctness (22-30), simulation robustness
(31-37), and qualification outcomes (38-44). Uses deterministic stub math runner for
fast offline unit tests; real Rust agents.exe --math-eval integration is tested in
test_math_reference.py on Cloud CI.
"""

from __future__ import annotations

import json
import math
import tempfile
import unittest
from pathlib import Path

import evaluate
import experiments
import qualification as qual
from demo import quotes


def make_intervals(count: int, step_ms: int = 1000, label_span_ms: int = 500):
    return [
        qual.ObservationInterval(
            index=i,
            start_ms=i * step_ms,
            end_ms=i * step_ms + step_ms - 1,
            label_available_ms=i * step_ms + label_span_ms,
            feature_available_ms=i * step_ms,
        )
        for i in range(count)
    ]


def make_env(root: Path):
    dev, val, hold, reg = (root / name for name in ("development", "validation", "holdout", "registry"))
    for folder in (dev, val, hold):
        folder.mkdir(parents=True, exist_ok=True)
    for day in range(3):
        (dev / f"{day}.csv").write_text(quotes(day, [("strong", 38)]), encoding="ascii")
    (val / "v.csv").write_text(quotes(5, [("strong", 38)]), encoding="ascii")
    (hold / "h.csv").write_text(quotes(7, [("strong", -9)]), encoding="ascii")
    engine = root / "fake_agents.exe"
    engine.write_bytes(b"FAKE_ENGINE_V618")
    code_file = root / "tracked_code.py"
    code_file.write_text("# v6-18\n", encoding="utf-8")
    return dev, val, hold, reg, engine, {"tracked_code.py": code_file}


def make_spec_v2(**overrides):
    base = {
        "schema": 2,
        "candidate_id": "qual-cand-1",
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
        "hypothesis": "Controlled synthetic edge for V6-18 qualification",
        "strategy_id": "strat-v618",
        "strategy_version": "1.0.0",
        "validated_params": {"lookback": 5},
        "calibration_profile": "BASELINE",
        "cost_assumptions": {"brokerage_bps": 2.0, "stt_bps": 10.0},
        "git_revision": "c" * 40,
        "evaluation_criteria": {
            "min_sessions": 4,
            "min_trades": 4,
            "min_psr": 0.90,
            "min_dsr": 0.80,
            "max_pbo": 0.50,
            "require_positive_net": True,
            "require_positive_2x_cost_shock": True,
            "confidence_level": 0.95,
            "target_annualized_sr": 1.0,
        },
        "seed_schedule": {"master_seed": 20261219, "purposes": ["bootstrap", "partition"]},
    }
    base.update(overrides)
    return base


def make_sessions(net_values: list[int], fees_p: int = 500, turnover_p: int = 100_000, closed: int = 2):
    return [
        {
            "date": f"2026-01-{i + 1:02d}",
            "flat": True,
            "closed": closed,
            "wins": closed if n > 0 else 0,
            "net_p": n,
            "fees_p": fees_p,
            "turnover_p": turnover_p,
            "locked": False,
            "is_gap": False,
        }
        for i, n in enumerate(net_values)
    ]


def register_completed_v2(root: Path, spec=None, net_p: int = 20_000, sessions=None):
    dev, val, hold, reg, engine, code_files = make_env(root)
    sp = make_spec_v2() if spec is None else spec
    attempt = experiments.register_experiment(
        sp, dev, val, hold, reg, "validation", engine_path=engine, code_files=code_files
    )
    logged_rows = (
        [{"date": s["date"], "sha256": "1" * 64, "status": "COMPLETE", "net_p": s["net_p"]} for s in sessions]
        if sessions is not None
        else [{"date": "2025-12-31", "sha256": "1" * 64, "status": "COMPLETE", "net_p": net_p}]
    )

    def _eval(history, target, tick, on_session=None):
        if on_session is not None:
            for row in logged_rows:
                on_session(row)
        return {
            "mode": "SIMULATION_ONLY",
            "strategy_qualification": "UNQUALIFIED",
            "totals": {"agents": {"net_p": sum(r["net_p"] for r in logged_rows)}, "baseline": {"net_p": 0}},
            "sessions": logged_rows,
            "engine_sha256": experiments.file_sha256(engine),
        }

    experiments.execute_attempt(
        attempt, dev, val, hold, evaluator=_eval, engine_path=engine, code_files=code_files
    )
    return dev, val, hold, reg, engine, code_files, attempt


def stdlib_math_runner(commands: list[str]) -> list[dict]:
    """Independent pure-Python stdlib math runner mirroring agents.exe --math-eval contract."""
    def norm_cdf(x: float) -> float:
        return 0.5 * math.erfc(-x / math.sqrt(2.0))

    def norm_ppf(p: float) -> float:
        if not (0.0 < p < 1.0):
            raise ValueError("bad p")
        lo, hi = -10.0, 10.0
        for _ in range(90):
            mid = 0.5 * (lo + hi)
            if norm_cdf(mid) < p:
                lo = mid
            else:
                hi = mid
        return 0.5 * (lo + hi)

    def psr_val(sr_hat: float, sr_star: float, n_obs: int, skew: float, kurt: float):
        if n_obs < 2:
            return {"status": "UNAVAIL", "reason": "InsufficientObservations"}
        if kurt < 1.0:
            return {"status": "ERR", "error": "InvalidParameter:raw_kurtosis"}
        vt = 1.0 - skew * sr_hat + 0.25 * (kurt - 1.0) * sr_hat * sr_hat
        if vt <= 0.0:
            return {"status": "ERR", "error": "InvalidParameter:variance_term"}
        return {"status": "OK", "value": norm_cdf((sr_hat - sr_star) * math.sqrt(n_obs - 1) / math.sqrt(vt))}

    out = []
    for line in commands:
        cmd, rest = line.split(" ", 1)
        if cmd == "SHARPE":
            kind, rf_s, ann_s, csv = rest.split()
            xs = [float(v) - float(rf_s) for v in csv.split(",")]
            if len(xs) < 2:
                out.append({"status": "UNAVAIL", "reason": "InsufficientObservations"})
                continue
            mu = sum(xs) / len(xs)
            denom = len(xs) - 1 if kind == "S" else len(xs)
            var = sum((x - mu) ** 2 for x in xs) / denom
            if var == 0.0:
                out.append({"status": "UNAVAIL", "reason": "ZeroVariance"})
                continue
            val = mu / math.sqrt(var) * (math.sqrt(float(ann_s)) if ann_s != "NONE" else 1.0)
            out.append({"status": "OK", "value": val})
        elif cmd == "SKEW":
            xs = [float(v) for v in rest.split(",")]
            if len(xs) < 3:
                out.append({"status": "UNAVAIL", "reason": "InsufficientObservations"})
                continue
            mu = sum(xs) / len(xs)
            m2 = sum((x - mu) ** 2 for x in xs) / len(xs)
            if m2 == 0.0:
                out.append({"status": "UNAVAIL", "reason": "ZeroVariance"})
                continue
            m3 = sum((x - mu) ** 3 for x in xs) / len(xs)
            out.append({"status": "OK", "value": m3 / (m2 * math.sqrt(m2))})
        elif cmd == "RAW_KURT":
            xs = [float(v) for v in rest.split(",")]
            if len(xs) < 4:
                out.append({"status": "UNAVAIL", "reason": "InsufficientObservations"})
                continue
            mu = sum(xs) / len(xs)
            m2 = sum((x - mu) ** 2 for x in xs) / len(xs)
            if m2 == 0.0:
                out.append({"status": "UNAVAIL", "reason": "ZeroVariance"})
                continue
            m4 = sum((x - mu) ** 4 for x in xs) / len(xs)
            out.append({"status": "OK", "value": m4 / (m2 * m2)})
        elif cmd == "PSR":
            a, b, n, s, k = rest.split()
            out.append(psr_val(float(a), float(b), int(n), float(s), float(k)))
        elif cmd == "DSR":
            a, var_s, nt, no, s, k = rest.split()
            nt_i = int(nt)
            if nt_i == 0:
                out.append({"status": "UNAVAIL", "reason": "InsufficientObservations"})
            elif nt_i == 1:
                out.append(psr_val(float(a), 0.0, int(no), float(s), float(k)))
            elif var_s == "NONE" or float(var_s) == 0.0:
                out.append({"status": "UNAVAIL", "reason": "MissingTrialDistribution"})
            else:
                g = 0.5772156649015329
                zmax = -((1 - g) * norm_ppf(1 / nt_i) + g * norm_ppf(1 / (nt_i * math.e)))
                sr0 = math.sqrt(float(var_s)) * zmax
                out.append(psr_val(float(a), sr0, int(no), float(s), float(k)))
        elif cmd == "MIN_TRL":
            a, b, s, k, c = rest.split()
            sr_h, sr_b, sk, ku, cf = float(a), float(b), float(s), float(k), float(c)
            if sr_h <= sr_b:
                out.append({"status": "UNAVAIL", "reason": "NonPositiveEdge"})
            else:
                vt = 1.0 - sk * sr_h + 0.25 * (ku - 1.0) * sr_h * sr_h
                out.append({"status": "OK", "value": 1.0 + vt * (norm_ppf(cf) / (sr_h - sr_b)) ** 2})
        elif cmd == "MIN_BTL":
            nt_s, tsr_s = rest.split()
            nt_i = int(nt_s)
            if nt_i < 2:
                out.append({"status": "UNAVAIL", "reason": "InsufficientObservations"})
            else:
                out.append({"status": "OK", "value": 2.0 * math.log(nt_i) / (float(tsr_s) ** 2)})
        elif cmd == "PBO":
            import itertools

            s_str, mat_s = rest.split(" ", 1)
            s_parts = int(s_str)
            mat = [[float(v) for v in row.split(",")] for row in mat_s.split("|")]
            t_rows, m_cols = len(mat), len(mat[0])
            blk = t_rows // s_parts
            logits = []
            overfit = 0
            losses = 0

            def sc(vals):
                mu = sum(vals) / len(vals)
                var = sum((v - mu) ** 2 for v in vals) / (len(vals) - 1)
                return (0.0 if mu == 0.0 else math.copysign(math.inf, mu)) if var == 0.0 else mu / math.sqrt(var)

            for is_blks in itertools.combinations(range(s_parts), s_parts // 2):
                is_set = set(is_blks)
                is_sc = [sc([mat[b * blk + r][m] for b in range(s_parts) if b in is_set for r in range(blk)]) for m in range(m_cols)]
                oos_sc = [sc([mat[b * blk + r][m] for b in range(s_parts) if b not in is_set for r in range(blk)]) for m in range(m_cols)]
                best = max(range(m_cols), key=lambda m: (is_sc[m], -m))
                tgt = oos_sc[best]
                lt = sum(1 for v in oos_sc if v < tgt)
                eq = sum(1 for v in oos_sc if v == tgt)
                w = (lt + 0.5 * (eq + 1)) / (m_cols + 1)
                lg = math.log(w / (1.0 - w))
                overfit += lg <= 0.0
                losses += tgt < 0.0
                logits.append(lg)
            n_sp = len(logits)
            out.append({"status": "OK_PBO", "pbo": overfit / n_sp, "prob_oos_loss": losses / n_sp, "logit_mean": sum(logits) / n_sp, "num_splits": n_sp})
        else:
            raise AssertionError(f"unexpected cmd: {cmd}")
    return out


class TestV618TemporalPartitioning(unittest.TestCase):
    def test_01_02_rolling_and_expanding_walk_forward(self):
        ivs = make_intervals(10, step_ms=1000, label_span_ms=500)
        rolling = qual.rolling_walk_forward(ivs, train_size=4, test_size=2, step=2)
        self.assertEqual([f.train_indices for f in rolling], [(0, 1, 2, 3), (2, 3, 4, 5), (4, 5, 6, 7)])
        self.assertEqual([f.test_indices for f in rolling], [(4, 5), (6, 7), (8, 9)])

        expanding = qual.expanding_walk_forward(ivs, min_train_size=4, test_size=2, step=2)
        self.assertEqual([f.train_indices for f in expanding], [(0, 1, 2, 3), (0, 1, 2, 3, 4, 5), (0, 1, 2, 3, 4, 5, 6, 7)])
        self.assertEqual([f.test_indices for f in expanding], [(4, 5), (6, 7), (8, 9)])

    def test_03_04_06_purged_k_fold_overlap_and_embargo(self):
        ivs = make_intervals(12, step_ms=1000, label_span_ms=2500)
        folds = qual.purged_k_fold(ivs, n_splits=3, purge_ms=500, embargo_ms=1500)
        self.assertEqual(len(folds), 3)
        # The latest test label matures at 9500. Purge includes 10000 and
        # embargo includes 11000, so observation 11 is embargoed.
        f1 = folds[1]
        self.assertEqual(f1.test_indices, (4, 5, 6, 7))
        self.assertEqual(f1.train_indices, (0,))
        self.assertEqual(f1.purged_indices, (1, 2, 3, 8, 9, 10))
        self.assertEqual(f1.embargoed_indices, (11,))

    def test_purge_uses_closed_effective_horizons(self):
        maturity = [(10, 12, 18), (15, 16, 16), (18, 20, 20), (19, 22, 22)]
        observation_end = [(0, 15, 5), (10, 12, 12), (20, 25, 21)]
        symmetric = [(0, 4, 4), (2, 5, 5), (10, 12, 12), (15, 16, 16), (17, 19, 19), (18, 20, 20)]
        near_max = [(0, 4, 4), (10, 12, (1 << 63) - 3), (20, 21, 21)]
        cases = (
            ("held-out label", maturity, 0, 0, (3,), (1, 2)),
            ("training observation", observation_end, 1, 0, (2,), (0,)),
            ("symmetric margin", symmetric, 2, 5, (0, 5), (1, 3, 4)),
            ("i64 boundary", near_max, 1, 2, (0,), (2,)),
        )
        for name, rows, test_pos, margin, train, purged in cases:
            with self.subTest(name=name):
                ivs = [qual.ObservationInterval(i, *row) for i, row in enumerate(rows)]
                fold = qual._build_purged_fold(ivs, 0, [(test_pos, test_pos + 1)], margin, 0)
                self.assertEqual(fold.test_indices, (test_pos,))
                self.assertEqual(fold.train_indices, train)
                self.assertEqual(fold.purged_indices, purged)
                self.assertEqual(fold.embargoed_indices, ())

    def test_embargo_after_maturity_with_purge_precedence(self):
        rows = [(0, 5, 5), (10, 12, 18), (15, 16, 16), (18, 19, 19),
                (20, 21, 21), (21, 22, 22), (25, 26, 26), (26, 27, 27)]
        ivs = [qual.ObservationInterval(i, *row) for i, row in enumerate(rows)]
        cases = (
            (0, 7, (0, 7), (2, 3), (4, 5, 6)),
            (2, 7, (0, 7), (2, 3, 4), (5, 6)),
            (7, 5, (7,), (0, 2, 3, 4, 5, 6), ()),
        )
        for purge, embargo, train, purged, embargoed in cases:
            with self.subTest(purge=purge, embargo=embargo):
                fold = qual._build_purged_fold(ivs, 0, [(1, 2)], purge, embargo)
                self.assertEqual(fold.train_indices, train)
                self.assertEqual(fold.purged_indices, purged)
                self.assertEqual(fold.embargoed_indices, embargoed)

    def test_cpcv_partitions_disjoint_groups_by_individual_horizons(self):
        rows = [(0, 2, 8), (5, 7, 14), (15, 17, 17), (25, 27, 27),
                (40, 42, 42), (45, 47, 55), (57, 59, 59), (70, 72, 72)]
        ivs = [qual.ObservationInterval(i, *row) for i, row in enumerate(rows)]
        folds = list(qual.iter_cpcv(ivs, n_groups=4, k_test_groups=2, purge_ms=1, embargo_ms=3))
        expected = [
            ((0, 1, 2, 3), (4, 5, 6, 7), (), ()),
            ((0, 1, 4, 5), (3, 7), (2,), (6,)),
            ((0, 1, 6, 7), (3, 4, 5), (2,), ()),
            ((2, 3, 4, 5), (0, 7), (1,), (6,)),
            ((2, 3, 6, 7), (0, 4, 5), (1,), ()),
            ((4, 5, 6, 7), (0, 1, 2, 3), (), ()),
        ]
        actual = [(f.test_indices, f.train_indices, f.purged_indices, f.embargoed_indices) for f in folds]
        self.assertEqual(actual, expected)

    def test_purge_builder_rejects_negative_or_boolean_windows(self):
        ivs = make_intervals(3)
        for purge, embargo, parameter in ((-1, 0, "purge_ms"), (0, -1, "embargo_ms"),
                                          (True, 0, "purge_ms"), (0, True, "embargo_ms")):
            with self.subTest(purge=purge, embargo=embargo):
                with self.assertRaisesRegex(ValueError, f"invalid {parameter}"):
                    qual._build_purged_fold(ivs, 0, [(1, 2)], purge, embargo)

    def test_05_cpcv_combinations_paths_and_lazy_iteration(self):
        ivs = make_intervals(12, step_ms=1000, label_span_ms=1200)
        self.assertEqual(qual.cpcv_combination_count(6, 2), 15)
        self.assertEqual(qual.cpcv_path_count(6, 2), 5)
        gen = qual.iter_cpcv(ivs, n_groups=6, k_test_groups=2, purge_ms=0, embargo_ms=1000)
        folds = list(gen)
        self.assertEqual(len(folds), 15)
        for fold in folds:
            self.assertEqual(len(fold.test_indices), 4)
            self.assertTrue(fold.train_indices)
            self.assertFalse(set(fold.train_indices).intersection(fold.test_indices))
        with self.assertRaisesRegex(ValueError, "combination bound"):
            list(qual.iter_cpcv(make_intervals(20), n_groups=20, k_test_groups=10, max_combinations=100))

    def test_06_reconstruct_cpcv_paths_bijection_and_canonical_oracle(self):
        # Canonical (6, 2) matrix matching Rust tide_lab::math::reconstruct_cpcv_paths byte-for-byte.
        expected_6_2 = (
            (0, 0, 1, 2, 3, 4),
            (1, 5, 5, 6, 7, 8),
            (2, 6, 9, 9, 10, 11),
            (3, 7, 10, 12, 12, 13),
            (4, 8, 11, 13, 14, 14),
        )
        self.assertEqual(qual.reconstruct_cpcv_paths(6, 2), expected_6_2)
        self.assertEqual(qual.reconstruct_cpcv_paths(5, 1), ((0, 1, 2, 3, 4),))

        import itertools
        for n in range(2, 9):
            for k in range(1, n):
                combos = list(itertools.combinations(range(n), k))
                paths = qual.reconstruct_cpcv_paths(n, k)
                self.assertEqual(len(paths), qual.cpcv_path_count(n, k))
                split_counts = [0] * len(combos)
                seen_pairs = set()
                for path in paths:
                    self.assertEqual(len(path), n)
                    for g, split_idx in enumerate(path):
                        self.assertIn(g, combos[split_idx])
                        self.assertNotIn((split_idx, g), seen_pairs)
                        seen_pairs.add((split_idx, g))
                        split_counts[split_idx] += 1
                self.assertEqual(split_counts, [k] * len(combos))
                self.assertEqual(len(seen_pairs), len(combos) * k)

        with self.assertRaisesRegex(ValueError, "combination bound"):
            qual.reconstruct_cpcv_paths(20, 10, max_combinations=100)
        with self.assertRaisesRegex(ValueError, "max_combinations"):
            qual.reconstruct_cpcv_paths(4, 2, max_combinations=0)

    def test_07_08_empty_invalid_and_unordered_partitions_rejected(self):
        unordered = [
            qual.ObservationInterval(0, 2000, 2500, 2600),
            qual.ObservationInterval(1, 1000, 1500, 1600),
        ]
        with self.assertRaisesRegex(ValueError, "chronological"):
            qual.validate_chronological_intervals(unordered)
        with self.assertRaises(ValueError):
            qual.rolling_walk_forward([], train_size=2, test_size=1)
        with self.assertRaises(ValueError):
            qual.purged_k_fold(make_intervals(4), n_splits=5)
        # Excessively large embargo leaves empty train fold -> rejected.
        with self.assertRaisesRegex(ValueError, "empty train"):
            qual.purged_k_fold(make_intervals(6, step_ms=1000, label_span_ms=10000), n_splits=3, purge_ms=5000)


class TestV618LeakagePrevention(unittest.TestCase):
    def test_09_10_11_12_13_leakage_guards(self):
        with self.assertRaisesRegex(ValueError, "feature leakage"):
            qual.validate_feature_availability([1000, 2050], [1000, 2000])
        qual.validate_feature_availability([900, 2000], [1000, 2000])

        with self.assertRaisesRegex(ValueError, "label leakage"):
            qual.validate_label_availability([1500, 2100], cutoff_ms=2000)
        qual.validate_label_availability([1500, 2000], cutoff_ms=2000)

        with self.assertRaisesRegex(ValueError, "preprocessing leakage"):
            qual.validate_preprocessing_fit([1000, 5001], train_end_ms=5000)
        qual.validate_preprocessing_fit([1000, 5000], train_end_ms=5000)

        with self.assertRaisesRegex(ValueError, "warmup"):
            qual.validate_warmup_boundary(warmup_count=10, available_history_count=5)
        with self.assertRaisesRegex(ValueError, "future"):
            qual.validate_warmup_boundary(warmup_count=5, available_history_count=10, future_rows_used=1)
        qual.validate_warmup_boundary(warmup_count=5, available_history_count=10, future_rows_used=0)

        with self.assertRaisesRegex(ValueError, "parameter selection"):
            qual.validate_parameter_selection(["train", "holdout"])
        with self.assertRaisesRegex(ValueError, "parameter selection"):
            qual.validate_parameter_selection(["development", "test"])
        qual.validate_parameter_selection(["development", "validation"])

    def test_14_repeated_holdout_access_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            dev, val, hold, reg, engine, code_files, _ = register_completed_v2(Path(tmp))
            # Manually place two holdout attempts touching the same holdout hash.
            h1 = experiments.register_experiment(
                make_spec_v2(), dev, val, hold, reg, "holdout", engine_path=engine, code_files=code_files
            )
            self.assertTrue(h1.is_dir())
            qual.check_single_touch_holdout_registry(reg)
            # Duplicate the holdout manifest under a second attempt dir to simulate bypassed lock.
            h2 = reg / "attempt-dup-holdout"
            h2.mkdir()
            m = json.loads((h1 / "manifest.json").read_text(encoding="utf-8"))
            m["attempt_id"] = h2.name
            m["manifest_sha256"] = experiments.digest({k: v for k, v in m.items() if k != "manifest_sha256"})
            experiments.write_new(h2 / "manifest.json", m)
            with self.assertRaisesRegex(ValueError, "holdout"):
                qual.check_single_touch_holdout_registry(reg)


class TestV618SimulationRobustness(unittest.TestCase):
    def test_31_32_33_34_35_calibration_cost_shock_no_double_count(self):
        sessions = make_sessions([10_000, 12_000, 8_000, 9_000], fees_p=500, turnover_p=100_000)
        base = qual.evaluate_cost_sensitivity(sessions, "BASELINE", fidelity="TOP_OF_BOOK", cost_basis="NET")
        cons = qual.evaluate_cost_sensitivity(sessions, "CONSERVATIVE", fidelity="TOP_OF_BOOK", cost_basis="NET")
        strs = qual.evaluate_cost_sensitivity(sessions, "STRESSED", fidelity="TOP_OF_BOOK", cost_basis="NET")
        # SYNTHETIC and L2_DEPTH (from experiments.SCHEMA_V2_DATA_FIDELITY) are accepted with no OHLCV fallback.
        for fid in ("SYNTHETIC", "L2_DEPTH"):
            fid_res = qual.evaluate_cost_sensitivity(sessions, "BASELINE", fidelity=fid, cost_basis="NET")
            self.assertEqual(fid_res["fidelity"], fid)
            self.assertEqual(fid_res["modeled_spread_fallback_p"], 0)
        self.assertEqual(base["calibration_status"], "UNCALIBRATED")
        self.assertEqual(base["observation_kind"], "ESTIMATED")
        # NET basis: baseline_net = sum(net_p) = 39000; 2x cost shock deducts 1x extra fees = 2000 -> 37000
        self.assertEqual(base["baseline_net_p"], 39_000)
        self.assertEqual(base["modeled_spread_fallback_p"], 0)
        self.assertEqual(base["double_cost_shock_net_p"], 37_000)
        # GROSS basis subtracts 1x fees (37000) and 2x fees (35000) — never double-counts on NET.
        gross = qual.evaluate_cost_sensitivity(sessions, "BASELINE", fidelity="TOP_OF_BOOK", cost_basis="GROSS")
        self.assertEqual(gross["baseline_net_p"], 37_000)
        self.assertEqual(gross["double_cost_shock_net_p"], 35_000)
        # OHLCV applies fallback half-spread; gap session adds extra gap slippage.
        gap_sessions = make_sessions([10_000], fees_p=500, turnover_p=100_000)
        gap_sessions[0]["is_gap"] = True
        ohlcv_strs = qual.evaluate_cost_sensitivity(gap_sessions, "STRESSED", fidelity="OHLCV", cost_basis="NET")
        self.assertGreater(ohlcv_strs["modeled_spread_fallback_p"], 0)
        self.assertGreater(ohlcv_strs["modeled_gap_cost_p"], 0)
        self.assertGreaterEqual(base["stressed_profile_net_p"], cons["stressed_profile_net_p"])
        self.assertGreaterEqual(cons["stressed_profile_net_p"], strs["stressed_profile_net_p"])

    def test_36_37_deterministic_paired_bootstrap_and_paise_aggregate(self):
        sessions = make_sessions([10_000, 15_000, -2_000, 12_000])
        agg = evaluate.aggregate(sessions)
        self.assertEqual(agg["net_p"], 35_000)
        b1 = evaluate.whole_session_bootstrap([s["net_p"] for s in sessions])
        b2 = evaluate.whole_session_bootstrap([s["net_p"] for s in sessions])
        self.assertEqual(b1, b2)
        self.assertEqual(b1["seed"], 20261219)
        self.assertEqual(b1["resamples"], 10_000)


class TestV618QualificationOutcomes(unittest.TestCase):
    def test_38_43_controlled_synthetic_qualified_simulation_only(self):
        with tempfile.TemporaryDirectory() as tmp:
            sessions = make_sessions([12_000, 15_000, 9_000, 18_000, 11_000, 16_000, 13_000, 14_000], fees_p=400)
            dev, val, hold, reg, engine, code_files, attempt = register_completed_v2(Path(tmp), sessions=sessions)
            # Clear non-overfit performance matrix (strategy 1 consistently best)
            mat = [
                [-0.01, 0.05, 0.00],
                [-0.02, 0.06, 0.01],
                [0.00, 0.04, -0.01],
                [-0.01, 0.07, 0.00],
                [-0.01, 0.05, 0.01],
                [-0.02, 0.06, 0.00],
                [0.00, 0.04, 0.01],
                [-0.01, 0.05, -0.01],
            ]
            res = qual.qualify_experiment(
                attempt,
                reg,
                sessions=sessions,
                performance_matrix=mat,
                num_pbo_partitions=4,
                trial_sharpes=[2.5],
                effective_independent_trials=1,
                effective_trials_assumption="single preregistered logical trial",
                development=dev,
                validation=val,
                holdout=hold,
                engine_path=engine,
                code_files=code_files,
                math_runner=stdlib_math_runner,
            )
            self.assertEqual(res["outcome"], qual.OUTCOME_QUALIFIED)
            self.assertEqual(res["execution_mode"], "SIMULATION_ONLY")
            self.assertFalse(res["authorizes_live_trading"])
            self.assertFalse(res["guarantees_profitability"])
            for field in (
                "experiment_id", "candidate_sha256", "strategy_version", "validated_params",
                "dataset_hashes", "evaluation_criteria", "sample_counts", "logical_trial_evidence",
                "effective_trials_assumption", "metrics", "cost_sensitivity", "calibration_profile",
                "validation_methodology", "failed_checks", "rationale", "known_limitations",
            ):
                self.assertIn(field, res)

    def test_15_16_17_18_19_20_21_integrity_and_retry_contamination(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            sessions = make_sessions([10_000, 11_000, 9_000, 12_000])
            dev, val, hold, reg, engine, code_files, attempt = register_completed_v2(root, sessions=sessions)

            # 18: Dataset drift -> INVALID_EXPERIMENT
            orig_v = (val / "v.csv").read_bytes()
            (val / "v.csv").write_text(quotes(5, [("strong", 99)]), encoding="ascii")
            drifted = qual.qualify_experiment(
                attempt, reg, sessions=sessions, trial_sharpes=[1.5],
                effective_independent_trials=1, development=dev, validation=val, holdout=hold,
                engine_path=engine, code_files=code_files, math_runner=stdlib_math_runner,
            )
            self.assertEqual(drifted["outcome"], qual.OUTCOME_INVALID_EXPERIMENT)
            (val / "v.csv").write_bytes(orig_v)

            # 17: Corrupted manifest -> INVALID_EXPERIMENT
            orig_s = (attempt / "sessions.jsonl").read_bytes()
            (attempt / "sessions.jsonl").write_text('{"tampered":true}\n', encoding="utf-8")
            corrupted = qual.qualify_experiment(
                attempt, reg, sessions=sessions, trial_sharpes=[1.5],
                effective_independent_trials=1, math_runner=stdlib_math_runner,
            )
            self.assertEqual(corrupted["outcome"], qual.OUTCOME_INVALID_EXPERIMENT)
            (attempt / "sessions.jsonl").write_bytes(orig_s)

            # 15 & 21: Truncated / missing trial history -> INVALID_EXPERIMENT
            missing_trials = qual.qualify_experiment(
                attempt, reg, sessions=sessions, trial_sharpes=[],
                effective_independent_trials=1, math_runner=stdlib_math_runner,
            )
            self.assertEqual(missing_trials["outcome"], qual.OUTCOME_INVALID_EXPERIMENT)

            # 16: Retries must NOT inflate logical_trial_count or effective_independent_trials.
            r2_root = root / "retry_case"
            d2, v2, h2, reg2, e2, c2 = make_env(r2_root)
            a1 = experiments.register_experiment(make_spec_v2(), d2, v2, h2, reg2, "validation", engine_path=e2, code_files=c2)
            with self.assertRaises(ValueError):
                def _fail(h, t, tk, on_session=None):
                    raise ValueError("transient")
                experiments.execute_attempt(a1, d2, v2, h2, evaluator=_fail, engine_path=e2, code_files=c2)
            m1 = json.loads((a1 / "manifest.json").read_text(encoding="utf-8"))
            a2 = experiments.register_experiment(
                make_spec_v2(), d2, v2, h2, reg2, "validation",
                parent_attempt_id=m1["attempt_id"], engine_path=e2, code_files=c2,
            )
            def _ok(h, t, tk, on_session=None):
                for s in sessions:
                    on_session({"date": s["date"], "sha256": "1" * 64, "status": "COMPLETE", "net_p": s["net_p"]})
                return {"mode": "SIMULATION_ONLY", "strategy_qualification": "UNQUALIFIED", "engine_sha256": experiments.file_sha256(e2)}
            experiments.execute_attempt(a2, d2, v2, h2, evaluator=_ok, engine_path=e2, code_files=c2)
            res_retry = qual.qualify_experiment(
                a2, reg2, sessions=sessions, trial_sharpes=[2.0],
                effective_independent_trials=1, development=d2, validation=v2, holdout=h2,
                engine_path=e2, code_files=c2, math_runner=stdlib_math_runner,
            )
            self.assertEqual(res_retry["logical_trial_evidence"]["logical_trial_count"], 1)
            self.assertEqual(res_retry["logical_trial_evidence"]["execution_attempt_count"], 2)
            self.assertEqual(res_retry["logical_trial_evidence"]["retry_count"], 1)
            # Claiming effective_independent_trials=2 when logical_trial_count=1 -> INVALID_EXPERIMENT
            bad_eff = qual.qualify_experiment(
                a2, reg2, sessions=sessions, trial_sharpes=[2.0],
                effective_independent_trials=2, math_runner=stdlib_math_runner,
            )
            self.assertEqual(bad_eff["outcome"], qual.OUTCOME_INVALID_EXPERIMENT)

            # 20: Legacy schema=1 attempt can NEVER produce QUALIFIED.
            leg_dir = reg / "attempt-legacy-1"
            leg_dir.mkdir()
            experiments.write_new(leg_dir / "manifest.json", {"schema": 1, "candidate_sha256": "a" * 64, "stage": "validation"})
            leg_res = qual.qualify_experiment(
                leg_dir, reg, sessions=sessions, trial_sharpes=[2.0],
                effective_independent_trials=1, math_runner=stdlib_math_runner,
            )
            self.assertEqual(leg_res["outcome"], qual.OUTCOME_INVALID_EXPERIMENT)

    def test_22_23_24_25_39_40_42_rejected_and_insufficient_evidence(self):
        with tempfile.TemporaryDirectory() as tmp:
            # 22 & 40: Insufficient sessions -> INSUFFICIENT_EVIDENCE
            few_s = make_sessions([10_000, 12_000])
            _, _, _, reg_f, _, _, att_f = register_completed_v2(Path(tmp) / "few", sessions=few_s)
            few = qual.qualify_experiment(
                att_f, reg_f, sessions=few_s,
                trial_sharpes=[2.0], effective_independent_trials=1, math_runner=stdlib_math_runner,
            )
            self.assertEqual(few["outcome"], qual.OUTCOME_INSUFFICIENT_EVIDENCE)

            # 23 & 25: Constant zero-variance returns -> INSUFFICIENT_EVIDENCE (undefined Sharpe)
            const_s = make_sessions([5_000, 5_000, 5_000, 5_000])
            _, _, _, reg_c, _, _, att_c = register_completed_v2(Path(tmp) / "const", sessions=const_s)
            const = qual.qualify_experiment(
                att_c, reg_c, sessions=const_s,
                trial_sharpes=[2.0], effective_independent_trials=1, math_runner=stdlib_math_runner,
            )
            self.assertEqual(const["outcome"], qual.OUTCOME_INSUFFICIENT_EVIDENCE)

            # 39: Negative net edge (with matrix supplied) -> REJECTED
            neg_mat = [
                [-0.01, 0.05, 0.00],
                [-0.02, 0.06, 0.01],
                [0.00, 0.04, -0.01],
                [-0.01, 0.07, 0.00],
                [-0.01, 0.05, 0.01],
                [-0.02, 0.06, 0.00],
                [0.00, 0.04, 0.01],
                [-0.01, 0.05, -0.01],
            ]
            neg_s = make_sessions([-5_000, -8_000, -2_000, -4_000])
            _, _, _, reg_n, _, _, att_n = register_completed_v2(Path(tmp) / "neg", sessions=neg_s)
            neg = qual.qualify_experiment(
                att_n, reg_n, sessions=neg_s,
                performance_matrix=neg_mat,
                trial_sharpes=[-1.0], effective_independent_trials=1, math_runner=stdlib_math_runner,
            )
            self.assertEqual(neg["outcome"], qual.OUTCOME_REJECTED)

            pos_s = make_sessions([12_000, 15_000, 9_000, 18_000])
            _, _, _, reg, _, _, attempt = register_completed_v2(Path(tmp) / "pos", sessions=pos_s)

            # 27 & 30 & 42: Multiple logical trials with identical sharpes (var=0 -> MissingTrialDistribution) -> INSUFFICIENT_EVIDENCE
            mt_var0_dir = Path(tempfile.mkdtemp())
            try:
                md0, mv0, mh0, mreg0, me0, mc0 = make_env(mt_var0_dir)
                atts0 = []
                for idx in range(2):
                    sp0 = make_spec_v2(candidate_id=f"v0-{idx}", validated_params={"lookback": 5 + idx})
                    a0 = experiments.register_experiment(sp0, md0, mv0, mh0, mreg0, "validation", engine_path=me0, code_files=mc0)
                    def _ok0(h, t, tk, on_session=None):
                        for s in pos_s:
                            on_session({"date": s["date"], "sha256": "1" * 64, "status": "COMPLETE", "net_p": s["net_p"]})
                        return {"mode": "SIMULATION_ONLY", "strategy_qualification": "UNQUALIFIED", "engine_sha256": experiments.file_sha256(me0)}
                    experiments.execute_attempt(a0, md0, mv0, mh0, evaluator=_ok0, engine_path=me0, code_files=mc0)
                    atts0.append(a0)
                r_var0 = qual.qualify_experiment(
                    atts0[-1], mreg0, sessions=pos_s,
                    performance_matrix=neg_mat,
                    trial_sharpes=[2.0, 2.0], effective_independent_trials=2, math_runner=stdlib_math_runner,
                )
                self.assertEqual(r_var0["outcome"], qual.OUTCOME_INSUFFICIENT_EVIDENCE)
            finally:
                import shutil
                shutil.rmtree(mt_var0_dir, ignore_errors=True)

            # Missing required metric (max_pbo set without performance_matrix) -> INSUFFICIENT_EVIDENCE
            no_pbo = qual.qualify_experiment(
                attempt, reg, sessions=pos_s,
                trial_sharpes=[2.0], effective_independent_trials=1, math_runner=stdlib_math_runner,
            )
            self.assertEqual(no_pbo["outcome"], qual.OUTCOME_INSUFFICIENT_EVIDENCE)

            # Non-COMPLETED attempt (REGISTERED) cannot be qualified even with valid envelope
            reg_only_dir = Path(tempfile.mkdtemp())
            try:
                rd, rv, rh, rreg, re_, rc = make_env(reg_only_dir)
                ra = experiments.register_experiment(make_spec_v2(), rd, rv, rh, rreg, "validation", engine_path=re_, code_files=rc)
                r_not_done = qual.qualify_experiment(
                    ra, rreg, sessions=make_sessions([12_000, 15_000, 9_000, 18_000]),
                    performance_matrix=neg_mat, trial_sharpes=[2.0], effective_independent_trials=1,
                    math_runner=stdlib_math_runner,
                )
                self.assertEqual(r_not_done["outcome"], qual.OUTCOME_INVALID_EXPERIMENT)
            finally:
                import shutil
                shutil.rmtree(reg_only_dir, ignore_errors=True)

            # Minimal/missing evaluation_criteria keys -> INVALID_EXPERIMENT
            bad_crit_dir = Path(tempfile.mkdtemp())
            try:
                _, _, _, creg, _, _, catt = register_completed_v2(
                    bad_crit_dir, spec=make_spec_v2(evaluation_criteria={"note": "incomplete"})
                )
                r_bad_crit = qual.qualify_experiment(
                    catt, creg, sessions=make_sessions([12_000, 15_000, 9_000, 18_000]),
                    performance_matrix=neg_mat, trial_sharpes=[2.0], effective_independent_trials=1,
                    math_runner=stdlib_math_runner,
                )
                self.assertEqual(r_bad_crit["outcome"], qual.OUTCOME_INVALID_EXPERIMENT)
            finally:
                import shutil
                shutil.rmtree(bad_crit_dir, ignore_errors=True)

            # Session count mismatch (1 logged vs 8 supplied) -> INVALID_EXPERIMENT
            count_mismatch = qual.qualify_experiment(
                attempt, reg, sessions=make_sessions([12_000] * 8),
                performance_matrix=neg_mat, trial_sharpes=[2.0], effective_independent_trials=1,
                math_runner=stdlib_math_runner,
            )
            self.assertEqual(count_mismatch["outcome"], qual.OUTCOME_INVALID_EXPERIMENT)
            # Session net_p mismatch against durable attempt sessions.jsonl -> INVALID_EXPERIMENT
            mismatch = qual.qualify_experiment(
                attempt, reg, sessions=[{"date": "2026-01-01", "flat": True, "closed": 2, "wins": 2, "net_p": 999_999, "locked": False}] + pos_s[1:],
                performance_matrix=neg_mat, trial_sharpes=[2.0], effective_independent_trials=1,
                math_runner=stdlib_math_runner,
            )
            self.assertEqual(mismatch["outcome"], qual.OUTCOME_INVALID_EXPERIMENT)
            # Non-flat session / invalid fidelity / non-bool is_gap fail closed without uncaught exceptions
            r_unflat = qual.qualify_experiment(
                attempt, reg, sessions=[{"date": "2026-01-01", "flat": False, "closed": 1, "wins": 0, "net_p": 1000, "locked": False}],
                performance_matrix=neg_mat, trial_sharpes=[2.0], effective_independent_trials=1,
                math_runner=stdlib_math_runner,
            )
            self.assertEqual(r_unflat["outcome"], qual.OUTCOME_INVALID_EXPERIMENT)
            with self.assertRaisesRegex(ValueError, "fidelity"):
                qual.evaluate_cost_sensitivity(make_sessions([1000]), "BASELINE", fidelity="OHLC")
            bad_gap = make_sessions([1000])
            bad_gap[0]["is_gap"] = "false"
            with self.assertRaisesRegex(ValueError, "is_gap"):
                qual.evaluate_cost_sensitivity(bad_gap, "BASELINE")

    def test_19_24_26_27_28_29_30_extra_contract_cases(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            sessions = make_sessions([12_000, 15_000, 9_000, 18_000, 11_000, 16_000, 13_000, 14_000], fees_p=400)
            _dev, _val, _hold, reg, _engine, _code_files, attempt = register_completed_v2(root, sessions=sessions)
            good_mat = [
                [-0.01, 0.05, 0.00],
                [-0.02, 0.06, 0.01],
                [0.00, 0.04, -0.01],
                [-0.01, 0.07, 0.00],
                [-0.01, 0.05, 0.01],
                [-0.02, 0.06, 0.00],
                [0.00, 0.04, 0.01],
                [-0.01, 0.05, -0.01],
            ]

            # 19: Candidate identity conflict -> INVALID_EXPERIMENT
            conflict = qual.qualify_experiment(
                attempt, reg, sessions=sessions, performance_matrix=good_mat,
                trial_sharpes=[2.5], effective_independent_trials=1,
                expected_candidate_sha256="f" * 64, math_runner=stdlib_math_runner,
            )
            self.assertEqual(conflict["outcome"], qual.OUTCOME_INVALID_EXPERIMENT)

            # 24: Invalid statistical assumptions (NaN risk_free_rate, non-positive ann_factor) -> INVALID_EXPERIMENT
            bad_rf = qual.qualify_experiment(
                attempt, reg, sessions=sessions, performance_matrix=good_mat,
                trial_sharpes=[2.5], effective_independent_trials=1,
                risk_free_rate=float("nan"), math_runner=stdlib_math_runner,
            )
            self.assertEqual(bad_rf["outcome"], qual.OUTCOME_INVALID_EXPERIMENT)
            bad_ann = qual.qualify_experiment(
                attempt, reg, sessions=sessions, performance_matrix=good_mat,
                trial_sharpes=[2.5], effective_independent_trials=1,
                annualization_factor=-252.0, math_runner=stdlib_math_runner,
            )
            self.assertEqual(bad_ann["outcome"], qual.OUTCOME_INVALID_EXPERIMENT)

            # 29: Overfitted PBO matrix (alternating regimes: winner in IS reverses in OOS -> PBO = 1.0) -> REJECTED
            overfit_mat = [
                [0.10, -0.02, 0.00],
                [0.101, -0.021, 0.001],
                [0.102, -0.019, -0.001],
                [0.099, -0.020, 0.00],
                [-0.10, 0.02, 0.00],
                [-0.101, 0.021, 0.001],
                [-0.102, 0.019, -0.001],
                [-0.099, 0.020, 0.00],
            ]
            bad_pbo = qual.qualify_experiment(
                attempt, reg, sessions=sessions, performance_matrix=overfit_mat,
                num_pbo_partitions=4, trial_sharpes=[2.5], effective_independent_trials=1,
                math_runner=stdlib_math_runner,
            )
            self.assertEqual(bad_pbo["outcome"], qual.OUTCOME_REJECTED)
            self.assertGreater(bad_pbo["metrics"]["pbo"]["pbo"], 0.50)

            # 28: n_sessions < ceil(MinTRL) -> INSUFFICIENT_EVIDENCE
            noisy_spec = make_spec_v2(
                candidate_id="qual-noisy",
                evaluation_criteria={
                    "min_sessions": 4, "min_trades": 4, "min_psr": 0.50,
                    "min_dsr": 0.50, "max_pbo": 0.50, "require_positive_net": True,
                    "require_positive_2x_cost_shock": False, "confidence_level": 0.99,
                    "target_annualized_sr": 1.0,
                },
            )
            noisy_dir = root / "noisy_reg"
            noisy_sessions = make_sessions([5_000, -4_800, 5_100, -4_700], fees_p=100)
            _, _, _, nreg, _, _, natt = register_completed_v2(noisy_dir, spec=noisy_spec, sessions=noisy_sessions)
            low_trl = qual.qualify_experiment(
                natt, nreg, sessions=noisy_sessions, performance_matrix=good_mat,
                num_pbo_partitions=4, trial_sharpes=[0.1], effective_independent_trials=1,
                math_runner=stdlib_math_runner,
            )
            self.assertEqual(low_trl["outcome"], qual.OUTCOME_INSUFFICIENT_EVIDENCE)

            # 26, 27, 30: Multi-trial registry DSR sensitivity (N=1 vs N=2) & MinBTL reference
            mt_dir = root / "multi_trial"
            md, mv, mh, mreg, me, mc = make_env(mt_dir)
            attempts = []
            for idx in range(5):
                sp = make_spec_v2(
                    candidate_id=f"mt-{idx}",
                    validated_params={"lookback": 5 + idx},
                    evaluation_criteria={
                        "min_sessions": 4, "min_trades": 4, "min_psr": 0.50,
                        "min_dsr": 0.10, "max_pbo": 0.50, "require_positive_net": True,
                        "require_positive_2x_cost_shock": False, "confidence_level": 0.95,
                        "target_annualized_sr": 1.0,
                    },
                )
                att = experiments.register_experiment(sp, md, mv, mh, mreg, "validation", engine_path=me, code_files=mc)
                def _ok(h, t, tk, on_session=None):
                    for s in sessions:
                        on_session({"date": s["date"], "sha256": "1" * 64, "status": "COMPLETE", "net_p": s["net_p"]})
                    return {"mode": "SIMULATION_ONLY", "strategy_qualification": "UNQUALIFIED", "engine_sha256": experiments.file_sha256(me)}
                experiments.execute_attempt(att, md, mv, mh, evaluator=_ok, engine_path=me, code_files=mc)
                attempts.append(att)
            sharpes_5 = [0.1, 0.4, 0.9, 1.5, 2.2]
            r_eff1 = qual.qualify_experiment(
                attempts[-1], mreg, sessions=sessions, performance_matrix=good_mat,
                trial_sharpes=sharpes_5, effective_independent_trials=1,
                development=md, validation=mv, holdout=mh, engine_path=me, code_files=mc,
                math_runner=stdlib_math_runner,
            )
            r_eff5 = qual.qualify_experiment(
                attempts[-1], mreg, sessions=sessions, performance_matrix=good_mat,
                trial_sharpes=sharpes_5, effective_independent_trials=5,
                development=md, validation=mv, holdout=mh, engine_path=me, code_files=mc,
                math_runner=stdlib_math_runner,
            )
            self.assertGreater(r_eff1["metrics"]["dsr"]["value"], r_eff5["metrics"]["dsr"]["value"])
            self.assertAlmostEqual(
                r_eff5["metrics"]["min_btl"]["value"],
                2.0 * math.log(5.0),
                places=12,
            )


if __name__ == "__main__":
    unittest.main()
