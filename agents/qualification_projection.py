"""V6-18 qualification status projection (read-only aggregate).

Builds a bounded, validated projection of the AUTHORITATIVE experiment registry
and qualification outcomes into the ``qualification_status.json`` contract read
by the desktop ControlService. This is a projection, not a second qualification
database: it reads the authoritative checkpoint outcomes and per-attempt
manifests/result.json and never mutates them. The aggregate is written
atomically (temp file + fsync + rename in the destination directory).

Integrity rules:
  * Never silently qualify. An experiment is QUALIFIED only when its authoritative
    qualification_outcome is QUALIFIED and its identity resolves to a registry
    attempt whose manifest experiment_id matches.
  * A missing/corrupt source yields an unavailable/insufficient/invalid state,
    never a fabricated QUALIFIED result.
  * Authoritative experiment results (manifest.json/result.json/lifecycle.jsonl)
    are never overwritten; only the aggregate projection file is rewritten.
  * Everything is SIMULATION_ONLY and authorizes no live trading or OMS/risk
    mutation.

The projection schema (v1) is read by ``hft-app`` ``qualification_status_view``
and mapped to the six UI states: EMPTY, QUALIFIED, REJECTED,
INVALID_EXPERIMENT, INSUFFICIENT_EVIDENCE, MALFORMED_SCHEMA.
"""

from __future__ import annotations

import hashlib
import json
import os
import tempfile
from collections.abc import Iterable, Mapping, Sequence
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

SCHEMA_VERSION = "v1"
SIMULATION_ONLY = "SIMULATION_ONLY"

VALID_OUTCOMES = frozenset(
    {
        "QUALIFIED",
        "REJECTED",
        "INSUFFICIENT_EVIDENCE",
        "INVALID_EXPERIMENT",
    }
)
OVERALL_EMPTY = "EMPTY"
OVERALL_QUALIFIED = "QUALIFIED"
OVERALL_REJECTED = "REJECTED"
OVERALL_INSUFFICIENT = "INSUFFICIENT_EVIDENCE"
OVERALL_INVALID = "INVALID_EXPERIMENT"
OVERALL_MALFORMED = "MALFORMED_SCHEMA"
OVERALL_UNQUALIFIED = "UNQUALIFIED"

PUBLICATION_SCHEMA_VERSION = "v1"
PUBLICATION_FILENAME = "qualification_projection_publication.json"
PREVIOUS_SUFFIX = ".previous"

_MAX_ATTEMPT_BYTES = 16 * 1024 * 1024
_MAX_ATTEMPT_COUNT = 2000
_MAX_MANIFEST_BYTES = 1024 * 1024
_MAX_RESULT_BYTES = 16 * 1024 * 1024


def _utc_now() -> str:
    return datetime.now(UTC).strftime("%Y-%m-%dT%H:%M:%S.%fZ")


def _read_json_bounded(path: Path, limit: int) -> Any | None:
    try:
        if path.is_symlink() or not path.is_file():
            return None
        with path.open("rb") as handle:
            raw = handle.read(limit + 1)
    except (OSError, UnicodeDecodeError):
        return None
    if len(raw) > limit:
        return None
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError:
        return None
    try:
        value = json.loads(text, parse_constant=_reject_constant)
    except (json.JSONDecodeError, ValueError):
        return None
    return value if isinstance(value, (dict, list)) else None


def _reject_constant(token: str) -> None:
    raise ValueError(f"non-finite JSON constant: {token}")


def _iter_attempt_dirs(registry_root: Path) -> Iterable[Path]:
    try:
        entries = sorted(registry_root.iterdir())
    except OSError:
        return
    yielded = 0
    for entry in entries:
        if yielded >= _MAX_ATTEMPT_COUNT:
            break
        try:
            if entry.is_symlink():
                continue
            if entry.is_dir() and (entry / "manifest.json").is_file():
                yield entry
                yielded += 1
        except OSError:
            continue


