"""Parallel verification suite (Workstream C): advanced math bridge command
parsing & dispatch, exhaustive paper promotion gate matrix, rejected experiment
accounting, stale-attempt interruption recovery, and supervisor checkpoint
tamper checks.

Pure Python 3.11 stdlib. NOT executed locally under workspace restrictions.
"""

from __future__ import annotations

import json
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import experiments
import qualification
import supervisor
from test_experiments_v2 import make_splits, spec_v2


class TestMathEvalBridgeCommands(unittest.TestCase):
    def test_parse_math_eval_line_covers_new_and_existing_tags(self) -> None:
        self.assertEqual(
            qualification._parse_math_eval_line("OK_BOOLS 1,0,1"),
            {"status": "OK_BOOLS", "values": [True, False, True]},
        )
        self.assertEqual(
            qualification._parse_math_eval_line("OK_BOOLS "),
            {"status": "OK_BOOLS", "values": []},
        )
        self.assertEqual(
            qualification._parse_math_eval_line("OK_OPT_USIZE NONE"),
            {"status": "OK_OPT_USIZE", "index": None},
        )
        self.assertEqual(
            qualification._parse_math_eval_line("OK_OPT_USIZE 4"),
            {"status": "OK_OPT_USIZE", "index": 4},
        )
        self.assertEqual(
            qualification._parse_math_eval_line("OK 1.5"),
            {"status": "OK", "value": 1.5},
        )

    def test_evaluate_advanced_metrics_dispatches_exact_commands(self) -> None:
        captured: list[list[str]] = []

        def fake_batch(commands, *, executable=None, timeout_seconds=None):
            captured.append(list(commands))
            out = [
                {"status": "OK", "value": 1.25},
                {"status": "OK", "value": 2.0},
                {"status": "OK", "value": 0.04},
                {"status": "OK", "value": 0.05},
                {"status": "OK_OPT_USIZE", "index": None},
            ]
            if len(commands) == 6:
                out.append({"status": "OK_BOOLS", "values": [True, False]})
            return out

        with mock.patch.object(qualification, "run_math_eval_batch", side_effect=fake_batch):
            without_p = qualification.evaluate_advanced_metrics_via_rust([0.01, -0.02])
            self.assertEqual(without_p["classification"], "SIMULATION_ONLY")
            self.assertNotIn("benjamini_hochberg_fdr", without_p)
            self.assertEqual(len(captured[0]), 5)
            self.assertTrue(captured[0][0].startswith("SORTINO "))
            self.assertTrue(captured[0][1].startswith("NET_PF "))
            self.assertTrue(captured[0][2].startswith("HIST_VAR "))
            self.assertTrue(captured[0][3].startswith("EXP_SHORTFALL "))
            self.assertTrue(captured[0][4].startswith("PAGE_HINKLEY "))

            with_p = qualification.evaluate_advanced_metrics_via_rust(
                [0.01, -0.02], p_values=[0.01, 0.80], alpha=0.05
            )
            self.assertIn("benjamini_hochberg_fdr", with_p)
            self.assertEqual(len(captured[1]), 6)
            self.assertTrue(captured[1][5].startswith("BH_FDR "))


