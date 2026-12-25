"""Comprehensive V6-17 Experiment Registry tests (pure Python stdlib).

Covers all 24 requirements without compiling or invoking Cargo/agents.exe by
using stubbed evaluators, temp engine files, and temp tracked code files.
"""

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import experiments
from demo import quotes


def make_splits(root: Path):
    dev, val, hold, reg = (root / name for name in ("development", "validation", "holdout", "registry"))
    for folder in (dev, val, hold):
        folder.mkdir(parents=True, exist_ok=True)
    for day in range(3):
        (dev / f"{day}.csv").write_text(quotes(day, [("strong", 38)]), encoding="ascii")
    (val / "v.csv").write_text(quotes(5, [("strong", 38)]), encoding="ascii")
    (hold / "h.csv").write_text(quotes(7, [("strong", -9)]), encoding="ascii")
    engine = root / "fake_agents.exe"
    engine.write_bytes(b"FAKE_ENGINE_V1")
    code_file = root / "tracked_code.py"
    code_file.write_text("# tracked v1\n", encoding="utf-8")
    return dev, val, hold, reg, engine, {"tracked_code.py": code_file}


def spec_v1():
    return {
        "schema": 1,
        "candidate_id": "fixture-control",
        "instrument_id": "SYNTHETIC",
        "asset_class": "NSE_CASH_EQUITY",
        "currency": "INR",
        "data_classification": "TOP_OF_BOOK",
        "decoder_version": "fixture-v1",
        "clock_precision": "REPORTED_MILLISECONDS",
        "sequence_capability": "UNAVAILABLE",
        "fee_policy": "lab-compatibility",
        "matcher_assumptions": "full-size fixture",
        "model_version": "frozen-lab",
        "quality_omissions": "synthetic, no market depth or session coverage",
        "session_completeness": "synthetic bounded demonstration",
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
    }


def spec_v2(**overrides):
    base = {
        "schema": 2,
        "candidate_id": "fixture-v2",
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
        "quality_omissions": "synthetic, no market depth or session coverage",
        "session_completeness": "synthetic bounded demonstration",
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
        "hypothesis": "Momentum filter improves net paise over baseline on synthetic sessions",
        "strategy_id": "strat-momentum-v1",
        "strategy_version": "1.0.0",
        "validated_params": {"lookback": 5, "threshold_bps": 12.5},
        "calibration_profile": "BASELINE",
        "cost_assumptions": {"brokerage_bps": 2.0, "stt_bps": 10.0, "slippage_ticks": 1},
        "git_revision": "a" * 40,
        "evaluation_criteria": {"min_sessions": 1, "require_flat": True, "metric": "net_p"},
        "seed_schedule": {"master_seed": 20261225, "purposes": ["bootstrap", "partition", "stress"]},
    }
    base.update(overrides)
    return base


def stub_evaluator(status="COMPLETED", engine_path: Path | None = None, net_p: int = 100):
    def _run(history, target, tick, on_session=None):
        row = {
            "date": "1970-01-06",
            "sha256": "1" * 64,
            "status": "COMPLETE" if status != "FAILED" else "UNRESOLVED_OR_FAILED",
            "net_p": net_p,
        }
        if on_session is not None:
            on_session(row)
        if status == "FAILED":
            raise ValueError("simulated evaluator failure")
        return {
            "mode": "SIMULATION_ONLY",
            "strategy_qualification": "UNQUALIFIED",
            "totals": {"agents": {"net_p": net_p}, "baseline": {"net_p": 0}},
            "sessions": [row],
            "engine_sha256": experiments.file_sha256(engine_path) if engine_path else "2" * 64,
        }

    return _run