def _load_attempt(attempt_dir: Path) -> dict[str, Any] | None:
    manifest = _read_json_bounded(attempt_dir / "manifest.json", _MAX_MANIFEST_BYTES)
    if not isinstance(manifest, dict):
        return None
    result = _read_json_bounded(attempt_dir / "result.json", _MAX_RESULT_BYTES)
    if result is not None and not isinstance(result, dict):
        # Corrupt result.json is treated as missing: it only fails a QUALIFIED
        # outcome downstream, never a non-QUALIFIED one.
        result = None
    experiment_id = manifest.get("experiment_id")
    attempt_id = manifest.get("attempt_id")
    logical_trial_id = manifest.get("logical_trial_id")
    candidate_sha = manifest.get("candidate_sha256")
    if not (isinstance(experiment_id, str) and experiment_id):
        return None
    if not (isinstance(attempt_id, str) and attempt_id):
        return None
    if not (isinstance(logical_trial_id, str) and logical_trial_id):
        return None
    if not (isinstance(candidate_sha, str) and candidate_sha):
        return None
    return {"manifest": manifest, "result": result}


def _identity_of(manifest: Mapping[str, Any]) -> dict[str, Any]:
    identity = manifest.get("identity")
    return identity if isinstance(identity, dict) else {}


def _result_report(result: Mapping[str, Any] | None) -> Mapping[str, Any]:
    if not isinstance(result, dict):
        return {}
    report = result.get("report")
    return report if isinstance(report, dict) else {}


def _trial_count(manifest: Mapping[str, Any]) -> int:
    for key in ("logical_trial_index", "attempt_number"):
        value = manifest.get(key)
        if isinstance(value, int) and not isinstance(value, bool):
            return value
    return 0


def _sample_info(result: Mapping[str, Any] | None) -> dict[str, Any]:
    report = _result_report(result)
    totals = report.get("totals")
    totals = totals if isinstance(totals, dict) else {}
    sessions = report.get("sessions")
    session_count = len(sessions) if isinstance(sessions, list) else 0
    agents_net = _net_p(totals.get("agents"))
    baseline_net = _net_p(totals.get("baseline"))
    return {
        "session_count": session_count,
        "net_p_agents": agents_net,
        "net_p_baseline": baseline_net,
    }


def _net_p(node: Any) -> int | None:
    if isinstance(node, dict):
        value = node.get("net_p")
        if isinstance(value, int) and not isinstance(value, bool):
            return value
    return None


def _validate_identity(
    experiment_id: str,
    manifest: Mapping[str, Any] | None,
    outcome: Mapping[str, Any] | None = None,
) -> bool:
    if not experiment_id or not isinstance(manifest, Mapping):
        return False
    if manifest.get("experiment_id") != experiment_id:
        return False
    if outcome is not None:
        outcome_attempt = outcome.get("attempt_id")
        if isinstance(outcome_attempt, str) and outcome_attempt and manifest.get("attempt_id") != outcome_attempt:
            return False
        outcome_logical = outcome.get("logical_trial_id")
        if isinstance(outcome_logical, str) and outcome_logical and manifest.get("logical_trial_id") != outcome_logical:
            return False
        outcome_candidate = outcome.get("candidate_sha256")
        if isinstance(outcome_candidate, str) and outcome_candidate and manifest.get("candidate_sha256") != outcome_candidate:
            return False
    return True


def _classify_outcome(raw: Any) -> str:
    if isinstance(raw, str) and raw in VALID_OUTCOMES:
        return raw
    return "INVALID_EXPERIMENT"


