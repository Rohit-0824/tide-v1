"""V6-19 Autonomous Research Supervisor (pure Python 3.11 stdlib, SIMULATION_ONLY).

Orchestrates bounded, single-job-at-a-time research execution on top of:
- V6-17 experiment registry (`agents/experiments.py`, schema v2)
- V6-18 statistical qualification (`agents/qualification.py`)

Enforces:
- Immutable SHA-256 hash-chained `PreRegistrationLedger` (`preregistration_ledger.jsonl`)
- Immutable SHA-256 hash-chained fail-closed rejection log (`rejection_log.jsonl`)
- Bounded research roles (DR81) with capability restrictions and `PROVIDERS_OFF` mode
- Hard iteration, cumulative wall-clock, per-job timeout, per-family trial, and
  consecutive-failure budgets
- Single-job OS advisory lock (`supervisor.lock` + registry `.supervisor.lock`);
  NEVER held by out-of-band `EmergencyControlLatch`
- Deadlock-free temp-file-backed subprocess I/O with byte caps and process-tree cleanup
- Qualification executed strictly BEFORE committing V6-17 terminal state
  (`COMPLETED` only for `QUALIFIED`; `REJECTED` otherwise; `FAILED` on exception)
- Atomic integrity-verified resumable `checkpoint.json` with linked retry lineage
- Permanent `SIMULATION_ONLY`, `authorizes_live_trading=False`, `mutates_oms_or_risk=False`
"""

from __future__ import annotations

import datetime as dt
import errno
import hashlib
import json
import math
import os
import signal
import subprocess
import tempfile
import threading
import time
from collections.abc import Callable, Sequence
from contextlib import ExitStack, contextmanager, suppress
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
REGISTRY_SUPERVISOR_LOCK_FILENAME = ".supervisor.lock"
EMERGENCY_LATCH_FILENAME = "emergency.latch"

ALLOWED_RESEARCH_ROLES = frozenset(
    {"HYPOTHESIS_PROPOSER", "EVALUATOR", "REVIEWER"}
)
ALLOWED_PROVIDERS_MODE = "PROVIDERS_OFF"

STATUS_COMPLETED = "COMPLETED"
STATUS_RUNNING = "RUNNING"
STATUS_TIMED_OUT = "TIMED_OUT"
STATUS_CANCELLED = "CANCELLED"
STATUS_EMERGENCY_HALTED = "EMERGENCY_HALTED"
STATUS_BUDGET_EXHAUSTED = "BUDGET_EXHAUSTED"
STATUS_FAILED_CLOSED = "FAILED_CLOSED"

VALID_CHECKPOINT_STATUSES = frozenset(
    {
        STATUS_COMPLETED,
        STATUS_RUNNING,
        STATUS_TIMED_OUT,
        STATUS_CANCELLED,
        STATUS_EMERGENCY_HALTED,
        STATUS_BUDGET_EXHAUSTED,
        STATUS_FAILED_CLOSED,
    }
)

MAX_WALL_CLOCK_SECONDS_CAP = 86_400.0
MAX_PER_JOB_TIMEOUT_CAP = 3_600.0
MAX_ITERATIONS_CAP = 10_000
MAX_FAMILY_TRIALS_CAP = 1_000
MAX_CONSECUTIVE_FAILURES_CAP = 1_000
MAX_LEDGER_BYTES = 16 * 1024 * 1024
MAX_CHECKPOINT_BYTES = 4 * 1024 * 1024
MAX_WORKER_OUTPUT_BYTES = 4 * 1024 * 1024
SUBPROCESS_POLL_INTERVAL_SECONDS = 0.02

_SCRUBBED_ENV_KEYS = frozenset(
    {
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "GEMINI_API_KEY",
        "OPENROUTER_API_KEY",
        "GOOGLE_API_KEY",
        "COHERE_API_KEY",
        "MISTRAL_API_KEY",
        "GROQ_API_KEY",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    }
)

_LOCK_CONTENTION_ERRNOS = frozenset(
    {errno.EAGAIN, errno.EACCES, errno.EWOULDBLOCK, errno.EDEADLK}
)
_LOCK_CONTENTION_WINERRORS = frozenset({32, 33, 5})

_held_locks_tls = threading.local()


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
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return False
    try:
        return math.isfinite(float(value))
    except OverflowError:
        return False


def _is_list_of_str(value: object) -> bool:
    return isinstance(value, list) and all(isinstance(item, str) for item in value)


def _is_lock_contention(error: OSError) -> bool:
    winerr = getattr(error, "winerror", None)
    if winerr in _LOCK_CONTENTION_WINERRORS:
        return True
    return error.errno in _LOCK_CONTENTION_ERRNOS


def _replace_with_retry(src: Path, dst: Path, *, attempts: int = 12) -> None:
    last_error: PermissionError | None = None
    for idx in range(attempts):
        try:
            os.replace(src, dst)
            return
        except PermissionError as error:
            last_error = error
            if idx + 1 >= attempts:
                break
            time.sleep(0.005 * (idx + 1))
    assert last_error is not None
    raise last_error


def _atomic_write_bytes(path: Path, raw: bytes) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp_path = path.with_name(f".{path.name}.{os.getpid()}.{threading.get_ident()}.tmp")
    try:
        with tmp_path.open("wb") as stream:
            stream.write(raw)
            stream.flush()
            os.fsync(stream.fileno())
        _replace_with_retry(tmp_path, path)
    except Exception:
        if tmp_path.exists():
            with suppress(OSError):
                tmp_path.unlink()
        raise


def _atomic_write_json(path: Path, payload: dict[str, Any]) -> None:
    _atomic_write_bytes(path, canonical(payload) + b"\n")


def _read_strict_json(path: Path, limit: int = MAX_CHECKPOINT_BYTES) -> dict[str, Any]:
    if path.is_symlink() or not path.is_file():
        raise SupervisorError("INVALID_FILE", f"{path.name} is not a regular file")
    with path.open("rb") as stream:
        contents = stream.read(limit + 1)
    if len(contents) > limit:
        raise SupervisorError("FILE_TOO_LARGE", f"{path.name} exceeds {limit} bytes")
    data = json.loads(contents, parse_constant=_reject_json_constant)
    if not isinstance(data, dict):
        raise SupervisorError("INVALID_JSON", f"{path.name} must be a JSON object")
    return data


@contextmanager
def _reentrant_state_lock(state_dir: Path):
    """Thread-reentrant OS advisory lock serializing state_dir mutations."""
    state_dir = Path(state_dir)
    state_dir.mkdir(parents=True, exist_ok=True)
    lock_path = (state_dir / SUPERVISOR_LOCK_FILENAME).resolve()
    held: set[Path] = getattr(_held_locks_tls, "paths", set())
    if not hasattr(_held_locks_tls, "paths"):
        _held_locks_tls.paths = held
    if lock_path in held:
        yield
        return
    try:
        ctx = _nonblocking_file_lock(lock_path)
        ctx.__enter__()
    except OSError as error:
        if _is_lock_contention(error):
            raise SupervisorError(
                "JOB_ALREADY_RUNNING",
                f"another supervisor run holds {lock_path.name}",
            ) from error
        raise SupervisorError("LOCK_IO_ERROR", f"failed to lock {lock_path.name}: {error}") from error
    held.add(lock_path)
    try:
        yield
    finally:
        held.discard(lock_path)
        ctx.__exit__(None, None, None)


@contextmanager
def _acquire_run_locks(state_dir: Path, registry: Path):
    """Acquire state_dir and registry supervisor locks in deterministic sorted order."""
    state_dir = Path(state_dir)
    registry = Path(registry)
    state_dir.mkdir(parents=True, exist_ok=True)
    registry.mkdir(parents=True, exist_ok=True)
    lock_paths = sorted(
        {
            (state_dir / SUPERVISOR_LOCK_FILENAME).resolve(),
            (registry / REGISTRY_SUPERVISOR_LOCK_FILENAME).resolve(),
        },
        key=str,
    )
    held: set[Path] = getattr(_held_locks_tls, "paths", set())
    if not hasattr(_held_locks_tls, "paths"):
        _held_locks_tls.paths = held

    with ExitStack() as stack:
        acquired: list[Path] = []
        try:
            for lock_path in lock_paths:
                if lock_path in held:
                    continue
                try:
                    stack.enter_context(_nonblocking_file_lock(lock_path))
                except OSError as error:
                    if _is_lock_contention(error):
                        raise SupervisorError(
                            "JOB_ALREADY_RUNNING",
                            f"another supervisor run holds {lock_path.name}",
                        ) from error
                    raise SupervisorError(
                        "LOCK_IO_ERROR", f"failed to lock {lock_path.name}: {error}"
                    ) from error
                held.add(lock_path)
                acquired.append(lock_path)
            yield
        finally:
            for lock_path in acquired:
                held.discard(lock_path)