class ExperimentV2Tests(unittest.TestCase):
    def test_01_stable_experiment_id(self):
        with tempfile.TemporaryDirectory() as tmp:
            dev, val, hold, _, _, _ = make_splits(Path(tmp))
            splits = experiments.split_manifest(dev, val, hold)
            id1 = experiments.compute_experiment_id(spec_v2(), splits)
            reordered = spec_v2(
                validated_params={"threshold_bps": 12.5, "lookback": 5},
                cost_assumptions={"slippage_ticks": 1, "stt_bps": 10.0, "brokerage_bps": 2.0},
            )
            id2 = experiments.compute_experiment_id(reordered, splits)
            self.assertEqual(id1, id2)
            self.assertTrue(experiments.hex_digest(id1))

    def test_02_material_definition_changes_alter_experiment_id(self):
        with tempfile.TemporaryDirectory() as tmp:
            dev, val, hold, _, _, _ = make_splits(Path(tmp))
            splits = experiments.split_manifest(dev, val, hold)
            base_id = experiments.compute_experiment_id(spec_v2(), splits)
            variants = [
                spec_v2(hypothesis="Different hypothesis text"),
                spec_v2(strategy_version="1.0.1"),
                spec_v2(validated_params={"lookback": 6, "threshold_bps": 12.5}),
                spec_v2(calibration_profile="STRESSED"),
                spec_v2(cost_assumptions={"brokerage_bps": 5.0, "stt_bps": 10.0, "slippage_ticks": 1}),
                spec_v2(data_fidelity="SYNTHETIC"),
                spec_v2(git_revision="b" * 40),
                spec_v2(seed_schedule={"master_seed": 999, "purposes": ["bootstrap", "partition", "stress"]}),
            ]
            for variant in variants:
                self.assertNotEqual(base_id, experiments.compute_experiment_id(variant, splits))
            # Dataset split change also changes experiment_id.
            (val / "v.csv").write_text(quotes(5, [("strong", 40)]), encoding="ascii")
            changed_splits = experiments.split_manifest(dev, val, hold)
            self.assertNotEqual(base_id, experiments.compute_experiment_id(spec_v2(), changed_splits))

    def test_03_schema_v1_backward_compatibility(self):
        experiments.validate_spec(spec_v1())
        with tempfile.TemporaryDirectory() as tmp:
            _, _, _, reg, _, _ = make_splits(Path(tmp))
            reg.mkdir(parents=True)
            legacy_dir = reg / "attempt-legacy001"
            legacy_dir.mkdir()
            legacy_manifest = {
                "schema": 1,
                "candidate_sha256": "a" * 64,
                "stage": "validation",
                "identity": {"spec": spec_v1(), "splits": {"holdout": [{"date": "1970-01-08", "sha256": "c" * 64}]}},
                "strategy_qualification": "UNQUALIFIED",
            }
            experiments.write_new(legacy_dir / "manifest.json", legacy_manifest)
            experiments.write_new(
                legacy_dir / "result.json",
                {"status": "COMPLETED", "candidate_sha256": "a" * 64, "strategy_qualification": "UNQUALIFIED"},
            )
            summary = experiments.summarize_registry(reg)
            self.assertEqual(summary["execution_attempt_count"], 1)
            self.assertEqual(summary["legacy_count"], 1)
            integrity = experiments.verify_manifest_integrity(legacy_dir)
            self.assertEqual(integrity["status"], "LEGACY_UNAVAILABLE")

    def test_04_schema_v2_validation(self):
        experiments.validate_spec(spec_v2())
        bad_cases = [
            spec_v2(schema=3),
            spec_v2(hypothesis=""),
            spec_v2(strategy_id=""),
            spec_v2(strategy_version=""),
            spec_v2(validated_params={"bad": float("nan")}),
            spec_v2(calibration_profile="UNKNOWN_PROFILE"),
            spec_v2(cost_assumptions={}),
            spec_v2(git_revision="not-a-sha"),
            spec_v2(data_fidelity="UNKNOWN"),
            spec_v2(evaluation_criteria={}),
            spec_v2(seed_schedule={"master_seed": -1, "purposes": ["bootstrap"]}),
            spec_v2(seed_schedule={"master_seed": True, "purposes": ["bootstrap"]}),
            spec_v2(execution_mode="LIVE_TRADING"),
        ]
        for bad in bad_cases:
            with self.assertRaises(ValueError, msg=f"Should reject {bad!r}"):
                experiments.validate_spec(bad)

    def test_05_preregistration_immutability(self):
        with tempfile.TemporaryDirectory() as tmp:
            dev, val, hold, reg, engine, code_files = make_splits(Path(tmp))
            attempt = experiments.register_experiment(
                spec_v2(), dev, val, hold, reg, "validation", engine_path=engine, code_files=code_files
            )
            manifest_path = attempt / "manifest.json"
            original = json.loads(manifest_path.read_text(encoding="utf-8"))
            self.assertEqual(original["schema"], 2)
            # Exclusive write refuses overwriting existing manifest.
            with self.assertRaises(FileExistsError):
                experiments.write_new(manifest_path, original)
            # Tampering is detected by verify_manifest_integrity.
            original["identity"]["spec"]["hypothesis"] = "Altered post-hoc"
            manifest_path.write_text(json.dumps(original), encoding="utf-8")
            check = experiments.verify_manifest_integrity(attempt, development=dev, validation=val, holdout=hold, engine_path=engine, code_files=code_files)
            self.assertFalse(check["ok"])
            self.assertEqual(check["status"], "CORRUPTED")

    def test_06_duplicate_registration(self):
        with tempfile.TemporaryDirectory() as tmp:
            dev, val, hold, reg, engine, code_files = make_splits(Path(tmp))
            a1 = experiments.register_experiment(
                spec_v2(), dev, val, hold, reg, "validation", engine_path=engine, code_files=code_files
            )
            with self.assertRaisesRegex(ValueError, "duplicate"):
                experiments.register_experiment(
                    spec_v2(), dev, val, hold, reg, "validation", engine_path=engine, code_files=code_files
                )
            a2 = experiments.register_experiment(
                spec_v2(), dev, val, hold, reg, "validation",
                idempotent=True, engine_path=engine, code_files=code_files,
            )
            self.assertEqual(a1, a2)
            self.assertEqual(len(list(reg.glob("attempt-*"))), 1)

    def test_07_08_09_10_logical_trial_attempts_retries_and_counters(self):
        with tempfile.TemporaryDirectory() as tmp:
            dev, val, hold, reg, engine, code_files = make_splits(Path(tmp))
            # Logical trial 1: fails on attempt 1, succeeds on retry attempt 2.
            a1 = experiments.register_experiment(
                spec_v2(), dev, val, hold, reg, "validation", engine_path=engine, code_files=code_files
            )
            with self.assertRaisesRegex(ValueError, "simulated evaluator failure"):
                experiments.execute_attempt(
                    a1, dev, val, hold, evaluator=stub_evaluator("FAILED", engine), engine_path=engine, code_files=code_files
                )
            m1 = json.loads((a1 / "manifest.json").read_text(encoding="utf-8"))
            self.assertNotEqual(m1["logical_trial_id"], m1["attempt_id"])
            self.assertIsNone(m1["parent_attempt_id"])

            # Retry inherits logical_trial_id and links parent_attempt_id.
            a2 = experiments.register_experiment(
                spec_v2(), dev, val, hold, reg, "validation",
                parent_attempt_id=m1["attempt_id"], engine_path=engine, code_files=code_files,
            )
            self.assertNotEqual(a1, a2)
            m2 = json.loads((a2 / "manifest.json").read_text(encoding="utf-8"))
            self.assertEqual(m2["logical_trial_id"], m1["logical_trial_id"])
            self.assertEqual(m2["parent_attempt_id"], m1["attempt_id"])
            self.assertTrue(m2["is_retry"])
            self.assertEqual(m2["attempt_number"], 2)
            experiments.execute_attempt(
                a2, dev, val, hold, evaluator=stub_evaluator("COMPLETED", engine, net_p=250), engine_path=engine, code_files=code_files
            )

            # Cannot retry a COMPLETED attempt.
            with self.assertRaisesRegex(ValueError, "cannot retry"):
                experiments.register_experiment(
                    spec_v2(), dev, val, hold, reg, "validation",
                    parent_attempt_id=m2["attempt_id"], engine_path=engine, code_files=code_files,
                )

            # Logical trial 2 (different params) -> REJECTED.
            a3 = experiments.register_experiment(
                spec_v2(validated_params={"lookback": 10, "threshold_bps": 5.0}),
                dev, val, hold, reg, "validation", engine_path=engine, code_files=code_files,
            )
            experiments.execute_attempt(
                a3, dev, val, hold, evaluator=stub_evaluator("COMPLETED", engine, net_p=-50),
                outcome="REJECTED", engine_path=engine, code_files=code_files,
            )

            # History-derived summary (no mutable counter file needed).
            summary = experiments.summarize_registry(reg)
            self.assertEqual(summary["logical_trial_count"], 2)
            self.assertEqual(summary["execution_attempt_count"], 3)
            self.assertEqual(summary["retry_count"], 1)
            self.assertEqual(summary["failed_count"], 1)
            self.assertEqual(summary["completed_count"], 1)
            self.assertEqual(summary["rejected_count"], 1)

    def test_11_12_failed_and_rejected_preserved(self):
        with tempfile.TemporaryDirectory() as tmp:
            dev, val, hold, reg, engine, code_files = make_splits(Path(tmp))
            a1 = experiments.register_experiment(
                spec_v2(), dev, val, hold, reg, "validation", engine_path=engine, code_files=code_files
            )
            with self.assertRaises(ValueError):
                experiments.execute_attempt(
                    a1, dev, val, hold, evaluator=stub_evaluator("FAILED", engine), engine_path=engine, code_files=code_files
                )
            self.assertTrue((a1 / "failure.json").is_file())
            self.assertTrue((a1 / "sessions.jsonl").is_file())
            self.assertEqual(experiments.get_attempt_state(a1), "FAILED")

            a2 = experiments.register_experiment(
                spec_v2(validated_params={"lookback": 9, "threshold_bps": 2.0}),
                dev, val, hold, reg, "validation", engine_path=engine, code_files=code_files,
            )
            experiments.execute_attempt(
                a2, dev, val, hold, evaluator=stub_evaluator("COMPLETED", engine, net_p=-10),
                outcome="REJECTED", engine_path=engine, code_files=code_files,
            )
            self.assertTrue((a2 / "result.json").is_file())
            self.assertEqual(experiments.get_attempt_state(a2), "REJECTED")

    def test_13_interrupted_attempt_recovery(self):
        with tempfile.TemporaryDirectory() as tmp:
            dev, val, hold, reg, engine, code_files = make_splits(Path(tmp))
            a1 = experiments.register_experiment(
                spec_v2(), dev, val, hold, reg, "validation", engine_path=engine, code_files=code_files
            )
            experiments.transition_attempt(a1, "RUNNING", reason="simulated start")
            (a1 / "sessions.jsonl").write_text('{"date":"1970-01-06","status":"COMPLETE"}\n', encoding="utf-8")
            recovered = experiments.recover_stale_attempts(reg)
            m1 = json.loads((a1 / "manifest.json").read_text(encoding="utf-8"))
            self.assertEqual(recovered, [m1["attempt_id"]])
            self.assertEqual(experiments.get_attempt_state(a1), "INTERRUPTED")
            self.assertTrue((a1 / "interrupted.json").is_file())
            self.assertTrue((a1 / "sessions.jsonl").is_file())

    def test_14_active_attempt_protection(self):
        with tempfile.TemporaryDirectory() as tmp:
            dev, val, hold, reg, engine, code_files = make_splits(Path(tmp))
            a1 = experiments.register_experiment(
                spec_v2(), dev, val, hold, reg, "validation", engine_path=engine, code_files=code_files
            )
            experiments.transition_attempt(a1, "RUNNING", reason="active worker")
            # Hold the real OS advisory lock in a child process to avoid same-process flock/msvcrt edge cases.
            holder = subprocess.Popen(
                [
                    sys.executable,
                    "-c",
                    (
                        f"import sys\n"
                        f"sys.path.insert(0, {str(Path(__file__).resolve().parent)!r})\n"
                        f"from pathlib import Path\n"
                        f"import experiments\n"
                        f"with experiments.attempt_run_lock(Path({str(a1)!r})):\n"
                        f"    print('LOCKED', flush=True)\n"
                        f"    sys.stdin.readline()\n"
                    ),
                ],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                text=True,
            )
            try:
                self.assertEqual(holder.stdout.readline().strip(), "LOCKED")
                recovered = experiments.recover_stale_attempts(reg)
                self.assertEqual(recovered, [])
                self.assertEqual(experiments.get_attempt_state(a1), "RUNNING")
            finally:
                try:
                    if holder.poll() is None and holder.stdin is not None:
                        holder.stdin.write("\n")
                        holder.stdin.flush()
                except OSError:
                    pass
                try:
                    holder.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    holder.kill()
                    holder.wait(timeout=5)
                for pipe in (holder.stdin, holder.stdout):
                    if pipe is not None:
                        pipe.close()

    def test_15_invalid_lifecycle_transitions(self):
        with tempfile.TemporaryDirectory() as tmp:
            dev, val, hold, reg, engine, code_files = make_splits(Path(tmp))
            a1 = experiments.register_experiment(
                spec_v2(), dev, val, hold, reg, "validation", engine_path=engine, code_files=code_files
            )
            with self.assertRaisesRegex(ValueError, "invalid transition"):
                experiments.transition_attempt(a1, "COMPLETED")
            experiments.transition_attempt(a1, "RUNNING")
            experiments.transition_attempt(a1, "COMPLETED")
            for bad in ("RUNNING", "FAILED", "INTERRUPTED", "CANCELLED"):
                with self.assertRaisesRegex(ValueError, "invalid transition"):
                    experiments.transition_attempt(a1, bad)

    def test_16_concurrent_registration_guard(self):
        with tempfile.TemporaryDirectory() as tmp:
            reg = Path(tmp) / "registry"
            reg.mkdir()
            holder = subprocess.Popen(
                [
                    sys.executable,
                    "-c",
                    (
                        f"import sys\n"
                        f"sys.path.insert(0, {str(Path(__file__).resolve().parent)!r})\n"
                        f"from pathlib import Path\n"
                        f"import experiments\n"
                        f"with experiments.registry_guard(Path({str(reg)!r})):\n"
                        f"    print('GUARDED', flush=True)\n"
                        f"    sys.stdin.readline()\n"
                    ),
                ],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                text=True,
            )
            try:
                self.assertEqual(holder.stdout.readline().strip(), "GUARDED")
                with (
                    self.assertRaises((OSError, BlockingIOError)),
                    experiments.registry_guard(reg),
                ):
                    pass
            finally:
                try:
                    if holder.poll() is None and holder.stdin is not None:
                        holder.stdin.write("\n")
                        holder.stdin.flush()
                except OSError:
                    pass
                try:
                    holder.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    holder.kill()
                    holder.wait(timeout=5)
                for pipe in (holder.stdin, holder.stdout):
                    if pipe is not None:
                        pipe.close()

    def test_17_crash_consistency_durable_before_execution(self):
        with tempfile.TemporaryDirectory() as tmp:
            dev, val, hold, reg, engine, code_files = make_splits(Path(tmp))
            a1 = experiments.register_experiment(
                spec_v2(), dev, val, hold, reg, "validation", engine_path=engine, code_files=code_files
            )
            self.assertTrue((a1 / "manifest.json").is_file())
            self.assertTrue((a1 / "lifecycle.jsonl").is_file())
            self.assertEqual(experiments.get_attempt_state(a1), "REGISTERED")

            def crashing_eval(history, target, tick, on_session=None):
                on_session({"date": "1970-01-06", "status": "PARTIAL"})
                raise RuntimeError("simulated hard crash")

            with self.assertRaises(RuntimeError):
                experiments.execute_attempt(
                    a1, dev, val, hold, evaluator=crashing_eval, engine_path=engine, code_files=code_files
                )
            self.assertTrue((a1 / "sessions.jsonl").is_file())
            self.assertTrue((a1 / "failure.json").is_file())
            self.assertEqual(experiments.get_attempt_state(a1), "FAILED")
            self.assertIn("PARTIAL", (a1 / "sessions.jsonl").read_text(encoding="utf-8"))

    def test_18_deterministic_seed_schedule(self):
        s1 = experiments.derive_seed(20261225, "a" * 64, 0, "bootstrap")
        s2 = experiments.derive_seed(20261225, "a" * 64, 0, "bootstrap")
        s3 = experiments.derive_seed(20261225, "a" * 64, 1, "bootstrap")
        s4 = experiments.derive_seed(20261225, "a" * 64, 0, "partition")
        self.assertEqual(s1, s2)
        self.assertNotEqual(s1, s3)
        self.assertNotEqual(s1, s4)
        self.assertTrue(0 <= s1 < 2**64)

    def test_19_20_21_drift_detection(self):
        with tempfile.TemporaryDirectory() as tmp:
            dev, val, hold, reg, engine, code_files = make_splits(Path(tmp))
            a1 = experiments.register_experiment(
                spec_v2(), dev, val, hold, reg, "validation", engine_path=engine, code_files=code_files
            )
            experiments.execute_attempt(
                a1, dev, val, hold, evaluator=stub_evaluator("COMPLETED", engine), engine_path=engine, code_files=code_files
            )
            ok = experiments.verify_manifest_integrity(
                a1, development=dev, validation=val, holdout=hold, engine_path=engine, code_files=code_files
            )
            self.assertTrue(ok["ok"])
            self.assertEqual(ok["status"], "VALID")

            # Dataset drift
            orig_val = (val / "v.csv").read_bytes()
            (val / "v.csv").write_text(quotes(5, [("strong", 99)]), encoding="ascii")
            drift_ds = experiments.verify_manifest_integrity(
                a1, development=dev, validation=val, holdout=hold, engine_path=engine, code_files=code_files
            )
            self.assertEqual(drift_ds["status"], "DRIFTED")
            self.assertTrue(any("DATASET_DRIFT" in i for i in drift_ds["issues"]))
            (val / "v.csv").write_bytes(orig_val)

            # Code drift
            orig_code = code_files["tracked_code.py"].read_bytes()
            code_files["tracked_code.py"].write_text("# modified\n", encoding="utf-8")
            drift_code = experiments.verify_manifest_integrity(
                a1, development=dev, validation=val, holdout=hold, engine_path=engine, code_files=code_files
            )
            self.assertEqual(drift_code["status"], "DRIFTED")
            self.assertTrue(any("CODE_DRIFT" in i for i in drift_code["issues"]))
            code_files["tracked_code.py"].write_bytes(orig_code)

            # Executable drift
            engine.write_bytes(b"FAKE_ENGINE_V2")
            drift_exe = experiments.verify_manifest_integrity(
                a1, development=dev, validation=val, holdout=hold, engine_path=engine, code_files=code_files
            )
            self.assertEqual(drift_exe["status"], "DRIFTED")
            self.assertTrue(any("EXECUTABLE_DRIFT" in i for i in drift_exe["issues"]))

    def test_22_artifact_corruption_blocks_downstream(self):
        with tempfile.TemporaryDirectory() as tmp:
            dev, val, hold, reg, engine, code_files = make_splits(Path(tmp))
            a1 = experiments.register_experiment(
                spec_v2(), dev, val, hold, reg, "validation", engine_path=engine, code_files=code_files
            )
            experiments.execute_attempt(
                a1, dev, val, hold, evaluator=stub_evaluator("COMPLETED", engine), engine_path=engine, code_files=code_files
            )
            # Tamper sessions.jsonl
            (a1 / "sessions.jsonl").write_text('{"tampered":true}\n', encoding="utf-8")
            check = experiments.verify_manifest_integrity(
                a1, development=dev, validation=val, holdout=hold, engine_path=engine, code_files=code_files
            )
            self.assertFalse(check["ok"])
            self.assertEqual(check["status"], "CORRUPTED")
            with self.assertRaisesRegex(ValueError, "integrity"):
                experiments.require_valid_attempt(
                    a1, development=dev, validation=val, holdout=hold, engine_path=engine, code_files=code_files
                )

    def test_23_holdout_protection_single_touch_and_no_retry(self):
        with tempfile.TemporaryDirectory() as tmp:
            dev, val, hold, reg, engine, code_files = make_splits(Path(tmp))
            with self.assertRaisesRegex(ValueError, "requires a completed validation"):
                experiments.register_experiment(
                    spec_v2(), dev, val, hold, reg, "holdout", engine_path=engine, code_files=code_files
                )
            a_val = experiments.register_experiment(
                spec_v2(), dev, val, hold, reg, "validation", engine_path=engine, code_files=code_files
            )
            experiments.execute_attempt(
                a_val, dev, val, hold, evaluator=stub_evaluator("COMPLETED", engine), engine_path=engine, code_files=code_files
            )
            a_hold = experiments.register_experiment(
                spec_v2(), dev, val, hold, reg, "holdout", engine_path=engine, code_files=code_files
            )
            with self.assertRaises(ValueError):
                experiments.execute_attempt(
                    a_hold, dev, val, hold, evaluator=stub_evaluator("FAILED", engine), engine_path=engine, code_files=code_files
                )
            m_hold = json.loads((a_hold / "manifest.json").read_text(encoding="utf-8"))
            # Second holdout attempt blocked even though first FAILED.
            with self.assertRaisesRegex(ValueError, "already attempted"):
                experiments.register_experiment(
                    spec_v2(), dev, val, hold, reg, "holdout", engine_path=engine, code_files=code_files
                )
            # Retry of holdout explicitly forbidden.
            with self.assertRaisesRegex(ValueError, "cannot retry holdout"):
                experiments.register_experiment(
                    spec_v2(), dev, val, hold, reg, "holdout",
                    parent_attempt_id=m_hold["attempt_id"], engine_path=engine, code_files=code_files,
                )

    def test_24_simulation_only_isolation(self):
        with tempfile.TemporaryDirectory() as tmp:
            dev, val, hold, reg, engine, code_files = make_splits(Path(tmp))
            with self.assertRaisesRegex(ValueError, "SIMULATION_ONLY"):
                experiments.register_experiment(
                    spec_v2(execution_mode="LIVE"), dev, val, hold, reg, "validation",
                    engine_path=engine, code_files=code_files,
                )
            priv = spec_v2(
                permission={
                    "classification": "PRIVATE_AUTHORIZED",
                    "allowed_use": "PRIVATE_OFFLINE_RESEARCH",
                    "source": "private",
                    "terms_sha256": "1" * 64,
                }
            )
            inside_repo = experiments.ROOT / "tmp_should_fail"
            with self.assertRaisesRegex(ValueError, "outside the source repository"):
                experiments.register_experiment(
                    priv, dev, val, hold, inside_repo, "validation",
                    engine_path=engine, code_files=code_files,
                )
            a1 = experiments.register_experiment(
                spec_v2(), dev, val, hold, reg, "validation", engine_path=engine, code_files=code_files
            )
            result = experiments.execute_attempt(
                a1, dev, val, hold, evaluator=stub_evaluator("COMPLETED", engine), engine_path=engine, code_files=code_files
            )
            self.assertEqual(result["strategy_qualification"], "UNQUALIFIED")

    def test_25_strict_types_and_nonfinite_json_rejected(self):
        strict_bad = [
            spec_v2(schema=True),
            spec_v2(schema=1.0),
            spec_v2(schema=2.0),
            spec_v2(lot_size_shares=True),
            spec_v2(price_scale=100.0),
            spec_v2(validated_params={"bad": float("inf")}),
        ]
        for bad in strict_bad:
            with self.assertRaises(ValueError, msg=f"Should reject {bad!r}"):
                experiments.validate_spec(bad)
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp) / "bad.json"
            for raw in ('{"x": NaN}', '{"x": Infinity}', '{"x": -Infinity}'):
                p.write_text(raw, encoding="utf-8")
                with self.assertRaisesRegex(ValueError, "non-finite JSON constant"):
                    experiments.read_json(p, 1024)

    def test_26_idempotent_returns_latest_and_forbids_branching_retries(self):
        with tempfile.TemporaryDirectory() as tmp:
            dev, val, hold, reg, engine, code_files = make_splits(Path(tmp))
            a1 = experiments.register_experiment(
                spec_v2(), dev, val, hold, reg, "validation", engine_path=engine, code_files=code_files
            )
            m1 = json.loads((a1 / "manifest.json").read_text(encoding="utf-8"))
            # Cannot retry REGISTERED attempt.
            with self.assertRaisesRegex(ValueError, "cannot retry attempt in state REGISTERED"):
                experiments.register_experiment(
                    spec_v2(), dev, val, hold, reg, "validation",
                    parent_attempt_id=m1["attempt_id"], engine_path=engine, code_files=code_files,
                )
            with self.assertRaises(ValueError):
                experiments.execute_attempt(
                    a1, dev, val, hold, evaluator=stub_evaluator("FAILED", engine), engine_path=engine, code_files=code_files
                )
            # Retry a2 registered (currently REGISTERED) -> idempotent returns a2, branching retry forbidden.
            a2 = experiments.register_experiment(
                spec_v2(), dev, val, hold, reg, "validation",
                parent_attempt_id=m1["attempt_id"], engine_path=engine, code_files=code_files,
            )
            idem = experiments.register_experiment(
                spec_v2(), dev, val, hold, reg, "validation",
                idempotent=True, engine_path=engine, code_files=code_files,
            )
            self.assertEqual(idem, a2)
            with self.assertRaisesRegex(ValueError, "sibling in state REGISTERED"):
                experiments.register_experiment(
                    spec_v2(), dev, val, hold, reg, "validation",
                    parent_attempt_id=m1["attempt_id"], engine_path=engine, code_files=code_files,
                )
            # Complete a2 -> branching retry from a1 still forbidden.
            experiments.execute_attempt(
                a2, dev, val, hold, evaluator=stub_evaluator("COMPLETED", engine), engine_path=engine, code_files=code_files
            )
            with self.assertRaisesRegex(ValueError, "sibling in state COMPLETED"):
                experiments.register_experiment(
                    spec_v2(), dev, val, hold, reg, "validation",
                    parent_attempt_id=m1["attempt_id"], engine_path=engine, code_files=code_files,
                )

    def test_27_retry_rules_and_drift_precheck(self):
        with tempfile.TemporaryDirectory() as tmp:
            dev, val, hold, reg, engine, code_files = make_splits(Path(tmp))
            # CANCELLED cannot be retried.
            ac = experiments.register_experiment(
                spec_v2(validated_params={"lookback": 11}), dev, val, hold, reg, "validation",
                engine_path=engine, code_files=code_files,
            )
            experiments.transition_attempt(ac, "CANCELLED", reason="owner cancelled")
            mc = json.loads((ac / "manifest.json").read_text(encoding="utf-8"))
            with self.assertRaisesRegex(ValueError, "cannot retry attempt in state CANCELLED"):
                experiments.register_experiment(
                    spec_v2(validated_params={"lookback": 11}), dev, val, hold, reg, "validation",
                    parent_attempt_id=mc["attempt_id"], engine_path=engine, code_files=code_files,
                )
            # INTERRUPTED can be retried, but engine drift blocks retry.
            ai = experiments.register_experiment(
                spec_v2(validated_params={"lookback": 12}), dev, val, hold, reg, "validation",
                engine_path=engine, code_files=code_files,
            )
            experiments.transition_attempt(ai, "RUNNING")
            experiments.recover_stale_attempts(reg)
            mi = json.loads((ai / "manifest.json").read_text(encoding="utf-8"))
            orig_engine = engine.read_bytes()
            engine.write_bytes(b"DRIFTED_ENGINE")
            with self.assertRaisesRegex(ValueError, "candidate_sha256 mismatch"):
                experiments.register_experiment(
                    spec_v2(validated_params={"lookback": 12}), dev, val, hold, reg, "validation",
                    parent_attempt_id=mi["attempt_id"], engine_path=engine, code_files=code_files,
                )
            engine.write_bytes(orig_engine)
            ai2 = experiments.register_experiment(
                spec_v2(validated_params={"lookback": 12}), dev, val, hold, reg, "validation",
                parent_attempt_id=mi["attempt_id"], engine_path=engine, code_files=code_files,
            )
            self.assertNotEqual(ai, ai2)
            # Pre-execution drift check stops execute_attempt before invoking evaluator.
            engine.write_bytes(b"DRIFTED_BEFORE_EXEC")
            called = {"count": 0}
            def counting_eval(*args, **kwargs):
                called["count"] += 1
                return stub_evaluator("COMPLETED", engine)(*args, **kwargs)
            with self.assertRaisesRegex(ValueError, "DRIFTED"):
                experiments.execute_attempt(
                    ai2, dev, val, hold, evaluator=counting_eval, engine_path=engine, code_files=code_files
                )
            self.assertEqual(called["count"], 0)

    def test_28_corrupted_validation_and_cross_candidate_holdout_seal(self):
        with tempfile.TemporaryDirectory() as tmp:
            dev, val, hold, reg, engine, code_files = make_splits(Path(tmp))
            # Corrupted validation attempt cannot unlock holdout.
            av = experiments.register_experiment(
                spec_v2(), dev, val, hold, reg, "validation", engine_path=engine, code_files=code_files
            )
            experiments.execute_attempt(
                av, dev, val, hold, evaluator=stub_evaluator("COMPLETED", engine), engine_path=engine, code_files=code_files
            )
            orig_sessions = (av / "sessions.jsonl").read_bytes()
            (av / "sessions.jsonl").write_text('{"corrupt":true}\n', encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "requires a completed validation"):
                experiments.register_experiment(
                    spec_v2(), dev, val, hold, reg, "holdout", engine_path=engine, code_files=code_files
                )
            (av / "sessions.jsonl").write_bytes(orig_sessions)
            # Valid validation unlocks holdout for candidate 1.
            experiments.register_experiment(
                spec_v2(), dev, val, hold, reg, "holdout", engine_path=engine, code_files=code_files
            )
            # Different candidate with valid validation is STILL blocked by holdout seal.
            other_spec = spec_v2(validated_params={"lookback": 99, "threshold_bps": 1.0})
            av2 = experiments.register_experiment(
                other_spec, dev, val, hold, reg, "validation", engine_path=engine, code_files=code_files
            )
            experiments.execute_attempt(
                av2, dev, val, hold, evaluator=stub_evaluator("COMPLETED", engine), engine_path=engine, code_files=code_files
            )
            with self.assertRaisesRegex(ValueError, "already attempted"):
                experiments.register_experiment(
                    other_spec, dev, val, hold, reg, "holdout", engine_path=engine, code_files=code_files
                )

    def test_29_artifact_envelope_tampering_detected(self):
        with tempfile.TemporaryDirectory() as tmp:
            dev, val, hold, reg, engine, code_files = make_splits(Path(tmp))
            a1 = experiments.register_experiment(
                spec_v2(), dev, val, hold, reg, "validation", engine_path=engine, code_files=code_files
            )
            experiments.execute_attempt(
                a1, dev, val, hold, evaluator=stub_evaluator("COMPLETED", engine), engine_path=engine, code_files=code_files
            )
            res_path = a1 / "result.json"
            res = json.loads(res_path.read_text(encoding="utf-8"))
            res["strategy_qualification"] = "QUALIFIED"
            res["status"] = "REJECTED"
            res_path.write_text(json.dumps(res), encoding="utf-8")
            check = experiments.verify_manifest_integrity(a1)
            self.assertFalse(check["ok"])
            self.assertEqual(check["status"], "CORRUPTED")
            self.assertTrue(any("QUALIFICATION_INVALID" in i for i in check["issues"]))
            self.assertTrue(any("STATUS_MISMATCH" in i for i in check["issues"]))

            # Renamed attempt dir triggers ATTEMPT_ID_MISMATCH.
            moved = reg / "attempt-renamed-mismatch"
            a1.rename(moved)
            check2 = experiments.verify_manifest_integrity(moved)
            self.assertFalse(check2["ok"])
            self.assertTrue(any("ATTEMPT_ID_MISMATCH" in i for i in check2["issues"]))


if __name__ == "__main__":
    unittest.main()
