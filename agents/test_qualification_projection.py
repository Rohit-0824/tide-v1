"""Regression tests for the V6-18 qualification projection publisher.

Cases A-H cover disabled destinations, authoritative QUALIFIED publication,
incomplete evidence, malformed/unknown identities, rejection, stale qualified
supersession, publication failure with stale archive, and idempotent refresh.

The producer is read-only with respect to the authoritative registry; these
tests never touch live trading, OMS, or risk state.
"""

from __future__ import annotations

import hashlib
import json
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import qualification_projection as qproj


def _write_json(path: Path, payload: object) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(payload, indent=2, sort_keys=False), encoding="utf-8")


def _make_experiment(
    root: Path,
    experiment_id: str,
    outcome: str,
    *,
    attempt_id: str = "attempt-1",
    logical_trial_id: str = "trial-1",
    failed_checks: list[str] | None = None,
    identity: dict[str, str] | None = None,
    malformed_manifest: bool = False,
) -> dict[str, object]:
    attempt_dir = root / experiment_id
    manifest = {
        "experiment_id": experiment_id,
        "attempt_id": attempt_id,
        "logical_trial_id": logical_trial_id,
        "logical_trial_index": 0,
        "stage": "validation",
        "candidate_sha256": "c" * 64,
        "identity": identity if identity is not None else {"symbol": "TEST", "timeframe": "1d"},
    }
    result = {
        "report": {
            "totals": {
                "agents": {"net_p": 1234},
                "baseline": {"net_p": 1000},
            },
            "sessions": [{"session_id": "s1"}],
        },
        "session_log_sha256": "f" * 64,
    }
    if malformed_manifest:
        attempt_dir.mkdir(parents=True, exist_ok=True)
        (attempt_dir / "manifest.json").write_text("{not json", encoding="utf-8")
        _write_json(attempt_dir / "result.json", result)
    else:
        _write_json(attempt_dir / "manifest.json", manifest)
        _write_json(attempt_dir / "result.json", result)
    return {
        "experiment_id": experiment_id,
        "attempt_id": attempt_id,
        "logical_trial_id": logical_trial_id,
        "qualification_outcome": outcome,
        "failed_checks": failed_checks or [],
    }


def _read(path: Path) -> dict[str, object]:
    return json.loads(path.read_text(encoding="utf-8"))


