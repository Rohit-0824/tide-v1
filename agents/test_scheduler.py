"""Regression tests for the PT-07 qualified-strategy scheduler planner.

The planner is pure simulation-only intent: it never executes experiments,
places orders, or claims profitability. Tests cover eligible planning, duplicate
suppression, stale-projection rejection, resource limits, authority violations,
and already-evaluated identities.
"""

from __future__ import annotations

import unittest

from experiments import plan_qualified_strategies


def _record(
    experiment_id: str,
    strategy_id: str,
    candidate_sha: str,
    *,
    outcome: str = "QUALIFIED",
    identity_resolved: bool = True,
    simulation_only: bool = True,
    authorizes_live_trading: bool = False,
    mutates_oms_or_risk: bool = False,
) -> dict[str, object]:
    return {
        "experiment_id": experiment_id,
        "strategy_identity": {"strategy_id": strategy_id},
        "candidate_sha256": candidate_sha,
        "outcome": outcome,
        "identity_resolved": identity_resolved,
        "simulation_only": simulation_only,
        "authorizes_live_trading": authorizes_live_trading,
        "mutates_oms_or_risk": mutates_oms_or_risk,
    }


def _projection(
    records: list[dict[str, object]],
    generated: str = "2026-12-29T00:00:00Z",
) -> dict[str, object]:
    return {
        "schema_version": "v1",
        "generated_utc": generated,
        "qualification_status": "QUALIFIED",
        "experiments": records,
    }


class SchedulerPlannerTests(unittest.TestCase):
    def test_eligible_qualified_are_planned_simulation_only(self) -> None:
        plan = plan_qualified_strategies(
            _projection([
                _record("e1", "s1", "a" * 64),
                _record("e2", "s2", "b" * 64),
            ]),
            max_age_seconds=3600,
            now_utc="2026-12-29T01:00:00Z",
        )

        self.assertEqual([item.experiment_id for item in plan.strategies], ["e1", "e2"])
        self.assertTrue(plan.simulation_only)
        self.assertFalse(plan.authorizes_live_trading)
        self.assertFalse(plan.mutates_oms_or_risk)
        self.assertTrue(
            all(
                item.simulation_only
                and not item.authorizes_live_trading
                and not item.mutates_oms_or_risk
                for item in plan.strategies
            )
        )
        self.assertEqual(plan.skipped, ())

    def test_duplicate_candidate_is_not_rescored(self) -> None:
        plan = plan_qualified_strategies(
            _projection([
                _record("e1", "s1", "a" * 64),
                _record("e2", "s1", "a" * 64),
            ]),
            max_age_seconds=3600,
            now_utc="2026-12-29T01:00:00Z",
        )

        self.assertEqual([item.experiment_id for item in plan.strategies], ["e1"])
        self.assertEqual(len(plan.skipped), 1)
        self.assertEqual(plan.skipped[0]["reason"], "duplicate_evaluation")

    def test_stale_projection_rejects_everything(self) -> None:
        plan = plan_qualified_strategies(
            _projection([_record("e1", "s1", "a" * 64)], generated="2026-12-28T00:00:00Z"),
            max_age_seconds=3600,
            now_utc="2026-12-29T01:00:00Z",
        )

        self.assertEqual(plan.strategies, ())
        self.assertEqual(len(plan.skipped), 1)
        self.assertEqual(plan.skipped[0]["reason"], "stale_projection")

    def test_resource_limit_and_non_qualified_skips(self) -> None:
        plan = plan_qualified_strategies(
            _projection([
                _record("e1", "s1", "a" * 64),
                _record("e2", "s2", "b" * 64),
                _record("e3", "s3", "c" * 64),
                _record("e4", "s4", "d" * 64, outcome="REJECTED"),
            ]),
            max_strategies=2,
            max_age_seconds=3600,
            now_utc="2026-12-29T01:00:00Z",
        )

        self.assertEqual([item.experiment_id for item in plan.strategies], ["e1", "e2"])
        reasons = {item["reason"] for item in plan.skipped}
        self.assertIn("resource_limit", reasons)
        self.assertIn("not_qualified:REJECTED", reasons)

    def test_authority_or_identity_violations_are_not_planned(self) -> None:
        plan = plan_qualified_strategies(
            _projection([
                _record("e1", "s1", "a" * 64, authorizes_live_trading=True),
                _record("e2", "s2", "b" * 64, identity_resolved=False),
                _record("e3", "s3", ""),
                _record("e4", "s4", "d" * 64),
            ]),
            max_age_seconds=3600,
            now_utc="2026-12-29T01:00:00Z",
        )

        self.assertEqual([item.experiment_id for item in plan.strategies], ["e4"])
        reasons = {item["reason"] for item in plan.skipped}
        self.assertIn("authority_violation", reasons)
        self.assertIn("identity_unresolved", reasons)
        self.assertIn("invalid_candidate_sha", reasons)

    def test_already_evaluated_identities_are_skipped(self) -> None:
        plan = plan_qualified_strategies(
            _projection([
                _record("e1", "s1", "a" * 64),
                _record("e2", "s2", "b" * 64),
            ]),
            max_age_seconds=3600,
            now_utc="2026-12-29T01:00:00Z",
            already_evaluated={"e1"},
        )

        self.assertEqual([item.experiment_id for item in plan.strategies], ["e2"])
        self.assertEqual(plan.skipped[0]["reason"], "already_evaluated")

    def test_invalid_experiment_sha_authority_schema_and_future_timestamp(self) -> None:
        plan = plan_qualified_strategies(
            _projection([
                _record("", "s1", "a" * 64),
                _record("e2", "s2", "not-a-hex-sha"),
                _record("e3", "s3", "c" * 64, simulation_only=False),
                _record("e4", "s4", "d" * 64, mutates_oms_or_risk=True),
                _record("e5", "   ", "e" * 64),
                _record("e6", "s6", "f" * 64),
                _record("e6", "s7", "0" * 64),
            ]),
            max_age_seconds=3600,
            now_utc="2026-12-29T01:00:00Z",
        )
        self.assertEqual([item.experiment_id for item in plan.strategies], ["e6"])
        reasons = [item["reason"] for item in plan.skipped]
        self.assertIn("invalid_experiment_id", reasons)
        self.assertIn("invalid_candidate_sha", reasons)
        self.assertIn("authority_violation", reasons)
        self.assertIn("invalid_identity", reasons)
        self.assertIn("duplicate_evaluation", reasons)

        non_qual = _projection([_record("e1", "s1", "a" * 64)])
        non_qual["qualification_status"] = "REJECTED"
        self.assertEqual(
            plan_qualified_strategies(non_qual, max_age_seconds=3600, now_utc="2026-12-29T01:00:00Z").strategies,
            (),
        )

        bad_schema = _projection([_record("e1", "s1", "a" * 64)])
        bad_schema["schema_version"] = "v99"
        self.assertEqual(
            plan_qualified_strategies(bad_schema, max_age_seconds=3600, now_utc="2026-12-29T01:00:00Z").strategies,
            (),
        )

        future = _projection([_record("e1", "s1", "a" * 64)], generated="2026-12-30T00:00:00Z")
        self.assertEqual(
            plan_qualified_strategies(future, max_age_seconds=3600, now_utc="2026-12-29T01:00:00Z").skipped[0]["reason"],
            "stale_projection",
        )

        with self.assertRaises(ValueError):
            plan_qualified_strategies(_projection([]), now_utc="   ")
        with self.assertRaises(ValueError):
            plan_qualified_strategies(_projection([]), max_strategies=True)  # type: ignore[arg-type]


if __name__ == "__main__":
    unittest.main()