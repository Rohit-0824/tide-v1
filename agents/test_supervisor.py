"""Comprehensive V6-19 Autonomous Research Supervisor tests (pure stdlib).

Covers:
1. PreRegistrationLedger immutability, SHA-256 hash-chain, tamper detection,
   duplicate idempotency, bounded DR81 research roles, PROVIDERS_OFF enforcement,
   and SIMULATION_ONLY / zero OMS-risk mutation guarantees.
2. Hard compute/time/trial budget validation and enforcement (max_iterations,
   max_wall_clock_seconds, max_family_trials freeze, max_consecutive_failures).
3. Single-job-at-a-time OS advisory lock guard (JOB_ALREADY_RUNNING).
4. Real stalled OS subprocess timeout + non-blocking out-of-band emergency control
   proof (< 50 ms), child cleanup, preserved V6-17 trial history & rejection log.
5. Mid-run cancellation and atomic resumable checkpoint restart without re-running
   completed jobs, plus tamper fail-closed on checkpoint/ledger/rejection log.
6. Persistent emergency latch blocking restart until explicitly cleared.
7. End-to-end V6-17 + V6-18 integration (holdout single-touch violation rejected,
   deterministic replay parity, QUALIFIED keeps SIMULATION_ONLY/no live trading).
"""

from __future__ import annotations

import json
import math
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path

import experiments
import supervisor as sup
from test_qualification import make_env, make_sessions, make_spec_v2


def _make_stub_math_runner(*, psr=0.98, dsr=0.96, pbo=0.10, min_trl=1.0, min_btl=1.0):
    def runner(commands: list[str]) -> list[dict[str, object]]:
        out: list[dict[str, object]] = []
        for cmd in commands:
            op = cmd.split()[0]
            if op == "SHARPE":
                out.append({"status": "OK", "value": 0.45})
            elif op == "SKEW":
                out.append({"status": "OK", "value": 0.1})
            elif op == "RAW_KURT":
                out.append({"status": "OK", "value": 3.0})
            elif op == "PSR":
                out.append({"status": "OK", "value": psr})
            elif op == "DSR":
                out.append({"status": "OK", "value": dsr})
            elif op == "MIN_TRL":
                out.append({"status": "OK", "value": min_trl})
            elif op == "MIN_BTL":
                out.append({"status": "OK", "value": min_btl})
            elif op == "PBO":
                out.append(
                    {
                        "status": "OK_PBO",
                        "pbo": pbo,
                        "prob_oos_loss": 0.0,
                        "logit_mean": 1.0,
                        "num_splits": 6,
                    }
                )
            else:
                out.append({"status": "OK", "value": 0.0})
        return out

    return runner


def _make_passing_sessions():
    return make_sessions([20_000, 15_000, 22_000, 18_000])


def _make_qual_kwargs(sessions=None, *, math_runner=None, trial_sharpes=None, effective_independent_trials=None):
    ts = list(trial_sharpes) if trial_sharpes is not None else [0.45]
    eit = effective_independent_trials if effective_independent_trials is not None else len(ts)
    return {
        "sessions": sessions if sessions is not None else _make_passing_sessions(),
        "performance_matrix": [
            [0.01, 0.02, 0.015, 0.03],
            [0.012, 0.019, 0.014, 0.028],
            [0.008, 0.015, 0.011, 0.022],
            [0.009, 0.017, 0.013, 0.025],
        ],
        "num_pbo_partitions": 4,
        "trial_sharpes": ts,
        "effective_independent_trials": eit,
        "leakage_checks": {
            "feature_availability_ok": True,
            "label_availability_ok": True,
            "warmup_boundary_ok": True,
            "preprocessing_fit_ok": True,
            "parameter_selection_ok": True,
        },
        "math_runner": math_runner or _make_stub_math_runner(),
    }