def build_projection(
    registry_root: Path,
    *,
    outcomes: Sequence[Mapping[str, Any]] | None = None,
    eligible_dataset_available: bool = False,
    independent_review_complete: bool = False,
) -> dict[str, Any]:
    """Build the qualification projection from authoritative inputs.

    ``outcomes`` are the authoritative supervisor outcome records (each with
    ``experiment_id``, ``attempt_id``, ``qualification_outcome``, ``failed_checks``).
    When omitted, the projection is derived from registry terminal states only;
    because fine-grained qualification outcomes are unavailable, every
    experiment is INSUFFICIENT_EVIDENCE and the overall is
    INSUFFICIENT_EVIDENCE (a COMPLETED result is not treated as QUALIFIED).
    """
    registry_root = Path(registry_root)
    attempts: dict[tuple[str, str], dict[str, Any]] = {}
    experiments: dict[str, dict[str, Any]] = {}
    for attempt_dir in _iter_attempt_dirs(registry_root):
        loaded = _load_attempt(attempt_dir)
        if loaded is None:
            continue
        manifest = loaded["manifest"]
        experiment_id = manifest.get("experiment_id")
        attempt_id = manifest.get("attempt_id")
        if isinstance(experiment_id, str) and experiment_id and isinstance(attempt_id, str) and attempt_id:
            attempts[(experiment_id, attempt_id)] = loaded
            experiments.setdefault(experiment_id, loaded)

    records: list[dict[str, Any]] = []
    used_attempt_ids: set[str] = set()

    if outcomes is None:
        seen: set[str] = set()
        for (experiment_id, _attempt_id), loaded in attempts.items():
            if experiment_id in seen:
                continue
            seen.add(experiment_id)
            manifest = loaded["manifest"]
            result = loaded["result"]
            records.append(
                _make_record(
                    experiment_id=experiment_id,
                    attempt_id=str(manifest.get("attempt_id", "")),
                    logical_trial_id=str(manifest.get("logical_trial_id", "")),
                    identity=_identity_of(manifest),
                    candidate_sha256=manifest.get("candidate_sha256"),
                    stage=manifest.get("stage"),
                    outcome="INSUFFICIENT_EVIDENCE",
                    failed_checks=["registry_only_outcome_unavailable"],
                    reason=(
                        "Registry-only projection: authoritative qualification "
                        "outcome unavailable; not treated as qualified."
                    ),
                    result=result,
                    trial_count=0,
                    identity_resolved=False,
                )
            )
            used_attempt_ids.add(str(manifest.get("attempt_id", "")))

    else:
        for outcome in outcomes:
            if not isinstance(outcome, Mapping):
                continue
            experiment_id = str(outcome.get("experiment_id", ""))
            attempt_id = str(outcome.get("attempt_id", ""))
            if not experiment_id:
                continue
            loaded = attempts.get((experiment_id, attempt_id)) if attempt_id else None
            if loaded is None and not attempt_id:
                loaded = experiments.get(experiment_id)
            manifest = loaded["manifest"] if loaded is not None else None
            result = loaded["result"] if loaded is not None else None
            identity_resolved = _validate_identity(experiment_id, manifest, outcome)
            raw_outcome = outcome.get("qualification_outcome")
            outcome_kind = _classify_outcome(raw_outcome)
            failed_checks = list(outcome.get("failed_checks") or [])
            reason = str(outcome.get("reason", ""))
            if not identity_resolved:
                outcome_kind = "INVALID_EXPERIMENT"
                if "identity_unresolved" not in failed_checks:
                    failed_checks.append("identity_unresolved")
                reason = "Qualified claim without resolved experiment identity; invalidated."
            if outcome_kind == "QUALIFIED" and (not eligible_dataset_available or not independent_review_complete):
                outcome_kind = "INSUFFICIENT_EVIDENCE"
                if not eligible_dataset_available and "eligible_dataset_unavailable" not in failed_checks:
                    failed_checks.append("eligible_dataset_unavailable")
                if not independent_review_complete and "independent_review_incomplete" not in failed_checks:
                    failed_checks.append("independent_review_incomplete")
                reason = "Eligible dataset or independent review unavailable; not qualified."
            if outcome_kind == "QUALIFIED" and not isinstance(result, dict):
                outcome_kind = "INVALID_EXPERIMENT"
                if "result_missing_or_corrupt" not in failed_checks:
                    failed_checks.append("result_missing_or_corrupt")
                reason = "Qualified claim without result evidence; invalidated."
            records.append(
                _make_record(
                    experiment_id=experiment_id,
                    attempt_id=attempt_id or str((manifest or {}).get("attempt_id", "")),
                    logical_trial_id=str(outcome.get("logical_trial_id") or (manifest or {}).get("logical_trial_id", "")),
                    identity=_identity_of(manifest) if isinstance(manifest, Mapping) else {},
                    candidate_sha256=outcome.get("candidate_sha256") or (manifest or {}).get("candidate_sha256"),
                    stage=outcome.get("stage") or (manifest or {}).get("stage"),
                    outcome=outcome_kind,
                    failed_checks=failed_checks,
                    reason=reason,
                    result=result,
                    trial_count=outcome.get("trial_count") if outcome.get("trial_count") is not None else _trial_count(manifest or {}),
                    identity_resolved=identity_resolved,
                )
            )
            used_attempt_ids.add(attempt_id)

    overall = _overall_from_records(records, eligible_dataset_available, independent_review_complete)
    return _assemble(records, overall, eligible_dataset_available, independent_review_complete, registry_root)