class QualificationProjectionPublisherTests(unittest.TestCase):
    def test_a_disabled_destination_writes_no_projection(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            registry = root / "registry"
            _make_experiment(registry, "e1", "QUALIFIED")
            out = root / "out" / "qualification_status.json"
            publication = root / "state" / "qualification_projection_publication.json"

            record = qproj.publish_projection(
                registry,
                None,
                publication_path=publication,
                outcomes=[_make_experiment(registry, "e1", "QUALIFIED")],
            )

            self.assertEqual(record["status"], "DISABLED")
            self.assertFalse(out.exists())
            self.assertTrue(publication.is_file())
            self.assertEqual(_read(publication)["status"], "DISABLED")
            self.assertFalse((root / "out" / "qualification_projection_publication.json").exists())

    def test_b_authoritative_qualified_publication_has_no_live_authority(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            registry = root / "registry"
            outcome = _make_experiment(registry, "e1", "QUALIFIED")
            out = root / "out" / "qualification_status.json"
            publication = root / "state" / "qualification_projection_publication.json"

            record = qproj.publish_projection(
                registry,
                out,
                publication_path=publication,
                outcomes=[outcome],
                eligible_dataset_available=True,
                independent_review_complete=True,
            )

            self.assertEqual(record["status"], "OK")
            self.assertTrue(out.is_file())
            projection = _read(out)
            self.assertEqual(projection["qualification_status"], "QUALIFIED")
            self.assertEqual(projection["qualified_strategy_count"], 1)
            self.assertEqual(projection["registered_strategy_count"], 1)
            self.assertFalse(projection["authorizes_live_trading"])
            self.assertFalse(projection["mutates_oms_or_risk"])
            self.assertTrue(projection["simulation_only"])
            self.assertTrue(projection["experiments"][0]["identity_resolved"])
            self.assertEqual(projection["experiments"][0]["outcome"], "QUALIFIED")

            state_record = _read(publication)
            sibling_record = _read(out.parent / qproj.PUBLICATION_FILENAME)
            for published in (state_record, sibling_record):
                self.assertEqual(published["status"], "OK")
                self.assertEqual(published["projection_sha256"], hashlib.sha256(out.read_bytes()).hexdigest())
                self.assertFalse(published["authorizes_live_trading"])

    def test_c_incomplete_evidence_is_insufficient_not_qualified(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            registry = root / "registry"
            _make_experiment(registry, "e1", "INSUFFICIENT_EVIDENCE")

            projection = qproj.build_projection(registry, outcomes=[_make_experiment(registry, "e1", "INSUFFICIENT_EVIDENCE")])
            self.assertEqual(projection["qualification_status"], "INSUFFICIENT_EVIDENCE")
            self.assertEqual(projection["qualified_strategy_count"], 0)

            registry_only = qproj.build_projection(registry, outcomes=None)
            self.assertEqual(registry_only["qualification_status"], "INSUFFICIENT_EVIDENCE")
            self.assertEqual(registry_only["qualified_strategy_count"], 0)
            self.assertTrue(
                all(
                    record["failed_checks"] == ["registry_only_outcome_unavailable"]
                    for record in registry_only["experiments"]
                )
            )

    def test_d_malformed_or_unknown_identity_never_qualifies(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            registry = root / "registry"
            _make_experiment(registry, "e1", "QUALIFIED")
            _make_experiment(registry, "e2", "QUALIFIED", malformed_manifest=True)

            projection = qproj.build_projection(
                registry,
                outcomes=[
                    _make_experiment(registry, "e1", "QUALIFIED"),
                    _make_experiment(registry, "e2", "QUALIFIED", malformed_manifest=True),
                    {
                        "experiment_id": "ghost",
                        "attempt_id": "attempt-ghost",
                        "logical_trial_id": "trial-ghost",
                        "qualification_outcome": "QUALIFIED",
                        "failed_checks": [],
                    },
                ],
                eligible_dataset_available=True,
                independent_review_complete=True,
            )

            self.assertEqual(projection["qualification_status"], "INVALID_EXPERIMENT")
            by_id = {record["experiment_id"]: record for record in projection["experiments"]}
            self.assertEqual(by_id["e1"]["outcome"], "QUALIFIED")
            self.assertEqual(by_id["e2"]["outcome"], "INVALID_EXPERIMENT")
            self.assertEqual(by_id["ghost"]["outcome"], "INVALID_EXPERIMENT")
            self.assertFalse(by_id["e2"]["identity_resolved"])
            self.assertFalse(by_id["ghost"]["identity_resolved"])

    def test_e_rejected_experiment_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            registry = root / "registry"
            outcome = _make_experiment(registry, "e1", "REJECTED", failed_checks=["holdout_drawdown"])
            projection = qproj.build_projection(registry, outcomes=[outcome])

            self.assertEqual(projection["qualification_status"], "REJECTED")
            self.assertEqual(projection["rejected_strategy_count"], 1)
            self.assertEqual(projection["qualified_strategy_count"], 0)
            self.assertEqual(projection["experiments"][0]["failed_checks"], ["holdout_drawdown"])

    def test_f_stale_qualified_is_not_the_sole_representation(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            registry = root / "registry"
            _make_experiment(registry, "e1", "QUALIFIED")
            outcomes = [
                _make_experiment(registry, "e1", "QUALIFIED"),
                _make_experiment(registry, "e1", "INSUFFICIENT_EVIDENCE"),
            ]

            projection = qproj.build_projection(registry, outcomes=outcomes, eligible_dataset_available=True, independent_review_complete=True)

            self.assertNotEqual(projection["qualification_status"], "QUALIFIED")
            self.assertEqual(projection["qualification_status"], "INSUFFICIENT_EVIDENCE")
            self.assertEqual(len(projection["experiments"]), 2)
            self.assertEqual(
                sorted(record["outcome"] for record in projection["experiments"]),
                ["INSUFFICIENT_EVIDENCE", "QUALIFIED"],
            )

    def test_g_publication_failure_archives_stale_and_records_failed(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            registry = root / "registry"
            outcome = _make_experiment(registry, "e1", "QUALIFIED")
            out = root / "out" / "qualification_status.json"
            publication = root / "state" / "qualification_projection_publication.json"

            first = qproj.publish_projection(
                registry,
                out,
                publication_path=publication,
                outcomes=[outcome],
                eligible_dataset_available=True,
                independent_review_complete=True,
            )
            self.assertEqual(first["status"], "OK")
            self.assertEqual(_read(out)["qualification_status"], "QUALIFIED")

            with mock.patch.object(qproj, "build_projection", side_effect=RuntimeError("forced build failure")):
                failed = qproj.publish_projection(
                    registry,
                    out,
                    publication_path=publication,
                    outcomes=[outcome],
                )

            self.assertEqual(failed["status"], "FAILED")
            self.assertFalse(out.exists())
            previous = out.with_name(out.name + qproj.PREVIOUS_SUFFIX)
            self.assertTrue(previous.is_file())
            self.assertEqual(_read(previous)["qualification_status"], "QUALIFIED")
            state_record = _read(publication)
            self.assertEqual(state_record["status"], "FAILED")
            self.assertEqual(state_record["projection_exists"], False)
            self.assertEqual(state_record["projection_sha256"], None)
            self.assertIn("forced build failure", str(state_record["error"]))
            self.assertEqual(state_record["previous_path"], str(previous))

    def test_h_duplicate_refresh_is_idempotent(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            registry = root / "registry"
            outcome = _make_experiment(registry, "e1", "QUALIFIED")
            out = root / "out" / "qualification_status.json"
            publication = root / "state" / "qualification_projection_publication.json"

            first = qproj.publish_projection(
                registry,
                out,
                publication_path=publication,
                outcomes=[outcome],
                eligible_dataset_available=True,
                independent_review_complete=True,
            )
            second = qproj.publish_projection(
                registry,
                out,
                publication_path=publication,
                outcomes=[outcome],
                eligible_dataset_available=True,
                independent_review_complete=True,
            )

            self.assertEqual(first["status"], "OK")
            self.assertEqual(second["status"], "OK")
            projection = _read(out)
            self.assertEqual(len(projection["experiments"]), 1)
            self.assertEqual(projection["registered_strategy_count"], 1)
            self.assertEqual(projection["qualified_strategy_count"], 1)
            self.assertEqual(_read(publication)["status"], "OK")


if __name__ == "__main__":
    unittest.main()