def _make_job(
    job_id: str,
    dev: Path,
    val: Path,
    hold: Path,
    *,
    family: str = "fam-alpha",
    candidate_id: str | None = None,
    lookback: int = 5,
    role: str = "EVALUATOR",
    providers_mode: str = "PROVIDERS_OFF",
    stage: str = "validation",
    logical_trial_index: int = 0,
    worker_cmd: list[str] | None = None,
    worker_fn=None,
    sessions=None,
    math_runner=None,
    trial_sharpes=None,
    effective_independent_trials=None,
) -> sup.ResearchJob:
    spec = make_spec_v2(
        candidate_id=candidate_id or f"cand-{job_id}",
        validated_params={"lookback": lookback},
    )
    qkw = _make_qual_kwargs(
        sessions=sessions,
        math_runner=math_runner,
        trial_sharpes=trial_sharpes,
        effective_independent_trials=effective_independent_trials,
    )
    return sup.ResearchJob(
        job_id=job_id,
        strategy_family=family,
        spec=spec,
        development=dev,
        validation=val,
        holdout=hold,
        stage=stage,
        role=role,
        providers_mode=providers_mode,
        logical_trial_index=logical_trial_index,
        worker_cmd=worker_cmd,
        worker_fn=worker_fn,
        qualification_kwargs=qkw,
    )


def _worker_returning_sessions(sessions):
    def fn(stop_event: threading.Event) -> dict[str, object]:
        if stop_event.is_set():
            return {"status": "CANCELLED"}
        return {"status": "COMPLETED", "sessions": sessions}

    return fn