def _outcome_reason(outcome_kind: str, outcome: Mapping[str, Any]) -> str:
    if outcome_kind == "QUALIFIED":
        return "Authoritative V6-18 qualification outcome QUALIFIED."
    failed = list(outcome.get("failed_checks") or [])
    if outcome_kind == "INSUFFICIENT_EVIDENCE":
        return "Insufficient statistical or sample evidence: " + (", ".join(failed) if failed else "no failed checks recorded")
    if outcome_kind == "INVALID_EXPERIMENT":
        return "Invalid experiment: " + (", ".join(failed) if failed else "identity/integrity failure")
    return "Rejected: " + (", ".join(failed) if failed else "preregistered criteria not met")


def _make_record(
    *,
    experiment_id: str,
    attempt_id: str,
    logical_trial_id: str,
    identity: Mapping[str, Any],
    candidate_sha256: Any,
    stage: Any,
    outcome: str,
    failed_checks: Sequence[str],
    reason: str,
    result: Mapping[str, Any] | None,
    trial_count: int,
    identity_resolved: bool,
) -> dict[str, Any]:
    session_log_sha = None
    if isinstance(result, dict):
        session_log_sha = result.get("session_log_sha256")
    return {
        "experiment_id": experiment_id,
        "attempt_id": attempt_id,
        "logical_trial_id": logical_trial_id,
        "strategy_identity": dict(identity),
        "candidate_sha256": candidate_sha256,
        "stage": stage,
        "outcome": outcome,
        "failed_checks": list(failed_checks),
        "reason": reason,
        "evidence": {
            "candidate_sha256": candidate_sha256,
            "session_log_sha256": session_log_sha,
        },
        "sample_info": _sample_info(result),
        "trial_count": trial_count,
        "cost_assumptions": {
            "model": SIMULATION_ONLY,
            "note": "Paper/simulation cost accounting only; not live execution cost.",
            "net_p_agents": _sample_info(result).get("net_p_agents"),
            "net_p_baseline": _sample_info(result).get("net_p_baseline"),
        },
        "identity_resolved": identity_resolved,
        "simulation_only": True,
        "authorizes_live_trading": False,
        "mutates_oms_or_risk": False,
    }


def _has_outcome_detail(records: Sequence[Mapping[str, Any]]) -> bool:
    return any(r.get("failed_checks") and r.get("failed_checks") != ["registry_only_outcome_unavailable"] for r in records)