def _append_chained_jsonl(path: Path, entry: dict[str, Any], hash_key: str) -> dict[str, Any]:
    path.parent.mkdir(parents=True, exist_ok=True)
    record = dict(entry)
    record[hash_key] = digest(record)
    line = canonical(record) + b"\n"
    existing = b""
    if path.exists():
        if path.is_symlink() or not path.is_file():
            raise SupervisorError("INVALID_FILE", f"{path.name} is not a regular file")
        with path.open("rb") as stream:
            existing = stream.read(MAX_LEDGER_BYTES + 1)
    if len(existing) + len(line) > MAX_LEDGER_BYTES:
        raise SupervisorError("FILE_TOO_LARGE", f"{path.name} would exceed {MAX_LEDGER_BYTES} bytes")
    _atomic_write_bytes(path, existing + line)
    return record


def _read_and_verify_chain(
    path: Path,
    *,
    hash_key: str,
    schema_version: int = SUPERVISOR_SCHEMA_VERSION,
    entry_validator: Callable[[dict[str, Any]], str | None] | None = None,
) -> tuple[list[dict[str, Any]], str | None]:
    """Read a hash-chained JSONL file with bounded reads and strict validation."""
    if not path.exists():
        return [], None
    if path.is_symlink() or not path.is_file():
        return [], f"{path.name} is not a regular file"
    try:
        with path.open("rb") as stream:
            raw = stream.read(MAX_LEDGER_BYTES + 1)
    except OSError as error:
        return [], f"failed to read {path.name}: {error}"
    if len(raw) > MAX_LEDGER_BYTES:
        return [], f"{path.name} exceeds {MAX_LEDGER_BYTES} bytes"
    if not raw:
        return [], None
    if not raw.endswith(b"\n"):
        return [], f"{path.name} missing trailing newline (possible truncated write)"

    entries: list[dict[str, Any]] = []
    expected_prev = GENESIS_HASH
    lines = raw[:-1].split(b"\n")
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
        if recorded_hash != digest(body):
            return [], f"hash tamper detected in {path.name} at seq {idx}"
        if entry_validator is not None:
            err = entry_validator(obj)
            if err is not None:
                return [], f"invalid entry payload in {path.name} at seq {idx}: {err}"
        expected_prev = recorded_hash
        entries.append(obj)
    return entries, None


def _validate_prereg_entry(obj: dict[str, Any]) -> str | None:
    if obj.get("safety_classification") != "SIMULATION_ONLY":
        return "safety_classification must be SIMULATION_ONLY"
    if obj.get("authorizes_live_trading") is not False:
        return "authorizes_live_trading must be False"
    if obj.get("mutates_oms_or_risk") is not False:
        return "mutates_oms_or_risk must be False"
    if obj.get("providers_mode") != ALLOWED_PROVIDERS_MODE:
        return "providers_mode must be PROVIDERS_OFF"
    if not isinstance(obj.get("role"), str) or obj["role"] not in ALLOWED_RESEARCH_ROLES:
        return "invalid research role"
    if not experiments.hex_digest(obj.get("experiment_id")):
        return "invalid experiment_id"
    if not experiments.hex_digest(obj.get("preregistration_id")):
        return "invalid preregistration_id"
    if not _is_strict_int(obj.get("logical_trial_index")) or obj["logical_trial_index"] < 0:
        return "invalid logical_trial_index"
    if obj.get("stage") not in ("validation", "holdout"):
        return "invalid stage"
    if not isinstance(obj.get("job_id"), str) or not obj["job_id"]:
        return "invalid job_id"
    if not isinstance(obj.get("strategy_family"), str) or not obj["strategy_family"]:
        return "invalid strategy_family"
    if not isinstance(obj.get("strategy_id"), str) or not obj["strategy_id"]:
        return "invalid strategy_id"
    return None


def _validate_rejection_entry(obj: dict[str, Any]) -> str | None:
    if obj.get("safety_classification") != "SIMULATION_ONLY":
        return "safety_classification must be SIMULATION_ONLY"
    if obj.get("authorizes_live_trading") is not False:
        return "authorizes_live_trading must be False"
    if obj.get("mutates_oms_or_risk") is not False:
        return "mutates_oms_or_risk must be False"
    if not _is_list_of_str(obj.get("reason_codes")):
        return "reason_codes must be list[str]"
    if not isinstance(obj.get("outcome"), str) or not obj["outcome"]:
        return "outcome must be non-empty string"
    return None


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
    if not isinstance(job.role, str) or job.role not in ALLOWED_RESEARCH_ROLES:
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
    if job.parent_attempt_id is not None and (
        not isinstance(job.parent_attempt_id, str) or not job.parent_attempt_id
    ):
        raise SupervisorError("INVALID_PARENT_ATTEMPT_ID", "parent_attempt_id must be a non-empty string or None")
    if job.worker_cmd is not None and job.worker_fn is not None:
        raise SupervisorError("AMBIGUOUS_WORKER", "specify at most one of worker_cmd or worker_fn")
    if job.worker_cmd is not None and (
        isinstance(job.worker_cmd, (str, bytes))
        or not isinstance(job.worker_cmd, Sequence)
        or not job.worker_cmd
        or not all(isinstance(part, str) and bool(part) for part in job.worker_cmd)
    ):
        raise SupervisorError("INVALID_WORKER_CMD", "worker_cmd must be a non-empty sequence of non-empty strings")
    # Bounded DR81 role capability restrictions: REVIEWER is read-only / validation-only.
    if job.role == "REVIEWER" and (
        job.worker_cmd is not None or job.worker_fn is not None or job.stage == "holdout"
    ):
        raise SupervisorError(
            "ROLE_CAPABILITY_DENIED",
            "REVIEWER role cannot execute worker_cmd/worker_fn or access holdout stage",
        )


def _job_fingerprint_payload(job: ResearchJob, experiment_id: str) -> dict[str, Any]:
    qkw = job.qualification_kwargs or {}
    locked_qkw = {
        k: qkw[k]
        for k in (
            "effective_independent_trials",
            "trial_sharpes",
            "num_pbo_partitions",
            "cost_basis",
            "risk_free_rate",
            "benchmark_sr",
            "annualization_factor",
        )
        if k in qkw
    }
    return {
        "job_id": job.job_id,
        "experiment_id": experiment_id,
        "strategy_family": job.strategy_family,
        "stage": job.stage,
        "role": job.role,
        "providers_mode": job.providers_mode,
        "logical_trial_index": job.logical_trial_index,
        "strategy_id": job.spec.get("strategy_id"),
        "strategy_version": job.spec.get("strategy_version"),
        "hypothesis": job.spec.get("hypothesis"),
        "validated_params": job.spec.get("validated_params"),
        "calibration_profile": job.spec.get("calibration_profile"),
        "data_fidelity": job.spec.get("data_fidelity"),
        "evaluation_criteria": job.spec.get("evaluation_criteria"),
        "worker_cmd": list(job.worker_cmd) if job.worker_cmd is not None else None,
        "qualification_contract": locked_qkw,
        "safety_classification": "SIMULATION_ONLY",
        "authorizes_live_trading": False,
        "mutates_oms_or_risk": False,
    }


def _sanitized_worker_env() -> dict[str, str]:
    env = {k: v for k, v in os.environ.items() if k not in _SCRUBBED_ENV_KEYS}
    env["TIDE_PROVIDERS_MODE"] = ALLOWED_PROVIDERS_MODE
    env["TIDE_EXECUTION_MODE"] = "SIMULATION_ONLY"
    return env