class SupervisorTest(unittest.TestCase):
    def test_preregistration_ledger_roles_providers_off_and_tamper_detection(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, _, _, _ = make_env(root)
            state_dir = root / "sup"
            budget = sup.SupervisorBudget(max_family_trials=2)
            ledger = sup.PreRegistrationLedger(state_dir)

            job1 = _make_job("j1", dev, val, hold, role="HYPOTHESIS_PROPOSER")
            entry1 = ledger.register(job1, experiment_id="a" * 64, budget=budget)
            self.assertEqual(entry1["role"], "HYPOTHESIS_PROPOSER")
            self.assertEqual(entry1["providers_mode"], "PROVIDERS_OFF")
            self.assertEqual(entry1["safety_classification"], "SIMULATION_ONLY")
            self.assertFalse(entry1["authorizes_live_trading"])
            self.assertFalse(entry1["mutates_oms_or_risk"])
            self.assertEqual(entry1["prev_sha256"], sup.GENESIS_HASH)

            # Duplicate identical registration is idempotent (no duplicate line, no counter inflation).
            entry1_dup = ledger.register(job1, experiment_id="a" * 64, budget=budget)
            self.assertEqual(entry1_dup["preregistration_id"], entry1["preregistration_id"])
            self.assertEqual(len(ledger.read_entries()), 1)

            # Conflicting payload for existing job_id must fail closed.
            job1_conflict = _make_job("j1", dev, val, hold, lookback=99)
            with self.assertRaises(sup.SupervisorError) as ctx:
                ledger.register(job1_conflict, experiment_id="b" * 64, budget=budget)
            self.assertEqual(ctx.exception.reason_code, "PREREG_CONFLICT")

            # Unknown / privileged role must fail closed (DR81).
            bad_role = _make_job("j_bad_role", dev, val, hold, role="LIVE_TRADER")
            with self.assertRaises(sup.SupervisorError) as ctx:
                ledger.register(bad_role, experiment_id="c" * 64, budget=budget)
            self.assertEqual(ctx.exception.reason_code, "INVALID_RESEARCH_ROLE")

            # Non-OFF provider mode must fail closed (V6-20 boundary).
            bad_prov = _make_job("j_bad_prov", dev, val, hold, providers_mode="CLOUD_LLM")
            with self.assertRaises(sup.SupervisorError) as ctx:
                ledger.register(bad_prov, experiment_id="d" * 64, budget=budget)
            self.assertEqual(ctx.exception.reason_code, "PROVIDERS_NOT_OFF")

            # Second trial allowed; third exhausts max_family_trials=2 and freezes family.
            job2 = _make_job("j2", dev, val, hold, lookback=7, logical_trial_index=1)
            ledger.register(job2, experiment_id="e" * 64, budget=budget)
            self.assertEqual(ledger.count_family_trials("fam-alpha"), 2)

            job3 = _make_job("j3", dev, val, hold, lookback=9, logical_trial_index=2)
            with self.assertRaises(sup.SupervisorError) as ctx:
                ledger.register(job3, experiment_id="f" * 64, budget=budget)
            self.assertEqual(ctx.exception.reason_code, "FAMILY_BUDGET_EXHAUSTED")

            # Ledger integrity OK before tamper, fails after single-byte modification.
            self.assertTrue(ledger.verify_integrity()["ok"])
            raw = ledger.path.read_text(encoding="utf-8")
            ledger.path.write_text(raw.replace("HYPOTHESIS_PROPOSER", "REVIEWER", 1), encoding="utf-8")
            self.assertFalse(ledger.verify_integrity()["ok"])

    def test_invalid_budgets_rejected_fail_closed(self):
        bad_cases = [
            sup.SupervisorBudget(max_iterations=0),
            sup.SupervisorBudget(max_iterations=True),  # type: ignore[arg-type]
            sup.SupervisorBudget(max_wall_clock_seconds=0.0),
            sup.SupervisorBudget(max_wall_clock_seconds=math.nan),
            sup.SupervisorBudget(max_wall_clock_seconds=math.inf),
            sup.SupervisorBudget(per_job_timeout_seconds=-1.0),
            sup.SupervisorBudget(per_job_timeout_seconds=10_000.0),
            sup.SupervisorBudget(max_family_trials=0),
            sup.SupervisorBudget(max_consecutive_failures=0),
        ]
        for budget in bad_cases:
            with self.assertRaises(sup.SupervisorError) as ctx:
                sup.validate_budget(budget)
            self.assertEqual(ctx.exception.reason_code, "INVALID_BUDGET")

    def test_max_iterations_and_consecutive_failures_and_family_freeze(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_env(root)
            state_dir = root / "sup"

            # max_iterations=1 stops after 1st job and records BUDGET_EXHAUSTED.
            jobs = [
                _make_job("it1", dev, val, hold, lookback=5, worker_fn=_worker_returning_sessions(_make_passing_sessions())),
                _make_job("it2", dev, val, hold, lookback=6, logical_trial_index=1, worker_fn=_worker_returning_sessions(_make_passing_sessions())),
            ]
            res = sup.run_research_batch(
                jobs,
                state_dir=state_dir,
                registry=reg,
                budget=sup.SupervisorBudget(max_iterations=1, max_family_trials=5),
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(res["status"], sup.STATUS_BUDGET_EXHAUSTED)
            self.assertEqual(res["completed_job_ids"], ["it1"])
            self.assertEqual(res["remaining_job_ids"], ["it2"])

            # max_consecutive_failures=2 halts after 2 failing jobs.
            state_dir2 = root / "sup2"
            reg2 = root / "reg2"

            def fail_worker(_stop):
                raise RuntimeError("synthetic worker crash")

            fail_jobs = [
                _make_job(f"f{i}", dev, val, hold, family=f"fam-{i}", lookback=10 + i, worker_fn=fail_worker)
                for i in range(3)
            ]
            res2 = sup.run_research_batch(
                fail_jobs,
                state_dir=state_dir2,
                registry=reg2,
                budget=sup.SupervisorBudget(max_iterations=5, max_consecutive_failures=2),
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(res2["status"], sup.STATUS_BUDGET_EXHAUSTED)
            self.assertEqual(res2["iterations_executed"], 2)
            rej = sup.RejectionLog(state_dir2)
            self.assertTrue(rej.verify_integrity()["ok"])
            self.assertGreaterEqual(len(rej.read_entries()), 2)

            # Family budget exhaustion freezes family and logs rejection without killing other families.
            state_dir3 = root / "sup3"
            reg3 = root / "reg3"
            fam_jobs = [
                _make_job("fa1", dev, val, hold, family="frozen-fam", lookback=20, worker_fn=_worker_returning_sessions(_make_passing_sessions())),
                _make_job("fa2", dev, val, hold, family="frozen-fam", lookback=21, logical_trial_index=1, worker_fn=_worker_returning_sessions(_make_passing_sessions())),
                _make_job(
                    "fb1",
                    dev,
                    val,
                    hold,
                    family="other-fam",
                    lookback=22,
                    trial_sharpes=[0.45, 0.25],
                    worker_fn=_worker_returning_sessions(_make_passing_sessions()),
                ),
            ]
            res3 = sup.run_research_batch(
                fam_jobs,
                state_dir=state_dir3,
                registry=reg3,
                budget=sup.SupervisorBudget(max_iterations=5, max_family_trials=1, max_consecutive_failures=5),
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(res3["completed_job_ids"], ["fa1", "fb1"])
            rej3 = sup.RejectionLog(state_dir3).read_entries()
            self.assertTrue(any("FAMILY_BUDGET_EXHAUSTED" in e["reason_codes"] for e in rej3))

    def test_single_job_lock_rejects_concurrent_runner(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_env(root)
            state_dir = root / "sup"
            state_dir.mkdir(parents=True, exist_ok=True)
            lock_path = state_dir / sup.SUPERVISOR_LOCK_FILENAME

            job = _make_job("conc1", dev, val, hold, worker_fn=_worker_returning_sessions(_make_passing_sessions()))
            with experiments._nonblocking_file_lock(lock_path):
                with self.assertRaises(sup.SupervisorError) as ctx:
                    sup.run_research_batch(
                        [job],
                        state_dir=state_dir,
                        registry=reg,
                        budget=sup.SupervisorBudget(),
                        engine_path=engine,
                        code_files=code,
                    )
                self.assertEqual(ctx.exception.reason_code, "JOB_ALREADY_RUNNING")

    def test_stalled_subprocess_times_out_preserves_history_and_emergency_unblocked(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_env(root)
            state_dir = root / "sup"
            latch = sup.EmergencyControlLatch(state_dir)

            # Job 1 succeeds first so we prove prior trial history is preserved.
            job1 = _make_job(
                "ok1",
                dev,
                val,
                hold,
                lookback=5,
                worker_fn=_worker_returning_sessions(_make_passing_sessions()),
            )
            # Job 2 spawns a real Python OS subprocess that sleeps forever.
            stall_cmd = [sys.executable, "-c", "import time; time.sleep(30)"]
            job2 = _make_job(
                "stall2",
                dev,
                val,
                hold,
                lookback=6,
                logical_trial_index=1,
                worker_cmd=stall_cmd,
            )

            trigger_elapsed_ms: list[float] = []
            result_box: dict[str, object] = {}

            def run_batch():
                result_box["res"] = sup.run_research_batch(
                    [job1, job2],
                    state_dir=state_dir,
                    registry=reg,
                    budget=sup.SupervisorBudget(
                        max_iterations=5,
                        max_wall_clock_seconds=30.0,
                        per_job_timeout_seconds=0.6,
                        max_family_trials=5,
                    ),
                    emergency_latch=latch,
                    engine_path=engine,
                    code_files=code,
                )

            t = threading.Thread(target=run_batch, daemon=True)
            t.start()
            # Wait until stall2 enters RUNNING inside V6-17 registry.
            deadline = time.monotonic() + 5.0
            while time.monotonic() < deadline:
                summary = experiments.summarize_registry(reg) if reg.exists() else {}
                if summary.get("execution_attempt_count", 0) >= 2:
                    break
                time.sleep(0.02)

            # Out-of-band emergency latch action must complete promptly (< 50 ms) while worker is stalled.
            t0 = time.perf_counter()
            latch.trigger("operator emergency stop test")
            trigger_elapsed_ms.append((time.perf_counter() - t0) * 1000.0)
            self.assertLess(trigger_elapsed_ms[0], 50.0)

            t.join(timeout=5.0)
            self.assertFalse(t.is_alive(), "supervisor thread did not stop promptly after emergency latch")
            res = result_box["res"]
            self.assertIn(res["status"], (sup.STATUS_EMERGENCY_HALTED, sup.STATUS_TIMED_OUT))
            self.assertEqual(res["completed_job_ids"], ["ok1"])

            # Trial history and ledger strictly preserved; counters did NOT reset.
            summary_after = experiments.summarize_registry(reg)
            self.assertEqual(summary_after["execution_attempt_count"], 2)
            self.assertEqual(summary_after["logical_trial_count"], 2)
            self.assertTrue(sup.PreRegistrationLedger(state_dir).verify_integrity()["ok"])
            self.assertTrue(sup.RejectionLog(state_dir).verify_integrity()["ok"])
            rej_entries = sup.RejectionLog(state_dir).read_entries()
            self.assertTrue(
                any(
                    "EMERGENCY_HALTED" in e["reason_codes"] or "WORKER_TIMEOUT" in e["reason_codes"]
                    for e in rej_entries
                )
            )
            self.assertTrue(sup.verify_checkpoint_integrity(state_dir)["ok"])

            # Resume MUST fail closed while emergency latch remains engaged.
            with self.assertRaises(sup.SupervisorError) as ctx:
                sup.resume_research_run(
                    [job1, job2],
                    state_dir=state_dir,
                    registry=reg,
                    budget=sup.SupervisorBudget(max_iterations=5, max_family_trials=5),
                    emergency_latch=latch,
                    engine_path=engine,
                    code_files=code,
                )
            self.assertEqual(ctx.exception.reason_code, "EMERGENCY_LATCH_ENGAGED")

    def test_pure_subprocess_timeout_kills_child_and_preserves_history(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_env(root)
            state_dir = root / "sup"
            stall_cmd = [sys.executable, "-c", "import time; time.sleep(30)"]
            job = _make_job("to1", dev, val, hold, worker_cmd=stall_cmd)

            t0 = time.monotonic()
            res = sup.run_research_batch(
                [job],
                state_dir=state_dir,
                registry=reg,
                budget=sup.SupervisorBudget(
                    max_iterations=3,
                    max_wall_clock_seconds=10.0,
                    per_job_timeout_seconds=0.4,
                    max_family_trials=3,
                ),
                engine_path=engine,
                code_files=code,
            )
            elapsed = time.monotonic() - t0
            self.assertLess(elapsed, 4.0)
            self.assertEqual(res["status"], sup.STATUS_TIMED_OUT)
            self.assertEqual(experiments.summarize_registry(reg)["execution_attempt_count"], 1)
            rej = sup.RejectionLog(state_dir).read_entries()
            self.assertTrue(any("WORKER_TIMEOUT" in e["reason_codes"] for e in rej))

    def test_cancel_checkpoint_resume_skips_completed_and_tamper_fails_closed(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_env(root)
            state_dir = root / "sup"
            cancel_event = threading.Event()
            executed: list[str] = []

            def job1_fn(stop):
                executed.append("j1")
                cancel_event.set()
                return {"status": "COMPLETED", "sessions": _make_passing_sessions()}

            def job2_fn(stop):
                executed.append("j2")
                return {"status": "COMPLETED", "sessions": _make_passing_sessions()}

            job1 = _make_job("j1", dev, val, hold, lookback=5, worker_fn=job1_fn)
            job2 = _make_job(
                "j2",
                dev,
                val,
                hold,
                lookback=6,
                logical_trial_index=1,
                trial_sharpes=[0.45, 0.30],
                worker_fn=job2_fn,
            )

            budget = sup.SupervisorBudget(max_iterations=5, max_family_trials=5)
            res1 = sup.run_research_batch(
                [job1, job2],
                state_dir=state_dir,
                registry=reg,
                budget=budget,
                cancel_event=cancel_event,
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(res1["status"], sup.STATUS_CANCELLED)
            self.assertEqual(res1["completed_job_ids"], ["j1"])
            self.assertEqual(executed, ["j1"])
            self.assertTrue(sup.verify_checkpoint_integrity(state_dir)["ok"])

            # Resume executes ONLY j2 without re-executing j1.
            res2 = sup.resume_research_run(
                [job1, job2],
                state_dir=state_dir,
                registry=reg,
                budget=budget,
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(res2["status"], sup.STATUS_COMPLETED)
            self.assertEqual(res2["completed_job_ids"], ["j1", "j2"])
            self.assertEqual(executed, ["j1", "j2"])
            self.assertEqual(experiments.summarize_registry(reg)["logical_trial_count"], 2)

            # Tampering checkpoint.json causes fail-closed refusal on resume.
            cp_path = state_dir / sup.CHECKPOINT_FILENAME
            cp = json.loads(cp_path.read_text(encoding="utf-8"))
            cp["iterations_executed"] = 0
            cp_path.write_text(json.dumps(cp), encoding="utf-8")
            self.assertFalse(sup.verify_checkpoint_integrity(state_dir)["ok"])
            with self.assertRaises(sup.SupervisorError) as ctx:
                sup.resume_research_run(
                    [job1, job2],
                    state_dir=state_dir,
                    registry=reg,
                    budget=budget,
                    engine_path=engine,
                    code_files=code,
                )
            self.assertEqual(ctx.exception.reason_code, "CHECKPOINT_INTEGRITY_FAILED")

    def test_v6_17_v6_18_integration_qualified_stays_simulation_only_and_deterministic(self):
        results = []
        for run_idx in range(2):
            with tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                dev, val, hold, reg, engine, code = make_env(root)
                state_dir = root / f"sup-{run_idx}"
                job = _make_job(
                    "qual1",
                    dev,
                    val,
                    hold,
                    worker_fn=_worker_returning_sessions(_make_passing_sessions()),
                )
                res = sup.run_research_batch(
                    [job],
                    state_dir=state_dir,
                    registry=reg,
                    budget=sup.SupervisorBudget(max_iterations=3, max_family_trials=3),
                    engine_path=engine,
                    code_files=code,
                )
                self.assertEqual(res["status"], sup.STATUS_COMPLETED)
                self.assertEqual(len(res["outcomes"]), 1)
                outcome = res["outcomes"][0]
                self.assertEqual(outcome["qualification_outcome"], "QUALIFIED")
                self.assertEqual(outcome["safety_classification"], "SIMULATION_ONLY")
                self.assertFalse(outcome["authorizes_live_trading"])
                self.assertFalse(outcome["mutates_oms_or_risk"])
                self.assertEqual(outcome["providers_mode"], "PROVIDERS_OFF")
                results.append(
                    (
                        outcome["qualification_outcome"],
                        outcome["preregistration_id"],
                        outcome["experiment_id"],
                    )
                )
        # Deterministic parity across two fresh runs.
        self.assertEqual(results[0], results[1])

    def test_holdout_without_validation_and_rejected_qualification_logged(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_env(root)
            state_dir = root / "sup"

            # Unvalidated holdout attempt must fail closed into rejection_log.jsonl.
            bad_hold = _make_job(
                "h_bad",
                dev,
                val,
                hold,
                stage="holdout",
                worker_fn=_worker_returning_sessions(_make_passing_sessions()),
            )
            # Low DSR qualification must be logged as REJECTED.
            low_dsr = _make_job(
                "rej1",
                dev,
                val,
                hold,
                family="fam-rej",
                lookback=12,
                math_runner=_make_stub_math_runner(psr=0.50, dsr=0.40, pbo=0.80),
                worker_fn=_worker_returning_sessions(_make_passing_sessions()),
            )

            res = sup.run_research_batch(
                [bad_hold, low_dsr],
                state_dir=state_dir,
                registry=reg,
                budget=sup.SupervisorBudget(max_iterations=5, max_family_trials=5, max_consecutive_failures=5),
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(res["completed_job_ids"], [])
            rej_entries = sup.RejectionLog(state_dir).read_entries()
            self.assertTrue(any(e["job_id"] == "h_bad" for e in rej_entries))
            self.assertTrue(any(e["job_id"] == "rej1" and "REJECTED" == e["outcome"] for e in rej_entries))
            self.assertTrue(sup.RejectionLog(state_dir).verify_integrity()["ok"])

    def test_emergency_latch_tamper_fails_closed_and_clear_enables_resume(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_env(root)
            state_dir = root / "sup"
            latch = sup.EmergencyControlLatch(state_dir)
            latch.trigger("maintenance halt")
            self.assertTrue(latch.is_engaged())

            # Tamper latch file to say engaged=False without updating latch_sha256.
            raw = json.loads(latch.latch_path.read_text(encoding="utf-8"))
            raw["engaged"] = False
            latch.latch_path.write_text(json.dumps(raw), encoding="utf-8")
            # Fresh latch instance must still fail closed.
            reloaded = sup.EmergencyControlLatch(state_dir)
            self.assertTrue(reloaded.is_engaged())
            self.assertTrue(reloaded.status()["corrupted"])

            # Clear explicitly with non-empty reason -> resume succeeds.
            reloaded.clear(operator_reason="verified safe to resume")
            self.assertFalse(reloaded.is_engaged())

            job = _make_job(
                "post_clear",
                dev,
                val,
                hold,
                worker_fn=_worker_returning_sessions(_make_passing_sessions()),
            )
            res = sup.run_research_batch(
                [job],
                state_dir=state_dir,
                registry=reg,
                budget=sup.SupervisorBudget(max_iterations=3, max_family_trials=3),
                emergency_latch=reloaded,
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(res["status"], sup.STATUS_COMPLETED)
            self.assertEqual(res["completed_job_ids"], ["post_clear"])

    def test_wall_clock_budget_exhaustion(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_env(root)
            state_dir = root / "sup"

            def slow_ok(_stop):
                time.sleep(0.15)
                return {"status": "COMPLETED", "sessions": _make_passing_sessions()}

            jobs = [
                _make_job("w1", dev, val, hold, lookback=5, worker_fn=slow_ok),
                _make_job("w2", dev, val, hold, lookback=6, logical_trial_index=1, worker_fn=slow_ok),
            ]
            res = sup.run_research_batch(
                jobs,
                state_dir=state_dir,
                registry=reg,
                budget=sup.SupervisorBudget(
                    max_iterations=5,
                    max_wall_clock_seconds=0.10,
                    per_job_timeout_seconds=1.0,
                    max_family_trials=5,
                ),
                engine_path=engine,
                code_files=code,
            )
            self.assertIn(res["status"], (sup.STATUS_TIMED_OUT, sup.STATUS_BUDGET_EXHAUSTED))
            rej = sup.RejectionLog(state_dir).read_entries()
            self.assertTrue(
                any(
                    "WALL_CLOCK_BUDGET_EXHAUSTED" in e["reason_codes"] or "WORKER_TIMEOUT" in e["reason_codes"]
                    for e in rej
                )
            )


if __name__ == "__main__":
    unittest.main()