def _overall_from_records(
    records: Sequence[Mapping[str, Any]],
    eligible: bool,
    review: bool,
) -> str:
    if not records:
        return OVERALL_EMPTY
    outcomes = [r.get("outcome") for r in records]
    if "INVALID_EXPERIMENT" in outcomes:
        return OVERALL_INVALID
    if "INSUFFICIENT_EVIDENCE" in outcomes:
        return OVERALL_INSUFFICIENT
    if "QUALIFIED" in outcomes:
        return OVERALL_QUALIFIED
    if "REJECTED" in outcomes:
        return OVERALL_REJECTED
    return OVERALL_UNQUALIFIED


def _assemble(
    records: Sequence[Mapping[str, Any]],
    overall: str,
    eligible: bool,
    review: bool,
    registry_root: Path,
) -> dict[str, Any]:
    qualified = sum(1 for r in records if r.get("outcome") == "QUALIFIED")
    rejected = sum(1 for r in records if r.get("outcome") == "REJECTED")
    insufficient = sum(1 for r in records if r.get("outcome") == "INSUFFICIENT_EVIDENCE")
    invalid = sum(1 for r in records if r.get("outcome") == "INVALID_EXPERIMENT")
    reason = _overall_reason(overall, qualified, rejected, insufficient, invalid)
    return {
        "schema_version": SCHEMA_VERSION,
        "generated_utc": _utc_now(),
        "simulation_only": True,
        "authorizes_live_trading": False,
        "mutates_oms_or_risk": False,
        "eligible_dataset_available": bool(eligible),
        "independent_review_complete": bool(review),
        "registered_strategy_count": len(records),
        "qualified_strategy_count": qualified,
        "rejected_strategy_count": rejected,
        "insufficient_evidence_count": insufficient,
        "invalid_experiment_count": invalid,
        "qualification_status": overall,
        "reason": reason,
        "source": {
            "kind": "authoritative_registry_projection",
            "registry_root": str(registry_root),
            "outcome_source": "supervisor_checkpoint_outcomes",
        },
        "experiments": [dict(r) for r in records],
    }


def _overall_reason(
    overall: str,
    qualified: int,
    rejected: int,
    insufficient: int,
    invalid: int,
) -> str:
    if overall == OVERALL_EMPTY:
        return "No authoritative qualification outcomes found in the registry."
    if overall == OVERALL_INVALID:
        return f"{invalid} experiment(s) reference invalid or unresolvable identities; not qualified."
    if overall == OVERALL_QUALIFIED:
        return f"{qualified} qualified experiment(s) under authoritative V6-18 outcomes."
    if overall == OVERALL_INSUFFICIENT:
        return f"{insufficient} experiment(s) with insufficient evidence; none qualified."
    if overall == OVERALL_REJECTED:
        return f"{rejected} experiment(s) rejected; none qualified."
    return "No qualified experiment."


def build_projection_dict(
    registry_root: Path,
    *,
    outcomes: Sequence[Mapping[str, Any]] | None = None,
    eligible_dataset_available: bool = False,
    independent_review_complete: bool = False,
) -> dict[str, Any]:
    return build_projection(
        registry_root,
        outcomes=outcomes,
        eligible_dataset_available=eligible_dataset_available,
        independent_review_complete=independent_review_complete,
    )


def _write_json_atomic(path: Path, payload: Mapping[str, Any]) -> None:
    """Atomically write a JSON document (temp + fsync + rename in destination dir)."""
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    payload_text = json.dumps(dict(payload), indent=2, sort_keys=False)
    fd, tmp_name = tempfile.mkstemp(
        prefix=f".{path.name}.", suffix=".tmp", dir=str(path.parent)
    )
    tmp_path = Path(tmp_name)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            handle.write(payload_text)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(tmp_path, path)
    except BaseException:
        try:
            tmp_path.unlink()
        except OSError:
            pass
        raise


