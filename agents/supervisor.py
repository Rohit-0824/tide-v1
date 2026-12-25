"""V6-19 Autonomous Research Supervisor (pure Python 3.11 stdlib, SIMULATION_ONLY).

Orchestrates bounded, single-job-at-a-time research execution on top of:
- V6-17 experiment registry (`agents/experiments.py`, schema v2)
- V6-18 statistical qualification (`agents/qualification.py`)

Enforces:
- Immutable SHA-256 hash-chained `PreRegistrationLedger` (`preregistration_ledger.jsonl`)
- Immutable SHA-256 hash-chained fail-closed rejection log (`rejection_log.jsonl`)
- Bounded research roles (DR81) and `PROVIDERS_OFF` default offline mode
- Hard iteration, wall-clock, per-job timeout, per-family trial, and consecutive-failure budgets
- Single-job OS advisory lock (`supervisor.lock`); NEVER held by out-of-band emergency latch
- Real OS subprocess worker termination on timeout/cancel/emergency without losing trial history
- Atomic integrity-verified resumable `checkpoint.json`
- Permanent `SIMULATION_ONLY`, `authorizes_live_trading=False`, `mutates_oms_or_risk=False`
"""

from __future__ import annotations

import datetime as dt
import hashlib
import json
import math
import os
import subprocess
import threading
import time
from collections.abc import Callable, Sequence
from contextlib import contextmanager, suppress
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

import experiments
import qualification as qual
from experiments import (
    GENESIS_HASH,
    _nonblocking_file_lock,
    _reject_json_constant,
    canonical,
    digest,
)

SUPERVISOR_SCHEMA_VERSION = 1
PREREG_LEDGER_FILENAME = "preregistration_ledger.jsonl"
REJECTION_LOG_FILENAME = "rejection_log.jsonl"
CHECKPOINT_FILENAME = "checkpoint.json"
SUPERVISOR_LOCK_FILENAME = "supervisor.lock"
EMERGENCY_LATCH_FILENAME = "emergency.latch"

ALLOWED_RESEARCH_ROLES = frozenset(
    {"HYPOTHESIS_PROPOSER", "EVALUATOR", "REVIEWER"}
)
ALLOWED_PROVIDERS_MODE = "PROVIDERS_OFF"

STATUS_COMPLETED = "COMPLETED"
STATUS_TIMED_OUT = "TIMED_OUT"
STATUS_CANCELLED = "CANCELLED"
STATUS_EMERGENCY_HALTED = "EMERGENCY_HALTED"
STATUS_BUDGET_EXHAUSTED = "BUDGET_EXHAUSTED"
STATUS_FAILED_CLOSED = "FAILED_CLOSED"

MAX_WALL_CLOCK_SECONDS_CAP = 86_400.0
MAX_PER_JOB_TIMEOUT_CAP = 3_600.0
MAX_ITERATIONS_CAP = 10_000
MAX_FAMILY_TRIALS_CAP = 1_000
MAX_CONSECUTIVE_FAILURES_CAP = 1_000
MAX_LEDGER_BYTES = 16 * 1024 * 1024
MAX_CHECKPOINT_BYTES = 4 * 1024 * 1024
SUBPROCESS_POLL_INTERVAL_SECONDS = 0.02


class SupervisorError(RuntimeError):
    """Fail-closed supervisor error with machine-readable reason code."""

    def __init__(self, reason_code: str, message: str) -> None:
        super().__init__(f"{reason_code}: {message}")
        self.reason_code = reason_code
        self.message = message


@dataclass(frozen=True)
class SupervisorBudget:
    """Hard compute and trial limits enforced before and during every job."""

    max_iterations: int = 10
    max_wall_clock_seconds: float = 300.0
    per_job_timeout_seconds: float = 60.0
    max_family_trials: int = 5
    max_consecutive_failures: int = 3


@dataclass(frozen=True)
class ResearchJob:
    """Immutable pre-registration request scheduled one job at a time."""

    job_id: str
    strategy_family: str
    spec: dict[str, Any]
    development: Path
    validation: Path
    holdout: Path
    stage: str = "validation"
    role: str = "EVALUATOR"
    providers_mode: str = ALLOWED_PROVIDERS_MODE
    logical_trial_index: int = 0
    parent_attempt_id: str | None = None
    worker_cmd: Sequence[str] | None = None
    worker_fn: Callable[[threading.Event], dict[str, Any]] | None = None
    qualification_kwargs: dict[str, Any] = field(default_factory=dict)


def _utc_now() -> str:
    return dt.datetime.now(dt.UTC).isoformat()


def _is_strict_int(value: object) -> bool:
    return type(value) is int


def _is_finite_float(value: object) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(float(value))


