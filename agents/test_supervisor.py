"""Comprehensive V6-19 Autonomous Research Supervisor tests (pure stdlib).

Covers:
1. PreRegistrationLedger immutability, SHA-256 hash-chain, tamper detection,
   duplicate idempotency, bounded DR81 research roles & capability restrictions,
   strategy_id->strategy_family binding, duplicate logical trial rejection,
   PROVIDERS_OFF enforcement, and SIMULATION_ONLY / zero OMS-risk mutation guarantees.
2. Hard compute/time/trial budget validation and enforcement (max_iterations,
   cumulative max_wall_clock_seconds across resume, max_family_trials freeze,
   max_consecutive_failures including on qualification failures).
3. Single-job-at-a-time OS advisory lock guard (JOB_ALREADY_RUNNING) on both
   state_dir and shared registry.
4. Real stalled OS subprocess with ready-flag synchronization, separate-instance
   EmergencyControlLatch (< 50 ms, exact EMERGENCY_HALTED), full process-tree kill,
   preserved V6-17 trial history & rejection log, clear() + resume_research_run()
   with linked parent_attempt_id retry lineage.
5. Subprocess >16 KB stdout (zero pipe deadlock), non-zero exit, invalid JSON,
   missing worker sessions fail-closed (no silent fixture fallback), and pure
   subprocess timeout + resume.
6. V6-18-rejected validation commits V6-17 state REJECTED (never COMPLETED) and
   blocks downstream stage="holdout".
7. Mid-run cancellation, atomic resumable checkpoint restart skipping completed
   and terminal-failed jobs, tamper fail-closed on checkpoint (incl. head-hash
   mismatch with recomputed checkpoint_sha256), ledger, rejection log, and NaN JSON.
8. Drift detection (DRIFT_DETECTED), duplicate job_id rejection, governance edge
   cases, and deterministic SIMULATION_ONLY parity across two fresh runs.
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


def _make_qual_kwargs(
    sessions=None,
    *,
    math_runner=None,
    trial_sharpes=None,
    effective_independent_trials=None,
):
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
    strategy_id: str = "strat-v618",
    candidate_id: str | None = None,
    lookback: int = 5,
    role: str = "EVALUATOR",
    providers_mode: str = "PROVIDERS_OFF",
    stage: str = "validation",
    logical_trial_index: int = 0,
    parent_attempt_id: str | None = None,
    worker_cmd: list[str] | None = None,
    worker_fn=None,
    sessions=None,
    math_runner=None,
    trial_sharpes=None,
    effective_independent_trials=None,
) -> sup.ResearchJob:
    spec = make_spec_v2(
        strategy_id=strategy_id,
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
        parent_attempt_id=parent_attempt_id,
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


def _subprocess_json_sessions_cmd(sessions, *, pad_bytes: int = 0) -> list[str]:
    payload = json.dumps({"status": "COMPLETED", "sessions": sessions, "pad": "x" * pad_bytes})
    return [sys.executable, "-c", f"import sys; sys.stdout.write({payload!r}); sys.stdout.flush()"]


class SupervisorTest(unittest.TestCase):
    def test_preregistration_ledger_roles_family_binding_and_tamper(self):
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

            # Duplicate identical registration is idempotent.
            entry1_dup = ledger.register(job1, experiment_id="a" * 64, budget=budget)
            self.assertEqual(entry1_dup["preregistration_id"], entry1["preregistration_id"])
            self.assertEqual(len(ledger.read_entries()), 1)

            # Conflicting payload for existing job_id fails closed.
            job1_conflict = _make_job("j1", dev, val, hold, lookback=99)
            with self.assertRaises(sup.SupervisorError) as ctx:
                ledger.register(job1_conflict, experiment_id="b" * 64, budget=budget)
            self.assertEqual(ctx.exception.reason_code, "PREREG_CONFLICT")

            # Renaming strategy_family for same strategy_id fails closed.
            job_renamed = _make_job("j_ren", dev, val, hold, family="fam-sneaky", logical_trial_index=5)
            with self.assertRaises(sup.SupervisorError) as ctx:
                ledger.register(job_renamed, experiment_id="b" * 64, budget=budget)
            self.assertEqual(ctx.exception.reason_code, "STRATEGY_FAMILY_MISMATCH")

            # Duplicate (experiment_id, stage, logical_trial_index) under new job_id fails closed.
            job_dup_trial = _make_job("j_dup", dev, val, hold, logical_trial_index=0)
            with self.assertRaises(sup.SupervisorError) as ctx:
                ledger.register(job_dup_trial, experiment_id="a" * 64, budget=budget)
            self.assertEqual(ctx.exception.reason_code, "DUPLICATE_LOGICAL_TRIAL")

            # Governance violations.
            bad_role = _make_job("j_bad_role", dev, val, hold, role="LIVE_TRADER")
            with self.assertRaises(sup.SupervisorError) as ctx:
                ledger.register(bad_role, experiment_id="c" * 64, budget=budget)
            self.assertEqual(ctx.exception.reason_code, "INVALID_RESEARCH_ROLE")

            bad_prov = _make_job("j_bad_prov", dev, val, hold, providers_mode="CLOUD_LLM")
            with self.assertRaises(sup.SupervisorError) as ctx:
                ledger.register(bad_prov, experiment_id="d" * 64, budget=budget)
            self.assertEqual(ctx.exception.reason_code, "PROVIDERS_NOT_OFF")

            rev_cmd = _make_job("j_rev_cmd", dev, val, hold, role="REVIEWER", worker_cmd=[sys.executable, "-V"])
            with self.assertRaises(sup.SupervisorError) as ctx:
                ledger.register(rev_cmd, experiment_id="d" * 64, budget=budget)
            self.assertEqual(ctx.exception.reason_code, "ROLE_CAPABILITY_DENIED")

            rev_fn = _make_job(
                "j_rev_fn",
                dev,
                val,
                hold,
                role="REVIEWER",
                worker_fn=_worker_returning_sessions(_make_passing_sessions()),
            )
            with self.assertRaises(sup.SupervisorError) as ctx:
                ledger.register(rev_fn, experiment_id="d" * 64, budget=budget)
            self.assertEqual(ctx.exception.reason_code, "ROLE_CAPABILITY_DENIED")

            rev_hold = _make_job("j_rev_hold", dev, val, hold, role="REVIEWER", stage="holdout")
            with self.assertRaises(sup.SupervisorError) as ctx:
                ledger.register(rev_hold, experiment_id="d" * 64, budget=budget)
            self.assertEqual(ctx.exception.reason_code, "ROLE_CAPABILITY_DENIED")

            bad_stage = _make_job("j_stage", dev, val, hold, stage="live")
            with self.assertRaises(sup.SupervisorError) as ctx:
                ledger.register(bad_stage, experiment_id="d" * 64, budget=budget)
            self.assertEqual(ctx.exception.reason_code, "INVALID_STAGE")

            bad_idx = _make_job("j_idx", dev, val, hold, logical_trial_index=-1)
            with self.assertRaises(sup.SupervisorError) as ctx:
                ledger.register(bad_idx, experiment_id="d" * 64, budget=budget)
            self.assertEqual(ctx.exception.reason_code, "INVALID_TRIAL_INDEX")

            ambig = _make_job(
                "j_amb",
                dev,
                val,
                hold,
                worker_cmd=[sys.executable, "-V"],
                worker_fn=_worker_returning_sessions(_make_passing_sessions()),
            )
            with self.assertRaises(sup.SupervisorError) as ctx:
                ledger.register(ambig, experiment_id="d" * 64, budget=budget)
            self.assertEqual(ctx.exception.reason_code, "AMBIGUOUS_WORKER")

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

    def test_invalid_budgets_and_duplicate_job_id_and_clear_reason(self):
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

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_env(root)
            latch = sup.EmergencyControlLatch(root / "sup")
            with self.assertRaises(sup.SupervisorError) as ctx:
                latch.clear(operator_reason="   ")
            self.assertEqual(ctx.exception.reason_code, "INVALID_CLEAR_REASON")

            j = _make_job("dup", dev, val, hold, worker_fn=_worker_returning_sessions(_make_passing_sessions()))
            with self.assertRaises(sup.SupervisorError) as ctx:
                sup.run_research_batch(
                    [j, j],
                    state_dir=root / "sup",
                    registry=reg,
                    budget=sup.SupervisorBudget(),
                    engine_path=engine,
                    code_files=code,
                )
            self.assertEqual(ctx.exception.reason_code, "DUPLICATE_JOB_ID")

    def test_max_iterations_consecutive_failures_and_family_freeze(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_env(root)
            state_dir = root / "sup"

            jobs = [
                _make_job("it1", dev, val, hold, lookback=5, worker_fn=_worker_returning_sessions(_make_passing_sessions())),
                _make_job("it2", dev, val, hold, lookback=6, logical_trial_index=1, trial_sharpes=[0.45, 0.3], worker_fn=_worker_returning_sessions(_make_passing_sessions())),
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
            self.assertTrue(
                any("MAX_ITERATIONS_EXHAUSTED" in e["reason_codes"] for e in sup.RejectionLog(state_dir).read_entries())
            )

            # Qualification rejections trigger max_consecutive_failures even on final job.
            state_dir2 = root / "sup2"
            reg2 = root / "reg2"
            low_jobs = [
                _make_job(
                    f"rej{i}",
                    dev,
                    val,
                    hold,
                    family=f"fam-{i}",
                    strategy_id=f"strat-{i}",
                    lookback=10 + i,
                    math_runner=_make_stub_math_runner(psr=0.50, dsr=0.40, pbo=0.80),
                    trial_sharpes=[0.45] * (i + 1),
                    worker_fn=_worker_returning_sessions(_make_passing_sessions()),
                )
                for i in range(2)
            ]
            res2 = sup.run_research_batch(
                low_jobs,
                state_dir=state_dir2,
                registry=reg2,
                budget=sup.SupervisorBudget(max_iterations=5, max_consecutive_failures=2),
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(res2["status"], sup.STATUS_BUDGET_EXHAUSTED)
            self.assertEqual(res2["iterations_executed"], 2)
            rej2 = sup.RejectionLog(state_dir2).read_entries()
            self.assertTrue(any("MAX_CONSECUTIVE_FAILURES_EXHAUSTED" in e["reason_codes"] for e in rej2))

            # Family freeze affects only the exhausted family, not independent families.
            state_dir3 = root / "sup3"
            reg3 = root / "reg3"
            fam_jobs = [
                _make_job("fa1", dev, val, hold, family="frozen-fam", strategy_id="s-frozen", lookback=20, worker_fn=_worker_returning_sessions(_make_passing_sessions())),
                _make_job("fa2", dev, val, hold, family="frozen-fam", strategy_id="s-frozen", lookback=21, logical_trial_index=1, trial_sharpes=[0.45, 0.2], worker_fn=_worker_returning_sessions(_make_passing_sessions())),
                _make_job("fb1", dev, val, hold, family="other-fam", strategy_id="s-other", lookback=22, trial_sharpes=[0.45, 0.25], worker_fn=_worker_returning_sessions(_make_passing_sessions())),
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

    def test_single_job_lock_blocks_state_dir_and_shared_registry(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_env(root)
            state_dir = root / "sup"
            state_dir.mkdir(parents=True, exist_ok=True)
            reg.mkdir(parents=True, exist_ok=True)
            job = _make_job("conc1", dev, val, hold, worker_fn=_worker_returning_sessions(_make_passing_sessions()))

            with experiments._nonblocking_file_lock(state_dir / sup.SUPERVISOR_LOCK_FILENAME):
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

            # Distinct state_dir sharing the same registry must also fail closed.
            other_state = root / "sup_other"
            with experiments._nonblocking_file_lock(reg / sup.REGISTRY_SUPERVISOR_LOCK_FILENAME):
                with self.assertRaises(sup.SupervisorError) as ctx:
                    sup.run_research_batch(
                        [job],
                        state_dir=other_state,
                        registry=reg,
                        budget=sup.SupervisorBudget(),
                        engine_path=engine,
                        code_files=code,
                    )
                self.assertEqual(ctx.exception.reason_code, "JOB_ALREADY_RUNNING")

    def test_cross_instance_emergency_halt_and_linked_retry_resume(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_env(root)
            state_dir = root / "sup"
            ready_flag = root / "worker.ready"
            pid_file = root / "worker.pid"

            job1 = _make_job(
                "ok1",
                dev,
                val,
                hold,
                lookback=5,
                worker_fn=_worker_returning_sessions(_make_passing_sessions()),
            )
            stall_code = (
                f"import os, pathlib, time; "
                f"pathlib.Path({str(pid_file)!r}).write_text(str(os.getpid()), encoding='ascii'); "
                f"pathlib.Path({str(ready_flag)!r}).write_text('ready', encoding='ascii'); "
                f"time.sleep(30)"
            )
            job2_stall = _make_job(
                "stall2",
                dev,
                val,
                hold,
                lookback=6,
                logical_trial_index=1,
                trial_sharpes=[0.45, 0.30],
                worker_cmd=[sys.executable, "-c", stall_code],
            )
            budget = sup.SupervisorBudget(
                max_iterations=5,
                max_wall_clock_seconds=30.0,
                per_job_timeout_seconds=10.0,
                max_family_trials=5,
            )

            result_box: dict[str, object] = {}

            def run_batch():
                result_box["res"] = sup.run_research_batch(
                    [job1, job2_stall],
                    state_dir=state_dir,
                    registry=reg,
                    budget=budget,
                    engine_path=engine,
                    code_files=code,
                )

            t = threading.Thread(target=run_batch, daemon=True)
            t.start()

            deadline = time.monotonic() + 5.0
            while time.monotonic() < deadline and not ready_flag.exists():
                time.sleep(0.01)
            self.assertTrue(ready_flag.exists(), "stalled child worker never signaled ready")

            # Use a SEPARATE EmergencyControlLatch instance to verify file-backed out-of-band stop.
            external_latch = sup.EmergencyControlLatch(state_dir)
            t0 = time.perf_counter()
            external_latch.trigger("cross-instance emergency stop")
            trigger_ms = (time.perf_counter() - t0) * 1000.0
            self.assertLess(trigger_ms, 50.0)

            t.join(timeout=5.0)
            self.assertFalse(t.is_alive(), "supervisor did not stop promptly after external emergency latch")
            # Confirm stalled child process PID actually exited.
            self.assertTrue(pid_file.exists())
            child_pid = int(pid_file.read_text(encoding="ascii").strip())
            pid_deadline = time.monotonic() + 3.0
            child_alive = True
            while time.monotonic() < pid_deadline:
                try:
                    import os
                    if os.name == "nt":
                        import subprocess as _sp
                        chk = _sp.run(
                            ["tasklist", "/FI", f"PID eq {child_pid}", "/NH"],
                            capture_output=True,
                            text=True,
                            timeout=3.0,
                            check=False,
                        )
                        child_alive = str(child_pid) in chk.stdout
                    else:
                        os.kill(child_pid, 0)
                        child_alive = True
                except OSError:
                    child_alive = False
                if not child_alive:
                    break
                time.sleep(0.05)
            self.assertFalse(child_alive, f"stalled child PID {child_pid} still alive after emergency halt")
            res = result_box["res"]
            self.assertEqual(res["status"], sup.STATUS_EMERGENCY_HALTED)
            self.assertEqual(res["completed_job_ids"], ["ok1"])
            self.assertEqual(res["failed_job_ids"], [])  # operator halt not charged as failure
            self.assertIn("stall2", res["interrupted_attempts"])
            self.assertEqual(experiments.summarize_registry(reg)["execution_attempt_count"], 2)
            self.assertEqual(experiments.summarize_registry(reg)["logical_trial_count"], 2)
            self.assertTrue(sup.verify_checkpoint_integrity(state_dir)["ok"])

            # Resume blocked while latch engaged.
            with self.assertRaises(sup.SupervisorError) as ctx:
                sup.resume_research_run(
                    [job1, job2_stall],
                    state_dir=state_dir,
                    registry=reg,
                    budget=budget,
                    engine_path=engine,
                    code_files=code,
                )
            self.assertEqual(ctx.exception.reason_code, "EMERGENCY_LATCH_ENGAGED")

            # Clear latch explicitly, resume with cooperating worker_fn -> links parent_attempt_id retry.
            # Tamper test first on latch file:
            tampered = json.loads(external_latch.latch_path.read_text(encoding="utf-8"))
            tampered["engaged"] = False
            external_latch.latch_path.write_text(json.dumps(tampered), encoding="utf-8")
            reloaded = sup.EmergencyControlLatch(state_dir)
            self.assertTrue(reloaded.is_engaged())
            self.assertTrue(reloaded.status()["corrupted"])

            cleared = reloaded.clear(operator_reason="verified safe to resume")
            self.assertEqual(cleared["previous_latch_sha256"], "CORRUPTED")
            self.assertFalse(reloaded.is_engaged())

            # Separate clean run proving linked retry lineage on resume_research_run:
            state_dir_r = root / "sup_retry"
            reg_r = root / "reg_retry"
            ready_r = root / "ready_r.flag"
            allow_r = root / "allow_r.flag"
            sessions_b64 = json.dumps(_make_passing_sessions())
            script_r = (
                "import json, pathlib, sys, time; "
                f"sessions = json.loads({sessions_b64!r}); "
                f"ready = pathlib.Path({str(ready_r)!r}); "
                f"allow = pathlib.Path({str(allow_r)!r}); "
                "ready.write_text('ready') if not ready.exists() else None; "
                "sys.stdout.write(json.dumps({'status':'COMPLETED','sessions':sessions})) if allow.exists() else time.sleep(30)"
            )
            jr = _make_job(
                "retry1",
                dev,
                val,
                hold,
                lookback=7,
                worker_cmd=[sys.executable, "-c", script_r],
            )
            r1 = sup.run_research_batch(
                [jr],
                state_dir=state_dir_r,
                registry=reg_r,
                budget=sup.SupervisorBudget(
                    max_iterations=5,
                    max_wall_clock_seconds=10.0,
                    per_job_timeout_seconds=0.4,
                    max_family_trials=5,
                ),
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(r1["status"], sup.STATUS_TIMED_OUT)
            first_attempt_id = r1["interrupted_attempts"]["retry1"]

            allow_r.write_text("ok", encoding="ascii")
            r2 = sup.resume_research_run(
                [jr],
                state_dir=state_dir_r,
                registry=reg_r,
                budget=sup.SupervisorBudget(
                    max_iterations=5,
                    max_wall_clock_seconds=10.0,
                    per_job_timeout_seconds=5.0,
                    max_family_trials=5,
                ),
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(r2["status"], sup.STATUS_COMPLETED)
            self.assertEqual(r2["completed_job_ids"], ["retry1"])
            summ = experiments.summarize_registry(reg_r)
            self.assertEqual(summ["execution_attempt_count"], 2)
            self.assertEqual(summ["logical_trial_count"], 1)
            self.assertEqual(summ["retry_count"], 1)
            attempts = list(experiments.registered_attempts(reg_r))
            self.assertTrue(any(m.get("parent_attempt_id") == first_attempt_id for _, m in attempts))

    def test_subprocess_large_stdout_and_fail_closed_bad_outputs(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_env(root)
            sessions = _make_passing_sessions()

            # >16 KB stdout must NOT deadlock (temp-file-backed I/O).
            big_job = _make_job(
                "big1",
                dev,
                val,
                hold,
                worker_cmd=_subprocess_json_sessions_cmd(sessions, pad_bytes=20_000),
            )
            res = sup.run_research_batch(
                [big_job],
                state_dir=root / "sup_big",
                registry=reg,
                budget=sup.SupervisorBudget(per_job_timeout_seconds=5.0),
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(res["status"], sup.STATUS_COMPLETED)
            self.assertEqual(res["completed_job_ids"], ["big1"])

            # Non-zero exit, invalid JSON, missing sessions, and NaN JSON must all fail closed.
            bad_cmds = [
                ("exit1", [sys.executable, "-c", "import sys; sys.exit(2)"]),
                ("badjson", [sys.executable, "-c", "print('not-json')"]),
                ("nosess", [sys.executable, "-c", "import json; print(json.dumps({'status':'COMPLETED'}))"]),
                ("nanjson", [sys.executable, "-c", "print('{\"sessions\": [], \"x\": NaN}')"]),
            ]
            for idx, (jid, cmd) in enumerate(bad_cmds):
                sdir = root / f"sup_bad_{jid}"
                rdir = root / f"reg_bad_{jid}"
                job = _make_job(jid, dev, val, hold, lookback=30 + idx, worker_cmd=cmd)
                rb = sup.run_research_batch(
                    [job],
                    state_dir=sdir,
                    registry=rdir,
                    budget=sup.SupervisorBudget(per_job_timeout_seconds=5.0),
                    engine_path=engine,
                    code_files=code,
                )
                self.assertEqual(rb["status"], sup.STATUS_FAILED_CLOSED, f"{jid} did not fail closed")
                self.assertEqual(rb["completed_job_ids"], [])

    def test_rejected_validation_marks_v6_17_rejected_and_blocks_holdout(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_env(root)
            state_dir = root / "sup"

            low_dsr = _make_job(
                "rej1",
                dev,
                val,
                hold,
                math_runner=_make_stub_math_runner(psr=0.50, dsr=0.40, pbo=0.80),
                worker_fn=_worker_returning_sessions(_make_passing_sessions()),
            )
            holdout_job = _make_job(
                "h1",
                dev,
                val,
                hold,
                stage="holdout",
                logical_trial_index=1,
                trial_sharpes=[0.45, 0.30],
                worker_fn=_worker_returning_sessions(_make_passing_sessions()),
            )
            res = sup.run_research_batch(
                [low_dsr, holdout_job],
                state_dir=state_dir,
                registry=reg,
                budget=sup.SupervisorBudget(max_iterations=5, max_family_trials=5, max_consecutive_failures=5),
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(res["completed_job_ids"], [])
            # V6-17 state for rej1 MUST be REJECTED (never COMPLETED).
            attempts = list(experiments.registered_attempts(reg))
            self.assertEqual(len(attempts), 1)
            self.assertEqual(experiments.get_attempt_state(attempts[0][0]), "REJECTED")
            # Pre-flight holdout check blocked h1 without burning a family slot.
            self.assertEqual(sup.PreRegistrationLedger(state_dir).count_family_trials("fam-alpha"), 1)
            rej_entries = sup.RejectionLog(state_dir).read_entries()
            self.assertTrue(any(e["job_id"] == "rej1" and e["outcome"] == "REJECTED" for e in rej_entries))
            self.assertTrue(any(e["job_id"] == "h1" for e in rej_entries))

    def test_qualified_validation_promotes_to_holdout_successfully(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_env(root)
            state_dir = root / "sup_promo"
            val_job = _make_job(
                "val_ok",
                dev,
                val,
                hold,
                stage="validation",
                candidate_id="promo-cand",
                lookback=7,
                logical_trial_index=0,
                trial_sharpes=[0.45],
                worker_fn=_worker_returning_sessions(_make_passing_sessions()),
            )
            hold_job = _make_job(
                "hold_ok",
                dev,
                val,
                hold,
                stage="holdout",
                candidate_id="promo-cand",
                lookback=7,
                logical_trial_index=1,
                trial_sharpes=[0.45, 0.35],
                worker_fn=_worker_returning_sessions(_make_passing_sessions()),
            )
            res = sup.run_research_batch(
                [val_job, hold_job],
                state_dir=state_dir,
                registry=reg,
                budget=sup.SupervisorBudget(max_iterations=5, max_family_trials=5),
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(res["status"], sup.STATUS_COMPLETED)
            self.assertEqual(res["completed_job_ids"], ["val_ok", "hold_ok"])
            self.assertEqual(len(res["outcomes"]), 2)
            for out in res["outcomes"]:
                self.assertEqual(out["qualification_outcome"], "QUALIFIED")
                self.assertEqual(out["safety_classification"], "SIMULATION_ONLY")
                self.assertFalse(out["authorizes_live_trading"])
                self.assertFalse(out["mutates_oms_or_risk"])
            # Second holdout access for same holdout split must still fail closed.
            dup_hold = _make_job(
                "hold_dup",
                dev,
                val,
                hold,
                stage="holdout",
                candidate_id="promo-cand",
                lookback=7,
                logical_trial_index=2,
                trial_sharpes=[0.45, 0.35, 0.30],
                worker_fn=_worker_returning_sessions(_make_passing_sessions()),
            )
            res_dup = sup.resume_research_run(
                [val_job, hold_job, dup_hold],
                state_dir=state_dir,
                registry=reg,
                budget=sup.SupervisorBudget(max_iterations=5, max_family_trials=5),
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(res_dup["status"], sup.STATUS_FAILED_CLOSED)
            self.assertEqual(res_dup["completed_job_ids"], ["val_ok", "hold_ok"])

    def test_projection_published_on_qualified_batch(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_env(root)
            state_dir = root / "sup_projection"
            val_job = _make_job(
                "proj_val",
                dev,
                val,
                hold,
                stage="validation",
                candidate_id="proj-cand",
                lookback=7,
                logical_trial_index=0,
                trial_sharpes=[0.45],
                worker_fn=_worker_returning_sessions(_make_passing_sessions()),
            )
            hold_job = _make_job(
                "proj_hold",
                dev,
                val,
                hold,
                stage="holdout",
                candidate_id="proj-cand",
                lookback=7,
                logical_trial_index=1,
                trial_sharpes=[0.45, 0.35],
                worker_fn=_worker_returning_sessions(_make_passing_sessions()),
            )
            projection_out = state_dir / "qualification_status.json"

            res = sup.run_research_batch(
                [val_job, hold_job],
                state_dir=state_dir,
                registry=reg,
                budget=sup.SupervisorBudget(max_iterations=5, max_family_trials=5),
                engine_path=engine,
                code_files=code,
                projection_out=projection_out,
                eligible_dataset_available=True,
                independent_review_complete=True,
            )

            self.assertEqual(res["status"], sup.STATUS_COMPLETED)
            self.assertTrue(projection_out.is_file())
            projection = json.loads(projection_out.read_text(encoding="utf-8"))
            self.assertEqual(projection["qualification_status"], "QUALIFIED")
            self.assertGreaterEqual(projection["qualified_strategy_count"], 1)
            self.assertFalse(projection["authorizes_live_trading"])
            self.assertFalse(projection["mutates_oms_or_risk"])
            publication = state_dir / "qualification_projection_publication.json"
            self.assertTrue(publication.is_file())
            self.assertEqual(json.loads(publication.read_text(encoding="utf-8"))["status"], "OK")

    def test_projection_fail_closed_on_early_cancel(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_env(root)
            state_dir = root / "sup_projection_cancel"
            job = _make_job(
                "proj_cancel",
                dev,
                val,
                hold,
                stage="validation",
                candidate_id="proj-cancel",
                lookback=7,
                logical_trial_index=0,
                trial_sharpes=[0.45],
                worker_fn=_worker_returning_sessions(_make_passing_sessions()),
            )
            cancel = threading.Event()
            cancel.set()
            projection_out = state_dir / "qualification_status.json"

            res = sup.run_research_batch(
                [job],
                state_dir=state_dir,
                registry=reg,
                budget=sup.SupervisorBudget(max_iterations=5, max_family_trials=5),
                engine_path=engine,
                code_files=code,
                projection_out=projection_out,
                eligible_dataset_available=True,
                independent_review_complete=True,
                cancel_event=cancel,
            )

            self.assertEqual(res["status"], sup.STATUS_CANCELLED)
            self.assertTrue(projection_out.is_file())
            projection = json.loads(projection_out.read_text(encoding="utf-8"))
            self.assertNotEqual(projection["qualification_status"], "QUALIFIED")
            self.assertEqual(projection["qualified_strategy_count"], 0)
            publication = state_dir / "qualification_projection_publication.json"
            self.assertEqual(json.loads(publication.read_text(encoding="utf-8"))["status"], "OK")

    def test_cancel_checkpoint_resume_and_tamper_checks(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_env(root)
            state_dir = root / "sup"
            cancel_event = threading.Event()
            executed: list[str] = []

            def job1_fn(_stop):
                executed.append("j1")
                return {"status": "COMPLETED", "sessions": _make_passing_sessions()}

            def job2_fn(_stop):
                executed.append("j2")
                return {"status": "COMPLETED", "sessions": _make_passing_sessions()}

            # Signal cancel strictly between j1 commit and j2 start.
            class DelayedCancelEvent:
                def __init__(self):
                    self._real = threading.Event()

                def is_set(self):
                    if not (state_dir / sup.CHECKPOINT_FILENAME).exists():
                        return False
                    cp = json.loads((state_dir / sup.CHECKPOINT_FILENAME).read_text(encoding="utf-8"))
                    if "j1" in cp.get("completed_job_ids", []):
                        self._real.set()
                    return self._real.is_set()

            cancel_event = DelayedCancelEvent()
            job1 = _make_job("j1", dev, val, hold, lookback=5, worker_fn=job1_fn)
            job2 = _make_job("j2", dev, val, hold, lookback=6, logical_trial_index=1, trial_sharpes=[0.45, 0.30], worker_fn=job2_fn)

            budget = sup.SupervisorBudget(max_iterations=5, max_family_trials=5)
            res1 = sup.run_research_batch(
                [job1, job2],
                state_dir=state_dir,
                registry=reg,
                budget=budget,
                cancel_event=cancel_event,  # type: ignore[arg-type]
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

            # Tampering checkpoint.json head hash WITH recomputed checkpoint_sha256 still fails closed.
            cp_path = state_dir / sup.CHECKPOINT_FILENAME
            cp = json.loads(cp_path.read_text(encoding="utf-8"))
            cp["prereg_ledger_head_sha256"] = "0" * 64
            cp_body = {k: v for k, v in cp.items() if k != "checkpoint_sha256"}
            cp["checkpoint_sha256"] = experiments.digest(cp_body)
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

            # Tampering rejection_log.jsonl also fails verification.
            rej = sup.RejectionLog(state_dir)
            raw = rej.path.read_text(encoding="utf-8")
            rej.path.write_text(raw.replace("CANCELLED", "TAMPERED", 1), encoding="utf-8")
            self.assertFalse(rej.verify_integrity()["ok"])

    def test_cumulative_wall_clock_budget_exhaustion(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_env(root)
            state_dir = root / "sup"

            def slow_ok(_stop):
                time.sleep(0.18)
                return {"status": "COMPLETED", "sessions": _make_passing_sessions()}

            jobs = [
                _make_job("w1", dev, val, hold, lookback=5, worker_fn=slow_ok),
                _make_job("w2", dev, val, hold, lookback=6, logical_trial_index=1, trial_sharpes=[0.45, 0.3], worker_fn=slow_ok),
            ]
            budget = sup.SupervisorBudget(
                max_iterations=5,
                max_wall_clock_seconds=0.15,
                per_job_timeout_seconds=1.0,
                max_family_trials=5,
            )
            res = sup.run_research_batch(
                jobs,
                state_dir=state_dir,
                registry=reg,
                budget=budget,
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(res["status"], sup.STATUS_BUDGET_EXHAUSTED)
            self.assertIn("WALL_CLOCK_BUDGET_EXHAUSTED", res["last_reason_codes"])

            # Resuming with same exhausted wall-clock budget must NOT reset elapsed clock.
            res2 = sup.resume_research_run(
                jobs,
                state_dir=state_dir,
                registry=reg,
                budget=budget,
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(res2["status"], sup.STATUS_BUDGET_EXHAUSTED)
            self.assertIn("WALL_CLOCK_BUDGET_EXHAUSTED", res2["last_reason_codes"])

    def test_mid_run_drift_detection_fails_closed(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_env(root)
            tracked = next(iter(code.values()))

            def drift_worker(_stop):
                tracked.write_text("# tampered mid-run\n", encoding="utf-8")
                return {"status": "COMPLETED", "sessions": _make_passing_sessions()}

            job = _make_job("dr1", dev, val, hold, worker_fn=drift_worker)
            res = sup.run_research_batch(
                [job],
                state_dir=root / "sup",
                registry=reg,
                budget=sup.SupervisorBudget(),
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(res["status"], sup.STATUS_FAILED_CLOSED)
            self.assertIn("DRIFT_DETECTED", res["last_reason_codes"])
            attempts = list(experiments.registered_attempts(reg))
            self.assertEqual(experiments.get_attempt_state(attempts[0][0]), "FAILED")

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
        self.assertEqual(results[0], results[1])


if __name__ == "__main__":
    unittest.main()