class TestPaperPromotionGateMatrix(unittest.TestCase):
    def test_representative_gate_combinations_never_authorize_live(self) -> None:
        cases = [
            (qualification.OUTCOME_QUALIFIED, True, "APPROVE_PAPER_ONLY", "APPROVE_PAPER_ONLY"),
            (qualification.OUTCOME_QUALIFIED, False, "APPROVE_PAPER_ONLY", "ABSTAIN"),
            (qualification.OUTCOME_QUALIFIED, True, "REJECT", "REJECT"),
            (qualification.OUTCOME_QUALIFIED, True, "ABSTAIN", "ABSTAIN"),
            (qualification.OUTCOME_REJECTED, True, "APPROVE_PAPER_ONLY", "REJECT"),
            (qualification.OUTCOME_INSUFFICIENT_EVIDENCE, True, "APPROVE_PAPER_ONLY", "ABSTAIN"),
            (qualification.OUTCOME_INVALID_EXPERIMENT, True, "APPROVE_PAPER_ONLY", "ABSTAIN"),
        ]
        for holdout_outcome, stress_ok, reviewer_dec, expected in cases:
            res = qualification.independent_paper_review_gate(
                holdout_outcome=holdout_outcome,
                stress_passed=stress_ok,
                reviewer_decision=reviewer_dec,
                reviewer_id="reviewer-alpha",
            )
            self.assertEqual(res["final_status"], expected)
            self.assertEqual(res["classification"], "SIMULATION_ONLY")
            self.assertFalse(res["live_trading_authorized"])

        # Case-insensitivity & missing outcome key default to fail-closed ABSTAIN.
        res_ci = qualification.evaluate_paper_promotion_gate(
            {"outcome": qualification.OUTCOME_QUALIFIED},
            stress_passed=True,
            reviewer_decision=" approve_paper_only ",
            reviewer_id="  rev-ci  ",
        )
        self.assertEqual(res_ci["final_status"], "APPROVE_PAPER_ONLY")
        self.assertEqual(res_ci["reviewer_id"], "rev-ci")

        res_missing = qualification.evaluate_paper_promotion_gate(
            {},
            stress_passed=True,
            reviewer_decision="APPROVE_PAPER_ONLY",
            reviewer_id="rev-miss",
        )
        self.assertEqual(res_missing["final_status"], "ABSTAIN")

    def test_invalid_reviewer_inputs_raise_value_error(self) -> None:
        with self.assertRaises(ValueError):
            qualification.independent_paper_review_gate(
                holdout_outcome=qualification.OUTCOME_QUALIFIED,
                stress_passed=True,
                reviewer_decision="ENABLE_LIVE",
                reviewer_id="rev-1",
            )
        with self.assertRaises(ValueError):
            qualification.independent_paper_review_gate(
                holdout_outcome=qualification.OUTCOME_QUALIFIED,
                stress_passed=True,
                reviewer_decision="APPROVE_PAPER_ONLY",
                reviewer_id="   ",
            )


class TestExperimentsAndSupervisorRecovery(unittest.TestCase):
    def test_rejected_experiment_and_stale_running_recovery_preserve_audit(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_splits(root)

            # Register two independent logical trials: one rejected, one left RUNNING then recovered.
            a_rej = experiments.register_experiment(
                spec_v2(candidate_id="cand-rej"),
                dev,
                val,
                hold,
                reg,
                "validation",
                logical_trial_index=0,
                engine_path=engine,
                code_files=code,
            )
            experiments.transition_attempt(a_rej, "RUNNING", reason="start")
            experiments.transition_attempt(a_rej, "REJECTED", reason="low_dsr")

            a_stale = experiments.register_experiment(
                spec_v2(candidate_id="cand-stale"),
                dev,
                val,
                hold,
                reg,
                "validation",
                logical_trial_index=1,
                engine_path=engine,
                code_files=code,
            )
            experiments.transition_attempt(a_stale, "RUNNING", reason="simulated_crash")

            recovered = experiments.recover_stale_attempts(reg)
            self.assertEqual(len(recovered), 1)
            self.assertEqual(experiments.get_attempt_state(a_stale), "INTERRUPTED")
            self.assertTrue((a_stale / "interrupted.json").is_file())

            summary = experiments.summarize_registry(reg)
            self.assertEqual(summary["execution_attempt_count"], 2)
            self.assertEqual(summary["rejected_count"], 1)
            self.assertEqual(summary["interrupted_count"], 1)

    def test_invalid_experiment_schema_and_supervisor_missing_or_tampered_checkpoint(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with self.assertRaises(ValueError):
                experiments.validate_spec(spec_v2(execution_mode="LIVE"))

            state_dir = root / "sup-state"
            state_dir.mkdir(parents=True, exist_ok=True)
            missing_check = supervisor.verify_checkpoint_integrity(state_dir)
            self.assertFalse(missing_check["ok"])

            # Write a tampered checkpoint JSON and verify integrity check fails closed.
            cp_path = state_dir / supervisor.CHECKPOINT_FILENAME
            cp_path.write_text(
                json.dumps(
                    {
                        "schema": supervisor.SUPERVISOR_SCHEMA_VERSION,
                        "status": supervisor.STATUS_RUNNING,
                        "checkpoint_sha256": "0" * 64,
                    }
                ),
                encoding="utf-8",
            )
            tamper_check = supervisor.verify_checkpoint_integrity(state_dir)
            self.assertFalse(tamper_check["ok"])
            self.assertEqual(tamper_check["error"], "checkpoint hash tamper detected")


if __name__ == "__main__":
    unittest.main()