def _atomic_write_json(path: Path, payload: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp_path = path.with_name(f".{path.name}.{os.getpid()}.{threading.get_ident()}.tmp")
    raw = canonical(payload) + b"\n"
    try:
        with tmp_path.open("wb") as stream:
            stream.write(raw)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(tmp_path, path)
    except Exception:
        if tmp_path.exists():
            try:
                tmp_path.unlink()
            except OSError:
                pass
        raise


def _read_strict_json(path: Path, limit: int = MAX_CHECKPOINT_BYTES) -> dict[str, Any]:
    with path.open("rb") as stream:
        contents = stream.read(limit + 1)
    if len(contents) > limit:
        raise SupervisorError("FILE_TOO_LARGE", f"{path.name} exceeds {limit} bytes")
    data = json.loads(contents, parse_constant=_reject_json_constant)
    if not isinstance(data, dict):
        raise SupervisorError("INVALID_JSON", f"{path.name} must be a JSON object")
    return data


def _append_chained_jsonl(path: Path, entry: dict[str, Any], hash_key: str) -> dict[str, Any]:
    path.parent.mkdir(parents=True, exist_ok=True)
    record = dict(entry)
    record[hash_key] = digest(record)
    mode = "xb" if not path.exists() else "ab"
    with path.open(mode) as stream:
        stream.write(canonical(record) + b"\n")
        stream.flush()
        os.fsync(stream.fileno())
    return record


def _read_and_verify_chain(
    path: Path,
    *,
    hash_key: str,
    schema_version: int = SUPERVISOR_SCHEMA_VERSION,
) -> tuple[list[dict[str, Any]], str | None]:
    """Read a hash-chained JSONL file and return (entries, error_message_or_none)."""
    if not path.exists():
        return [], None
    if path.is_symlink() or not path.is_file():
        return [], f"{path.name} is not a regular file"
    try:
        raw = path.read_bytes()
    except OSError as error:
        return [], f"failed to read {path.name}: {error}"
    if len(raw) > MAX_LEDGER_BYTES:
        return [], f"{path.name} exceeds {MAX_LEDGER_BYTES} bytes"
    if not raw:
        return [], None

    entries: list[dict[str, Any]] = []
    expected_prev = GENESIS_HASH
    lines = raw.splitlines()
    for idx, line in enumerate(lines):
        if not line.strip():
            return [], f"blank line in {path.name} at index {idx}"
        try:
            obj = json.loads(line, parse_constant=_reject_json_constant)
        except (ValueError, json.JSONDecodeError) as error:
            return [], f"invalid JSON in {path.name} at seq {idx}: {error}"
        if not isinstance(obj, dict):
            return [], f"non-object entry in {path.name} at seq {idx}"
        if not _is_strict_int(obj.get("schema")) or obj["schema"] != schema_version:
            return [], f"invalid schema in {path.name} at seq {idx}"
        if not _is_strict_int(obj.get("seq")) or obj["seq"] != idx:
            return [], f"sequence gap in {path.name} at index {idx}"
        if obj.get("prev_sha256") != expected_prev:
            return [], f"prev_sha256 mismatch in {path.name} at seq {idx}"
        recorded_hash = obj.get(hash_key)
        if not experiments.hex_digest(recorded_hash):
            return [], f"invalid {hash_key} in {path.name} at seq {idx}"
        body = {k: v for k, v in obj.items() if k != hash_key}
        computed = digest(body)
        if recorded_hash != computed:
            return [], f"hash tamper detected in {path.name} at seq {idx}"
        expected_prev = recorded_hash
        entries.append(obj)
    return entries, None


def validate_budget(budget: SupervisorBudget) -> SupervisorBudget:
    if not isinstance(budget, SupervisorBudget):
        raise SupervisorError("INVALID_BUDGET", "budget must be a SupervisorBudget instance")
    if not _is_strict_int(budget.max_iterations) or not (1 <= budget.max_iterations <= MAX_ITERATIONS_CAP):
        raise SupervisorError("INVALID_BUDGET", f"max_iterations must be int in [1, {MAX_ITERATIONS_CAP}]")
    if not _is_finite_float(budget.max_wall_clock_seconds) or not (
        0.0 < float(budget.max_wall_clock_seconds) <= MAX_WALL_CLOCK_SECONDS_CAP
    ):
        raise SupervisorError(
            "INVALID_BUDGET",
            f"max_wall_clock_seconds must be finite float in (0, {MAX_WALL_CLOCK_SECONDS_CAP}]",
        )
    if not _is_finite_float(budget.per_job_timeout_seconds) or not (
        0.0 < float(budget.per_job_timeout_seconds) <= MAX_PER_JOB_TIMEOUT_CAP
    ):
        raise SupervisorError(
            "INVALID_BUDGET",
            f"per_job_timeout_seconds must be finite float in (0, {MAX_PER_JOB_TIMEOUT_CAP}]",
        )
    if not _is_strict_int(budget.max_family_trials) or not (1 <= budget.max_family_trials <= MAX_FAMILY_TRIALS_CAP):
        raise SupervisorError("INVALID_BUDGET", f"max_family_trials must be int in [1, {MAX_FAMILY_TRIALS_CAP}]")
    if not _is_strict_int(budget.max_consecutive_failures) or not (
        1 <= budget.max_consecutive_failures <= MAX_CONSECUTIVE_FAILURES_CAP
    ):
        raise SupervisorError(
            "INVALID_BUDGET",
            f"max_consecutive_failures must be int in [1, {MAX_CONSECUTIVE_FAILURES_CAP}]",
        )
    return budget


def _validate_job_governance(job: ResearchJob) -> None:
    if not isinstance(job.job_id, str) or not (0 < len(job.job_id) <= 128):
        raise SupervisorError("INVALID_JOB_ID", "job_id must be a non-empty string <= 128 chars")
    if not isinstance(job.strategy_family, str) or not (0 < len(job.strategy_family) <= 128):
        raise SupervisorError("INVALID_STRATEGY_FAMILY", "strategy_family must be a non-empty string <= 128 chars")
    if job.role not in ALLOWED_RESEARCH_ROLES:
        raise SupervisorError(
            "INVALID_RESEARCH_ROLE",
            f"role {job.role!r} not in bounded DR81 roles {sorted(ALLOWED_RESEARCH_ROLES)}",
        )
    if job.providers_mode != ALLOWED_PROVIDERS_MODE:
        raise SupervisorError(
            "PROVIDERS_NOT_OFF",
            f"providers_mode must be {ALLOWED_PROVIDERS_MODE!r}, got {job.providers_mode!r}",
        )
    if job.stage not in ("validation", "holdout"):
        raise SupervisorError("INVALID_STAGE", f"stage must be 'validation' or 'holdout', got {job.stage!r}")
    if not _is_strict_int(job.logical_trial_index) or job.logical_trial_index < 0:
        raise SupervisorError("INVALID_TRIAL_INDEX", "logical_trial_index must be a non-negative int")
    if job.worker_cmd is not None and job.worker_fn is not None:
        raise SupervisorError("AMBIGUOUS_WORKER", "specify at most one of worker_cmd or worker_fn")


def _job_fingerprint_payload(job: ResearchJob, experiment_id: str) -> dict[str, Any]:
    return {
        "job_id": job.job_id,
        "experiment_id": experiment_id,
        "strategy_family": job.strategy_family,
        "stage": job.stage,
        "role": job.role,
        "providers_mode": job.providers_mode,
        "logical_trial_index": job.logical_trial_index,
        "parent_attempt_id": job.parent_attempt_id,
        "strategy_id": job.spec.get("strategy_id"),
        "strategy_version": job.spec.get("strategy_version"),
        "hypothesis": job.spec.get("hypothesis"),
        "validated_params": job.spec.get("validated_params"),
        "calibration_profile": job.spec.get("calibration_profile"),
        "data_fidelity": job.spec.get("data_fidelity"),
        "evaluation_criteria": job.spec.get("evaluation_criteria"),
        "safety_classification": "SIMULATION_ONLY",
        "authorizes_live_trading": False,
        "mutates_oms_or_risk": False,
    }


class EmergencyControlLatch:
    """Out-of-band lock-free emergency stop latch backed by Event + durable file.

    Never acquires `supervisor.lock`, so emergency stop completes immediately even
    while a research worker is stalled or blocked.
    """

    def __init__(self, state_dir: Path) -> None:
        self.state_dir = Path(state_dir)
        self.latch_path = self.state_dir / EMERGENCY_LATCH_FILENAME
        self._event = threading.Event()

    def trigger(self, reason: str) -> dict[str, Any]:
        # Set in-memory Event first so any polling supervisor thread observes it immediately.
        self._event.set()
        payload = {
            "schema": SUPERVISOR_SCHEMA_VERSION,
            "engaged": True,
            "reason": str(reason)[:512],
            "triggered_utc": _utc_now(),
            "safety_classification": "SIMULATION_ONLY",
        }
        payload["latch_sha256"] = digest(payload)
        _atomic_write_json(self.latch_path, payload)
        return payload

    def _verify_latch_payload(self, data: dict[str, Any]) -> bool:
        if not _is_strict_int(data.get("schema")) or data["schema"] != SUPERVISOR_SCHEMA_VERSION:
            return False
        if type(data.get("engaged")) is not bool:
            return False
        recorded = data.get("latch_sha256")
        if not experiments.hex_digest(recorded):
            return False
        body = {k: v for k, v in data.items() if k != "latch_sha256"}
        return digest(body) == recorded

    def is_engaged(self) -> bool:
        if self._event.is_set():
            return True
        if not self.latch_path.exists():
            return False
        try:
            data = _read_strict_json(self.latch_path)
            if not self._verify_latch_payload(data):
                return True
            return bool(data["engaged"])
        except (OSError, ValueError, TypeError, json.JSONDecodeError, SupervisorError):
            # Fail closed if emergency latch file is unreadable or tampered.
            return True

    def clear(self, *, operator_reason: str) -> dict[str, Any]:
        if not isinstance(operator_reason, str) or not operator_reason.strip():
            raise SupervisorError("INVALID_CLEAR_REASON", "clearing emergency latch requires non-empty reason")
        payload = {
            "schema": SUPERVISOR_SCHEMA_VERSION,
            "engaged": False,
            "reason": operator_reason.strip()[:512],
            "cleared_utc": _utc_now(),
            "safety_classification": "SIMULATION_ONLY",
        }
        payload["latch_sha256"] = digest(payload)
        _atomic_write_json(self.latch_path, payload)
        self._event.clear()
        return payload

    def status(self) -> dict[str, Any] | None:
        if not self.latch_path.exists():
            return None
        try:
            data = _read_strict_json(self.latch_path)
            if not self._verify_latch_payload(data):
                return {"engaged": True, "corrupted": True, "error": "emergency latch hash/schema invalid"}
            return data
        except (OSError, ValueError, TypeError, json.JSONDecodeError, SupervisorError) as error:
            return {"engaged": True, "corrupted": True, "error": str(error)}


class PreRegistrationLedger:
    """Append-only SHA-256 hash-chained ledger locked before job execution."""

    def __init__(self, state_dir: Path) -> None:
        self.state_dir = Path(state_dir)
        self.path = self.state_dir / PREREG_LEDGER_FILENAME

    def verify_integrity(self) -> dict[str, Any]:
        entries, err = _read_and_verify_chain(self.path, hash_key="entry_sha256")
        head = entries[-1]["entry_sha256"] if entries else GENESIS_HASH
        return {
            "ok": err is None,
            "error": err,
            "entry_count": len(entries),
            "head_sha256": head,
        }

    def read_entries(self) -> list[dict[str, Any]]:
        entries, err = _read_and_verify_chain(self.path, hash_key="entry_sha256")
        if err is not None:
            raise SupervisorError("PREREG_LEDGER_INTEGRITY_FAILED", err)
        return entries

    def count_family_trials(self, strategy_family: str) -> int:
        entries = self.read_entries()
        return len(
            {
                (e["experiment_id"], e["logical_trial_index"])
                for e in entries
                if e.get("strategy_family") == strategy_family
            }
        )

    def register(
        self,
        job: ResearchJob,
        *,
        experiment_id: str,
        budget: SupervisorBudget,
    ) -> dict[str, Any]:
        validate_budget(budget)
        _validate_job_governance(job)
        if not experiments.hex_digest(experiment_id):
            raise SupervisorError("INVALID_EXPERIMENT_ID", "experiment_id must be 64-char lowercase hex SHA-256")

        entries = self.read_entries()
        payload = _job_fingerprint_payload(job, experiment_id)
        prereg_id = digest(payload)

        for existing in entries:
            if existing.get("job_id") == job.job_id:
                if existing.get("preregistration_id") == prereg_id:
                    return existing
                raise SupervisorError(
                    "PREREG_CONFLICT",
                    f"job_id {job.job_id!r} already registered with different immutable payload",
                )

        family_keys = {
            (e["experiment_id"], e["logical_trial_index"])
            for e in entries
            if e.get("strategy_family") == job.strategy_family
        }
        new_key = (experiment_id, job.logical_trial_index)
        if new_key not in family_keys and len(family_keys) >= budget.max_family_trials:
            raise SupervisorError(
                "FAMILY_BUDGET_EXHAUSTED",
                f"strategy family {job.strategy_family!r} reached max_family_trials={budget.max_family_trials}",
            )

        prev_hash = entries[-1]["entry_sha256"] if entries else GENESIS_HASH
        entry: dict[str, Any] = {
            "schema": SUPERVISOR_SCHEMA_VERSION,
            "seq": len(entries),
            "prev_sha256": prev_hash,
            "preregistration_id": prereg_id,
            "registered_utc": _utc_now(),
            **payload,
        }
        return _append_chained_jsonl(self.path, entry, "entry_sha256")


class RejectionLog:
    """Append-only SHA-256 hash-chained log of fail-closed rejections."""

    def __init__(self, state_dir: Path) -> None:
        self.state_dir = Path(state_dir)
        self.path = self.state_dir / REJECTION_LOG_FILENAME

    def verify_integrity(self) -> dict[str, Any]:
        entries, err = _read_and_verify_chain(self.path, hash_key="record_sha256")
        head = entries[-1]["record_sha256"] if entries else GENESIS_HASH
        return {
            "ok": err is None,
            "error": err,
            "entry_count": len(entries),
            "head_sha256": head,
        }

    def read_entries(self) -> list[dict[str, Any]]:
        entries, err = _read_and_verify_chain(self.path, hash_key="record_sha256")
        if err is not None:
            raise SupervisorError("REJECTION_LOG_INTEGRITY_FAILED", err)
        return entries

    def append(
        self,
        *,
        job_id: str | None,
        preregistration_id: str | None,
        attempt_id: str | None,
        reason_codes: Sequence[str],
        detail: str,
        outcome: str = STATUS_FAILED_CLOSED,
    ) -> dict[str, Any]:
        entries = self.read_entries()
        prev_hash = entries[-1]["record_sha256"] if entries else GENESIS_HASH
        entry = {
            "schema": SUPERVISOR_SCHEMA_VERSION,
            "seq": len(entries),
            "prev_sha256": prev_hash,
            "recorded_utc": _utc_now(),
            "job_id": job_id,
            "preregistration_id": preregistration_id,
            "attempt_id": attempt_id,
            "outcome": outcome,
            "reason_codes": [str(code) for code in reason_codes],
            "detail": str(detail)[:1024],
            "safety_classification": "SIMULATION_ONLY",
            "authorizes_live_trading": False,
            "mutates_oms_or_risk": False,
        }
        return _append_chained_jsonl(self.path, entry, "record_sha256")


def read_checkpoint(state_dir: Path) -> dict[str, Any]:
    path = Path(state_dir) / CHECKPOINT_FILENAME
    if not path.is_file():
        raise SupervisorError("CHECKPOINT_MISSING", f"missing {CHECKPOINT_FILENAME}")
    return _read_strict_json(path)


def verify_checkpoint_integrity(state_dir: Path) -> dict[str, Any]:
    state_dir = Path(state_dir)
    path = state_dir / CHECKPOINT_FILENAME
    if not path.is_file():
        return {"ok": False, "error": f"missing {CHECKPOINT_FILENAME}"}
    try:
        cp = _read_strict_json(path)
    except (OSError, ValueError, TypeError, json.JSONDecodeError, SupervisorError) as error:
        return {"ok": False, "error": f"checkpoint read error: {error}"}
    if not _is_strict_int(cp.get("schema")) or cp["schema"] != SUPERVISOR_SCHEMA_VERSION:
        return {"ok": False, "error": "invalid checkpoint schema"}
    recorded = cp.get("checkpoint_sha256")
    if not experiments.hex_digest(recorded):
        return {"ok": False, "error": "missing/invalid checkpoint_sha256"}
    body = {k: v for k, v in cp.items() if k != "checkpoint_sha256"}
    if digest(body) != recorded:
        return {"ok": False, "error": "checkpoint hash tamper detected"}

    ledger_check = PreRegistrationLedger(state_dir).verify_integrity()
    if not ledger_check["ok"]:
        return {"ok": False, "error": f"ledger integrity failed: {ledger_check['error']}"}
    if cp.get("prereg_ledger_head_sha256") != ledger_check["head_sha256"]:
        return {"ok": False, "error": "checkpoint prereg_ledger_head_sha256 mismatch"}

    rej_check = RejectionLog(state_dir).verify_integrity()
    if not rej_check["ok"]:
        return {"ok": False, "error": f"rejection log integrity failed: {rej_check['error']}"}
    if cp.get("rejection_log_head_sha256") != rej_check["head_sha256"]:
        return {"ok": False, "error": "checkpoint rejection_log_head_sha256 mismatch"}

    return {"ok": True, "error": None, "checkpoint": cp}


def _write_checkpoint(
    state_dir: Path,
    *,
    status: str,
    completed_job_ids: list[str],
    completed_prereg_ids: list[str],
    remaining_job_ids: list[str],
    failed_job_ids: list[str],
    iterations_executed: int,
    consecutive_failures: int,
    outcomes: list[dict[str, Any]],
    last_reason_codes: list[str],
) -> dict[str, Any]:
    ledger_check = PreRegistrationLedger(state_dir).verify_integrity()
    rej_check = RejectionLog(state_dir).verify_integrity()
    cp: dict[str, Any] = {
        "schema": SUPERVISOR_SCHEMA_VERSION,
        "updated_utc": _utc_now(),
        "status": status,
        "completed_job_ids": list(completed_job_ids),
        "completed_prereg_ids": list(completed_prereg_ids),
        "remaining_job_ids": list(remaining_job_ids),
        "failed_job_ids": list(failed_job_ids),
        "iterations_executed": iterations_executed,
        "consecutive_failures": consecutive_failures,
        "outcomes": list(outcomes),
        "last_reason_codes": list(last_reason_codes),
        "prereg_ledger_head_sha256": ledger_check["head_sha256"],
        "prereg_ledger_entries": ledger_check["entry_count"],
        "rejection_log_head_sha256": rej_check["head_sha256"],
        "rejection_log_entries": rej_check["entry_count"],
        "providers_mode": ALLOWED_PROVIDERS_MODE,
        "safety_classification": "SIMULATION_ONLY",
        "authorizes_live_trading": False,
        "mutates_oms_or_risk": False,
    }
    cp["checkpoint_sha256"] = digest(cp)
    _atomic_write_json(state_dir / CHECKPOINT_FILENAME, cp)
    return cp


@contextmanager
def _supervisor_single_job_lock(state_dir: Path):
    state_dir.mkdir(parents=True, exist_ok=True)
    lock_path = state_dir / SUPERVISOR_LOCK_FILENAME
    try:
        with _nonblocking_file_lock(lock_path):
            yield
    except OSError as error:
        raise SupervisorError(
            "JOB_ALREADY_RUNNING",
            f"another supervisor run holds {lock_path.name}",
        ) from error


def _terminate_process_cleanly(proc: subprocess.Popen[bytes]) -> None:
    try:
        if proc.poll() is None:
            proc.kill()
        proc.wait(timeout=5.0)
    except (OSError, subprocess.SubprocessError):
        return
    finally:
        for pipe in (proc.stdout, proc.stderr, proc.stdin):
            if pipe is not None:
                with suppress(OSError):
                    pipe.close()


def _run_subprocess_worker(
    cmd: Sequence[str],
    *,
    timeout_seconds: float,
    emergency_latch: EmergencyControlLatch,
    cancel_event: threading.Event | None,
) -> tuple[str, dict[str, Any]]:
    proc = subprocess.Popen(
        list(cmd),
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        stdin=subprocess.DEVNULL,
    )
    deadline = time.monotonic() + timeout_seconds
    try:
        while True:
            if emergency_latch.is_engaged():
                _terminate_process_cleanly(proc)
                return STATUS_EMERGENCY_HALTED, {"reason": "emergency latch engaged during subprocess execution"}
            if cancel_event is not None and cancel_event.is_set():
                _terminate_process_cleanly(proc)
                return STATUS_CANCELLED, {"reason": "cancel requested during subprocess execution"}
            rc = proc.poll()
            if rc is not None:
                out_bytes = proc.stdout.read() if proc.stdout is not None else b""
                err_bytes = proc.stderr.read() if proc.stderr is not None else b""
                _terminate_process_cleanly(proc)
                if rc != 0:
                    return STATUS_FAILED_CLOSED, {
                        "reason": f"worker subprocess exited with code {rc}: {err_bytes[:256].decode('utf-8', 'replace')}"
                    }
                if out_bytes.strip():
                    parsed = json.loads(out_bytes.decode("utf-8"), parse_constant=_reject_json_constant)
                    if isinstance(parsed, dict):
                        return STATUS_COMPLETED, parsed
                return STATUS_COMPLETED, {}
            if time.monotonic() >= deadline:
                _terminate_process_cleanly(proc)
                return STATUS_TIMED_OUT, {"reason": f"worker subprocess exceeded timeout {timeout_seconds}s"}
            time.sleep(SUBPROCESS_POLL_INTERVAL_SECONDS)
    except (OSError, ValueError, TypeError, json.JSONDecodeError, subprocess.SubprocessError) as error:
        _terminate_process_cleanly(proc)
        return STATUS_FAILED_CLOSED, {"reason": f"subprocess error: {error}"}


def _run_callable_worker(
    fn: Callable[[threading.Event], dict[str, Any]],
    *,
    timeout_seconds: float,
    emergency_latch: EmergencyControlLatch,
    cancel_event: threading.Event | None,
) -> tuple[str, dict[str, Any]]:
    stop_event = threading.Event()
    box: dict[str, Any] = {}

    def target() -> None:
        try:
            box["result"] = fn(stop_event)
        except Exception as error:  # noqa: BLE001 - isolate arbitrary worker failure fail-closed
            box["error"] = error

    worker = threading.Thread(target=target, daemon=True)
    worker.start()
    deadline = time.monotonic() + timeout_seconds
    while worker.is_alive():
        if emergency_latch.is_engaged():
            stop_event.set()
            worker.join(timeout=0.5)
            return STATUS_EMERGENCY_HALTED, {"reason": "emergency latch engaged during worker execution"}
        if cancel_event is not None and cancel_event.is_set():
            stop_event.set()
            worker.join(timeout=0.5)
            return STATUS_CANCELLED, {"reason": "cancel requested during worker execution"}
        if time.monotonic() >= deadline:
            stop_event.set()
            worker.join(timeout=0.5)
            return STATUS_TIMED_OUT, {"reason": f"worker exceeded timeout {timeout_seconds}s"}
        time.sleep(SUBPROCESS_POLL_INTERVAL_SECONDS)

    if "error" in box:
        return STATUS_FAILED_CLOSED, {"reason": str(box["error"])}
    result = box.get("result")
    if not isinstance(result, dict):
        return STATUS_COMPLETED, {}
    if result.get("status") == STATUS_CANCELLED:
        return STATUS_CANCELLED, result
    return STATUS_COMPLETED, result


def _mark_attempt_terminal_failure(
    attempt_path: Path,
    *,
    target_state: str,
    reason: str,
) -> None:
    try:
        current = experiments.get_attempt_state(attempt_path)
    except (OSError, ValueError, KeyError, json.JSONDecodeError):
        return
    if current in experiments.TERMINAL_STATES:
        return
    try:
        receipt = experiments.read_json(attempt_path / "manifest.json", 2 * 1024 * 1024)
    except (OSError, ValueError, json.JSONDecodeError):
        receipt = {}
    if current == "REGISTERED":
        try:
            experiments.transition_attempt(attempt_path, "RUNNING", reason="supervisor_abort_transition")
        except (OSError, ValueError, KeyError):
            return
    if target_state == "INTERRUPTED":
        marker = attempt_path / "interrupted.json"
        if not marker.exists():
            with suppress(OSError, ValueError):
                experiments.write_new(
                    marker,
                    {
                        "status": "INTERRUPTED",
                        "attempt_id": receipt.get("attempt_id"),
                        "experiment_id": receipt.get("experiment_id"),
                        "logical_trial_id": receipt.get("logical_trial_id"),
                        "candidate_sha256": receipt.get("candidate_sha256"),
                        "reason": reason[:512],
                        "execution_mode": "SIMULATION_ONLY",
                        "strategy_qualification": "UNQUALIFIED",
                    },
                )
    else:
        marker = attempt_path / "failure.json"
        if not marker.exists():
            with suppress(OSError, ValueError):
                experiments.write_new(
                    marker,
                    {
                        "status": "FAILED",
                        "attempt_id": receipt.get("attempt_id"),
                        "experiment_id": receipt.get("experiment_id"),
                        "logical_trial_id": receipt.get("logical_trial_id"),
                        "candidate_sha256": receipt.get("candidate_sha256"),
                        "reason": reason[:512],
                        "execution_mode": "SIMULATION_ONLY",
                        "strategy_qualification": "UNQUALIFIED",
                    },
                )
    try:
        experiments.transition_attempt(attempt_path, target_state, reason=reason[:512])
    except (OSError, ValueError, KeyError):
        return


def _execute_batch_impl(
    jobs: Sequence[ResearchJob],
    *,
    state_dir: Path,
    registry: Path,
    budget: SupervisorBudget,
    emergency_latch: EmergencyControlLatch | None,
    cancel_event: threading.Event | None,
    engine_path: Path | None,
    code_files: dict[str, Path] | None,
    math_runner: Callable[[list[str]], list[dict[str, object]]] | None,
    is_resume: bool,
) -> dict[str, Any]:
    validate_budget(budget)
    state_dir = Path(state_dir)
    registry = Path(registry).resolve()
    latch = emergency_latch if emergency_latch is not None else EmergencyControlLatch(state_dir)

    if latch.is_engaged():
        raise SupervisorError("EMERGENCY_LATCH_ENGAGED", "emergency latch is engaged; clear before running/resuming")

    with _supervisor_single_job_lock(state_dir):
        ledger = PreRegistrationLedger(state_dir)
        rej_log = RejectionLog(state_dir)

        # Verify chain integrity up front (fail closed on any tamper).
        ledger_check = ledger.verify_integrity()
        if not ledger_check["ok"]:
            raise SupervisorError("PREREG_LEDGER_INTEGRITY_FAILED", str(ledger_check["error"]))
        rej_check = rej_log.verify_integrity()
        if not rej_check["ok"]:
            raise SupervisorError("REJECTION_LOG_INTEGRITY_FAILED", str(rej_check["error"]))

        completed_job_ids: list[str] = []
        completed_prereg_ids: list[str] = []
        failed_job_ids: list[str] = []
        outcomes: list[dict[str, Any]] = []
        iterations_executed = 0
        consecutive_failures = 0

        if is_resume:
            cp_check = verify_checkpoint_integrity(state_dir)
            if not cp_check["ok"]:
                raise SupervisorError("CHECKPOINT_INTEGRITY_FAILED", str(cp_check["error"]))
            cp = cp_check["checkpoint"]
            completed_job_ids = list(cp.get("completed_job_ids", []))
            completed_prereg_ids = list(cp.get("completed_prereg_ids", []))
            failed_job_ids = list(cp.get("failed_job_ids", []))
            outcomes = list(cp.get("outcomes", []))
            iterations_executed = int(cp.get("iterations_executed", 0))
            consecutive_failures = int(cp.get("consecutive_failures", 0))
            if registry.exists():
                experiments.recover_stale_attempts(registry)

        batch_start = time.monotonic()
        completed_set = set(completed_job_ids)
        remaining = [job for job in jobs if job.job_id not in completed_set]
        final_status = STATUS_COMPLETED
        last_reason_codes: list[str] = []

        for idx, job in enumerate(remaining):
            rest_ids = [j.job_id for j in remaining[idx + 1 :]]

            # Out-of-band emergency / cancel checks before starting next job.
            if latch.is_engaged():
                rej_log.append(
                    job_id=job.job_id,
                    preregistration_id=None,
                    attempt_id=None,
                    reason_codes=["EMERGENCY_HALTED"],
                    detail="emergency latch engaged before job start",
                    outcome=STATUS_EMERGENCY_HALTED,
                )
                final_status = STATUS_EMERGENCY_HALTED
                last_reason_codes = ["EMERGENCY_HALTED"]
                return _write_checkpoint(
                    state_dir,
                    status=final_status,
                    completed_job_ids=completed_job_ids,
                    completed_prereg_ids=completed_prereg_ids,
                    remaining_job_ids=[j.job_id for j in remaining[idx:]],
                    failed_job_ids=failed_job_ids,
                    iterations_executed=iterations_executed,
                    consecutive_failures=consecutive_failures,
                    outcomes=outcomes,
                    last_reason_codes=last_reason_codes,
                )

            if cancel_event is not None and cancel_event.is_set():
                rej_log.append(
                    job_id=job.job_id,
                    preregistration_id=None,
                    attempt_id=None,
                    reason_codes=["CANCELLED"],
                    detail="cancel requested before job start",
                    outcome=STATUS_CANCELLED,
                )
                final_status = STATUS_CANCELLED
                last_reason_codes = ["CANCELLED"]
                return _write_checkpoint(
                    state_dir,
                    status=final_status,
                    completed_job_ids=completed_job_ids,
                    completed_prereg_ids=completed_prereg_ids,
                    remaining_job_ids=[j.job_id for j in remaining[idx:]],
                    failed_job_ids=failed_job_ids,
                    iterations_executed=iterations_executed,
                    consecutive_failures=consecutive_failures,
                    outcomes=outcomes,
                    last_reason_codes=last_reason_codes,
                )

            # Hard budget gates.
            if iterations_executed >= budget.max_iterations:
                final_status = STATUS_BUDGET_EXHAUSTED
                last_reason_codes = ["MAX_ITERATIONS_EXHAUSTED"]
                return _write_checkpoint(
                    state_dir,
                    status=final_status,
                    completed_job_ids=completed_job_ids,
                    completed_prereg_ids=completed_prereg_ids,
                    remaining_job_ids=[j.job_id for j in remaining[idx:]],
                    failed_job_ids=failed_job_ids,
                    iterations_executed=iterations_executed,
                    consecutive_failures=consecutive_failures,
                    outcomes=outcomes,
                    last_reason_codes=last_reason_codes,
                )
            wall_remaining = float(budget.max_wall_clock_seconds) - (time.monotonic() - batch_start)
            if wall_remaining <= 0.0:
                rej_log.append(
                    job_id=job.job_id,
                    preregistration_id=None,
                    attempt_id=None,
                    reason_codes=["WALL_CLOCK_BUDGET_EXHAUSTED"],
                    detail=f"wall clock budget {budget.max_wall_clock_seconds}s exhausted",
                    outcome=STATUS_BUDGET_EXHAUSTED,
                )
                final_status = STATUS_BUDGET_EXHAUSTED
                last_reason_codes = ["WALL_CLOCK_BUDGET_EXHAUSTED"]
                return _write_checkpoint(
                    state_dir,
                    status=final_status,
                    completed_job_ids=completed_job_ids,
                    completed_prereg_ids=completed_prereg_ids,
                    remaining_job_ids=[j.job_id for j in remaining[idx:]],
                    failed_job_ids=failed_job_ids,
                    iterations_executed=iterations_executed,
                    consecutive_failures=consecutive_failures,
                    outcomes=outcomes,
                    last_reason_codes=last_reason_codes,
                )
            if consecutive_failures >= budget.max_consecutive_failures:
                final_status = STATUS_BUDGET_EXHAUSTED
                last_reason_codes = ["MAX_CONSECUTIVE_FAILURES_EXHAUSTED"]
                return _write_checkpoint(
                    state_dir,
                    status=final_status,
                    completed_job_ids=completed_job_ids,
                    completed_prereg_ids=completed_prereg_ids,
                    remaining_job_ids=[j.job_id for j in remaining[idx:]],
                    failed_job_ids=failed_job_ids,
                    iterations_executed=iterations_executed,
                    consecutive_failures=consecutive_failures,
                    outcomes=outcomes,
                    last_reason_codes=last_reason_codes,
                )

            effective_timeout = min(float(budget.per_job_timeout_seconds), wall_remaining)
            prereg_entry: dict[str, Any] | None = None
            attempt_path: Path | None = None
            attempt_id: str | None = None

            try:
                _validate_job_governance(job)
                experiments.validate_spec(job.spec)
                splits = experiments.split_manifest(job.development, job.validation, job.holdout)
                exp_id = experiments.compute_experiment_id(job.spec, splits)

                # Pre-register immutably BEFORE touching registry execution.
                prereg_entry = ledger.register(job, experiment_id=exp_id, budget=budget)

                # Register immutable V6-17 schema v2 attempt (enforces holdout validation & lock).
                attempt_path = experiments.register_experiment(
                    job.spec,
                    job.development,
                    job.validation,
                    job.holdout,
                    registry,
                    job.stage,
                    parent_attempt_id=job.parent_attempt_id,
                    logical_trial_index=job.logical_trial_index,
                    engine_path=engine_path,
                    code_files=code_files,
                )
                manifest = experiments.read_json(attempt_path / "manifest.json", 2 * 1024 * 1024)
                attempt_id = manifest["attempt_id"]
                expected_engine_sha = manifest["identity"]["engine_sha256"]
            except Exception as error:  # noqa: BLE001 - fail-closed registration boundary
                code = error.reason_code if isinstance(error, SupervisorError) else "REGISTRATION_REJECTED"
                rej_log.append(
                    job_id=job.job_id,
                    preregistration_id=prereg_entry["preregistration_id"] if prereg_entry else None,
                    attempt_id=attempt_id,
                    reason_codes=[code],
                    detail=str(error),
                    outcome=STATUS_FAILED_CLOSED,
                )
                failed_job_ids.append(job.job_id)
                iterations_executed += 1
                consecutive_failures += 1
                last_reason_codes = [code]
                _write_checkpoint(
                    state_dir,
                    status="RUNNING",
                    completed_job_ids=completed_job_ids,
                    completed_prereg_ids=completed_prereg_ids,
                    remaining_job_ids=rest_ids,
                    failed_job_ids=failed_job_ids,
                    iterations_executed=iterations_executed,
                    consecutive_failures=consecutive_failures,
                    outcomes=outcomes,
                    last_reason_codes=last_reason_codes,
                )
                if consecutive_failures >= budget.max_consecutive_failures:
                    final_status = STATUS_BUDGET_EXHAUSTED
                    last_reason_codes = ["MAX_CONSECUTIVE_FAILURES_EXHAUSTED"]
                    return _write_checkpoint(
                        state_dir,
                        status=final_status,
                        completed_job_ids=completed_job_ids,
                        completed_prereg_ids=completed_prereg_ids,
                        remaining_job_ids=rest_ids,
                        failed_job_ids=failed_job_ids,
                        iterations_executed=iterations_executed,
                        consecutive_failures=consecutive_failures,
                        outcomes=outcomes,
                        last_reason_codes=last_reason_codes,
                    )
                continue

            assert prereg_entry is not None and attempt_path is not None and attempt_id is not None

            # Hold V6-17 per-attempt lock across RUNNING -> worker -> terminal transition
            # so recover_stale_attempts() can never interrupt an active worker.
            early_checkpoint: dict[str, Any] | None = None
            with experiments.attempt_run_lock(attempt_path):
                experiments.transition_attempt(attempt_path, "RUNNING", reason="supervisor_job_started")
                if job.worker_cmd is not None:
                    worker_status, worker_payload = _run_subprocess_worker(
                        job.worker_cmd,
                        timeout_seconds=effective_timeout,
                        emergency_latch=latch,
                        cancel_event=cancel_event,
                    )
                elif job.worker_fn is not None:
                    worker_status, worker_payload = _run_callable_worker(
                        job.worker_fn,
                        timeout_seconds=effective_timeout,
                        emergency_latch=latch,
                        cancel_event=cancel_event,
                    )
                else:
                    worker_status, worker_payload = STATUS_COMPLETED, {}

                if worker_status != STATUS_COMPLETED:
                    term_state = "INTERRUPTED" if worker_status in (
                        STATUS_TIMED_OUT,
                        STATUS_CANCELLED,
                        STATUS_EMERGENCY_HALTED,
                    ) else "FAILED"
                    reason_code = (
                        "WORKER_TIMEOUT" if worker_status == STATUS_TIMED_OUT else worker_status
                    )
                    detail = str(worker_payload.get("reason", worker_status))
                    _mark_attempt_terminal_failure(attempt_path, target_state=term_state, reason=detail)
                    rej_log.append(
                        job_id=job.job_id,
                        preregistration_id=prereg_entry["preregistration_id"],
                        attempt_id=attempt_id,
                        reason_codes=[reason_code],
                        detail=detail,
                        outcome=worker_status,
                    )
                    failed_job_ids.append(job.job_id)
                    iterations_executed += 1
                    consecutive_failures += 1
                    last_reason_codes = [reason_code]
                    if worker_status in (STATUS_TIMED_OUT, STATUS_CANCELLED, STATUS_EMERGENCY_HALTED):
                        early_checkpoint = _write_checkpoint(
                            state_dir,
                            status=worker_status,
                            completed_job_ids=completed_job_ids,
                            completed_prereg_ids=completed_prereg_ids,
                            remaining_job_ids=[job.job_id, *rest_ids],
                            failed_job_ids=failed_job_ids,
                            iterations_executed=iterations_executed,
                            consecutive_failures=consecutive_failures,
                            outcomes=outcomes,
                            last_reason_codes=last_reason_codes,
                        )
                    else:
                        _write_checkpoint(
                            state_dir,
                            status="RUNNING",
                            completed_job_ids=completed_job_ids,
                            completed_prereg_ids=completed_prereg_ids,
                            remaining_job_ids=rest_ids,
                            failed_job_ids=failed_job_ids,
                            iterations_executed=iterations_executed,
                            consecutive_failures=consecutive_failures,
                            outcomes=outcomes,
                            last_reason_codes=last_reason_codes,
                        )
                        if consecutive_failures >= budget.max_consecutive_failures:
                            final_status = STATUS_BUDGET_EXHAUSTED
                            last_reason_codes = ["MAX_CONSECUTIVE_FAILURES_EXHAUSTED"]
                            early_checkpoint = _write_checkpoint(
                                state_dir,
                                status=final_status,
                                completed_job_ids=completed_job_ids,
                                completed_prereg_ids=completed_prereg_ids,
                                remaining_job_ids=rest_ids,
                                failed_job_ids=failed_job_ids,
                                iterations_executed=iterations_executed,
                                consecutive_failures=consecutive_failures,
                                outcomes=outcomes,
                                last_reason_codes=last_reason_codes,
                            )
                else:
                    # Persist durable sessions.jsonl and result.json inside the V6-17 attempt dir.
                    qkw = dict(job.qualification_kwargs)
                    sessions = worker_payload.get("sessions", qkw.get("sessions", []))
                    try:
                        # Re-verify split, engine, and code integrity before completing attempt.
                        _, current_engine_sha, current_code_hashes = experiments._resolve_engine_and_code(
                            engine_path, code_files
                        )
                        if current_engine_sha != expected_engine_sha:
                            raise SupervisorError("DRIFT_DETECTED", "engine changed during job execution")
                        if current_code_hashes != manifest["identity"]["code_sha256"]:
                            raise SupervisorError("DRIFT_DETECTED", "code files changed during job execution")
                        current_splits = experiments.split_manifest(
                            job.development, job.validation, job.holdout
                        )
                        if current_splits != manifest["identity"]["splits"]:
                            raise SupervisorError("DRIFT_DETECTED", "dataset splits changed during job execution")

                        logged_rows = [
                            {
                                "date": s["date"],
                                "sha256": hashlib.sha256(canonical(s)).hexdigest(),
                                "status": "COMPLETE",
                                "net_p": s["net_p"],
                            }
                            for s in sessions
                        ]
                        with (attempt_path / "sessions.jsonl").open("xb") as sf:
                            for row in logged_rows:
                                sf.write(canonical(row) + b"\n")
                            sf.flush()
                            os.fsync(sf.fileno())
                        result_payload = {
                            "status": "COMPLETED",
                            "attempt_id": attempt_id,
                            "experiment_id": prereg_entry["experiment_id"],
                            "logical_trial_id": manifest["logical_trial_id"],
                            "candidate_sha256": manifest["candidate_sha256"],
                            "session_log_sha256": experiments.file_sha256(attempt_path / "sessions.jsonl"),
                            "report": {
                                "mode": "SIMULATION_ONLY",
                                "strategy_qualification": "UNQUALIFIED",
                                "totals": {
                                    "agents": {"net_p": sum(int(s["net_p"]) for s in sessions)},
                                    "baseline": {"net_p": 0},
                                },
                                "sessions": logged_rows,
                                "engine_sha256": expected_engine_sha,
                            },
                            "execution_mode": "SIMULATION_ONLY",
                            "strategy_qualification": "UNQUALIFIED",
                        }
                        experiments.write_new(attempt_path / "result.json", result_payload)
                        experiments.transition_attempt(attempt_path, "COMPLETED", reason="supervisor_job_completed")

                        # Run V6-18 statistical qualification (fail-closed).
                        q_kwargs = dict(qkw)
                        q_kwargs["sessions"] = sessions
                        if math_runner is not None and "math_runner" not in q_kwargs:
                            q_kwargs["math_runner"] = math_runner
                        q_kwargs.setdefault("development", job.development)
                        q_kwargs.setdefault("validation", job.validation)
                        q_kwargs.setdefault("holdout", job.holdout)
                        if engine_path is not None:
                            q_kwargs.setdefault("engine_path", engine_path)
                        if code_files is not None:
                            q_kwargs.setdefault("code_files", code_files)

                        q_result = qual.qualify_experiment(attempt_path, registry, **q_kwargs)
                    except Exception as error:  # noqa: BLE001 - fail-closed qualification boundary
                        code = error.reason_code if isinstance(error, SupervisorError) else "QUALIFICATION_EXCEPTION"
                        _mark_attempt_terminal_failure(attempt_path, target_state="FAILED", reason=str(error))
                        rej_log.append(
                            job_id=job.job_id,
                            preregistration_id=prereg_entry["preregistration_id"],
                            attempt_id=attempt_id,
                            reason_codes=[code],
                            detail=str(error),
                            outcome=STATUS_FAILED_CLOSED,
                        )
                        failed_job_ids.append(job.job_id)
                        iterations_executed += 1
                        consecutive_failures += 1
                        last_reason_codes = [code]
                        _write_checkpoint(
                            state_dir,
                            status="RUNNING",
                            completed_job_ids=completed_job_ids,
                            completed_prereg_ids=completed_prereg_ids,
                            remaining_job_ids=rest_ids,
                            failed_job_ids=failed_job_ids,
                            iterations_executed=iterations_executed,
                            consecutive_failures=consecutive_failures,
                            outcomes=outcomes,
                            last_reason_codes=last_reason_codes,
                        )
                        early_checkpoint = None
                        q_result = None

            if early_checkpoint is not None:
                return early_checkpoint
            if worker_status != STATUS_COMPLETED or q_result is None:
                continue

            q_outcome = str(q_result.get("outcome", qual.OUTCOME_INVALID_EXPERIMENT))
            q_reasons = list(q_result.get("failed_checks", []))
            outcome_record = {
                "job_id": job.job_id,
                "preregistration_id": prereg_entry["preregistration_id"],
                "experiment_id": prereg_entry["experiment_id"],
                "attempt_id": attempt_id,
                "strategy_family": job.strategy_family,
                "role": job.role,
                "providers_mode": ALLOWED_PROVIDERS_MODE,
                "qualification_outcome": q_outcome,
                "failed_checks": q_reasons,
                "safety_classification": "SIMULATION_ONLY",
                "authorizes_live_trading": False,
                "mutates_oms_or_risk": False,
            }
            outcomes.append(outcome_record)
            iterations_executed += 1

            if q_outcome == qual.OUTCOME_QUALIFIED:
                completed_job_ids.append(job.job_id)
                completed_prereg_ids.append(prereg_entry["preregistration_id"])
                consecutive_failures = 0
                last_reason_codes = []
            else:
                failed_job_ids.append(job.job_id)
                consecutive_failures += 1
                last_reason_codes = q_reasons or [q_outcome]
                rej_log.append(
                    job_id=job.job_id,
                    preregistration_id=prereg_entry["preregistration_id"],
                    attempt_id=attempt_id,
                    reason_codes=last_reason_codes,
                    detail=str(q_result.get("rationale", q_outcome)),
                    outcome=q_outcome,
                )

            _write_checkpoint(
                state_dir,
                status="RUNNING",
                completed_job_ids=completed_job_ids,
                completed_prereg_ids=completed_prereg_ids,
                remaining_job_ids=rest_ids,
                failed_job_ids=failed_job_ids,
                iterations_executed=iterations_executed,
                consecutive_failures=consecutive_failures,
                outcomes=outcomes,
                last_reason_codes=last_reason_codes,
            )

        if latch.is_engaged():
            final_status = STATUS_EMERGENCY_HALTED
            last_reason_codes = ["EMERGENCY_HALTED"]
        elif cancel_event is not None and cancel_event.is_set():
            final_status = STATUS_CANCELLED
            last_reason_codes = ["CANCELLED"]
        elif failed_job_ids and not completed_job_ids:
            final_status = STATUS_FAILED_CLOSED

        return _write_checkpoint(
            state_dir,
            status=final_status,
            completed_job_ids=completed_job_ids,
            completed_prereg_ids=completed_prereg_ids,
            remaining_job_ids=[],
            failed_job_ids=failed_job_ids,
            iterations_executed=iterations_executed,
            consecutive_failures=consecutive_failures,
            outcomes=outcomes,
            last_reason_codes=last_reason_codes,
        )


def run_research_batch(
    jobs: Sequence[ResearchJob],
    *,
    state_dir: Path,
    registry: Path,
    budget: SupervisorBudget,
    emergency_latch: EmergencyControlLatch | None = None,
    cancel_event: threading.Event | None = None,
    engine_path: Path | None = None,
    code_files: dict[str, Path] | None = None,
    math_runner: Callable[[list[str]], list[dict[str, object]]] | None = None,
) -> dict[str, Any]:
    return _execute_batch_impl(
        jobs,
        state_dir=state_dir,
        registry=registry,
        budget=budget,
        emergency_latch=emergency_latch,
        cancel_event=cancel_event,
        engine_path=engine_path,
        code_files=code_files,
        math_runner=math_runner,
        is_resume=False,
    )


def resume_research_run(
    jobs: Sequence[ResearchJob],
    *,
    state_dir: Path,
    registry: Path,
    budget: SupervisorBudget,
    emergency_latch: EmergencyControlLatch | None = None,
    cancel_event: threading.Event | None = None,
    engine_path: Path | None = None,
    code_files: dict[str, Path] | None = None,
    math_runner: Callable[[list[str]], list[dict[str, object]]] | None = None,
) -> dict[str, Any]:
    return _execute_batch_impl(
        jobs,
        state_dir=state_dir,
        registry=registry,
        budget=budget,
        emergency_latch=emergency_latch,
        cancel_event=cancel_event,
        engine_path=engine_path,
        code_files=code_files,
        math_runner=math_runner,
        is_resume=True,
    )


__all__ = [
    "ALLOWED_PROVIDERS_MODE",
    "ALLOWED_RESEARCH_ROLES",
    "CHECKPOINT_FILENAME",
    "EMERGENCY_LATCH_FILENAME",
    "GENESIS_HASH",
    "PREREG_LEDGER_FILENAME",
    "REJECTION_LOG_FILENAME",
    "STATUS_BUDGET_EXHAUSTED",
    "STATUS_CANCELLED",
    "STATUS_COMPLETED",
    "STATUS_EMERGENCY_HALTED",
    "STATUS_FAILED_CLOSED",
    "STATUS_TIMED_OUT",
    "SUPERVISOR_LOCK_FILENAME",
    "SUPERVISOR_SCHEMA_VERSION",
    "EmergencyControlLatch",
    "PreRegistrationLedger",
    "RejectionLog",
    "ResearchJob",
    "SupervisorBudget",
    "SupervisorError",
    "read_checkpoint",
    "resume_research_run",
    "run_research_batch",
    "validate_budget",
    "verify_checkpoint_integrity",
]