class EmergencyControlLatch:
    """Out-of-band lock-free emergency stop latch backed by Event + durable file.

    Never acquires `supervisor.lock`, so emergency stop completes immediately even
    while a research worker is stalled or blocked.
    """

    def __init__(self, state_dir: Path) -> None:
        self.state_dir = Path(state_dir)
        self.latch_path = self.state_dir / EMERGENCY_LATCH_FILENAME
        self._event = threading.Event()

    def _verify_latch_payload(self, data: dict[str, Any]) -> bool:
        if not _is_strict_int(data.get("schema")) or data["schema"] != SUPERVISOR_SCHEMA_VERSION:
            return False
        if type(data.get("engaged")) is not bool:
            return False
        if data.get("safety_classification") != "SIMULATION_ONLY":
            return False
        if data.get("authorizes_live_trading") is not False:
            return False
        if data.get("mutates_oms_or_risk") is not False:
            return False
        recorded = data.get("latch_sha256")
        if not experiments.hex_digest(recorded):
            return False
        body = {k: v for k, v in data.items() if k != "latch_sha256"}
        return digest(body) == recorded

    def trigger(self, reason: str) -> dict[str, Any]:
        # Set in-memory Event first so any polling supervisor thread observes it immediately.
        self._event.set()
        payload = {
            "schema": SUPERVISOR_SCHEMA_VERSION,
            "engaged": True,
            "reason": str(reason)[:512],
            "triggered_utc": _utc_now(),
            "safety_classification": "SIMULATION_ONLY",
            "authorizes_live_trading": False,
            "mutates_oms_or_risk": False,
        }
        payload["latch_sha256"] = digest(payload)
        _atomic_write_json(self.latch_path, payload)
        return payload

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
        prev_sha: str | None = None
        if self.latch_path.exists():
            try:
                prev_data = _read_strict_json(self.latch_path)
                if self._verify_latch_payload(prev_data):
                    prev_sha = prev_data["latch_sha256"]
                else:
                    prev_sha = "CORRUPTED"
            except (OSError, ValueError, TypeError, json.JSONDecodeError, SupervisorError):
                prev_sha = "CORRUPTED"
        payload: dict[str, Any] = {
            "schema": SUPERVISOR_SCHEMA_VERSION,
            "engaged": False,
            "reason": operator_reason.strip()[:512],
            "previous_latch_sha256": prev_sha,
            "cleared_utc": _utc_now(),
            "safety_classification": "SIMULATION_ONLY",
            "authorizes_live_trading": False,
            "mutates_oms_or_risk": False,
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
        entries, err = _read_and_verify_chain(
            self.path, hash_key="entry_sha256", entry_validator=_validate_prereg_entry
        )
        head = entries[-1]["entry_sha256"] if entries else GENESIS_HASH
        return {
            "ok": err is None,
            "error": err,
            "entry_count": len(entries),
            "head_sha256": head,
        }

    def read_entries(self) -> list[dict[str, Any]]:
        entries, err = _read_and_verify_chain(
            self.path, hash_key="entry_sha256", entry_validator=_validate_prereg_entry
        )
        if err is not None:
            raise SupervisorError("PREREG_LEDGER_INTEGRITY_FAILED", err)
        return entries

    def count_family_trials(self, strategy_family: str) -> int:
        entries = self.read_entries()
        return len(
            {
                (e["experiment_id"], e["stage"], e["logical_trial_index"])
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
        experiments.validate_spec(job.spec)
        if not experiments.hex_digest(experiment_id):
            raise SupervisorError("INVALID_EXPERIMENT_ID", "experiment_id must be 64-char lowercase hex SHA-256")

        with _reentrant_state_lock(self.state_dir):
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

            # Bind strategy_id immutably to a single strategy_family so renaming cannot reset budgets.
            strategy_id = job.spec.get("strategy_id")
            for existing in entries:
                if existing.get("strategy_id") == strategy_id and existing.get("strategy_family") != job.strategy_family:
                    raise SupervisorError(
                        "STRATEGY_FAMILY_MISMATCH",
                        f"strategy_id {strategy_id!r} is bound to family {existing.get('strategy_family')!r}",
                    )

            trial_key = (experiment_id, job.stage, job.logical_trial_index)
            for existing in entries:
                if (
                    existing.get("experiment_id"),
                    existing.get("stage"),
                    existing.get("logical_trial_index"),
                ) == trial_key:
                    raise SupervisorError(
                        "DUPLICATE_LOGICAL_TRIAL",
                        f"logical trial {trial_key!r} already registered under job_id {existing.get('job_id')!r}",
                    )

            family_keys = {
                (e["experiment_id"], e["stage"], e["logical_trial_index"])
                for e in entries
                if e.get("strategy_family") == job.strategy_family
            }
            if len(family_keys) >= budget.max_family_trials:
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
        entries, err = _read_and_verify_chain(
            self.path, hash_key="record_sha256", entry_validator=_validate_rejection_entry
        )
        head = entries[-1]["record_sha256"] if entries else GENESIS_HASH
        return {
            "ok": err is None,
            "error": err,
            "entry_count": len(entries),
            "head_sha256": head,
        }

    def read_entries(self) -> list[dict[str, Any]]:
        entries, err = _read_and_verify_chain(
            self.path, hash_key="record_sha256", entry_validator=_validate_rejection_entry
        )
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
        with _reentrant_state_lock(self.state_dir):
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
    if path.is_symlink() or not path.is_file():
        raise SupervisorError("CHECKPOINT_MISSING", f"missing {CHECKPOINT_FILENAME}")
    return _read_strict_json(path)


def verify_checkpoint_integrity(state_dir: Path) -> dict[str, Any]:
    state_dir = Path(state_dir)
    path = state_dir / CHECKPOINT_FILENAME
    if path.is_symlink() or not path.is_file():
        return {"ok": False, "error": f"missing or invalid {CHECKPOINT_FILENAME}"}
    try:
        cp = _read_strict_json(path)
    except (OSError, ValueError, TypeError, json.JSONDecodeError, SupervisorError) as error:
        return {"ok": False, "error": f"checkpoint read error: {error}"}
    if not _is_strict_int(cp.get("schema")) or cp["schema"] != SUPERVISOR_SCHEMA_VERSION:
        return {"ok": False, "error": "invalid checkpoint schema"}
    if cp.get("status") not in VALID_CHECKPOINT_STATUSES:
        return {"ok": False, "error": "invalid checkpoint status"}
    recorded = cp.get("checkpoint_sha256")
    if not experiments.hex_digest(recorded):
        return {"ok": False, "error": "missing/invalid checkpoint_sha256"}
    body = {k: v for k, v in cp.items() if k != "checkpoint_sha256"}
    if digest(body) != recorded:
        return {"ok": False, "error": "checkpoint hash tamper detected"}

    for int_key in (
        "iterations_executed",
        "consecutive_failures",
        "prereg_ledger_entries",
        "rejection_log_entries",
    ):
        val = cp.get(int_key)
        if not _is_strict_int(val) or val < 0:
            return {"ok": False, "error": f"invalid checkpoint integer field {int_key}"}

    elapsed = cp.get("elapsed_wall_clock_seconds")
    if not _is_finite_float(elapsed) or float(elapsed) < 0.0:
        return {"ok": False, "error": "invalid checkpoint elapsed_wall_clock_seconds"}

    for list_key in (
        "completed_job_ids",
        "completed_prereg_ids",
        "remaining_job_ids",
        "failed_job_ids",
        "terminal_failed_job_ids",
        "last_reason_codes",
    ):
        if not _is_list_of_str(cp.get(list_key)):
            return {"ok": False, "error": f"invalid checkpoint list field {list_key}"}

    ia = cp.get("interrupted_attempts")
    if not isinstance(ia, dict) or not all(
        isinstance(k, str) and isinstance(v, str) for k, v in ia.items()
    ):
        return {"ok": False, "error": "invalid checkpoint interrupted_attempts"}

    if cp.get("providers_mode") != ALLOWED_PROVIDERS_MODE:
        return {"ok": False, "error": "checkpoint providers_mode must be PROVIDERS_OFF"}
    if cp.get("safety_classification") != "SIMULATION_ONLY":
        return {"ok": False, "error": "checkpoint safety_classification must be SIMULATION_ONLY"}
    if cp.get("authorizes_live_trading") is not False:
        return {"ok": False, "error": "checkpoint authorizes_live_trading must be False"}
    if cp.get("mutates_oms_or_risk") is not False:
        return {"ok": False, "error": "checkpoint mutates_oms_or_risk must be False"}

    ledger = PreRegistrationLedger(state_dir)
    ledger_check = ledger.verify_integrity()
    if not ledger_check["ok"]:
        return {"ok": False, "error": f"ledger integrity failed: {ledger_check['error']}"}
    if cp.get("prereg_ledger_head_sha256") != ledger_check["head_sha256"]:
        return {"ok": False, "error": "checkpoint prereg_ledger_head_sha256 mismatch"}
    if cp.get("prereg_ledger_entries") != ledger_check["entry_count"]:
        return {"ok": False, "error": "checkpoint prereg_ledger_entries mismatch"}

    ledger_entries = ledger.read_entries()
    ledger_by_prereg = {e["preregistration_id"]: e["job_id"] for e in ledger_entries}
    if len(cp["completed_job_ids"]) != len(cp["completed_prereg_ids"]):
        return {"ok": False, "error": "completed_job_ids/completed_prereg_ids length mismatch"}
    for jid, pid in zip(cp["completed_job_ids"], cp["completed_prereg_ids"]):
        if ledger_by_prereg.get(pid) != jid:
            return {"ok": False, "error": f"completed pair ({jid!r}, {pid!r}) mismatch against ledger"}
    if cp["failed_job_ids"] != cp["terminal_failed_job_ids"]:
        return {"ok": False, "error": "failed_job_ids does not match terminal_failed_job_ids"}

    rej_check = RejectionLog(state_dir).verify_integrity()
    if not rej_check["ok"]:
        return {"ok": False, "error": f"rejection log integrity failed: {rej_check['error']}"}
    if cp.get("rejection_log_head_sha256") != rej_check["head_sha256"]:
        return {"ok": False, "error": "checkpoint rejection_log_head_sha256 mismatch"}
    if cp.get("rejection_log_entries") != rej_check["entry_count"]:
        return {"ok": False, "error": "checkpoint rejection_log_entries mismatch"}

    return {"ok": True, "error": None, "checkpoint": cp}


def _write_checkpoint(
    state_dir: Path,
    *,
    status: str,
    completed_job_ids: list[str],
    completed_prereg_ids: list[str],
    remaining_job_ids: list[str],
    terminal_failed_job_ids: list[str],
    interrupted_attempts: dict[str, str],
    iterations_executed: int,
    consecutive_failures: int,
    elapsed_wall_clock_seconds: float,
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
        "failed_job_ids": list(terminal_failed_job_ids),
        "terminal_failed_job_ids": list(terminal_failed_job_ids),
        "interrupted_attempts": dict(interrupted_attempts),
        "iterations_executed": iterations_executed,
        "consecutive_failures": consecutive_failures,
        "elapsed_wall_clock_seconds": round(max(0.0, float(elapsed_wall_clock_seconds)), 6),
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


def _terminate_process_tree(proc: subprocess.Popen[bytes]) -> None:
    try:
        if proc.poll() is None:
            if os.name == "nt":
                with suppress(OSError, subprocess.SubprocessError):
                    subprocess.run(
                        ["taskkill", "/PID", str(proc.pid), "/T", "/F"],
                        stdout=subprocess.DEVNULL,
                        stderr=subprocess.DEVNULL,
                        timeout=5.0,
                        check=False,
                    )
            else:
                with suppress(OSError):
                    os.killpg(proc.pid, signal.SIGKILL)
            with suppress(OSError):
                proc.kill()
        with suppress(OSError, subprocess.SubprocessError):
            proc.wait(timeout=5.0)
    finally:
        for pipe in (proc.stdout, proc.stderr, proc.stdin):
            if pipe is not None:
                with suppress(OSError):
                    pipe.close()


def _read_bounded_file(path: Path, limit: int = MAX_WORKER_OUTPUT_BYTES) -> tuple[bytes, bool]:
    with path.open("rb") as stream:
        data = stream.read(limit + 1)
    if len(data) > limit:
        return data[:limit], True
    return data, False


def _run_subprocess_worker(
    cmd: Sequence[str],
    *,
    timeout_seconds: float,
    emergency_latch: EmergencyControlLatch,
    cancel_event: threading.Event | None,
) -> tuple[str, dict[str, Any]]:
    proc: subprocess.Popen[bytes] | None = None
    try:
        with tempfile.TemporaryDirectory(
            prefix="tide-sup-worker-", ignore_cleanup_errors=True
        ) as tmp_dir:
            out_path = Path(tmp_dir) / "stdout.bin"
            err_path = Path(tmp_dir) / "stderr.bin"
            popen_kwargs: dict[str, Any] = {
                "stdin": subprocess.DEVNULL,
                "env": _sanitized_worker_env(),
            }
            if os.name == "nt":
                popen_kwargs["creationflags"] = subprocess.CREATE_NEW_PROCESS_GROUP
            else:
                popen_kwargs["start_new_session"] = True

            with out_path.open("wb") as out_fh, err_path.open("wb") as err_fh:
                proc = subprocess.Popen(
                    list(cmd),
                    stdout=out_fh,
                    stderr=err_fh,
                    **popen_kwargs,
                )
                deadline = time.monotonic() + timeout_seconds
                while True:
                    if emergency_latch.is_engaged():
                        _terminate_process_tree(proc)
                        return STATUS_EMERGENCY_HALTED, {
                            "reason": "emergency latch engaged during subprocess execution"
                        }
                    if cancel_event is not None and cancel_event.is_set():
                        _terminate_process_tree(proc)
                        return STATUS_CANCELLED, {
                            "reason": "cancel requested during subprocess execution"
                        }
                    rc = proc.poll()
                    if rc is not None:
                        _terminate_process_tree(proc)
                        break
                    if time.monotonic() >= deadline:
                        _terminate_process_tree(proc)
                        return STATUS_TIMED_OUT, {
                            "reason": f"worker subprocess exceeded timeout {timeout_seconds}s"
                        }
                    time.sleep(SUBPROCESS_POLL_INTERVAL_SECONDS)

            out_bytes, out_truncated = _read_bounded_file(out_path)
            err_bytes, _ = _read_bounded_file(err_path, limit=4096)
            if emergency_latch.is_engaged():
                return STATUS_EMERGENCY_HALTED, {"reason": "emergency latch engaged before subprocess commit"}
            if cancel_event is not None and cancel_event.is_set():
                return STATUS_CANCELLED, {"reason": "cancel requested before subprocess commit"}
            if rc != 0:
                return STATUS_FAILED_CLOSED, {
                    "reason": f"worker subprocess exited with code {rc}: {err_bytes[:256].decode('utf-8', 'replace')}"
                }
            if out_truncated:
                return STATUS_FAILED_CLOSED, {
                    "reason": f"WORKER_OUTPUT_TOO_LARGE: stdout exceeded {MAX_WORKER_OUTPUT_BYTES} bytes"
                }
            if not out_bytes.strip():
                return STATUS_FAILED_CLOSED, {"reason": "worker subprocess produced empty stdout"}
            parsed = json.loads(out_bytes.decode("utf-8"), parse_constant=_reject_json_constant)
            if not isinstance(parsed, dict):
                return STATUS_FAILED_CLOSED, {"reason": "worker subprocess stdout must be a JSON object"}
            if parsed.get("status") == STATUS_CANCELLED:
                return STATUS_CANCELLED, parsed
            if parsed.get("status") == "FAILED":
                return STATUS_FAILED_CLOSED, parsed
            return STATUS_COMPLETED, parsed
    except (OSError, ValueError, TypeError, json.JSONDecodeError, subprocess.SubprocessError) as error:
        if proc is not None:
            _terminate_process_tree(proc)
        return STATUS_FAILED_CLOSED, {"reason": f"subprocess error: {error}"}
    except BaseException:
        if proc is not None:
            _terminate_process_tree(proc)
        raise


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

    if emergency_latch.is_engaged():
        return STATUS_EMERGENCY_HALTED, {"reason": "emergency latch engaged before worker commit"}
    if cancel_event is not None and cancel_event.is_set():
        return STATUS_CANCELLED, {"reason": "cancel requested before worker commit"}
    if "error" in box:
        return STATUS_FAILED_CLOSED, {"reason": str(box["error"])}
    result = box.get("result")
    if not isinstance(result, dict):
        return STATUS_FAILED_CLOSED, {"reason": "callable worker must return a dict"}
    if result.get("status") == STATUS_CANCELLED:
        return STATUS_CANCELLED, result
    if result.get("status") == "FAILED":
        return STATUS_FAILED_CLOSED, result
    return STATUS_COMPLETED, result


def _validate_worker_sessions(sessions: object) -> list[dict[str, Any]]:
    if not isinstance(sessions, list) or not sessions:
        raise SupervisorError("MISSING_WORKER_SESSIONS", "worker must return a non-empty sessions list")
    validated: list[dict[str, Any]] = []
    for idx, row in enumerate(sessions):
        if not isinstance(row, dict):
            raise SupervisorError("INVALID_SESSION_ROW", f"session row {idx} must be a dict")
        if not isinstance(row.get("date"), str) or not row["date"].strip():
            raise SupervisorError("INVALID_SESSION_ROW", f"session row {idx} missing valid date")
        if not _is_strict_int(row.get("net_p")):
            raise SupervisorError("INVALID_SESSION_ROW", f"session row {idx} net_p must be strict int")
        if type(row.get("flat")) is not bool:
            raise SupervisorError("INVALID_SESSION_ROW", f"session row {idx} flat must be strict bool")
        validated.append(row)
    return validated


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
    filename = "interrupted.json" if target_state == "INTERRUPTED" else "failure.json"
    marker = attempt_path / filename
    if not marker.exists():
        with suppress(OSError, ValueError):
            experiments.write_new(
                marker,
                {
                    "status": target_state,
                    "attempt_id": receipt.get("attempt_id"),
                    "experiment_id": receipt.get("experiment_id"),
                    "logical_trial_id": receipt.get("logical_trial_id"),
                    "candidate_sha256": receipt.get("candidate_sha256"),
                    "reason": reason[:512],
                    "execution_mode": "SIMULATION_ONLY",
                    "strategy_qualification": "UNQUALIFIED",
                },
            )
    with suppress(OSError, ValueError, KeyError):
        experiments.transition_attempt(attempt_path, target_state, reason=reason[:512])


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
    projection_out: Path | None = None,
    eligible_dataset_available: bool = False,
    independent_review_complete: bool = False,
) -> dict[str, Any]:
    validate_budget(budget)
    seen_job_ids: set[str] = set()
    for job in jobs:
        if job.job_id in seen_job_ids:
            raise SupervisorError("DUPLICATE_JOB_ID", f"duplicate job_id in batch: {job.job_id!r}")
        seen_job_ids.add(job.job_id)

    state_dir = Path(state_dir)
    registry = Path(registry).resolve()
    latch = emergency_latch if emergency_latch is not None else EmergencyControlLatch(state_dir)

    if latch.is_engaged():
        raise SupervisorError("EMERGENCY_LATCH_ENGAGED", "emergency latch is engaged; clear before running/resuming")

    with _acquire_run_locks(state_dir, registry):
        ledger = PreRegistrationLedger(state_dir)
        rej_log = RejectionLog(state_dir)

        ledger_check = ledger.verify_integrity()
        if not ledger_check["ok"]:
            raise SupervisorError("PREREG_LEDGER_INTEGRITY_FAILED", str(ledger_check["error"]))
        rej_check = rej_log.verify_integrity()
        if not rej_check["ok"]:
            raise SupervisorError("REJECTION_LOG_INTEGRITY_FAILED", str(rej_check["error"]))

        completed_job_ids: list[str] = []
        completed_prereg_ids: list[str] = []
        terminal_failed_job_ids: list[str] = []
        interrupted_attempts: dict[str, str] = {}
        outcomes: list[dict[str, Any]] = []
        iterations_executed = 0
        consecutive_failures = 0
        prior_elapsed = 0.0

        if is_resume:
            cp_check = verify_checkpoint_integrity(state_dir)
            if not cp_check["ok"]:
                raise SupervisorError("CHECKPOINT_INTEGRITY_FAILED", str(cp_check["error"]))
            cp = cp_check["checkpoint"]
            completed_job_ids = list(cp["completed_job_ids"])
            completed_prereg_ids = list(cp["completed_prereg_ids"])
            terminal_failed_job_ids = list(cp["terminal_failed_job_ids"])
            interrupted_attempts = dict(cp["interrupted_attempts"])
            outcomes = list(cp["outcomes"])
            iterations_executed = int(cp["iterations_executed"])
            consecutive_failures = int(cp["consecutive_failures"])
            prior_elapsed = float(cp["elapsed_wall_clock_seconds"])
            if registry.exists():
                experiments.recover_stale_attempts(registry)

        batch_start = time.monotonic()

        def total_elapsed() -> float:
            return prior_elapsed + (time.monotonic() - batch_start)

        completed_set = set(completed_job_ids)
        terminal_failed_set = set(terminal_failed_job_ids)

        # Verify completed jobs have not been mutated relative to immutable ledger.
        ledger_by_job = {e["job_id"]: e for e in ledger.read_entries()}
        for job in jobs:
            if job.job_id in completed_set:
                _validate_job_governance(job)
                splits = experiments.split_manifest(job.development, job.validation, job.holdout)
                exp_id = experiments.compute_experiment_id(job.spec, splits)
                fp = digest(_job_fingerprint_payload(job, exp_id))
                existing = ledger_by_job.get(job.job_id)
                if existing is None or existing.get("preregistration_id") != fp:
                    raise SupervisorError(
                        "PREREG_CONFLICT",
                        f"completed job_id {job.job_id!r} payload differs from ledger",
                    )

        remaining = [
            job for job in jobs if job.job_id not in completed_set and job.job_id not in terminal_failed_set
        ]
        final_status = STATUS_COMPLETED
        last_reason_codes: list[str] = []

        def emit_checkpoint(status: str, rem_ids: list[str]) -> dict[str, Any]:
            return _write_checkpoint(
                state_dir,
                status=status,
                completed_job_ids=completed_job_ids,
                completed_prereg_ids=completed_prereg_ids,
                remaining_job_ids=rem_ids,
                terminal_failed_job_ids=terminal_failed_job_ids,
                interrupted_attempts=interrupted_attempts,
                iterations_executed=iterations_executed,
                consecutive_failures=consecutive_failures,
                elapsed_wall_clock_seconds=total_elapsed(),
                outcomes=outcomes,
                last_reason_codes=last_reason_codes,
            )

        def publish_projection_now(*, final: bool) -> None:
            if projection_out is None:
                return
            publication_path = Path(state_dir) / "qualification_projection_publication.json"
            # Early returns are fail-closed: publish without authoritative
            # outcomes so every experiment is INSUFFICIENT_EVIDENCE, never a
            # partial QUALIFIED snapshot. The final block publishes the full
            # authoritative outcomes.
            active_outcomes = outcomes if final else None
            try:
                try:
                    from . import qualification_projection as _qproj
                except ImportError:
                    import qualification_projection as _qproj

                _qproj.publish_projection(
                    registry,
                    Path(projection_out),
                    publication_path=publication_path,
                    outcomes=active_outcomes,
                    eligible_dataset_available=eligible_dataset_available,
                    independent_review_complete=independent_review_complete,
                )
            except ImportError as exc:
                raise SupervisorError(
                    "QUALIFICATION_IMPORT_FAILED",
                    f"Unable to import qualification_projection: {exc}",
                ) from exc
            except Exception as exc:  # noqa: BLE001 - publisher failure is fail-closed
                try:
                    try:
                        from . import qualification_projection as _qproj
                    except ImportError:
                        import qualification_projection as _qproj

                    _qproj.archive_projection_failure(
                        Path(projection_out),
                        publication_path,
                        error=f"{type(exc).__name__}: {exc}",
                    )
                except Exception:  # noqa: BLE001,S110 - archive attempt is best-effort
                    pass

        for idx, job in enumerate(remaining):
            rest_ids = [j.job_id for j in remaining[idx + 1 :]]

            if latch.is_engaged():
                rej_log.append(
                    job_id=job.job_id,
                    preregistration_id=None,
                    attempt_id=None,
                    reason_codes=["EMERGENCY_HALTED"],
                    detail="emergency latch engaged before job start",
                    outcome=STATUS_EMERGENCY_HALTED,
                )
                last_reason_codes = ["EMERGENCY_HALTED"]
                publish_projection_now(final=False)
                return emit_checkpoint(STATUS_EMERGENCY_HALTED, [j.job_id for j in remaining[idx:]])

            if cancel_event is not None and cancel_event.is_set():
                rej_log.append(
                    job_id=job.job_id,
                    preregistration_id=None,
                    attempt_id=None,
                    reason_codes=["CANCELLED"],
                    detail="cancel requested before job start",
                    outcome=STATUS_CANCELLED,
                )
                last_reason_codes = ["CANCELLED"]
                publish_projection_now(final=False)
                return emit_checkpoint(STATUS_CANCELLED, [j.job_id for j in remaining[idx:]])

            if iterations_executed >= budget.max_iterations:
                rej_log.append(
                    job_id=job.job_id,
                    preregistration_id=None,
                    attempt_id=None,
                    reason_codes=["MAX_ITERATIONS_EXHAUSTED"],
                    detail=f"max_iterations={budget.max_iterations} exhausted",
                    outcome=STATUS_BUDGET_EXHAUSTED,
                )
                last_reason_codes = ["MAX_ITERATIONS_EXHAUSTED"]
                publish_projection_now(final=False)
                return emit_checkpoint(STATUS_BUDGET_EXHAUSTED, [j.job_id for j in remaining[idx:]])

            wall_remaining = float(budget.max_wall_clock_seconds) - total_elapsed()
            if wall_remaining <= 0.0:
                rej_log.append(
                    job_id=job.job_id,
                    preregistration_id=None,
                    attempt_id=None,
                    reason_codes=["WALL_CLOCK_BUDGET_EXHAUSTED"],
                    detail=f"wall clock budget {budget.max_wall_clock_seconds}s exhausted",
                    outcome=STATUS_BUDGET_EXHAUSTED,
                )
                last_reason_codes = ["WALL_CLOCK_BUDGET_EXHAUSTED"]
                publish_projection_now(final=False)
                return emit_checkpoint(STATUS_BUDGET_EXHAUSTED, [j.job_id for j in remaining[idx:]])

            if consecutive_failures >= budget.max_consecutive_failures:
                rej_log.append(
                    job_id=job.job_id,
                    preregistration_id=None,
                    attempt_id=None,
                    reason_codes=["MAX_CONSECUTIVE_FAILURES_EXHAUSTED"],
                    detail=f"max_consecutive_failures={budget.max_consecutive_failures} exhausted",
                    outcome=STATUS_BUDGET_EXHAUSTED,
                )
                last_reason_codes = ["MAX_CONSECUTIVE_FAILURES_EXHAUSTED"]
                publish_projection_now(final=False)
                return emit_checkpoint(STATUS_BUDGET_EXHAUSTED, [j.job_id for j in remaining[idx:]])

            effective_timeout = min(float(budget.per_job_timeout_seconds), wall_remaining)
            prereg_entry: dict[str, Any] | None = None
            attempt_path: Path | None = None
            attempt_id: str | None = None
            retry_parent_id = job.parent_attempt_id or interrupted_attempts.get(job.job_id)

            try:
                _validate_job_governance(job)
                experiments.validate_spec(job.spec)
                splits = experiments.split_manifest(job.development, job.validation, job.holdout)
                exp_id = experiments.compute_experiment_id(job.spec, splits)

                # Pre-flight holdout prerequisite check BEFORE burning a family trial slot.
                # Match experiments.register_experiment()'s exact identity schema (incl. "method").
                if job.stage == "holdout":
                    _, eng_hash, code_hashes = experiments._resolve_engine_and_code(engine_path, code_files)
                    cand_hash = digest(
                        {
                            "spec": job.spec,
                            "splits": splits,
                            "engine_sha256": eng_hash,
                            "code_sha256": code_hashes,
                            "bootstrap": {
                                "seed": experiments.BOOTSTRAP_SEED,
                                "resamples": experiments.BOOTSTRAP_RESAMPLES,
                            },
                            "method": "frozen-development-by-complete-session",
                        }
                    )
                    holdout_hashes = {row["sha256"] for row in splits["holdout"]}
                    experiments._check_prior_holdout_and_validation(
                        registry, "holdout", cand_hash, holdout_hashes
                    )

                prereg_entry = ledger.register(job, experiment_id=exp_id, budget=budget)

                attempt_path = experiments.register_experiment(
                    job.spec,
                    job.development,
                    job.validation,
                    job.holdout,
                    registry,
                    job.stage,
                    parent_attempt_id=retry_parent_id,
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
                terminal_failed_job_ids.append(job.job_id)
                iterations_executed += 1
                consecutive_failures += 1
                last_reason_codes = [code]
                if consecutive_failures >= budget.max_consecutive_failures:
                    rej_log.append(
                        job_id=job.job_id,
                        preregistration_id=prereg_entry["preregistration_id"] if prereg_entry else None,
                        attempt_id=attempt_id,
                        reason_codes=["MAX_CONSECUTIVE_FAILURES_EXHAUSTED"],
                        detail=f"max_consecutive_failures={budget.max_consecutive_failures} exhausted",
                        outcome=STATUS_BUDGET_EXHAUSTED,
                    )
                    last_reason_codes = ["MAX_CONSECUTIVE_FAILURES_EXHAUSTED"]
                    publish_projection_now(final=False)
                    return emit_checkpoint(STATUS_BUDGET_EXHAUSTED, rest_ids)
                emit_checkpoint(STATUS_RUNNING, rest_ids)
                continue

            assert prereg_entry is not None and attempt_path is not None and attempt_id is not None

            early_checkpoint: dict[str, Any] | None = None
            try:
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
                        is_operator_halt = worker_status in (STATUS_CANCELLED, STATUS_EMERGENCY_HALTED)
                        term_state = "INTERRUPTED" if (
                            is_operator_halt or worker_status == STATUS_TIMED_OUT
                        ) else "FAILED"
                        wall_exhausted_during_worker = (
                            worker_status == STATUS_TIMED_OUT
                            and total_elapsed() >= float(budget.max_wall_clock_seconds)
                        )
                        if wall_exhausted_during_worker:
                            reason_code = "WALL_CLOCK_BUDGET_EXHAUSTED"
                            ckpt_status = STATUS_BUDGET_EXHAUSTED
                        else:
                            reason_code = (
                                "WORKER_TIMEOUT" if worker_status == STATUS_TIMED_OUT else worker_status
                            )
                            ckpt_status = worker_status
                        detail = str(worker_payload.get("reason", ckpt_status))
                        _mark_attempt_terminal_failure(attempt_path, target_state=term_state, reason=detail)
                        rej_log.append(
                            job_id=job.job_id,
                            preregistration_id=prereg_entry["preregistration_id"],
                            attempt_id=attempt_id,
                            reason_codes=[reason_code],
                            detail=detail,
                            outcome=ckpt_status,
                        )
                        last_reason_codes = [reason_code]

                        if term_state == "INTERRUPTED":
                            interrupted_attempts[job.job_id] = attempt_id
                            if not is_operator_halt:
                                iterations_executed += 1
                                consecutive_failures += 1
                            early_checkpoint = emit_checkpoint(
                                ckpt_status, [job.job_id, *rest_ids]
                            )
                        else:
                            interrupted_attempts.pop(job.job_id, None)
                            terminal_failed_job_ids.append(job.job_id)
                            iterations_executed += 1
                            consecutive_failures += 1
                            if consecutive_failures >= budget.max_consecutive_failures:
                                last_reason_codes = ["MAX_CONSECUTIVE_FAILURES_EXHAUSTED"]
                                rej_log.append(
                                    job_id=job.job_id,
                                    preregistration_id=prereg_entry["preregistration_id"],
                                    attempt_id=attempt_id,
                                    reason_codes=last_reason_codes,
                                    detail=f"max_consecutive_failures={budget.max_consecutive_failures} exhausted",
                                    outcome=STATUS_BUDGET_EXHAUSTED,
                                )
                                early_checkpoint = emit_checkpoint(STATUS_BUDGET_EXHAUSTED, rest_ids)
                            else:
                                emit_checkpoint(STATUS_RUNNING, rest_ids)
                    else:
                        # Worker completed: validate sessions strictly, check drift & integrity,
                        # run V6-18 qualification BEFORE committing V6-17 terminal state.
                        qkw = dict(job.qualification_kwargs)
                        if job.worker_cmd is not None or job.worker_fn is not None:
                            if "sessions" not in worker_payload:
                                raise SupervisorError(
                                    "MISSING_WORKER_SESSIONS",
                                    "configured worker returned no 'sessions' field",
                                )
                            sessions = _validate_worker_sessions(worker_payload["sessions"])
                        else:
                            sessions = _validate_worker_sessions(qkw.get("sessions"))

                        worker_engine_sha = worker_payload.get("engine_sha256")
                        if worker_engine_sha is not None and worker_engine_sha != expected_engine_sha:
                            raise SupervisorError(
                                "DRIFT_DETECTED", "worker reported mismatched engine_sha256"
                            )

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

                        integrity_pre = experiments.verify_manifest_integrity(
                            attempt_path,
                            development=job.development,
                            validation=job.validation,
                            holdout=job.holdout,
                            engine_path=engine_path,
                            code_files=code_files,
                        )
                        if not integrity_pre["ok"] or integrity_pre["status"] != "VALID":
                            raise SupervisorError(
                                "DRIFT_DETECTED",
                                f"pre-qualification integrity check failed: {integrity_pre['issues']}",
                            )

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

                        qual_wall_rem = float(budget.max_wall_clock_seconds) - total_elapsed()
                        if qual_wall_rem <= 0.0:
                            _mark_attempt_terminal_failure(
                                attempt_path,
                                target_state="INTERRUPTED",
                                reason="wall clock budget exhausted before qualification",
                            )
                            interrupted_attempts[job.job_id] = attempt_id
                            last_reason_codes = ["WALL_CLOCK_BUDGET_EXHAUSTED"]
                            rej_log.append(
                                job_id=job.job_id,
                                preregistration_id=prereg_entry["preregistration_id"],
                                attempt_id=attempt_id,
                                reason_codes=last_reason_codes,
                                detail="wall clock budget exhausted before qualification",
                                outcome=STATUS_BUDGET_EXHAUSTED,
                            )
                            early_checkpoint = emit_checkpoint(
                                STATUS_BUDGET_EXHAUSTED, [job.job_id, *rest_ids]
                            )
                        elif latch.is_engaged():
                            _mark_attempt_terminal_failure(
                                attempt_path,
                                target_state="INTERRUPTED",
                                reason="emergency latch engaged before qualification",
                            )
                            interrupted_attempts[job.job_id] = attempt_id
                            last_reason_codes = ["EMERGENCY_HALTED"]
                            rej_log.append(
                                job_id=job.job_id,
                                preregistration_id=prereg_entry["preregistration_id"],
                                attempt_id=attempt_id,
                                reason_codes=last_reason_codes,
                                detail="emergency latch engaged before qualification",
                                outcome=STATUS_EMERGENCY_HALTED,
                            )
                            early_checkpoint = emit_checkpoint(
                                STATUS_EMERGENCY_HALTED, [job.job_id, *rest_ids]
                            )
                        elif cancel_event is not None and cancel_event.is_set():
                            _mark_attempt_terminal_failure(
                                attempt_path,
                                target_state="INTERRUPTED",
                                reason="cancel requested before qualification",
                            )
                            interrupted_attempts[job.job_id] = attempt_id
                            last_reason_codes = ["CANCELLED"]
                            rej_log.append(
                                job_id=job.job_id,
                                preregistration_id=prereg_entry["preregistration_id"],
                                attempt_id=attempt_id,
                                reason_codes=last_reason_codes,
                                detail="cancel requested before qualification",
                                outcome=STATUS_CANCELLED,
                            )
                            early_checkpoint = emit_checkpoint(
                                STATUS_CANCELLED, [job.job_id, *rest_ids]
                            )
                        else:
                            q_kwargs = dict(qkw)
                            q_kwargs["sessions"] = sessions
                            q_kwargs["development"] = job.development
                            q_kwargs["validation"] = job.validation
                            q_kwargs["holdout"] = job.holdout
                            q_kwargs["engine_path"] = engine_path
                            q_kwargs["code_files"] = code_files
                            q_kwargs["allow_precommit_running"] = True
                            q_kwargs["math_timeout_seconds"] = min(
                                float(budget.per_job_timeout_seconds), qual_wall_rem
                            )
                            base_runner = q_kwargs.get("math_runner", math_runner)
                            if base_runner is None:
                                _math_to = q_kwargs["math_timeout_seconds"]
                                _eng = engine_path

                                def _default_guarded_runner(
                                    cmds: list[str],
                                    _timeout: float = _math_to,
                                    _executable: Path | None = _eng,
                                ) -> list[dict[str, object]]:
                                    if latch.is_engaged():
                                        raise SupervisorError(
                                            "EMERGENCY_HALTED",
                                            "emergency latch engaged before math evaluation",
                                        )
                                    res = qual.run_math_eval_batch(
                                        cmds, executable=_executable, timeout_seconds=_timeout
                                    )
                                    if latch.is_engaged():
                                        raise SupervisorError(
                                            "EMERGENCY_HALTED",
                                            "emergency latch engaged during math evaluation",
                                        )
                                    return res

                                q_kwargs["math_runner"] = _default_guarded_runner
                            else:
                                def _guarded_runner(
                                    cmds: list[str],
                                    _inner=base_runner,
                                ) -> list[dict[str, object]]:
                                    if latch.is_engaged():
                                        raise SupervisorError(
                                            "EMERGENCY_HALTED",
                                            "emergency latch engaged before math evaluation",
                                        )
                                    res = _inner(cmds)
                                    if latch.is_engaged():
                                        raise SupervisorError(
                                            "EMERGENCY_HALTED",
                                            "emergency latch engaged during math evaluation",
                                        )
                                    return res

                                q_kwargs["math_runner"] = _guarded_runner

                            q_result = qual.qualify_experiment(attempt_path, registry, **q_kwargs)

                            if latch.is_engaged():
                                _mark_attempt_terminal_failure(
                                    attempt_path,
                                    target_state="INTERRUPTED",
                                    reason="emergency latch engaged before terminal commit",
                                )
                                interrupted_attempts[job.job_id] = attempt_id
                                last_reason_codes = ["EMERGENCY_HALTED"]
                                rej_log.append(
                                    job_id=job.job_id,
                                    preregistration_id=prereg_entry["preregistration_id"],
                                    attempt_id=attempt_id,
                                    reason_codes=last_reason_codes,
                                    detail="emergency latch engaged before terminal commit",
                                    outcome=STATUS_EMERGENCY_HALTED,
                                )
                                early_checkpoint = emit_checkpoint(
                                    STATUS_EMERGENCY_HALTED, [job.job_id, *rest_ids]
                                )
                            elif cancel_event is not None and cancel_event.is_set():
                                _mark_attempt_terminal_failure(
                                    attempt_path,
                                    target_state="INTERRUPTED",
                                    reason="cancel requested before terminal commit",
                                )
                                interrupted_attempts[job.job_id] = attempt_id
                                last_reason_codes = ["CANCELLED"]
                                rej_log.append(
                                    job_id=job.job_id,
                                    preregistration_id=prereg_entry["preregistration_id"],
                                    attempt_id=attempt_id,
                                    reason_codes=last_reason_codes,
                                    detail="cancel requested before terminal commit",
                                    outcome=STATUS_CANCELLED,
                                )
                                early_checkpoint = emit_checkpoint(
                                    STATUS_CANCELLED, [job.job_id, *rest_ids]
                                )
                            else:
                                q_outcome = str(q_result.get("outcome", qual.OUTCOME_INVALID_EXPERIMENT))
                                q_reasons = list(q_result.get("failed_checks", []))
                                commit_state = (
                                    "COMPLETED" if q_outcome == qual.OUTCOME_QUALIFIED else "REJECTED"
                                )
                                result_payload = {
                                    "status": commit_state,
                                    "attempt_id": attempt_id,
                                    "experiment_id": prereg_entry["experiment_id"],
                                    "logical_trial_id": manifest["logical_trial_id"],
                                    "candidate_sha256": manifest["candidate_sha256"],
                                    "session_log_sha256": experiments.file_sha256(attempt_path / "sessions.jsonl"),
                                    "report": {
                                        "mode": "SIMULATION_ONLY",
                                        "strategy_qualification": "UNQUALIFIED",
                                        "totals": {
                                            "agents": {"net_p": sum(s["net_p"] for s in sessions)},
                                            "baseline": {"net_p": 0},
                                        },
                                        "sessions": logged_rows,
                                        "engine_sha256": expected_engine_sha,
                                    },
                                    "execution_mode": "SIMULATION_ONLY",
                                    "strategy_qualification": "UNQUALIFIED",
                                }
                                experiments.write_new(attempt_path / "result.json", result_payload)
                                experiments.transition_attempt(
                                    attempt_path,
                                    commit_state,
                                    reason=f"supervisor_qualification_{q_outcome}",
                                )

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
                                interrupted_attempts.pop(job.job_id, None)

                                if q_outcome == qual.OUTCOME_QUALIFIED:
                                    completed_job_ids.append(job.job_id)
                                    completed_prereg_ids.append(prereg_entry["preregistration_id"])
                                    consecutive_failures = 0
                                    last_reason_codes = []
                                else:
                                    terminal_failed_job_ids.append(job.job_id)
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
                                    if consecutive_failures >= budget.max_consecutive_failures:
                                        last_reason_codes = ["MAX_CONSECUTIVE_FAILURES_EXHAUSTED"]
                                        rej_log.append(
                                            job_id=job.job_id,
                                            preregistration_id=prereg_entry["preregistration_id"],
                                            attempt_id=attempt_id,
                                            reason_codes=last_reason_codes,
                                            detail=(
                                                f"max_consecutive_failures="
                                                f"{budget.max_consecutive_failures} exhausted"
                                            ),
                                            outcome=STATUS_BUDGET_EXHAUSTED,
                                        )
                                        early_checkpoint = emit_checkpoint(STATUS_BUDGET_EXHAUSTED, rest_ids)

                                if early_checkpoint is None:
                                    emit_checkpoint(STATUS_RUNNING, rest_ids)
            except Exception as error:  # noqa: BLE001 - fail-closed execution/qualification boundary
                if isinstance(error, SupervisorError) and error.reason_code == "EMERGENCY_HALTED":
                    _mark_attempt_terminal_failure(
                        attempt_path, target_state="INTERRUPTED", reason=str(error)
                    )
                    interrupted_attempts[job.job_id] = attempt_id
                    last_reason_codes = ["EMERGENCY_HALTED"]
                    rej_log.append(
                        job_id=job.job_id,
                        preregistration_id=prereg_entry["preregistration_id"],
                        attempt_id=attempt_id,
                        reason_codes=last_reason_codes,
                        detail=str(error),
                        outcome=STATUS_EMERGENCY_HALTED,
                    )
                    publish_projection_now(final=False)
                    return emit_checkpoint(STATUS_EMERGENCY_HALTED, [job.job_id, *rest_ids])
                code = error.reason_code if isinstance(error, SupervisorError) else "QUALIFICATION_EXCEPTION"
                _mark_attempt_terminal_failure(attempt_path, target_state="FAILED", reason=str(error))
                interrupted_attempts.pop(job.job_id, None)
                rej_log.append(
                    job_id=job.job_id,
                    preregistration_id=prereg_entry["preregistration_id"],
                    attempt_id=attempt_id,
                    reason_codes=[code],
                    detail=str(error),
                    outcome=STATUS_FAILED_CLOSED,
                )
                terminal_failed_job_ids.append(job.job_id)
                iterations_executed += 1
                consecutive_failures += 1
                last_reason_codes = [code]
                if consecutive_failures >= budget.max_consecutive_failures:
                    last_reason_codes = ["MAX_CONSECUTIVE_FAILURES_EXHAUSTED"]
                    rej_log.append(
                        job_id=job.job_id,
                        preregistration_id=prereg_entry["preregistration_id"],
                        attempt_id=attempt_id,
                        reason_codes=last_reason_codes,
                        detail=f"max_consecutive_failures={budget.max_consecutive_failures} exhausted",
                        outcome=STATUS_BUDGET_EXHAUSTED,
                    )
                    publish_projection_now(final=False)
                    return emit_checkpoint(STATUS_BUDGET_EXHAUSTED, rest_ids)
                emit_checkpoint(STATUS_RUNNING, rest_ids)
                continue

            if early_checkpoint is not None:
                publish_projection_now(final=False)
                return early_checkpoint

            # Enforce wall-clock budget promptly after every completed job too.
            if total_elapsed() >= float(budget.max_wall_clock_seconds) and rest_ids:
                rej_log.append(
                    job_id=rest_ids[0],
                    preregistration_id=None,
                    attempt_id=None,
                    reason_codes=["WALL_CLOCK_BUDGET_EXHAUSTED"],
                    detail=f"wall clock budget {budget.max_wall_clock_seconds}s exhausted",
                    outcome=STATUS_BUDGET_EXHAUSTED,
                )
                last_reason_codes = ["WALL_CLOCK_BUDGET_EXHAUSTED"]
                publish_projection_now(final=False)
                return emit_checkpoint(STATUS_BUDGET_EXHAUSTED, rest_ids)

        if latch.is_engaged():
            final_status = STATUS_EMERGENCY_HALTED
            last_reason_codes = ["EMERGENCY_HALTED"]
        elif cancel_event is not None and cancel_event.is_set():
            final_status = STATUS_CANCELLED
            last_reason_codes = ["CANCELLED"]
        elif terminal_failed_job_ids:
            final_status = STATUS_FAILED_CLOSED

        publish_projection_now(final=True)

        return emit_checkpoint(final_status, [])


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
    projection_out: Path | None = None,
    eligible_dataset_available: bool = False,
    independent_review_complete: bool = False,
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
        projection_out=projection_out,
        eligible_dataset_available=eligible_dataset_available,
        independent_review_complete=independent_review_complete,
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
    projection_out: Path | None = None,
    eligible_dataset_available: bool = False,
    independent_review_complete: bool = False,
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
        projection_out=projection_out,
        eligible_dataset_available=eligible_dataset_available,
        independent_review_complete=independent_review_complete,
    )


__all__ = [
    "ALLOWED_PROVIDERS_MODE",
    "ALLOWED_RESEARCH_ROLES",
    "CHECKPOINT_FILENAME",
    "EMERGENCY_LATCH_FILENAME",
    "GENESIS_HASH",
    "MAX_WORKER_OUTPUT_BYTES",
    "PREREG_LEDGER_FILENAME",
    "REGISTRY_SUPERVISOR_LOCK_FILENAME",
    "REJECTION_LOG_FILENAME",
    "STATUS_BUDGET_EXHAUSTED",
    "STATUS_CANCELLED",
    "STATUS_COMPLETED",
    "STATUS_EMERGENCY_HALTED",
    "STATUS_FAILED_CLOSED",
    "STATUS_RUNNING",
    "STATUS_TIMED_OUT",
    "SUPERVISOR_LOCK_FILENAME",
    "SUPERVISOR_SCHEMA_VERSION",
    "VALID_CHECKPOINT_STATUSES",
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
