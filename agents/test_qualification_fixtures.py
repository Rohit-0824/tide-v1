"""V6-18 / K-016: Standalone Qualification screen acceptance fixture suite.

Real end-to-end tests exercising ``qualification_projection`` and its CLI
without touching production OMS/risk state or live trading routes.
"""

from __future__ import annotations

import hashlib
import json
import sys
import tempfile
import unittest
from pathlib import Path

AGENTS_DIR = Path(__file__).resolve().parent
if str(AGENTS_DIR) not in sys.path:
    sys.path.insert(0, str(AGENTS_DIR))

import qualification_projection as qproj


def _write_json(path: Path, payload: object) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(payload, indent=2), encoding="utf-8")


def _seed_attempt(
    registry: Path,
    experiment_id: str,
    outcome: str,
    *,
    attempt_id: str = "attempt-1",
    logical_trial_id: str = "trial-1",
    failed_checks: list[str] | None = None,
    write_result: bool = True,
    malformed_manifest: bool = False,
) -> dict[str, object]:
    attempt_dir = registry / experiment_id
    attempt_dir.mkdir(parents=True, exist_ok=True)
    if malformed_manifest:
        (attempt_dir / "manifest.json").write_text("{broken json", encoding="utf-8")
    else:
        _write_json(
            attempt_dir / "manifest.json",
            {
                "experiment_id": experiment_id,
                "attempt_id": attempt_id,
                "logical_trial_id": logical_trial_id,
                "logical_trial_index": 0,
                "stage": "validation",
                "candidate_sha256": "a" * 64,
                "identity": {"symbol": "TEST", "timeframe": "1d"},
            },
        )
    if write_result:
        _write_json(
            attempt_dir / "result.json",
            {
                "report": {
                    "totals": {"agents": {"net_p": 500}, "baseline": {"net_p": 250}},
                    "sessions": [{"session_id": "s1"}],
                },
                "session_log_sha256": "b" * 64,
            },
        )
    return {
        "experiment_id": experiment_id,
        "attempt_id": attempt_id,
        "logical_trial_id": logical_trial_id,
        "qualification_outcome": outcome,
        "failed_checks": list(failed_checks or []),
        "reason": f"fixture outcome {outcome}",
    }


