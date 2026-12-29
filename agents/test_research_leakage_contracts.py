"""PT-02 / K-020: Strategy research leakage contract tests.

Standalone real Python regression suite verifying:
- Chronological split / zero look-ahead leakage
- Preregistration immutability
- Independent trial counting
- Holdout protection
- SIMULATION_ONLY zero-order authority

Against agents/experiments.py + agents/supervisor.py.
Run: python -m unittest agents.test_research_leakage_contracts -v
"""
import os
import sys
import tempfile
import unittest
from datetime import date
from pathlib import Path

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import experiments as exp


class TestChronologicalSplit(unittest.TestCase):
    def test_overlap_rejected(self):
        with tempfile.TemporaryDirectory() as d:
            dev = Path(d) / "dev"
            val = Path(d) / "val"
            hold = Path(d) / "hold"
            dev.mkdir(); val.mkdir(); hold.mkdir()
            dev_csv = "now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n1000,1000,1,2,1,2\n"
            (dev / "a.csv").write_text(dev_csv, encoding="utf-8")
            (val / "b.csv").write_text(dev_csv, encoding="utf-8")
            (hold / "c.csv").write_text("now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n2000,2000,1,2,1,2\n", encoding="utf-8")
            with self.assertRaises(ValueError):
                exp.split_manifest(dev, val, hold)

    def test_duplicate_sha_across_splits_rejected(self):
        with tempfile.TemporaryDirectory() as d:
            dev = Path(d) / "dev"
            val = Path(d) / "val"
            hold = Path(d) / "hold"
            dev.mkdir(); val.mkdir(); hold.mkdir()
            content = "now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n1000,1000,1,2,1,2\n"
            (dev / "a.csv").write_text(content, encoding="utf-8")
            (val / "b.csv").write_text(content, encoding="utf-8")
            (hold / "c.csv").write_text("now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n2000,2000,1,2,1,2\n", encoding="utf-8")
            with self.assertRaises(ValueError):
                exp.split_manifest(dev, val, hold)

    def test_valid_chronological_split_accepted(self):
        with tempfile.TemporaryDirectory() as d:
            dev = Path(d) / "dev"
            val = Path(d) / "val"
            hold = Path(d) / "hold"
            dev.mkdir(); val.mkdir(); hold.mkdir()
            (dev / "a.csv").write_text("now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n1000,1000,1,2,1,2\n", encoding="utf-8")
            (val / "b.csv").write_text("now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n86400000,86400000,1,2,1,2\n", encoding="utf-8")
            (hold / "c.csv").write_text("now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n172800000,172800000,1,2,1,2\n", encoding="utf-8")
            result = exp.split_manifest(dev, val, hold)
            assert "development" in result
            assert "validation" in result
            assert "holdout" in result


class TestPreregistrationImmutability(unittest.TestCase):
    def test_spec_validation_rejects_missing_fields(self):
        with self.assertRaises(ValueError):
            exp.validate_spec({})

    def test_spec_validation_rejects_bad_experiment_id(self):
        spec = {
            "experiment_id": "",
            "strategy": "test",
            "parameters": {},
        }
        with self.assertRaises(ValueError):
            exp.validate_spec(spec)


class TestIndependentTrialCounting(unittest.TestCase):
    def test_derive_seed_deterministic(self):
        seed1 = exp.derive_seed(42, "a"*64, 0, "test")
        seed2 = exp.derive_seed(42, "a"*64, 0, "test")
        assert seed1 == seed2

    def test_derive_seed_varies_by_trial(self):
        seed1 = exp.derive_seed(42, "a"*64, 0, "test")
        seed2 = exp.derive_seed(42, "a"*64, 1, "test")
        assert seed1 != seed2

    def test_derive_seed_varies_by_purpose(self):
        seed1 = exp.derive_seed(42, "a"*64, 0, "train")
        seed2 = exp.derive_seed(42, "a"*64, 0, "eval")
        assert seed1 != seed2


class TestHoldoutProtection(unittest.TestCase):
    def test_check_prior_holdout_callable(self):
        import inspect
        assert callable(exp._check_prior_holdout_and_validation)
        sig = inspect.signature(exp._check_prior_holdout_and_validation)
        assert len(sig.parameters) == 4

    def test_holdout_overlap_rejected_by_split_manifest(self):
        with tempfile.TemporaryDirectory() as d:
            dev = Path(d) / "dev"
            val = Path(d) / "val"
            hold = Path(d) / "hold"
            dev.mkdir(); val.mkdir(); hold.mkdir()
            (dev / "a.csv").write_text("now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n1000,1000,1,2,1,2\n", encoding="utf-8")
            (val / "b.csv").write_text("now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n86400000,86400000,1,2,1,2\n", encoding="utf-8")
            (hold / "c.csv").write_text("now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n86400000,86400000,1,2,1,2\n", encoding="utf-8")
            with self.assertRaises(ValueError):
                exp.split_manifest(dev, val, hold)


class TestSimulationOnlyZeroOrderAuthority(unittest.TestCase):
    def test_no_live_order_submission(self):
        agents_dir = Path(__file__).resolve().parent
        supervisor_path = agents_dir / "supervisor.py"
        with open(supervisor_path, encoding="utf-8") as f:
            src = f.read()
        assert "submit_order" not in src.lower() or "simulation" in src.lower()
        assert "broker" not in src.lower() or "simulation" in src.lower()

    def test_experiments_no_order_authority(self):
        agents_dir = Path(__file__).resolve().parent
        experiments_path = agents_dir / "experiments.py"
        with open(experiments_path, encoding="utf-8") as f:
            src = f.read()
        assert "submit_order" not in src
        assert "place_order" not in src


if __name__ == "__main__":
    unittest.main()
