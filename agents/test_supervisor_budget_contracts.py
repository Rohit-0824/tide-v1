"""Adversarial black-box conformance tests for V6-19 supervisor research-budget
and trial-accounting governance (pure Python 3.11 stdlib, SIMULATION_ONLY).

Exercises the real production supervisor/experiment-registry code paths inside
isolated temporary directories (no repository files touched). Covers:
1. Budget validation boundaries: exact caps accepted; overflow, non-finite
   (NaN/Inf), booleans, wrong types rejected fail-closed before state mutation.
2. Hard iteration, per-family trial, and consecutive-failure caps at exact
   boundaries; exhaustion reported; repeated invocations cannot bypass caps.
3. Trial accounting exactly-once: append-only SHA-256 hash-chained ledger,
   idempotent re-registration, duplicate logical-trial rejection, tamper /
   truncation / blank-line integrity failures.
4. Duplicate experiment identity: identical spec is deterministic and rejected
   or deduplicated; near-duplicate parameters produce distinct immutable IDs.
5. Promotion gating fail-closed: holdout without completed validation, rejected
   qualification evidence, malformed worker sessions, missing/non-finite specs.
6. Rejection log: append-only hash chain, reasoned rejections, semantic tamper
   detection even when the hash chain is re-signed, batch refusal on tamper.
7. Determinism across fresh directories and restart/persistence of counters
   (resume cannot reset iteration counters or mutate completed payloads).
"""

from __future__ import annotations

import copy
import json
import math
import tempfile
import unittest
from pathlib import Path

import experiments
import supervisor as sup
from demo import quotes
from test_qualification import make_env, make_sessions, make_spec_v2

PASSING_NETS = [20_000, 15_000, 22_000, 18_000]


def _passing_sessions():
    return make_sessions(PASSING_NETS)


def _sessions_worker(sessions=None):
    payload = sessions if sessions is not None else _passing_sessions()

    def fn(_stop_event):
        return {"status": "COMPLETED", "sessions": payload}

    return fn


def _stub_runner(*, psr=0.98, dsr=0.96, pbo=0.10, min_trl=1.0, min_btl=1.0):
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


def _qual_kwargs(sessions=None, *, math_runner=None, trial_sharpes=None, effective_independent_trials=None):
    ts = list(trial_sharpes) if trial_sharpes is not None else [0.45]
    eit = effective_independent_trials if effective_independent_trials is not None else len(ts)
    return {
        "sessions": sessions if sessions is not None else _passing_sessions(),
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
        "math_runner": math_runner if math_runner is not None else _stub_runner(),
    }


def _job(
    job_id: str,
    dev: Path,
    val: Path,
    hold: Path,
    *,
    family: str = "fam-alpha",
    strategy_id: str = "strat-v618",
    candidate_id: str | None = None,
    lookback: int = 5,
    stage: str = "validation",
    role: str = "EVALUATOR",
    providers_mode: str = "PROVIDERS_OFF",
    logical_trial_index: int = 0,
    parent_attempt_id: str | None = None,
    worker_cmd: list[str] | None = None,
    worker_fn=None,
    spec: dict | None = None,
    sessions=None,
    math_runner=None,
    trial_sharpes=None,
    effective_independent_trials=None,
) -> sup.ResearchJob:
    job_spec = (
        spec
        if spec is not None
        else make_spec_v2(
            candidate_id=candidate_id if candidate_id is not None else f"cand-{job_id}",
            strategy_id=strategy_id,
            validated_params={"lookback": lookback},
        )
    )
    return sup.ResearchJob(
        job_id=job_id,
        strategy_family=family,
        spec=job_spec,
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
        qualification_kwargs=_qual_kwargs(
            sessions=sessions,
            math_runner=math_runner,
            trial_sharpes=trial_sharpes,
            effective_independent_trials=effective_independent_trials,
        ),
    )


class BudgetValidationContractTests(unittest.TestCase):
    def test_exact_caps_accepted_and_overflow_nonfinite_or_wrong_type_rejected(self):
        exact = sup.SupervisorBudget(
            max_iterations=sup.MAX_ITERATIONS_CAP,
            max_wall_clock_seconds=float(sup.MAX_WALL_CLOCK_SECONDS_CAP),
            per_job_timeout_seconds=float(sup.MAX_PER_JOB_TIMEOUT_CAP),
            max_family_trials=sup.MAX_FAMILY_TRIALS_CAP,
            max_consecutive_failures=sup.MAX_CONSECUTIVE_FAILURES_CAP,
        )
        self.assertIs(sup.validate_budget(exact), exact)
        minimal = sup.SupervisorBudget(
            max_iterations=1,
            max_wall_clock_seconds=0.001,
            per_job_timeout_seconds=0.001,
            max_family_trials=1,
            max_consecutive_failures=1,
        )
        self.assertIs(sup.validate_budget(minimal), minimal)

        for candidate in (None, {}, object(), "budget", 1):
            with self.subTest(candidate=type(candidate).__name__):
                with self.assertRaises(sup.SupervisorError) as ctx:
                    sup.validate_budget(candidate)  # type: ignore[arg-type]
                self.assertEqual(ctx.exception.reason_code, "INVALID_BUDGET")

        bad_fields = {
            "max_iterations": (
                0,
                -1,
                sup.MAX_ITERATIONS_CAP + 1,
                1.0,
                True,
                "10",
                None,
            ),
            "max_wall_clock_seconds": (
                0.0,
                -1.0,
                math.nan,
                math.inf,
                -math.inf,
                float(sup.MAX_WALL_CLOCK_SECONDS_CAP) + 1.0,
                True,
                "300",
            ),
            "per_job_timeout_seconds": (
                0.0,
                -0.5,
                math.nan,
                math.inf,
                -math.inf,
                float(sup.MAX_PER_JOB_TIMEOUT_CAP) + 1.0,
                False,
                "60",
            ),
            "max_family_trials": (
                0,
                -1,
                sup.MAX_FAMILY_TRIALS_CAP + 1,
                2.0,
                True,
                "5",
            ),
            "max_consecutive_failures": (
                0,
                -1,
                sup.MAX_CONSECUTIVE_FAILURES_CAP + 1,
                1.0,
                True,
                "3",
            ),
        }
        for field, values in bad_fields.items():
            for value in values:
                with self.subTest(field=field, value=value):
                    with self.assertRaises(sup.SupervisorError) as ctx:
                        sup.validate_budget(sup.SupervisorBudget(**{field: value}))
                    self.assertEqual(ctx.exception.reason_code, "INVALID_BUDGET")

    def test_invalid_budget_fails_closed_before_any_state_mutation(self):
        bad_budgets = (
            sup.SupervisorBudget(max_iterations=0),
            sup.SupervisorBudget(max_wall_clock_seconds=math.nan),
            sup.SupervisorBudget(per_job_timeout_seconds=math.inf),
            sup.SupervisorBudget(max_family_trials=0),
            sup.SupervisorBudget(max_consecutive_failures=0),
        )
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_env(root)
            job = _job("badbudget", dev, val, hold, worker_fn=_sessions_worker())
            for idx, budget in enumerate(bad_budgets):
                state_dir = root / f"sup_bad_{idx}"
                with self.subTest(idx=idx):
                    with self.assertRaises(sup.SupervisorError) as ctx:
                        sup.run_research_batch(
                            [job],
                            state_dir=state_dir,
                            registry=reg,
                            budget=budget,
                            engine_path=engine,
                            code_files=code,
                        )
                    self.assertEqual(ctx.exception.reason_code, "INVALID_BUDGET")
                    self.assertFalse(state_dir.exists())
                    self.assertFalse(reg.exists())

                    ledger = sup.PreRegistrationLedger(state_dir)
                    with self.assertRaises(sup.SupervisorError) as ledger_ctx:
                        ledger.register(job, experiment_id="a" * 64, budget=budget)
                    self.assertEqual(ledger_ctx.exception.reason_code, "INVALID_BUDGET")
                    self.assertFalse(ledger.path.exists())