class QualificationFixturesAcceptanceTests(unittest.TestCase):
    def test_empty_registry_produces_empty_projection(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            registry = root / "empty_registry"
            registry.mkdir()
            out = root / "qualification_status.json"

            record = qproj.publish_projection(registry, out, outcomes=[])
            self.assertEqual(record["status"], "OK")
            payload = json.loads(out.read_text(encoding="utf-8"))
            self.assertEqual(payload["qualification_status"], "EMPTY")
            self.assertEqual(payload["qualified_strategy_count"], 0)
            self.assertTrue(payload["simulation_only"])
            self.assertFalse(payload["authorizes_live_trading"])

    def test_qualified_fixture_emits_matching_sha256_publication(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            registry = root / "registry"
            out = root / "qualification_status.json"
            outcome = _seed_attempt(registry, "exp-q", "QUALIFIED")

            record = qproj.publish_projection(
                registry,
                out,
                outcomes=[outcome],
                eligible_dataset_available=True,
                independent_review_complete=True,
            )
            self.assertEqual(record["status"], "OK")
            raw = out.read_bytes()
            pub = json.loads((root / qproj.PUBLICATION_FILENAME).read_text(encoding="utf-8"))
            self.assertEqual(pub["projection_sha256"], hashlib.sha256(raw).hexdigest())
            payload = json.loads(raw.decode("utf-8"))
            self.assertEqual(payload["qualification_status"], "QUALIFIED")
            self.assertEqual(payload["qualified_strategy_count"], 1)
            self.assertFalse(payload["authorizes_live_trading"])

    def test_qualified_without_eligible_or_review_downgrades(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            registry = root / "registry"
            out = root / "qualification_status.json"
            outcome = _seed_attempt(registry, "exp-ins", "QUALIFIED")

            record = qproj.publish_projection(
                registry,
                out,
                outcomes=[outcome],
                eligible_dataset_available=False,
                independent_review_complete=False,
            )
            self.assertEqual(record["status"], "OK")
            payload = json.loads(out.read_text(encoding="utf-8"))
            self.assertEqual(payload["qualification_status"], "INSUFFICIENT_EVIDENCE")
            self.assertEqual(payload["qualified_strategy_count"], 0)

    def test_rejected_and_invalid_experiment_fixtures(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            registry = root / "registry"
            rej_out = root / "rejected.json"
            rej = _seed_attempt(
                registry,
                "exp-rej",
                "REJECTED",
                failed_checks=["drawdown_limit"],
                write_result=False,
            )
            qproj.publish_projection(
                registry,
                rej_out,
                outcomes=[rej],
                eligible_dataset_available=True,
                independent_review_complete=True,
            )
            rej_payload = json.loads(rej_out.read_text(encoding="utf-8"))
            self.assertEqual(rej_payload["qualification_status"], "REJECTED")
            self.assertEqual(rej_payload["qualified_strategy_count"], 0)

            inv_reg = root / "invalid_registry"
            inv_out = root / "invalid.json"
            inv = _seed_attempt(inv_reg, "exp-inv", "QUALIFIED", malformed_manifest=True)
            qproj.publish_projection(
                inv_reg,
                inv_out,
                outcomes=[inv],
                eligible_dataset_available=True,
                independent_review_complete=True,
            )
            inv_payload = json.loads(inv_out.read_text(encoding="utf-8"))
            self.assertEqual(inv_payload["qualification_status"], "INVALID_EXPERIMENT")
            self.assertEqual(inv_payload["qualified_strategy_count"], 0)

    def test_malformed_outcome_entries_skipped_and_missing_result_invalid(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            registry = root / "registry"
            outcome = _seed_attempt(registry, "exp-no-res", "QUALIFIED", write_result=False)

            projection = qproj.build_projection(
                registry,
                outcomes=["not-a-dict", 123, outcome],  # type: ignore[list-item]
                eligible_dataset_available=True,
                independent_review_complete=True,
            )
            self.assertEqual(projection["qualification_status"], "INVALID_EXPERIMENT")
            self.assertEqual(projection["qualified_strategy_count"], 0)
            self.assertEqual(len(projection["experiments"]), 1)

    def test_tampered_projection_digest_detected(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            registry = root / "registry"
            out = root / "qualification_status.json"
            outcome = _seed_attempt(registry, "exp-t", "QUALIFIED")
            qproj.publish_projection(
                registry,
                out,
                outcomes=[outcome],
                eligible_dataset_available=True,
                independent_review_complete=True,
            )
            pub = json.loads((root / qproj.PUBLICATION_FILENAME).read_text(encoding="utf-8"))
            tampered = out.read_text(encoding="utf-8").replace("QUALIFIED", "REJECTED", 1)
            out.write_text(tampered, encoding="utf-8")
            actual_sha = hashlib.sha256(out.read_bytes()).hexdigest()
            self.assertNotEqual(pub["projection_sha256"], actual_sha)

    def test_cli_outcomes_json_bare_array_emits_publication_sidecar(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            registry = root / "registry"
            out = root / "out" / "qualification_status.json"
            outcomes_file = root / "outcomes.json"
            outcome = _seed_attempt(registry, "exp-cli", "QUALIFIED")
            _write_json(outcomes_file, [outcome])

            rc = qproj.main(
                [
                    "--registry",
                    str(registry),
                    "--out",
                    str(out),
                    "--outcomes-json",
                    str(outcomes_file),
                    "--eligible-dataset",
                    "--review-complete",
                ]
            )
            self.assertEqual(rc, 0)
            self.assertTrue(out.is_file())
            pub_path = out.parent / qproj.PUBLICATION_FILENAME
            self.assertTrue(pub_path.is_file())
            pub = json.loads(pub_path.read_text(encoding="utf-8"))
            self.assertEqual(pub["status"], "OK")
            self.assertEqual(
                pub["projection_sha256"], hashlib.sha256(out.read_bytes()).hexdigest()
            )

    def test_cli_rejects_bad_outcomes_json_root(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            registry = root / "registry"
            registry.mkdir()
            out = root / "qualification_status.json"
            bad_file = root / "bad_outcomes.json"
            _write_json(bad_file, {"not_outcomes": "oops"})
            rc = qproj.main(
                [
                    "--registry",
                    str(registry),
                    "--out",
                    str(out),
                    "--outcomes-json",
                    str(bad_file),
                ]
            )
            self.assertEqual(rc, 2)


if __name__ == "__main__":
    unittest.main()