def write_projection_atomic(projection: Mapping[str, Any], out_path: Path) -> None:
    """Atomically write the projection. Never touches authoritative experiment files."""
    _write_json_atomic(Path(out_path), projection)


def _sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with Path(path).open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _archive_stale(out_path: Path) -> Path | None:
    """Move a stale active projection to ``<name>.previous`` (never overwrite new data)."""
    out_path = Path(out_path)
    if not out_path.exists() or out_path.is_dir():
        return None
    previous = out_path.with_name(out_path.name + PREVIOUS_SUFFIX)
    os.replace(out_path, previous)
    return previous


def _build_publication(
    status: str,
    out_path: Path | None,
    *,
    projection: Mapping[str, Any] | None = None,
    error: str | None = None,
    previous_path: Path | None = None,
) -> dict[str, Any]:
    out_path = Path(out_path) if out_path is not None else None
    return {
        "schema_version": PUBLICATION_SCHEMA_VERSION,
        "status": status,
        "updated_utc": _utc_now(),
        "projection_path": str(out_path) if out_path is not None else None,
        "projection_exists": bool(out_path is not None and out_path.is_file()),
        "projection_sha256": (
            _sha256_file(out_path)
            if status == "OK" and out_path is not None and out_path.is_file()
            else None
        ),
        "qualification_status": projection.get("qualification_status")
        if isinstance(projection, Mapping)
        else None,
        "previous_path": str(previous_path) if previous_path is not None else None,
        "error": error,
        "simulation_only": True,
        "authorizes_live_trading": False,
        "mutates_oms_or_risk": False,
    }


def _write_publication(
    paths: Sequence[Path], record: Mapping[str, Any]
) -> dict[str, Any]:
    targets = [Path(path) for path in paths if path is not None]
    if not targets:
        return dict(record)
    errors: list[str] = []
    for path in targets:
        try:
            _write_json_atomic(path, record)
        except OSError as exc:
            errors.append(f"{path}: {exc}")
    if errors:
        raise OSError("; ".join(errors))
    return dict(record)


def publish_projection(
    registry_root: Path,
    out_path: Path | None,
    *,
    outcomes: Sequence[Mapping[str, Any]] | None = None,
    eligible_dataset_available: bool = False,
    independent_review_complete: bool = False,
    publication_path: Path | None = None,
) -> dict[str, Any]:
    """Publish the projection or fail closed with a durable publication record.

    The active destination is never left stale-qualified after a failure: a
    build/write failure moves the old projection to ``<name>.previous`` and
    writes a FAILED publication record. DISABLED means no destination was
    configured and no projection is written. All outputs remain SIMULATION_ONLY
    and authorize no live trading or OMS/risk mutation.
    """
    out_path = Path(out_path) if out_path is not None else None
    primary = out_path.parent / PUBLICATION_FILENAME if out_path is not None else None
    extra = Path(publication_path) if publication_path is not None else None
    paths = [path for path in (primary, extra) if path is not None]

    if out_path is None:
        record = _build_publication("DISABLED", None, error="projection destination not configured")
        try:
            _write_publication(paths, record)
        except OSError:
            pass
        return record

    try:
        projection = build_projection(
            registry_root,
            outcomes=outcomes,
            eligible_dataset_available=eligible_dataset_available,
            independent_review_complete=independent_review_complete,
        )
    except Exception as exc:  # noqa: BLE001 - fail closed on any projection build error
        previous = _archive_stale(out_path)
        record = _build_publication(
            "FAILED",
            out_path,
            error=f"{type(exc).__name__}: {exc}",
            previous_path=previous,
        )
        try:
            _write_publication(paths, record)
        except OSError:
            pass
        return record

    try:
        write_projection_atomic(projection, out_path)
    except Exception as exc:  # noqa: BLE001 - fail closed on any projection build error
        previous = _archive_stale(out_path)
        record = _build_publication(
            "FAILED",
            out_path,
            error=f"{type(exc).__name__}: {exc}",
            previous_path=previous,
        )
        try:
            _write_publication(paths, record)
        except OSError:
            pass
        return record

    record = _build_publication("OK", out_path, projection=projection)
    try:
        _write_publication(paths, record)
    except Exception as exc:  # noqa: BLE001 - fail closed on any projection build error
        previous = _archive_stale(out_path)
        failed = _build_publication(
            "FAILED",
            out_path,
            error=f"publication_write_failed: {type(exc).__name__}: {exc}",
            previous_path=previous,
        )
        _write_publication(paths, failed)
        return failed
    return record