class ResearchBudgetCapContractTests(unittest.TestCase):
    def test_iteration_cap_exact_boundary_completes_and_cap_plus_one_exhausts(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, _, engine, code = make_env(root)
            jobs = [
                _job(
                    f"it{i}",
                    dev,
                    val,
                    hold,
                    family=f"fam-{i}",
                    strategy_id=f"s-{i}",
                    candidate_id=f"c-{i}",
                    lookback=5 + i,
                    trial_sharpes=[0.45] * (i + 1),
                    worker_fn=_sessions_worker(),
                )
                for i in range(3)
            ]

            exact = sup.run_research_batch(
                jobs,
                state_dir=root / "sup_exact",
                registry=root / "reg_exact",
                budget=sup.SupervisorBudget(max_iterations=3, max_family_trials=5),
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(exact["status"], sup.STATUS_COMPLETED)
            self.assertEqual(exact["completed_job_ids"], ["it0", "it1", "it2"])
            self.assertEqual(exact["failed_job_ids"], [])
            self.assertEqual(exact["remaining_job_ids"], [])
            self.assertEqual(exact["iterations_executed"], 3)
            self.assertEqual(exact["last_reason_codes"], [])
            self.assertEqual(len(exact["outcomes"]), 3)
            self.assertEqual(sup.RejectionLog(root / "sup_exact").read_entries(), [])
            self.assertEqual(
                sup.PreRegistrationLedger(root / "sup_exact").verify_integrity()["entry_count"], 3
            )
            self.assertEqual(
                experiments.summarize_registry(root / "reg_exact")["execution_attempt_count"], 3
            )

            capped = sup.run_research_batch(
                jobs,
                state_dir=root / "sup_cap",
                registry=root / "reg_cap",
                budget=sup.SupervisorBudget(max_iterations=2, max_family_trials=5),
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(capped["status"], sup.STATUS_BUDGET_EXHAUSTED)
            self.assertEqual(capped["completed_job_ids"], ["it0", "it1"])
            self.assertEqual(capped["remaining_job_ids"], ["it2"])
            self.assertEqual(capped["iterations_executed"], 2)
            self.assertEqual(capped["last_reason_codes"], ["MAX_ITERATIONS_EXHAUSTED"])
            rejected = sup.RejectionLog(root / "sup_cap").read_entries()
            self.assertEqual(len(rejected), 1)
            self.assertEqual(rejected[0]["job_id"], "it2")
            self.assertEqual(rejected[0]["outcome"], sup.STATUS_BUDGET_EXHAUSTED)
            self.assertEqual(rejected[0]["reason_codes"], ["MAX_ITERATIONS_EXHAUSTED"])
            self.assertEqual(
                sup.PreRegistrationLedger(root / "sup_cap").verify_integrity()["entry_count"], 2
            )
            self.assertEqual(
                experiments.summarize_registry(root / "reg_cap")["execution_attempt_count"], 2
            )

    def test_family_trial_cap_boundary_and_idempotent_registration(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, _, _, _ = make_env(root)
            state_dir = root / "sup"
            budget = sup.SupervisorBudget(max_family_trials=2)
            ledger = sup.PreRegistrationLedger(state_dir)
            j0 = _job("j0", dev, val, hold, lookback=5, logical_trial_index=0)
            j1 = _job("j1", dev, val, hold, lookback=6, logical_trial_index=1)
            j2 = _job("j2", dev, val, hold, lookback=7, logical_trial_index=2)

            first = ledger.register(j0, experiment_id="a" * 64, budget=budget)
            raw_after_first = ledger.path.read_bytes()
            duplicate = ledger.register(j0, experiment_id="a" * 64, budget=budget)
            self.assertEqual(duplicate, first)
            self.assertEqual(ledger.path.read_bytes(), raw_after_first)
            self.assertEqual(len(ledger.read_entries()), 1)
            self.assertEqual(ledger.count_family_trials("fam-alpha"), 1)

            ledger.register(j1, experiment_id="b" * 64, budget=budget)
            raw_at_cap = ledger.path.read_bytes()
            self.assertEqual(ledger.count_family_trials("fam-alpha"), 2)

            with self.assertRaises(sup.SupervisorError) as ctx:
                ledger.register(j2, experiment_id="c" * 64, budget=budget)
            self.assertEqual(ctx.exception.reason_code, "FAMILY_BUDGET_EXHAUSTED")
            self.assertEqual(ledger.path.read_bytes(), raw_at_cap)
            self.assertEqual(len(ledger.read_entries()), 2)

            replay = ledger.register(j1, experiment_id="b" * 64, budget=budget)
            self.assertEqual(replay["job_id"], "j1")
            self.assertEqual(ledger.path.read_bytes(), raw_at_cap)
            self.assertEqual(ledger.count_family_trials("fam-alpha"), 2)

            other = _job(
                "jo",
                dev,
                val,
                hold,
                family="fam-beta",
                strategy_id="strat-beta",
                lookback=8,
                logical_trial_index=0,
            )
            ledger.register(other, experiment_id="d" * 64, budget=budget)
            self.assertEqual(ledger.count_family_trials("fam-beta"), 1)
            self.assertTrue(ledger.verify_integrity()["ok"])

    def test_family_cap_exhaustion_in_batch_is_reported_and_not_registered(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_env(root)
            state_dir = root / "sup"
            jobs = [
                _job(
                    f"f{i}",
                    dev,
                    val,
                    hold,
                    candidate_id=f"cand-f{i}",
                    lookback=5 + i,
                    logical_trial_index=i,
                    trial_sharpes=[0.45] * (i + 1),
                    worker_fn=_sessions_worker(),
                )
                for i in range(3)
            ]
            res = sup.run_research_batch(
                jobs,
                state_dir=state_dir,
                registry=reg,
                budget=sup.SupervisorBudget(
                    max_iterations=5,
                    max_family_trials=2,
                    max_consecutive_failures=5,
                ),
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(res["status"], sup.STATUS_FAILED_CLOSED)
            self.assertEqual(res["completed_job_ids"], ["f0", "f1"])
            self.assertEqual(res["failed_job_ids"], ["f2"])
            self.assertEqual(res["iterations_executed"], 3)
            self.assertEqual(res["last_reason_codes"], ["FAMILY_BUDGET_EXHAUSTED"])
            self.assertEqual(
                sup.PreRegistrationLedger(state_dir).verify_integrity()["entry_count"], 2
            )
            self.assertEqual(experiments.summarize_registry(reg)["execution_attempt_count"], 2)
            rejected = sup.RejectionLog(state_dir).read_entries()
            self.assertEqual(len(rejected), 1)
            self.assertEqual(rejected[0]["job_id"], "f2")
            self.assertEqual(rejected[0]["outcome"], sup.STATUS_FAILED_CLOSED)
            self.assertEqual(rejected[0]["reason_codes"], ["FAMILY_BUDGET_EXHAUSTED"])
            self.assertTrue(sup.verify_checkpoint_integrity(state_dir)["ok"])

    def test_consecutive_failure_cap_boundary_stops_at_exact_cap(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_env(root)
            state_dir = root / "sup"
            low_runner = _stub_runner(psr=0.50, dsr=0.40, pbo=0.80)
            jobs = [
                _job(
                    f"cf{i}",
                    dev,
                    val,
                    hold,
                    family=f"fam-{i}",
                    strategy_id=f"s-{i}",
                    candidate_id=f"cand-cf{i}",
                    lookback=10 + i,
                    logical_trial_index=0,
                    trial_sharpes=[0.45] * (i + 1),
                    math_runner=low_runner,
                    worker_fn=_sessions_worker(),
                )
                for i in range(3)
            ]
            res = sup.run_research_batch(
                jobs,
                state_dir=state_dir,
                registry=reg,
                budget=sup.SupervisorBudget(
                    max_iterations=5,
                    max_family_trials=5,
                    max_consecutive_failures=2,
                ),
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(res["status"], sup.STATUS_BUDGET_EXHAUSTED)
            self.assertEqual(res["completed_job_ids"], [])
            self.assertEqual(res["failed_job_ids"], ["cf0", "cf1"])
            self.assertEqual(res["remaining_job_ids"], ["cf2"])
            self.assertEqual(res["iterations_executed"], 2)
            self.assertEqual(
                res["last_reason_codes"], ["MAX_CONSECUTIVE_FAILURES_EXHAUSTED"]
            )
            rejected = sup.RejectionLog(state_dir).read_entries()
            self.assertEqual(
                [(e["job_id"], e["outcome"]) for e in rejected],
                [
                    ("cf0", "REJECTED"),
                    ("cf1", "REJECTED"),
                    ("cf1", sup.STATUS_BUDGET_EXHAUSTED),
                ],
            )
            self.assertEqual(
                rejected[-1]["reason_codes"], ["MAX_CONSECUTIVE_FAILURES_EXHAUSTED"]
            )
            self.assertTrue(all(e["reason_codes"] for e in rejected))
            self.assertEqual(
                sup.PreRegistrationLedger(state_dir).verify_integrity()["entry_count"], 2
            )
            # Third job never registered a logical trial or attempt.
            self.assertEqual(experiments.summarize_registry(reg)["execution_attempt_count"], 2)

    def test_repeated_invocation_cannot_duplicate_or_bypass_accounting(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_env(root)
            job = _job("replay", dev, val, hold, worker_fn=_sessions_worker())
            budget = sup.SupervisorBudget(max_iterations=3, max_family_trials=3)
            state_dir_one = root / "sup1"
            first = sup.run_research_batch(
                [job],
                state_dir=state_dir_one,
                registry=reg,
                budget=budget,
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(first["status"], sup.STATUS_COMPLETED)
            self.assertEqual(first["completed_job_ids"], ["replay"])
            first_ledger = sup.PreRegistrationLedger(state_dir_one).read_entries()
            self.assertEqual(len(first_ledger), 1)
            self.assertEqual(experiments.summarize_registry(reg)["execution_attempt_count"], 1)

            replay_same = sup.run_research_batch(
                [job],
                state_dir=state_dir_one,
                registry=reg,
                budget=budget,
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(replay_same["status"], sup.STATUS_FAILED_CLOSED)
            self.assertEqual(replay_same["completed_job_ids"], [])
            self.assertEqual(replay_same["failed_job_ids"], ["replay"])
            self.assertEqual(replay_same["last_reason_codes"], ["REGISTRATION_REJECTED"])
            self.assertEqual(
                sup.PreRegistrationLedger(state_dir_one).read_entries(), first_ledger
            )
            self.assertEqual(
                experiments.summarize_registry(reg)["execution_attempt_count"], 1
            )
            self.assertEqual(experiments.summarize_registry(reg)["logical_trial_count"], 1)
            rejection_same = sup.RejectionLog(state_dir_one).read_entries()
            self.assertEqual(
                [(e["job_id"], e["outcome"], e["reason_codes"]) for e in rejection_same],
                [("replay", sup.STATUS_FAILED_CLOSED, ["REGISTRATION_REJECTED"])],
            )

            state_dir_two = root / "sup2"
            replay_fresh = sup.run_research_batch(
                [job],
                state_dir=state_dir_two,
                registry=reg,
                budget=budget,
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(replay_fresh["status"], sup.STATUS_FAILED_CLOSED)
            self.assertEqual(replay_fresh["last_reason_codes"], ["REGISTRATION_REJECTED"])
            self.assertEqual(
                experiments.summarize_registry(reg)["execution_attempt_count"], 1
            )
            self.assertEqual(experiments.summarize_registry(reg)["logical_trial_count"], 1)
            self.assertEqual(
                sup.PreRegistrationLedger(state_dir_two).verify_integrity()["entry_count"], 1
            )
            rejection_fresh = sup.RejectionLog(state_dir_two).read_entries()
            self.assertEqual(len(rejection_fresh), 1)
            self.assertEqual(rejection_fresh[0]["reason_codes"], ["REGISTRATION_REJECTED"])
            self.assertTrue(sup.verify_checkpoint_integrity(state_dir_one)["ok"])


class TrialAccountingLedgerContractTests(unittest.TestCase):
    def test_ledger_hash_chain_prefix_and_reload_preserves_family_counters(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, _, _, _ = make_env(root)
            state_dir = root / "sup"
            budget = sup.SupervisorBudget(max_family_trials=3)
            ledger = sup.PreRegistrationLedger(state_dir)
            snapshots: list[bytes] = []
            for i in range(3):
                job = _job(
                    f"c{i}", dev, val, hold, lookback=5 + i, logical_trial_index=i
                )
                ledger.register(
                    job, experiment_id=chr(ord("a") + i) * 64, budget=budget
                )
                snapshots.append(ledger.path.read_bytes())

            self.assertTrue(snapshots[1].startswith(snapshots[0]))
            self.assertTrue(snapshots[2].startswith(snapshots[1]))

            entries = ledger.read_entries()
            self.assertEqual([e["seq"] for e in entries], [0, 1, 2])
            self.assertEqual(entries[0]["prev_sha256"], sup.GENESIS_HASH)
            for idx, entry in enumerate(entries):
                body = {k: v for k, v in entry.items() if k != "entry_sha256"}
                self.assertEqual(entry["entry_sha256"], experiments.digest(body))
                if idx > 0:
                    self.assertEqual(
                        entry["prev_sha256"], entries[idx - 1]["entry_sha256"]
                    )
                self.assertEqual(entry["safety_classification"], "SIMULATION_ONLY")
                self.assertIs(entry["authorizes_live_trading"], False)
                self.assertIs(entry["mutates_oms_or_risk"], False)
                self.assertEqual(entry["providers_mode"], "PROVIDERS_OFF")

            reloaded = sup.PreRegistrationLedger(state_dir)
            self.assertEqual(reloaded.read_entries(), entries)
            integrity = reloaded.verify_integrity()
            self.assertTrue(integrity["ok"])
            self.assertEqual(integrity["entry_count"], 3)
            self.assertEqual(integrity["head_sha256"], entries[-1]["entry_sha256"])
            self.assertEqual(reloaded.count_family_trials("fam-alpha"), 3)

            # Restart/reload cannot reset the persisted family trial budget.
            overflow = _job(
                "c3", dev, val, hold, lookback=8, logical_trial_index=3
            )
            with self.assertRaises(sup.SupervisorError) as ctx:
                reloaded.register(overflow, experiment_id="d" * 64, budget=budget)
            self.assertEqual(ctx.exception.reason_code, "FAMILY_BUDGET_EXHAUSTED")
            self.assertEqual(len(reloaded.read_entries()), 3)

    def test_ledger_rejects_invalid_ids_conflicting_duplicates_and_bad_governance(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, _, _, _ = make_env(root)
            state_dir = root / "sup"
            budget = sup.SupervisorBudget(max_family_trials=5)
            ledger = sup.PreRegistrationLedger(state_dir)
            job = _job(
                "j0",
                dev,
                val,
                hold,
                candidate_id="cand-x",
                lookback=5,
                logical_trial_index=0,
            )

            for bad_id in ("a" * 63, "a" * 65, "A" * 64, "g" * 64, "", None, 123):
                with self.subTest(bad_id=bad_id):
                    with self.assertRaises(sup.SupervisorError) as ctx:
                        ledger.register(job, experiment_id=bad_id, budget=budget)
                    self.assertEqual(ctx.exception.reason_code, "INVALID_EXPERIMENT_ID")
                    self.assertFalse(ledger.path.exists())

            ledger.register(job, experiment_id="a" * 64, budget=budget)
            raw = ledger.path.read_bytes()

            conflict = _job(
                "j0",
                dev,
                val,
                hold,
                candidate_id="cand-x",
                lookback=99,
                logical_trial_index=0,
            )
            with self.assertRaises(sup.SupervisorError) as ctx:
                ledger.register(conflict, experiment_id="b" * 64, budget=budget)
            self.assertEqual(ctx.exception.reason_code, "PREREG_CONFLICT")
            self.assertEqual(ledger.path.read_bytes(), raw)

            duplicate_trial = _job(
                "j_dup",
                dev,
                val,
                hold,
                candidate_id="cand-x",
                lookback=5,
                logical_trial_index=0,
            )
            with self.assertRaises(sup.SupervisorError) as ctx:
                ledger.register(duplicate_trial, experiment_id="a" * 64, budget=budget)
            self.assertEqual(ctx.exception.reason_code, "DUPLICATE_LOGICAL_TRIAL")
            self.assertEqual(ledger.path.read_bytes(), raw)

            renamed = _job(
                "j_renamed",
                dev,
                val,
                hold,
                family="fam-sneaky",
                candidate_id="cand-ren",
                lookback=7,
                logical_trial_index=5,
            )
            with self.assertRaises(sup.SupervisorError) as ctx:
                ledger.register(renamed, experiment_id="b" * 64, budget=budget)
            self.assertEqual(ctx.exception.reason_code, "STRATEGY_FAMILY_MISMATCH")
            self.assertEqual(ledger.path.read_bytes(), raw)

            governance_cases = (
                (_job("j_prov", dev, val, hold, providers_mode="CLOUD_LLM"), "PROVIDERS_NOT_OFF"),
                (_job("j_role", dev, val, hold, role="LIVE_TRADER"), "INVALID_RESEARCH_ROLE"),
                (
                    _job(
                        "j_review",
                        dev,
                        val,
                        hold,
                        role="REVIEWER",
                        worker_fn=_sessions_worker(),
                    ),
                    "ROLE_CAPABILITY_DENIED",
                ),
                (
                    _job(
                        "j_review_hold",
                        dev,
                        val,
                        hold,
                        role="REVIEWER",
                        stage="holdout",
                    ),
                    "ROLE_CAPABILITY_DENIED",
                ),
                (_job("j_stage", dev, val, hold, stage="live"), "INVALID_STAGE"),
                (_job("j_idx", dev, val, hold, logical_trial_index=-1), "INVALID_TRIAL_INDEX"),
            )
            for bad_job, expected_code in governance_cases:
                with self.subTest(job_id=bad_job.job_id):
                    with self.assertRaises(sup.SupervisorError) as ctx:
                        ledger.register(bad_job, experiment_id="e" * 64, budget=budget)
                    self.assertEqual(ctx.exception.reason_code, expected_code)
                    self.assertEqual(ledger.path.read_bytes(), raw)

            nan_spec = make_spec_v2(
                candidate_id="cand-nan",
                strategy_id="strat-nan",
                validated_params={"lookback": 5, "bad": float("nan")},
            )
            nan_job = sup.ResearchJob(
                job_id="j_nan",
                strategy_family="fam-alpha",
                spec=nan_spec,
                development=dev,
                validation=val,
                holdout=hold,
            )
            nan_dir = root / "sup_nan"
            nan_ledger = sup.PreRegistrationLedger(nan_dir)
            with self.assertRaises(ValueError):
                nan_ledger.register(
                    nan_job, experiment_id="a" * 64, budget=budget
                )
            self.assertFalse(nan_ledger.path.exists())

    def test_ledger_tamper_truncation_and_blank_line_fail_closed(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, _, engine, code = make_env(root)
            tamper_cases = (
                (
                    "hash_payload",
                    lambda raw: raw.replace(b"HYPOTHESIS_PROPOSER", b"REVIEWER", 1),
                ),
                ("truncated", lambda raw: raw[:-5]),
                ("blank_line", lambda raw: raw + b"\n"),
            )
            for name, mutate in tamper_cases:
                with self.subTest(case=name):
                    state_dir = root / f"sup_{name}"
                    ledger = sup.PreRegistrationLedger(state_dir)
                    job = _job(
                        "ledger-job", dev, val, hold, role="HYPOTHESIS_PROPOSER"
                    )
                    ledger.register(job, experiment_id="a" * 64, budget=sup.SupervisorBudget())
                    original = ledger.path.read_bytes()
                    mutated = mutate(original)
                    self.assertNotEqual(mutated, original)
                    ledger.path.write_bytes(mutated)

                    self.assertFalse(ledger.verify_integrity()["ok"])
                    with self.assertRaises(sup.SupervisorError) as ctx:
                        ledger.read_entries()
                    self.assertEqual(
                        ctx.exception.reason_code, "PREREG_LEDGER_INTEGRITY_FAILED"
                    )

                    reg_dir = root / f"reg_{name}"
                    batch_job = _job(
                        f"batch-{name}",
                        dev,
                        val,
                        hold,
                        lookback=6,
                        logical_trial_index=1,
                        worker_fn=_sessions_worker(),
                    )
                    with self.assertRaises(sup.SupervisorError) as batch_ctx:
                        sup.run_research_batch(
                            [batch_job],
                            state_dir=state_dir,
                            registry=reg_dir,
                            budget=sup.SupervisorBudget(),
                            engine_path=engine,
                            code_files=code,
                        )
                    self.assertEqual(
                        batch_ctx.exception.reason_code,
                        "PREREG_LEDGER_INTEGRITY_FAILED",
                    )
                    self.assertEqual(list(experiments.registered_attempts(reg_dir)), [])


class DuplicateExperimentIdentityContractTests(unittest.TestCase):
    def test_experiment_id_is_deterministic_and_near_duplicates_are_distinct(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, _, _, _ = make_env(root)
            splits = experiments.split_manifest(dev, val, hold)
            base = make_spec_v2(candidate_id="cand-id", strategy_id="strat-id")

            first = experiments.compute_experiment_id(copy.deepcopy(base), splits)
            second = experiments.compute_experiment_id(copy.deepcopy(base), splits)
            self.assertEqual(first, second)
            self.assertTrue(experiments.hex_digest(first))

            near_variants = {
                "validated_params": {"validated_params": {"lookback": 6}},
                "candidate_id": {"candidate_id": "cand-id-other"},
                "hypothesis": {"hypothesis": "Different but plausible hypothesis"},
                "strategy_version": {"strategy_version": "1.0.1"},
                "evaluation_criteria": {
                    "evaluation_criteria": {
                        "min_sessions": 4,
                        "min_trades": 4,
                        "min_psr": 0.95,
                        "min_dsr": 0.80,
                        "max_pbo": 0.50,
                        "require_positive_net": True,
                        "require_positive_2x_cost_shock": True,
                        "confidence_level": 0.95,
                        "target_annualized_sr": 1.0,
                    }
                },
                "seed_schedule": {
                    "seed_schedule": {
                        "master_seed": 20261220,
                        "purposes": ["bootstrap", "partition"],
                    }
                },
            }
            for name, override in near_variants.items():
                with self.subTest(variant=name):
                    variant = copy.deepcopy(base)
                    variant.update(override)
                    variant_id = experiments.compute_experiment_id(variant, splits)
                    self.assertTrue(experiments.hex_digest(variant_id))
                    self.assertNotEqual(variant_id, first)

            # Different dataset split content changes experiment identity.
            alt_dev, alt_val, alt_hold, _, _, _ = make_env(root / "alt_env")
            (alt_val / "v.csv").write_text(
                quotes(5, [("strong", -8)]), encoding="ascii"
            )
            alt_splits = experiments.split_manifest(alt_dev, alt_val, alt_hold)
            alt_id = experiments.compute_experiment_id(copy.deepcopy(base), alt_splits)
            self.assertNotEqual(alt_id, first)

            for bad_spec in (
                make_spec_v2(
                    candidate_id="cand-nan",
                    strategy_id="strat-nan",
                    validated_params={"lookback": 5, "bad": float("nan")},
                ),
                make_spec_v2(
                    candidate_id="cand-inf",
                    strategy_id="strat-inf",
                    cost_assumptions={"brokerage_bps": float("inf")},
                ),
                make_spec_v2(
                    candidate_id="cand-live",
                    strategy_id="strat-live",
                    execution_mode="LIVE_TRADING",
                ),
            ):
                with self.subTest(bad_candidate=bad_spec["candidate_id"]):
                    with self.assertRaises(ValueError):
                        experiments.validate_spec(bad_spec)
                    with self.assertRaises(ValueError):
                        experiments.compute_experiment_id(bad_spec, splits)

    def test_duplicate_registration_is_rejected_and_idempotent_flag_deduplicates(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_env(root)
            base = make_spec_v2(candidate_id="cand-dup-id", strategy_id="strat-dup-id")
            first_path = experiments.register_experiment(
                copy.deepcopy(base),
                dev,
                val,
                hold,
                reg,
                "validation",
                engine_path=engine,
                code_files=code,
            )
            with self.assertRaises(ValueError) as ctx:
                experiments.register_experiment(
                    copy.deepcopy(base),
                    dev,
                    val,
                    hold,
                    reg,
                    "validation",
                    engine_path=engine,
                    code_files=code,
                )
            self.assertIn("duplicate experiment registration", str(ctx.exception))
            self.assertEqual(len(list(experiments.registered_attempts(reg))), 1)

            deduped_path = experiments.register_experiment(
                copy.deepcopy(base),
                dev,
                val,
                hold,
                reg,
                "validation",
                idempotent=True,
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(deduped_path, first_path)
            self.assertEqual(len(list(experiments.registered_attempts(reg))), 1)

            near = copy.deepcopy(base)
            near["validated_params"] = {"lookback": 6}
            near_path = experiments.register_experiment(
                near,
                dev,
                val,
                hold,
                reg,
                "validation",
                engine_path=engine,
                code_files=code,
            )
            self.assertNotEqual(near_path, first_path)
            manifests = [
                experiments.read_json(path / "manifest.json", 2 * 1024 * 1024)
                for path in (first_path, near_path)
            ]
            self.assertNotEqual(
                manifests[0]["experiment_id"], manifests[1]["experiment_id"]
            )
            self.assertNotEqual(
                manifests[0]["logical_trial_id"], manifests[1]["logical_trial_id"]
            )
            self.assertNotEqual(
                manifests[0]["attempt_id"], manifests[1]["attempt_id"]
            )
            for path, manifest in ((first_path, manifests[0]), (near_path, manifests[1])):
                self.assertEqual(manifest["schema"], 2)
                self.assertEqual(manifest["execution_mode"], "SIMULATION_ONLY")
                self.assertEqual(manifest["strategy_qualification"], "UNQUALIFIED")
                body = {k: v for k, v in manifest.items() if k != "manifest_sha256"}
                self.assertEqual(manifest["manifest_sha256"], experiments.digest(body))
                self.assertEqual(experiments.get_attempt_state(path), "REGISTERED")
            summary = experiments.summarize_registry(reg)
            self.assertEqual(summary["execution_attempt_count"], 2)
            self.assertEqual(summary["logical_trial_count"], 2)

    def test_supervisor_rejects_duplicate_logical_trial_once(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_env(root)
            state_dir = root / "sup"
            jobs = [
                _job(
                    job_id,
                    dev,
                    val,
                    hold,
                    candidate_id="cand-dup",
                    strategy_id="strat-dup",
                    lookback=5,
                    logical_trial_index=0,
                    trial_sharpes=[0.45],
                    worker_fn=_sessions_worker(),
                )
                for job_id in ("dupA", "dupB")
            ]
            res = sup.run_research_batch(
                jobs,
                state_dir=state_dir,
                registry=reg,
                budget=sup.SupervisorBudget(
                    max_iterations=5,
                    max_family_trials=5,
                    max_consecutive_failures=5,
                ),
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(res["status"], sup.STATUS_FAILED_CLOSED)
            self.assertEqual(res["completed_job_ids"], ["dupA"])
            self.assertEqual(res["failed_job_ids"], ["dupB"])
            self.assertEqual(res["iterations_executed"], 2)
            self.assertEqual(res["last_reason_codes"], ["DUPLICATE_LOGICAL_TRIAL"])
            self.assertEqual(len(res["outcomes"]), 1)
            self.assertEqual(res["outcomes"][0]["job_id"], "dupA")
            self.assertEqual(
                sup.PreRegistrationLedger(state_dir).verify_integrity()["entry_count"], 1
            )
            self.assertEqual(experiments.summarize_registry(reg)["execution_attempt_count"], 1)
            rejected = sup.RejectionLog(state_dir).read_entries()
            self.assertEqual(
                [(e["job_id"], e["outcome"], e["reason_codes"]) for e in rejected],
                [("dupB", sup.STATUS_FAILED_CLOSED, ["DUPLICATE_LOGICAL_TRIAL"])],
            )
            self.assertTrue(sup.verify_checkpoint_integrity(state_dir)["ok"])


class PromotionGatingFailClosedContractTests(unittest.TestCase):
    def test_holdout_without_completed_validation_rejected_without_burning_budget(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_env(root)
            state_dir = root / "sup"
            job = _job(
                "h-early",
                dev,
                val,
                hold,
                stage="holdout",
                worker_fn=_sessions_worker(),
            )
            res = sup.run_research_batch(
                [job],
                state_dir=state_dir,
                registry=reg,
                budget=sup.SupervisorBudget(),
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(res["status"], sup.STATUS_FAILED_CLOSED)
            self.assertEqual(res["completed_job_ids"], [])
            self.assertEqual(res["failed_job_ids"], ["h-early"])
            self.assertEqual(res["iterations_executed"], 1)
            self.assertEqual(res["last_reason_codes"], ["REGISTRATION_REJECTED"])

            ledger = sup.PreRegistrationLedger(state_dir)
            self.assertEqual(ledger.verify_integrity()["entry_count"], 0)
            self.assertEqual(ledger.count_family_trials("fam-alpha"), 0)
            self.assertEqual(list(experiments.registered_attempts(reg)), [])
            rejected = sup.RejectionLog(state_dir).read_entries()
            self.assertEqual(len(rejected), 1)
            entry = rejected[0]
            self.assertEqual(entry["job_id"], "h-early")
            self.assertIsNone(entry["preregistration_id"])
            self.assertEqual(entry["outcome"], sup.STATUS_FAILED_CLOSED)
            self.assertEqual(entry["reason_codes"], ["REGISTRATION_REJECTED"])
            self.assertIn(
                "frozen candidate requires a completed validation attempt before holdout",
                entry["detail"],
            )
            self.assertEqual(entry["safety_classification"], "SIMULATION_ONLY")
            self.assertIs(entry["authorizes_live_trading"], False)
            self.assertIs(entry["mutates_oms_or_risk"], False)
            self.assertTrue(sup.verify_checkpoint_integrity(state_dir)["ok"])

    def test_insufficient_evidence_candidate_is_rejected_and_not_promoted(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_env(root)
            state_dir = root / "sup"
            low = _job(
                "low1",
                dev,
                val,
                hold,
                math_runner=_stub_runner(psr=0.50, dsr=0.40, pbo=0.80),
                trial_sharpes=[0.45],
                worker_fn=_sessions_worker(),
            )
            budget = sup.SupervisorBudget(max_iterations=5, max_family_trials=5)
            res = sup.run_research_batch(
                [low],
                state_dir=state_dir,
                registry=reg,
                budget=budget,
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(res["status"], sup.STATUS_FAILED_CLOSED)
            self.assertEqual(res["completed_job_ids"], [])
            self.assertEqual(res["failed_job_ids"], ["low1"])
            self.assertEqual(res["iterations_executed"], 1)
            self.assertTrue(res["last_reason_codes"])
            self.assertEqual(len(res["outcomes"]), 1)
            outcome = res["outcomes"][0]
            self.assertEqual(outcome["qualification_outcome"], "REJECTED")
            self.assertEqual(outcome["safety_classification"], "SIMULATION_ONLY")
            self.assertIs(outcome["authorizes_live_trading"], False)
            self.assertIs(outcome["mutates_oms_or_risk"], False)

            attempts = list(experiments.registered_attempts(reg))
            self.assertEqual(len(attempts), 1)
            attempt_path = attempts[0][0]
            self.assertEqual(experiments.get_attempt_state(attempt_path), "REJECTED")
            result_payload = experiments.read_json(
                attempt_path / "result.json", 2 * 1024 * 1024
            )
            self.assertEqual(result_payload["status"], "REJECTED")
            self.assertEqual(result_payload["strategy_qualification"], "UNQUALIFIED")
            self.assertEqual(result_payload["execution_mode"], "SIMULATION_ONLY")

            rejected = sup.RejectionLog(state_dir).read_entries()
            self.assertEqual(len(rejected), 1)
            entry = rejected[0]
            self.assertEqual(entry["job_id"], "low1")
            self.assertEqual(entry["outcome"], "REJECTED")
            self.assertTrue(entry["reason_codes"])
            self.assertTrue(
                all(isinstance(code, str) and code for code in entry["reason_codes"])
            )
            self.assertTrue(entry["detail"])
            self.assertEqual(entry["safety_classification"], "SIMULATION_ONLY")
            self.assertIs(entry["authorizes_live_trading"], False)
            self.assertIs(entry["mutates_oms_or_risk"], False)
            self.assertEqual(
                sup.PreRegistrationLedger(state_dir).verify_integrity()["entry_count"], 1
            )

            # Resume replays terminal failures without double-accounting them.
            resumed = sup.resume_research_run(
                [low],
                state_dir=state_dir,
                registry=reg,
                budget=budget,
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(resumed["status"], sup.STATUS_FAILED_CLOSED)
            self.assertEqual(resumed["failed_job_ids"], ["low1"])
            self.assertEqual(resumed["iterations_executed"], 1)
            self.assertEqual(len(resumed["outcomes"]), 1)
            self.assertEqual(
                experiments.summarize_registry(reg)["execution_attempt_count"], 1
            )
            self.assertEqual(
                sup.PreRegistrationLedger(state_dir).verify_integrity()["entry_count"], 1
            )
            self.assertEqual(len(sup.RejectionLog(state_dir).read_entries()), 1)
            self.assertTrue(sup.verify_checkpoint_integrity(state_dir)["ok"])

    def test_malformed_worker_sessions_fail_closed_with_rejection_reason(self):
        cases = (
            (
                "missing_sessions",
                lambda _stop: {"status": "COMPLETED"},
                "MISSING_WORKER_SESSIONS",
            ),
            (
                "empty_sessions",
                lambda _stop: {"status": "COMPLETED", "sessions": []},
                "MISSING_WORKER_SESSIONS",
            ),
            (
                "float_net",
                lambda _stop: {
                    "status": "COMPLETED",
                    "sessions": [{"date": "2026-01-01", "net_p": 1.5, "flat": True}],
                },
                "INVALID_SESSION_ROW",
            ),
            (
                "bool_net",
                lambda _stop: {
                    "status": "COMPLETED",
                    "sessions": [{"date": "2026-01-01", "net_p": True, "flat": True}],
                },
                "INVALID_SESSION_ROW",
            ),
            (
                "blank_date",
                lambda _stop: {
                    "status": "COMPLETED",
                    "sessions": [{"date": "  ", "net_p": 100, "flat": True}],
                },
                "INVALID_SESSION_ROW",
            ),
            (
                "non_bool_flat",
                lambda _stop: {
                    "status": "COMPLETED",
                    "sessions": [{"date": "2026-01-01", "net_p": 100, "flat": "yes"}],
                },
                "INVALID_SESSION_ROW",
            ),
            (
                "non_dict_row",
                lambda _stop: {"status": "COMPLETED", "sessions": ["not-a-row"]},
                "INVALID_SESSION_ROW",
            ),
        )
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, _, engine, code = make_env(root)
            for name, worker_fn, expected_code in cases:
                with self.subTest(case=name):
                    state_dir = root / f"sup_{name}"
                    reg_dir = root / f"reg_{name}"
                    job_id = f"bad-{name}"
                    job = _job(
                        job_id,
                        dev,
                        val,
                        hold,
                        lookback=5,
                        worker_fn=worker_fn,
                    )
                    res = sup.run_research_batch(
                        [job],
                        state_dir=state_dir,
                        registry=reg_dir,
                        budget=sup.SupervisorBudget(),
                        engine_path=engine,
                        code_files=code,
                    )
                    self.assertEqual(res["status"], sup.STATUS_FAILED_CLOSED)
                    self.assertEqual(res["completed_job_ids"], [])
                    self.assertEqual(res["failed_job_ids"], [job_id])
                    self.assertEqual(res["iterations_executed"], 1)
                    self.assertEqual(res["last_reason_codes"], [expected_code])
                    attempts = list(experiments.registered_attempts(reg_dir))
                    self.assertEqual(len(attempts), 1)
                    attempt_path = attempts[0][0]
                    self.assertEqual(experiments.get_attempt_state(attempt_path), "FAILED")
                    self.assertFalse((attempt_path / "result.json").exists())
                    self.assertEqual(
                        sup.PreRegistrationLedger(state_dir).verify_integrity()["entry_count"],
                        1,
                    )
                    rejected = sup.RejectionLog(state_dir).read_entries()
                    self.assertEqual(len(rejected), 1)
                    self.assertEqual(rejected[0]["job_id"], job_id)
                    self.assertEqual(rejected[0]["outcome"], sup.STATUS_FAILED_CLOSED)
                    self.assertEqual(rejected[0]["reason_codes"], [expected_code])
                    self.assertTrue(sup.verify_checkpoint_integrity(state_dir)["ok"])

    def test_missing_or_non_finite_spec_fields_fail_closed_without_registration(self):
        missing_eval = make_spec_v2(candidate_id="cand-miss", strategy_id="strat-miss")
        missing_eval.pop("evaluation_criteria")
        cases = (
            ("missing_evaluation_criteria", missing_eval),
            (
                "blank_hypothesis",
                make_spec_v2(
                    candidate_id="cand-blank",
                    strategy_id="strat-blank",
                    hypothesis="   ",
                ),
            ),
            (
                "nan_validated_params",
                make_spec_v2(
                    candidate_id="cand-nan",
                    strategy_id="strat-nan",
                    validated_params={"lookback": 5, "bad": float("nan")},
                ),
            ),
            (
                "inf_cost_assumptions",
                make_spec_v2(
                    candidate_id="cand-inf",
                    strategy_id="strat-inf",
                    cost_assumptions={"brokerage_bps": float("inf")},
                ),
            ),
            (
                "live_execution_mode",
                make_spec_v2(
                    candidate_id="cand-live",
                    strategy_id="strat-live",
                    execution_mode="LIVE_TRADING",
                ),
            ),
        )
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, _, engine, code = make_env(root)
            for name, spec in cases:
                with self.subTest(case=name):
                    state_dir = root / f"sup_{name}"
                    reg_dir = root / f"reg_{name}"
                    job_id = f"spec-{name}"
                    job = _job(
                        job_id,
                        dev,
                        val,
                        hold,
                        spec=spec,
                        worker_fn=_sessions_worker(),
                    )
                    res = sup.run_research_batch(
                        [job],
                        state_dir=state_dir,
                        registry=reg_dir,
                        budget=sup.SupervisorBudget(),
                        engine_path=engine,
                        code_files=code,
                    )
                    self.assertEqual(res["status"], sup.STATUS_FAILED_CLOSED)
                    self.assertEqual(res["completed_job_ids"], [])
                    self.assertEqual(res["failed_job_ids"], [job_id])
                    self.assertEqual(res["iterations_executed"], 1)
                    self.assertEqual(res["last_reason_codes"], ["REGISTRATION_REJECTED"])
                    ledger = sup.PreRegistrationLedger(state_dir)
                    self.assertEqual(ledger.verify_integrity()["entry_count"], 0)
                    self.assertFalse(ledger.path.exists())
                    self.assertEqual(list(experiments.registered_attempts(reg_dir)), [])
                    rejected = sup.RejectionLog(state_dir).read_entries()
                    self.assertEqual(len(rejected), 1)
                    self.assertEqual(rejected[0]["job_id"], job_id)
                    self.assertEqual(rejected[0]["outcome"], sup.STATUS_FAILED_CLOSED)
                    self.assertEqual(rejected[0]["reason_codes"], ["REGISTRATION_REJECTED"])
                    self.assertTrue(rejected[0]["detail"])
                    self.assertTrue(sup.verify_checkpoint_integrity(state_dir)["ok"])


class RejectionLogContractTests(unittest.TestCase):
    def test_rejection_log_is_append_only_hash_chained_and_reloads(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            state_dir = root / "sup"
            log = sup.RejectionLog(state_dir)
            snapshots: list[bytes] = []
            for i in range(3):
                log.append(
                    job_id=f"j{i}",
                    preregistration_id=("a" * 64) if i == 0 else None,
                    attempt_id=f"attempt-{i}" if i == 0 else None,
                    reason_codes=[f"R{i}"],
                    detail=f"detail-{i}",
                    outcome=sup.STATUS_FAILED_CLOSED,
                )
                snapshots.append(log.path.read_bytes())

            self.assertTrue(snapshots[1].startswith(snapshots[0]))
            self.assertTrue(snapshots[2].startswith(snapshots[1]))

            entries = log.read_entries()
            self.assertEqual([e["seq"] for e in entries], [0, 1, 2])
            self.assertEqual(entries[0]["prev_sha256"], sup.GENESIS_HASH)
            for idx, entry in enumerate(entries):
                body = {k: v for k, v in entry.items() if k != "record_sha256"}
                self.assertEqual(entry["record_sha256"], experiments.digest(body))
                if idx > 0:
                    self.assertEqual(
                        entry["prev_sha256"], entries[idx - 1]["record_sha256"]
                    )
                self.assertEqual(entry["job_id"], f"j{idx}")
                self.assertEqual(entry["reason_codes"], [f"R{idx}"])
                self.assertEqual(entry["detail"], f"detail-{idx}")
                self.assertEqual(entry["outcome"], sup.STATUS_FAILED_CLOSED)
                self.assertEqual(entry["safety_classification"], "SIMULATION_ONLY")
                self.assertIs(entry["authorizes_live_trading"], False)
                self.assertIs(entry["mutates_oms_or_risk"], False)
            self.assertEqual(entries[0]["preregistration_id"], "a" * 64)
            self.assertEqual(entries[0]["attempt_id"], "attempt-0")

            reloaded = sup.RejectionLog(state_dir)
            self.assertEqual(reloaded.read_entries(), entries)
            integrity = reloaded.verify_integrity()
            self.assertTrue(integrity["ok"])
            self.assertEqual(integrity["entry_count"], 3)
            self.assertEqual(integrity["head_sha256"], entries[-1]["record_sha256"])

            appended = reloaded.append(
                job_id="j3",
                preregistration_id=None,
                attempt_id=None,
                reason_codes=["R3"],
                detail="detail-3",
                outcome=sup.STATUS_BUDGET_EXHAUSTED,
            )
            self.assertEqual(appended["seq"], 3)
            self.assertEqual(appended["prev_sha256"], entries[-1]["record_sha256"])
            snapshots.append(reloaded.path.read_bytes())
            self.assertTrue(snapshots[3].startswith(snapshots[2]))
            self.assertTrue(reloaded.verify_integrity()["ok"])
            self.assertEqual(reloaded.verify_integrity()["entry_count"], 4)

            corrupt_dir = root / "corrupt"
            corrupt = sup.RejectionLog(corrupt_dir)
            corrupt.append(
                job_id="jc",
                preregistration_id=None,
                attempt_id=None,
                reason_codes=["R"],
                detail="detail-1",
                outcome=sup.STATUS_FAILED_CLOSED,
            )
            corrupt.path.write_bytes(
                corrupt.path.read_bytes().replace(b"detail-1", b"tampered-1", 1)
            )
            with self.assertRaises(sup.SupervisorError) as ctx:
                corrupt.append(
                    job_id="jc2",
                    preregistration_id=None,
                    attempt_id=None,
                    reason_codes=["R2"],
                    detail="detail-2",
                    outcome=sup.STATUS_FAILED_CLOSED,
                )
            self.assertEqual(
                ctx.exception.reason_code, "REJECTION_LOG_INTEGRITY_FAILED"
            )

    def test_rejection_log_semantic_tamper_fails_closed_even_with_resigned_hashes(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            state_dir = root / "sup"
            log = sup.RejectionLog(state_dir)
            log.append(
                job_id="j0",
                preregistration_id=None,
                attempt_id=None,
                reason_codes=["R0"],
                detail="d0",
                outcome=sup.STATUS_FAILED_CLOSED,
            )
            log.append(
                job_id="j1",
                preregistration_id=None,
                attempt_id=None,
                reason_codes=["R1"],
                detail="d1",
                outcome=sup.STATUS_FAILED_CLOSED,
            )
            entries = log.read_entries()
            forged0 = dict(entries[0])
            forged0["authorizes_live_trading"] = True
            forged0.pop("record_sha256")
            forged0["record_sha256"] = experiments.digest(forged0)
            forged1 = dict(entries[1])
            forged1["prev_sha256"] = forged0["record_sha256"]
            forged1.pop("record_sha256")
            forged1["record_sha256"] = experiments.digest(forged1)
            log.path.write_bytes(
                experiments.canonical(forged0)
                + b"\n"
                + experiments.canonical(forged1)
                + b"\n"
            )

            check = log.verify_integrity()
            self.assertFalse(check["ok"])
            self.assertIn("authorizes_live_trading must be False", check["error"])
            with self.assertRaises(sup.SupervisorError) as ctx:
                log.read_entries()
            self.assertEqual(ctx.exception.reason_code, "REJECTION_LOG_INTEGRITY_FAILED")
            with self.assertRaises(sup.SupervisorError) as append_ctx:
                log.append(
                    job_id="j2",
                    preregistration_id=None,
                    attempt_id=None,
                    reason_codes=["R2"],
                    detail="d2",
                    outcome=sup.STATUS_FAILED_CLOSED,
                )
            self.assertEqual(
                append_ctx.exception.reason_code, "REJECTION_LOG_INTEGRITY_FAILED"
            )

            dev, val, hold, reg, engine, code = make_env(root)
            blocked_job = _job("blocked", dev, val, hold, worker_fn=_sessions_worker())
            with self.assertRaises(sup.SupervisorError) as batch_ctx:
                sup.run_research_batch(
                    [blocked_job],
                    state_dir=state_dir,
                    registry=reg,
                    budget=sup.SupervisorBudget(),
                    engine_path=engine,
                    code_files=code,
                )
            self.assertEqual(
                batch_ctx.exception.reason_code, "REJECTION_LOG_INTEGRITY_FAILED"
            )
            self.assertEqual(list(experiments.registered_attempts(reg)), [])

            plain_dir = root / "plain"
            plain = sup.RejectionLog(plain_dir)
            plain.append(
                job_id="jp",
                preregistration_id=None,
                attempt_id=None,
                reason_codes=["RP"],
                detail="detail-plain",
                outcome=sup.STATUS_FAILED_CLOSED,
            )
            plain.path.write_bytes(
                plain.path.read_bytes().replace(b"detail-plain", b"tampered", 1)
            )
            self.assertFalse(plain.verify_integrity()["ok"])
            with self.assertRaises(sup.SupervisorError) as read_ctx:
                plain.read_entries()
            self.assertEqual(
                read_ctx.exception.reason_code, "REJECTION_LOG_INTEGRITY_FAILED"
            )

    def test_rejected_candidates_record_reasons_and_outputs_are_deterministic(self):
        def run_projection(base: Path) -> dict:
            dev, val, hold, reg, engine, code = make_env(base)
            state_dir = base / "sup"
            jobs = [
                _job(
                    "d1",
                    dev,
                    val,
                    hold,
                    family="fam-a",
                    strategy_id="s-a",
                    candidate_id="cand-a",
                    lookback=5,
                    trial_sharpes=[0.45],
                    worker_fn=_sessions_worker(),
                ),
                _job(
                    "d2",
                    dev,
                    val,
                    hold,
                    family="fam-b",
                    strategy_id="s-b",
                    candidate_id="cand-b",
                    lookback=6,
                    trial_sharpes=[0.45, 0.30],
                    math_runner=_stub_runner(psr=0.50, dsr=0.40, pbo=0.80),
                    worker_fn=_sessions_worker(),
                ),
                _job(
                    "d3",
                    dev,
                    val,
                    hold,
                    family="fam-c",
                    strategy_id="s-c",
                    candidate_id="cand-c",
                    lookback=7,
                    trial_sharpes=[0.45, 0.30, 0.20],
                    worker_fn=_sessions_worker(),
                ),
            ]
            res = sup.run_research_batch(
                jobs,
                state_dir=state_dir,
                registry=reg,
                budget=sup.SupervisorBudget(
                    max_iterations=2,
                    max_family_trials=5,
                    max_consecutive_failures=5,
                ),
                engine_path=engine,
                code_files=code,
            )
            ledger_entries = sup.PreRegistrationLedger(state_dir).read_entries()
            rejection_entries = sup.RejectionLog(state_dir).read_entries()
            checkpoint = sup.read_checkpoint(state_dir)

            def project_ledger(entry):
                return {
                    key: entry[key]
                    for key in (
                        "seq",
                        "job_id",
                        "experiment_id",
                        "preregistration_id",
                        "strategy_family",
                        "strategy_id",
                        "stage",
                        "role",
                        "logical_trial_index",
                        "providers_mode",
                        "safety_classification",
                        "authorizes_live_trading",
                        "mutates_oms_or_risk",
                    )
                }

            def project_outcome(outcome):
                return {
                    key: outcome[key]
                    for key in (
                        "job_id",
                        "preregistration_id",
                        "experiment_id",
                        "qualification_outcome",
                        "failed_checks",
                        "strategy_family",
                        "role",
                        "safety_classification",
                        "authorizes_live_trading",
                        "mutates_oms_or_risk",
                        "providers_mode",
                    )
                }

            return {
                "status": res["status"],
                "completed": res["completed_job_ids"],
                "failed": res["failed_job_ids"],
                "remaining": res["remaining_job_ids"],
                "iterations": res["iterations_executed"],
                "last_reason_codes": res["last_reason_codes"],
                "outcomes": [project_outcome(o) for o in res["outcomes"]],
                "ledger": [project_ledger(e) for e in ledger_entries],
                "rejections": [
                    (
                        e["seq"],
                        e["job_id"],
                        e["preregistration_id"],
                        e["outcome"],
                        e["reason_codes"],
                    )
                    for e in rejection_entries
                ],
                "checkpoint": {
                    key: checkpoint[key]
                    for key in (
                        "status",
                        "completed_job_ids",
                        "remaining_job_ids",
                        "failed_job_ids",
                        "iterations_executed",
                        "last_reason_codes",
                    )
                },
                "integrity": {
                    "checkpoint": sup.verify_checkpoint_integrity(state_dir)["ok"],
                    "ledger": sup.PreRegistrationLedger(state_dir).verify_integrity()["ok"],
                    "rejection": sup.RejectionLog(state_dir).verify_integrity()["ok"],
                },
            }

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            first = run_projection(root / "run0")
            second = run_projection(root / "run1")
            self.assertEqual(first, second)
            self.assertEqual(first["status"], sup.STATUS_BUDGET_EXHAUSTED)
            self.assertEqual(first["completed"], ["d1"])
            self.assertEqual(first["failed"], ["d2"])
            self.assertEqual(first["remaining"], ["d3"])
            self.assertEqual(first["iterations"], 2)
            self.assertEqual(first["last_reason_codes"], ["MAX_ITERATIONS_EXHAUSTED"])
            self.assertEqual(len(first["outcomes"]), 2)
            self.assertEqual(len(first["ledger"]), 2)
            self.assertEqual(len(first["rejections"]), 2)
            self.assertEqual(first["rejections"][0][1], "d2")
            self.assertEqual(first["rejections"][0][3], "REJECTED")
            self.assertTrue(first["rejections"][0][4])
            self.assertTrue(
                all(isinstance(code, str) and code for code in first["rejections"][0][4])
            )
            self.assertEqual(first["rejections"][1][1], "d3")
            self.assertIsNone(first["rejections"][1][2])
            self.assertEqual(first["rejections"][1][3], sup.STATUS_BUDGET_EXHAUSTED)
            self.assertEqual(
                first["rejections"][1][4], ["MAX_ITERATIONS_EXHAUSTED"]
            )
            self.assertEqual(
                first["checkpoint"],
                {
                    "status": sup.STATUS_BUDGET_EXHAUSTED,
                    "completed_job_ids": ["d1"],
                    "remaining_job_ids": ["d3"],
                    "failed_job_ids": ["d2"],
                    "iterations_executed": 2,
                    "last_reason_codes": ["MAX_ITERATIONS_EXHAUSTED"],
                },
            )
            self.assertTrue(all(first["integrity"].values()))


class PersistenceRestartContractTests(unittest.TestCase):
    def test_iteration_counter_persists_across_resume_and_larger_budget_continues(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_env(root)
            state_dir = root / "sup"
            jobs = [
                _job(
                    "i1",
                    dev,
                    val,
                    hold,
                    family="fam-1",
                    strategy_id="s1",
                    candidate_id="c1",
                    lookback=5,
                    trial_sharpes=[0.45],
                    worker_fn=_sessions_worker(),
                ),
                _job(
                    "i2",
                    dev,
                    val,
                    hold,
                    family="fam-2",
                    strategy_id="s2",
                    candidate_id="c2",
                    lookback=6,
                    trial_sharpes=[0.45, 0.30],
                    worker_fn=_sessions_worker(),
                ),
            ]
            tight = sup.SupervisorBudget(max_iterations=1, max_family_trials=5)
            first = sup.run_research_batch(
                jobs,
                state_dir=state_dir,
                registry=reg,
                budget=tight,
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(first["status"], sup.STATUS_BUDGET_EXHAUSTED)
            self.assertEqual(first["completed_job_ids"], ["i1"])
            self.assertEqual(first["remaining_job_ids"], ["i2"])
            self.assertEqual(first["iterations_executed"], 1)
            self.assertEqual(first["last_reason_codes"], ["MAX_ITERATIONS_EXHAUSTED"])
            checkpoint_one = sup.read_checkpoint(state_dir)
            self.assertEqual(checkpoint_one["iterations_executed"], 1)
            self.assertEqual(checkpoint_one["status"], sup.STATUS_BUDGET_EXHAUSTED)
            self.assertEqual(checkpoint_one["remaining_job_ids"], ["i2"])
            self.assertTrue(sup.verify_checkpoint_integrity(state_dir)["ok"])
            self.assertEqual(
                experiments.summarize_registry(reg)["execution_attempt_count"], 1
            )
            self.assertEqual(
                sup.PreRegistrationLedger(state_dir).verify_integrity()["entry_count"], 1
            )

            # Same exhausted budget after restart must NOT reset the counter.
            still_tight = sup.resume_research_run(
                jobs,
                state_dir=state_dir,
                registry=reg,
                budget=tight,
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(still_tight["status"], sup.STATUS_BUDGET_EXHAUSTED)
            self.assertEqual(still_tight["completed_job_ids"], ["i1"])
            self.assertEqual(still_tight["remaining_job_ids"], ["i2"])
            self.assertEqual(still_tight["iterations_executed"], 1)
            self.assertEqual(
                still_tight["last_reason_codes"], ["MAX_ITERATIONS_EXHAUSTED"]
            )
            self.assertEqual(
                experiments.summarize_registry(reg)["execution_attempt_count"], 1
            )
            self.assertEqual(
                sup.PreRegistrationLedger(state_dir).verify_integrity()["entry_count"], 1
            )
            rejections_after_retry = sup.RejectionLog(state_dir).read_entries()
            self.assertEqual(len(rejections_after_retry), 2)
            self.assertEqual(
                [(e["job_id"], e["reason_codes"]) for e in rejections_after_retry],
                [
                    ("i2", ["MAX_ITERATIONS_EXHAUSTED"]),
                    ("i2", ["MAX_ITERATIONS_EXHAUSTED"]),
                ],
            )

            # Larger budget resumes from persisted iteration count and finishes i2.
            wider = sup.SupervisorBudget(max_iterations=2, max_family_trials=5)
            resumed = sup.resume_research_run(
                jobs,
                state_dir=state_dir,
                registry=reg,
                budget=wider,
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(resumed["status"], sup.STATUS_COMPLETED)
            self.assertEqual(resumed["completed_job_ids"], ["i1", "i2"])
            self.assertEqual(resumed["failed_job_ids"], [])
            self.assertEqual(resumed["remaining_job_ids"], [])
            self.assertEqual(resumed["iterations_executed"], 2)
            self.assertEqual(resumed["last_reason_codes"], [])
            self.assertEqual(len(resumed["outcomes"]), 2)
            self.assertEqual(
                experiments.summarize_registry(reg)["execution_attempt_count"], 2
            )
            self.assertEqual(
                sup.PreRegistrationLedger(state_dir).verify_integrity()["entry_count"], 2
            )
            self.assertEqual(len(sup.RejectionLog(state_dir).read_entries()), 2)
            checkpoint_two = sup.read_checkpoint(state_dir)
            self.assertEqual(checkpoint_two["iterations_executed"], 2)
            self.assertEqual(checkpoint_two["status"], sup.STATUS_COMPLETED)
            self.assertTrue(sup.verify_checkpoint_integrity(state_dir)["ok"])

    def test_resume_requires_valid_checkpoint_and_rejects_mutated_completed_payload(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_env(root)
            job = _job("job", dev, val, hold, lookback=5, worker_fn=_sessions_worker())
            budget = sup.SupervisorBudget(max_iterations=3, max_family_trials=3)

            fresh_state = root / "sup_missing"
            fresh_reg = root / "reg_missing"
            with self.assertRaises(sup.SupervisorError) as ctx:
                sup.resume_research_run(
                    [job],
                    state_dir=fresh_state,
                    registry=fresh_reg,
                    budget=budget,
                    engine_path=engine,
                    code_files=code,
                )
            self.assertEqual(ctx.exception.reason_code, "CHECKPOINT_INTEGRITY_FAILED")
            self.assertFalse((fresh_state / sup.CHECKPOINT_FILENAME).exists())
            self.assertFalse(
                sup.PreRegistrationLedger(fresh_state).path.exists()
            )
            self.assertEqual(list(experiments.registered_attempts(fresh_reg)), [])
            with self.assertRaises(sup.SupervisorError) as read_ctx:
                sup.read_checkpoint(fresh_state)
            self.assertEqual(read_ctx.exception.reason_code, "CHECKPOINT_MISSING")

            state_dir = root / "sup"
            registry = root / "reg"
            initial = sup.run_research_batch(
                [job],
                state_dir=state_dir,
                registry=registry,
                budget=budget,
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(initial["status"], sup.STATUS_COMPLETED)
            self.assertEqual(initial["completed_job_ids"], ["job"])
            self.assertEqual(
                experiments.summarize_registry(registry)["execution_attempt_count"], 1
            )
            self.assertEqual(
                sup.PreRegistrationLedger(state_dir).verify_integrity()["entry_count"], 1
            )

            mutated_job = _job(
                "job", dev, val, hold, lookback=9, worker_fn=_sessions_worker()
            )
            with self.assertRaises(sup.SupervisorError) as conflict_ctx:
                sup.resume_research_run(
                    [mutated_job],
                    state_dir=state_dir,
                    registry=registry,
                    budget=budget,
                    engine_path=engine,
                    code_files=code,
                )
            self.assertEqual(conflict_ctx.exception.reason_code, "PREREG_CONFLICT")
            self.assertEqual(
                experiments.summarize_registry(registry)["execution_attempt_count"], 1
            )
            self.assertEqual(
                sup.PreRegistrationLedger(state_dir).verify_integrity()["entry_count"], 1
            )
            checkpoint = sup.read_checkpoint(state_dir)
            self.assertEqual(checkpoint["completed_job_ids"], ["job"])
            self.assertEqual(checkpoint["iterations_executed"], 1)
            self.assertTrue(sup.verify_checkpoint_integrity(state_dir)["ok"])

            # Tampering the persisted iteration counter without re-signing fails closed.
            checkpoint["iterations_executed"] = 0
            (state_dir / sup.CHECKPOINT_FILENAME).write_text(
                json.dumps(checkpoint), encoding="utf-8"
            )
            self.assertFalse(sup.verify_checkpoint_integrity(state_dir)["ok"])
            with self.assertRaises(sup.SupervisorError) as tamper_ctx:
                sup.resume_research_run(
                    [job],
                    state_dir=state_dir,
                    registry=registry,
                    budget=budget,
                    engine_path=engine,
                    code_files=code,
                )
            self.assertEqual(
                tamper_ctx.exception.reason_code, "CHECKPOINT_INTEGRITY_FAILED"
            )
            self.assertEqual(
                experiments.summarize_registry(registry)["execution_attempt_count"], 1
            )
            self.assertEqual(
                sup.PreRegistrationLedger(state_dir).verify_integrity()["entry_count"], 1
            )

    def test_mixed_batch_resume_preserves_accounting_exactly_once(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dev, val, hold, reg, engine, code = make_env(root)
            state_dir = root / "sup"
            qualified_job = _job(
                "q1",
                dev,
                val,
                hold,
                family="fam-a",
                strategy_id="s-a",
                candidate_id="cand-a",
                lookback=5,
                trial_sharpes=[0.45],
                worker_fn=_sessions_worker(),
            )
            rejected_job = _job(
                "r1",
                dev,
                val,
                hold,
                family="fam-b",
                strategy_id="s-b",
                candidate_id="cand-b",
                lookback=6,
                trial_sharpes=[0.45, 0.30],
                math_runner=_stub_runner(psr=0.50, dsr=0.40, pbo=0.80),
                worker_fn=_sessions_worker(),
            )
            budget = sup.SupervisorBudget(max_iterations=5, max_family_trials=5)
            first = sup.run_research_batch(
                [qualified_job, rejected_job],
                state_dir=state_dir,
                registry=reg,
                budget=budget,
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(first["status"], sup.STATUS_FAILED_CLOSED)
            self.assertEqual(first["completed_job_ids"], ["q1"])
            self.assertEqual(first["failed_job_ids"], ["r1"])
            self.assertEqual(first["iterations_executed"], 2)
            self.assertEqual(len(first["outcomes"]), 2)
            self.assertEqual(
                sorted(o["job_id"] for o in first["outcomes"]), ["q1", "r1"]
            )
            by_job = {o["job_id"]: o for o in first["outcomes"]}
            self.assertEqual(by_job["q1"]["qualification_outcome"], "QUALIFIED")
            self.assertEqual(by_job["r1"]["qualification_outcome"], "REJECTED")
            self.assertEqual(
                experiments.summarize_registry(reg)["execution_attempt_count"], 2
            )
            self.assertEqual(
                sup.PreRegistrationLedger(state_dir).verify_integrity()["entry_count"], 2
            )
            first_rejections = sup.RejectionLog(state_dir).read_entries()
            self.assertEqual(len(first_rejections), 1)
            self.assertEqual(first_rejections[0]["job_id"], "r1")
            self.assertEqual(first_rejections[0]["outcome"], "REJECTED")
            first_projection = [
                (e["seq"], e["job_id"], e["outcome"], e["reason_codes"])
                for e in first_rejections
            ]
            checkpoint = sup.read_checkpoint(state_dir)
            self.assertEqual(checkpoint["status"], sup.STATUS_FAILED_CLOSED)
            self.assertEqual(checkpoint["iterations_executed"], 2)
            self.assertEqual(checkpoint["completed_job_ids"], ["q1"])
            self.assertEqual(checkpoint["terminal_failed_job_ids"], ["r1"])
            self.assertTrue(sup.verify_checkpoint_integrity(state_dir)["ok"])

            resumed = sup.resume_research_run(
                [qualified_job, rejected_job],
                state_dir=state_dir,
                registry=reg,
                budget=budget,
                engine_path=engine,
                code_files=code,
            )
            self.assertEqual(resumed["status"], sup.STATUS_FAILED_CLOSED)
            self.assertEqual(resumed["completed_job_ids"], ["q1"])
            self.assertEqual(resumed["failed_job_ids"], ["r1"])
            self.assertEqual(resumed["iterations_executed"], 2)
            self.assertEqual(len(resumed["outcomes"]), 2)
            self.assertEqual(
                experiments.summarize_registry(reg)["execution_attempt_count"], 2
            )
            self.assertEqual(
                sup.PreRegistrationLedger(state_dir).verify_integrity()["entry_count"], 2
            )
            second_rejections = sup.RejectionLog(state_dir).read_entries()
            self.assertEqual(
                [(e["seq"], e["job_id"], e["outcome"], e["reason_codes"]) for e in second_rejections],
                first_projection,
            )
            checkpoint_after = sup.read_checkpoint(state_dir)
            self.assertEqual(checkpoint_after["completed_job_ids"], ["q1"])
            self.assertEqual(checkpoint_after["terminal_failed_job_ids"], ["r1"])
            self.assertEqual(checkpoint_after["iterations_executed"], 2)
            self.assertTrue(sup.verify_checkpoint_integrity(state_dir)["ok"])


if __name__ == "__main__":
    unittest.main()