def archive_projection_failure(
    out_path: Path,
    publication_path: Path,
    *,
    error: str,
) -> dict[str, Any]:
    """Fail closed after an unexpected publisher error: archive the active file and record FAILED."""
    previous = _archive_stale(Path(out_path))
    record = _build_publication(
        "FAILED",
        Path(out_path),
        error=error,
        previous_path=previous,
    )
    try:
        _write_json_atomic(Path(publication_path), record)
    except OSError:
        pass
    return record


def refresh_projection(
    registry_root: Path,
    out_path: Path,
    *,
    outcomes: Sequence[Mapping[str, Any]] | None = None,
    eligible_dataset_available: bool = False,
    independent_review_complete: bool = False,
) -> dict[str, Any]:
    projection = build_projection(
        registry_root,
        outcomes=outcomes,
        eligible_dataset_available=eligible_dataset_available,
        independent_review_complete=independent_review_complete,
    )
    write_projection_atomic(projection, out_path)
    return projection


def main(argv: Sequence[str] | None = None) -> int:
    import argparse

    parser = argparse.ArgumentParser(description="Build/write the V6-18 qualification status projection.")
    parser.add_argument("--registry", required=True, type=Path, help="Authoritative experiment registry root.")
    parser.add_argument("--out", required=True, type=Path, help="Destination qualification_status.json path.")
    parser.add_argument(
        "--outcomes-json",
        type=Path,
        default=None,
        help="Optional JSON array of authoritative supervisor outcome records.",
    )
    parser.add_argument("--eligible-dataset", action="store_true")
    parser.add_argument("--review-complete", action="store_true")
    args = parser.parse_args(argv)

    outcomes = None
    if args.outcomes_json is not None:
        loaded = _read_json_bounded(args.outcomes_json, _MAX_RESULT_BYTES)
        if loaded is None:
            print("error: could not read outcomes-json", file=__import__("sys").stderr)
            return 2
        # Accept either a bare list or an object with an "outcomes" key.
        if isinstance(loaded, dict) and isinstance(loaded.get("outcomes"), list):
            outcomes = [o for o in loaded["outcomes"] if isinstance(o, Mapping)]
        elif isinstance(loaded, list):
            outcomes = [o for o in loaded if isinstance(o, Mapping)]
        else:
            print("error: outcomes-json must be a list or an object with an 'outcomes' list", file=__import__("sys").stderr)
            return 2

    record = publish_projection(
        args.registry,
        args.out,
        outcomes=outcomes,
        eligible_dataset_available=args.eligible_dataset,
        independent_review_complete=args.review_complete,
    )
    if record.get("status") != "OK":
        print(
            "error: projection publication failed: "
            + str(record.get("error") or record.get("status")),
            file=__import__("sys").stderr,
        )
        return 1
    projection = _read_json_bounded(args.out, _MAX_RESULT_BYTES)
    if not isinstance(projection, dict):
        projection = {}
    print(
        json.dumps(
            {
                "out": str(args.out),
                "qualification_status": record.get("qualification_status"),
                "registered_strategy_count": projection.get("registered_strategy_count", 0),
                "qualified_strategy_count": projection.get("qualified_strategy_count", 0),
            }
        )
    )
    return 0


if __name__ == "__main__":  # pragma: no cover
    raise SystemExit(main())
