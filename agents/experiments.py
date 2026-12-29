"""Register an immutable candidate before isolated validation or sealed holdout.

The original lab remains the fixed compatibility comparator, not a market-aware
execution engine. Every result remains unqualified until independent review.
Schema v2 (V6-17) adds preregistered experiment provenance, canonical
experiment/trial/attempt separation, history-derived trial counters, an explicit
hash-chained lifecycle state machine with lock-protected stale recovery, and
manifest/artifact/drift integrity verification while preserving full schema v1
compatibility.
"""

import argparse
import datetime as dt
import hashlib
import json
import math
import os
import shutil
import uuid
from contextlib import contextmanager
from dataclasses import dataclass
from pathlib import Path

from evaluate import (
    BOOTSTRAP_RESAMPLES,
    BOOTSTRAP_SEED,
    evaluate,
    file_sha256,
    manifest,
    prebuilt_agent,
    require,
)

ROOT = Path(__file__).resolve().parent.parent
MAX_SPEC_BYTES = 16384
MAX_REGISTRY_ATTEMPTS = 2000
MAX_LIFECYCLE_BYTES = 1024 * 1024
DEFAULT_CODE_FILES = (
    "agents/evaluate.py",
    "agents/experiments.py",
    "lab/src/agents.rs",
    "lab/src/lib.rs",
    "lab/src/bin/agents.rs",
)
REQUIRED_TEXT = (
    "candidate_id",
    "instrument_id",
    "asset_class",
    "currency",
    "data_classification",
    "decoder_version",
    "clock_precision",
    "sequence_capability",
    "fee_policy",
    "matcher_assumptions",
    "model_version",
    "quality_omissions",
    "session_completeness",
    "session_calendar_version",
)
SCHEMA_V2_CALIBRATION_PROFILES = ("BASELINE", "CONSERVATIVE", "STRESSED")
SCHEMA_V2_DATA_FIDELITY = ("SYNTHETIC", "TOP_OF_BOOK", "L2_DEPTH")
LIFECYCLE_STATES = (
    "REGISTERED",
    "RUNNING",
    "COMPLETED",
    "FAILED",
    "INTERRUPTED",
    "CANCELLED",
    "REJECTED",
)
TERMINAL_STATES = ("COMPLETED", "FAILED", "INTERRUPTED", "CANCELLED", "REJECTED")
ALLOWED_TRANSITIONS = {
    "REGISTERED": ("RUNNING", "CANCELLED"),
    "RUNNING": ("COMPLETED", "FAILED", "INTERRUPTED", "CANCELLED", "REJECTED"),
    "COMPLETED": (),
    "FAILED": (),
    "INTERRUPTED": (),
    "CANCELLED": (),
    "REJECTED": (),
}
RETRYABLE_STATES = ("FAILED", "INTERRUPTED")
GENESIS_HASH = "0" * 64


def _reject_json_constant(token):
    raise ValueError(f"non-finite JSON constant: {token}")


def read_json(path, limit):
    with path.open("rb") as stream:
        contents = stream.read(limit + 1)
    require(len(contents) <= limit, "manifest exceeds byte bound")
    value = json.loads(contents, parse_constant=_reject_json_constant)
    require(isinstance(value, dict), "manifest must be an object")
    return value


def canonical(value):
    return json.dumps(
        value, sort_keys=True, separators=(",", ":"), ensure_ascii=False, allow_nan=False
    ).encode("utf8")


def digest(value):
    return hashlib.sha256(canonical(value)).hexdigest()


def write_new(path, value):
    with path.open("xb") as stream:
        stream.write(canonical(value) + b"\n")
        stream.flush()
        os.fsync(stream.fileno())


def hex_digest(value):
    return (
        isinstance(value, str)
        and len(value) == 64
        and all(char in "0123456789abcdef" for char in value)
    )


def _is_git_sha(value):
    return (
        isinstance(value, str)
        and len(value) == 40
        and all(char in "0123456789abcdef" for char in value)
    )


def _validate_finite_json(value, field):
    if value is None or isinstance(value, (bool, str, int)):
        return
    if isinstance(value, float):
        require(math.isfinite(value), f"non-finite float in {field}")
        return
    if isinstance(value, list):
        for item in value:
            _validate_finite_json(item, field)
        return
    if isinstance(value, dict):
        for k, v in value.items():
            require(isinstance(k, str) and bool(k), f"invalid key in {field}")
            _validate_finite_json(v, f"{field}.{k}")
        return
    require(False, f"unsupported value type in {field}")


def _validate_common_spec(spec):
    for key in REQUIRED_TEXT:
        require(
            isinstance(spec.get(key), str) and 0 < len(spec[key]) <= 1024,
            f"missing/invalid {key}",
        )
    require(
        spec["asset_class"] == "NSE_CASH_EQUITY" and spec["currency"] == "INR",
        "unsupported research profile",
    )
    require(
        spec["data_classification"] == "TOP_OF_BOOK",
        "six-column evaluator requires top-of-book classification",
    )
    require(
        spec["clock_precision"] == "REPORTED_MILLISECONDS",
        "CSV clock precision must remain reported milliseconds",
    )
    require(
        spec["sequence_capability"] == "UNAVAILABLE",
        "six-column CSV does not carry source sequence",
    )
    require(
        type(spec.get("tick_p")) is int and 1 <= spec["tick_p"] <= 10000, "invalid tick"
    )
    require(
        type(spec.get("lot_size_shares")) is int
        and spec["lot_size_shares"] == 1
        and type(spec.get("price_scale")) is int
        and spec["price_scale"] == 100,
        "unsupported price/lot domain",
    )
    permissions = spec.get("permission")
    require(isinstance(permissions, dict), "permission provenance required")
    require(
        permissions.get("classification") in ("SYNTHETIC", "PRIVATE_AUTHORIZED"),
        "unsupported permission classification",
    )
    require(
        permissions.get("allowed_use") == "PRIVATE_OFFLINE_RESEARCH",
        "dataset not declared eligible for private research",
    )
    require(
        isinstance(permissions.get("source"), str) and bool(permissions["source"]),
        "dataset source required",
    )
    require(
        hex_digest(permissions.get("terms_sha256")), "terms snapshot SHA-256 required"
    )


def validate_spec(spec):
    require(isinstance(spec, dict), "spec must be an object")
    schema = spec.get("schema")
    require(type(schema) is int and schema in (1, 2), "unsupported experiment schema")
    _validate_common_spec(spec)
    if schema == 1:
        return
    # Schema v2 (V6-17) strict preregistration & SIMULATION_ONLY checks.
    require(
        spec.get("execution_mode") == "SIMULATION_ONLY",
        "only SIMULATION_ONLY execution mode is permitted",
    )
    for key in ("hypothesis", "strategy_id", "strategy_version"):
        require(
            isinstance(spec.get(key), str) and 0 < len(spec[key].strip()) <= 2048,
            f"missing/invalid {key}",
        )
    require(
        spec.get("calibration_profile") in SCHEMA_V2_CALIBRATION_PROFILES,
        "invalid calibration_profile",
    )
    require(
        spec.get("data_fidelity") in SCHEMA_V2_DATA_FIDELITY,
        "invalid data_fidelity",
    )
    require(_is_git_sha(spec.get("git_revision")), "invalid git_revision SHA-1")
    for mapping_key in ("validated_params", "cost_assumptions", "evaluation_criteria"):
        mapping = spec.get(mapping_key)
        require(isinstance(mapping, dict) and bool(mapping), f"missing/invalid {mapping_key}")
        _validate_finite_json(mapping, mapping_key)
    schedule = spec.get("seed_schedule")
    require(isinstance(schedule, dict), "missing/invalid seed_schedule")
    master_seed = schedule.get("master_seed")
    require(
        type(master_seed) is int and 0 <= master_seed < 2**64,
        "invalid seed_schedule.master_seed",
    )
    purposes = schedule.get("purposes")
    require(
        isinstance(purposes, list)
        and bool(purposes)
        and all(isinstance(p, str) and bool(p.strip()) for p in purposes)
        and len(set(purposes)) == len(purposes),
        "invalid seed_schedule.purposes",
    )


def compute_experiment_id(spec, splits):
    """Canonical SHA-256 over the material preregistered experiment definition."""
    validate_spec(spec)
    if spec["schema"] == 1:
        payload = {"schema": 1, "spec": spec, "splits": splits}
    else:
        payload = {
            "schema": 2,
            "hypothesis": spec["hypothesis"],
            "strategy_id": spec["strategy_id"],
            "strategy_version": spec["strategy_version"],
            "validated_params": spec["validated_params"],
            "calibration_profile": spec["calibration_profile"],
            "cost_assumptions": spec["cost_assumptions"],
            "data_fidelity": spec["data_fidelity"],
            "evaluation_criteria": spec["evaluation_criteria"],
            "seed_schedule": spec["seed_schedule"],
            "execution_mode": spec["execution_mode"],
            "git_revision": spec["git_revision"],
            "candidate_id": spec["candidate_id"],
            "instrument_id": spec["instrument_id"],
            "asset_class": spec["asset_class"],
            "currency": spec["currency"],
            "data_classification": spec["data_classification"],
            "decoder_version": spec["decoder_version"],
            "clock_precision": spec["clock_precision"],
            "sequence_capability": spec["sequence_capability"],
            "fee_policy": spec["fee_policy"],
            "matcher_assumptions": spec["matcher_assumptions"],
            "model_version": spec["model_version"],
            "quality_omissions": spec["quality_omissions"],
            "session_completeness": spec["session_completeness"],
            "session_calendar_version": spec["session_calendar_version"],
            "tick_p": spec["tick_p"],
            "lot_size_shares": spec["lot_size_shares"],
            "price_scale": spec["price_scale"],
            "splits": splits,
        }
    return digest(payload)


def derive_seed(master_seed, experiment_id, logical_trial_index, purpose):
    """Deterministically derive an unsigned 64-bit seed."""
    require(
        type(master_seed) is int and 0 <= master_seed < 2**64,
        "invalid master_seed",
    )
    require(hex_digest(experiment_id), "invalid experiment_id")
    require(
        type(logical_trial_index) is int and logical_trial_index >= 0,
        "invalid logical_trial_index",
    )
    require(isinstance(purpose, str) and bool(purpose.strip()), "invalid seed purpose")
    h = digest(
        {
            "master_seed": master_seed,
            "experiment_id": experiment_id,
            "logical_trial_index": logical_trial_index,
            "purpose": purpose,
        }
    )
    return int(h[:16], 16)


def split_manifest(development, validation, holdout):
    splits = {
        name: manifest(path)
        for name, path in [
            ("development", development),
            ("validation", validation),
            ("holdout", holdout),
        ]
    }
    require(
        splits["development"][-1][1] < splits["validation"][0][1] < splits["holdout"][0][1],
        "chronological split overlap",
    )
    require(
        splits["validation"][-1][1] < splits["holdout"][0][1],
        "validation overlaps holdout",
    )
    hashes = set()
    output = {}
    for name, rows in splits.items():
        entries = []
        for _, date, sha in rows:
            require(sha not in hashes, "duplicate session content across splits")
            hashes.add(sha)
            entries.append({"date": date.isoformat(), "sha256": sha})
        output[name] = entries
    return output


def registered_attempts(registry):
    for count, path in enumerate(sorted(registry.glob("attempt-*"))):
        require(count < MAX_REGISTRY_ATTEMPTS, "experiment registry exceeds bound")
        require(path.is_dir() and not path.is_symlink(), "invalid registry attempt path")
        yield path, read_json(path / "manifest.json", 2 * 1024 * 1024)


@contextmanager
def _nonblocking_file_lock(lock_path):
    with lock_path.open("a+b") as handle:
        handle.seek(0, os.SEEK_END)
        if handle.tell() == 0:
            handle.write(b"0")
            handle.flush()
        handle.seek(0)
        if os.name == "nt":
            import msvcrt

            msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl

            fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        try:
            yield
        finally:
            handle.seek(0)
            if os.name == "nt":
                msvcrt.locking(handle.fileno(), msvcrt.LK_UNLCK, 1)
            else:
                fcntl.flock(handle.fileno(), fcntl.LOCK_UN)


@contextmanager
def registry_guard(registry):
    # OS-backed nonblocking advisory lock. A crashed process does not leave a
    # live lock; only the manifest entries persist. Hold through registration.
    with _nonblocking_file_lock(Path(registry) / ".registration.lock"):
        yield


@contextmanager
def attempt_run_lock(attempt_path):
    # Per-attempt OS advisory lock held while an attempt is actively executing.
    with _nonblocking_file_lock(Path(attempt_path) / ".running.lock"):
        yield


def is_attempt_lock_held(attempt_path):
    lock_path = Path(attempt_path) / ".running.lock"
    if not lock_path.is_file():
        return False
    try:
        with attempt_run_lock(attempt_path):
            return False
    except OSError:
        return True


def _utc_now():
    return dt.datetime.now(dt.UTC).isoformat()


def _append_lifecycle_event(attempt_path, state, prev_state, prev_hash, seq, reason=None, metadata=None):
    event = {
        "seq": seq,
        "state": state,
        "prev_state": prev_state,
        "prev_sha256": prev_hash,
        "timestamp_utc": _utc_now(),
        "reason": reason,
        "metadata": metadata or {},
    }
    event["event_sha256"] = digest(event)
    log_path = Path(attempt_path) / "lifecycle.jsonl"
    mode = "xb" if seq == 0 else "ab"
    with log_path.open(mode) as stream:
        stream.write(canonical(event) + b"\n")
        stream.flush()
        os.fsync(stream.fileno())
    return event


def read_lifecycle(attempt_path):
    log_path = Path(attempt_path) / "lifecycle.jsonl"
    require(log_path.is_file(), "missing lifecycle.jsonl")
    with log_path.open("rb") as stream:
        raw = stream.read(MAX_LIFECYCLE_BYTES + 1)
    require(len(raw) <= MAX_LIFECYCLE_BYTES, "lifecycle.jsonl exceeds byte bound")
    lines = [line for line in raw.splitlines() if line]
    require(bool(lines), "empty lifecycle.jsonl")
    events = []
    expected_prev_hash = GENESIS_HASH
    prev_state = None
    for idx, line in enumerate(lines):
        event = json.loads(line, parse_constant=_reject_json_constant)
        require(isinstance(event, dict), "lifecycle event must be an object")
        recorded_hash = event.get("event_sha256")
        require(hex_digest(recorded_hash), "invalid lifecycle event_sha256")
        body = {k: v for k, v in event.items() if k != "event_sha256"}
        require(digest(body) == recorded_hash, "lifecycle hash chain tampered")
        require(type(event.get("seq")) is int and event.get("seq") == idx, "lifecycle seq mismatch")
        require(event.get("prev_sha256") == expected_prev_hash, "lifecycle prev_sha256 mismatch")
        state = event.get("state")
        require(state in LIFECYCLE_STATES, f"invalid lifecycle state {state!r}")
        if idx == 0:
            require(state == "REGISTERED" and event.get("prev_state") is None, "invalid genesis lifecycle event")
        else:
            require(event.get("prev_state") == prev_state, "lifecycle prev_state mismatch")
            require(
                state in ALLOWED_TRANSITIONS.get(prev_state, ()),
                f"invalid transition {prev_state} -> {state}",
            )
        events.append(event)
        expected_prev_hash = recorded_hash
        prev_state = state
    return events


def get_attempt_state(attempt_path):
    attempt_path = Path(attempt_path)
    if (attempt_path / "lifecycle.jsonl").is_file():
        return read_lifecycle(attempt_path)[-1]["state"]
    if (attempt_path / "result.json").is_file():
        return "LEGACY_COMPLETED"
    if (attempt_path / "failure.json").is_file():
        return "LEGACY_FAILED"
    return "LEGACY_UNKNOWN"


def transition_attempt(attempt_path, to_state, *, reason=None, metadata=None):
    require(to_state in LIFECYCLE_STATES, f"unknown lifecycle state {to_state!r}")
    events = read_lifecycle(attempt_path)
    last = events[-1]
    prev_state = last["state"]
    require(
        to_state in ALLOWED_TRANSITIONS.get(prev_state, ()),
        f"invalid transition {prev_state} -> {to_state}",
    )
    return _append_lifecycle_event(
        attempt_path,
        to_state,
        prev_state,
        last["event_sha256"],
        len(events),
        reason=reason,
        metadata=metadata,
    )


def _resolve_engine_and_code(engine_path, code_files):
    resolved_engine = Path(engine_path) if engine_path is not None else prebuilt_agent()
    engine_hash = file_sha256(resolved_engine)
    if code_files is None:
        code_map = {name: file_sha256(ROOT / name) for name in DEFAULT_CODE_FILES}
    else:
        code_map = {name: file_sha256(Path(path)) for name, path in sorted(code_files.items())}
    return resolved_engine, engine_hash, code_map


def _validate_registry_boundary(spec, registry):
    registry = Path(registry).resolve()
    if spec["permission"]["classification"] == "PRIVATE_AUTHORIZED":
        require(
            not registry.is_relative_to(ROOT),
            "private experiments must stay outside the source repository",
        )
    return registry


def _check_prior_holdout_and_validation(registry, stage, candidate_hash, holdout_hashes):
    validated = False
    for prior_path, prior in registered_attempts(registry):
        if prior.get("stage") == "holdout":
            prior_hashes = {
                row["sha256"] for row in prior["identity"]["splits"]["holdout"]
            }
            if stage == "holdout":
                require(
                    not holdout_hashes.intersection(prior_hashes),
                    "holdout already attempted; sealed status lost",
                )
        if (
            stage == "holdout"
            and prior.get("stage") == "validation"
            and prior.get("candidate_sha256") == candidate_hash
            and (prior_path / "result.json").is_file()
        ):
            prior_result = read_json(prior_path / "result.json", 16 * 1024 * 1024)
            if prior_result.get("candidate_sha256") == candidate_hash and prior_result.get("status") == "COMPLETED":
                prior_schema = prior.get("schema")
                if type(prior_schema) is int and prior_schema == 2:
                    integrity = verify_manifest_integrity(prior_path)
                    if integrity["ok"] and integrity.get("state") == "COMPLETED":
                        validated = True
                elif type(prior_schema) is int and prior_schema == 1:
                    validated = True
    if stage == "holdout":
        require(
            validated,
            "frozen candidate requires a completed validation attempt before holdout",
        )


def register_experiment(
    spec,
    development,
    validation,
    holdout,
    registry,
    stage,
    *,
    parent_attempt_id=None,
    logical_trial_index=0,
    idempotent=False,
    engine_path=None,
    code_files=None,
):
    """Register an immutable schema v2 experiment attempt before execution."""
    validate_spec(spec)
    require(type(spec["schema"]) is int and spec["schema"] == 2, "register_experiment requires schema=2")
    require(stage in ("validation", "holdout"), "invalid experiment stage")
    require(
        type(logical_trial_index) is int and logical_trial_index >= 0,
        "invalid logical_trial_index",
    )
    registry = _validate_registry_boundary(spec, registry)
    registry.mkdir(parents=True, exist_ok=True)
    splits = split_manifest(development, validation, holdout)
    _, engine_hash, code_hashes = _resolve_engine_and_code(engine_path, code_files)
    identity = {
        "spec": spec,
        "splits": splits,
        "engine_sha256": engine_hash,
        "code_sha256": code_hashes,
        "bootstrap": {"seed": BOOTSTRAP_SEED, "resamples": BOOTSTRAP_RESAMPLES},
        "method": "frozen-development-by-complete-session",
    }
    experiment_id = compute_experiment_id(spec, splits)
    candidate_hash = digest(identity)
    holdout_hashes = {row["sha256"] for row in splits["holdout"]}

    with registry_guard(registry):
        priors = list(registered_attempts(registry))
        # Reject holdout retries explicitly before the general holdout seal check.
        if parent_attempt_id is not None:
            for prior_path, prior in priors:
                if prior.get("attempt_id") == parent_attempt_id or prior_path.name == parent_attempt_id:
                    require(prior.get("stage") != "holdout", "cannot retry holdout attempt")
                    break
        # Check validation prerequisite and single-touch holdout seal.
        if stage == "holdout":
            _check_prior_holdout_and_validation(registry, stage, candidate_hash, holdout_hashes)

        parent_entry = None
        if parent_attempt_id is not None:
            for prior_path, prior in priors:
                if prior.get("attempt_id") == parent_attempt_id or prior_path.name == parent_attempt_id:
                    parent_entry = (prior_path, prior)
                    break
            require(parent_entry is not None, f"parent attempt not found: {parent_attempt_id}")
            parent_path, parent_manifest = parent_entry
            require(
                type(parent_manifest.get("schema")) is int and parent_manifest.get("schema") == 2,
                "cannot retry legacy schema=1 attempt",
            )
            require(parent_manifest.get("stage") != "holdout", "cannot retry holdout attempt")
            require(parent_manifest.get("stage") == stage, "retry stage mismatch")
            require(
                parent_manifest.get("experiment_id") == experiment_id,
                "retry experiment_id mismatch",
            )
            require(
                parent_manifest.get("candidate_sha256") == candidate_hash,
                "retry candidate_sha256 mismatch",
            )
            parent_state = get_attempt_state(parent_path)
            require(
                parent_state in RETRYABLE_STATES,
                f"cannot retry attempt in state {parent_state}",
            )
            trial_id = parent_manifest["logical_trial_id"]
            trial_idx = parent_manifest["logical_trial_index"]
            siblings = [
                (p_path, p)
                for p_path, p in priors
                if type(p.get("schema")) is int
                and p.get("schema") == 2
                and p.get("logical_trial_id") == trial_id
            ]
            for sib_path, _ in siblings:
                sib_state = get_attempt_state(sib_path)
                require(
                    sib_state not in ("REGISTERED", "RUNNING", "COMPLETED", "REJECTED"),
                    f"cannot retry trial with sibling in state {sib_state}",
                )
            same_trial_numbers = [p.get("attempt_number", 1) for _, p in siblings]
            attempt_number = max(same_trial_numbers) + 1
            is_retry = True
        else:
            trial_idx = logical_trial_index
            trial_id = digest(
                {
                    "experiment_id": experiment_id,
                    "stage": stage,
                    "logical_trial_index": trial_idx,
                }
            )
            matches = [
                (prior_path, prior)
                for prior_path, prior in priors
                if type(prior.get("schema")) is int
                and prior.get("schema") == 2
                and prior.get("logical_trial_id") == trial_id
            ]
            if matches:
                if idempotent:
                    return max(matches, key=lambda item: item[1].get("attempt_number", 1))[0]
                require(False, "duplicate experiment registration")
            attempt_number = 1
            is_retry = False

        attempt_id = f"attempt-{uuid.uuid4().hex}"
        attempt_path = registry / attempt_id
        attempt_path.mkdir()
        try:
            derived_seeds = {
                purpose: derive_seed(
                    spec["seed_schedule"]["master_seed"], experiment_id, trial_idx, purpose
                )
                for purpose in spec["seed_schedule"]["purposes"]
            }
            receipt = {
                "schema": 2,
                "attempt_id": attempt_id,
                "experiment_id": experiment_id,
                "logical_trial_id": trial_id,
                "logical_trial_index": trial_idx,
                "attempt_number": attempt_number,
                "parent_attempt_id": parent_attempt_id,
                "is_retry": is_retry,
                "candidate_sha256": candidate_hash,
                "stage": stage,
                "identity": identity,
                "derived_seeds": derived_seeds,
                "created_utc": _utc_now(),
                "permission_verification": "OPERATOR_DECLARED",
                "execution_mode": "SIMULATION_ONLY",
                "strategy_qualification": "UNQUALIFIED",
            }
            receipt["manifest_sha256"] = digest(receipt)
            write_new(attempt_path / "manifest.json", receipt)
            _append_lifecycle_event(
                attempt_path,
                "REGISTERED",
                None,
                GENESIS_HASH,
                0,
                reason="retry_registered" if is_retry else "initial_registration",
                metadata={"attempt_number": attempt_number, "is_retry": is_retry},
            )
        except Exception:
            shutil.rmtree(attempt_path, ignore_errors=True)
            raise
    return attempt_path


def execute_attempt(
    attempt_path,
    development,
    validation,
    holdout,
    *,
    evaluator=None,
    outcome="COMPLETED",
    engine_path=None,
    code_files=None,
):
    """Execute a registered schema v2 attempt with lock, drift, and durability guards."""
    require(outcome in ("COMPLETED", "REJECTED"), "invalid terminal outcome")
    attempt_path = Path(attempt_path)
    receipt = read_json(attempt_path / "manifest.json", 2 * 1024 * 1024)
    require(type(receipt.get("schema")) is int and receipt.get("schema") == 2, "execute_attempt requires schema=2")
    identity = receipt["identity"]
    spec = identity["spec"]
    splits = identity["splits"]
    candidate_hash = receipt["candidate_sha256"]
    attempt_id = receipt["attempt_id"]
    run_fn = evaluator if evaluator is not None else evaluate

    # Fail closed before starting execution or running evaluator on corruption/drift.
    require_valid_attempt(
        attempt_path,
        development=development,
        validation=validation,
        holdout=holdout,
        engine_path=engine_path,
        code_files=code_files,
    )

    with attempt_run_lock(attempt_path):
        transition_attempt(attempt_path, "RUNNING", reason="execution_started")
        result_written = False
        try:
            target = validation if receipt["stage"] == "validation" else holdout
            with (attempt_path / "sessions.jsonl").open("xb") as sessions:
                def record(row):
                    sessions.write(canonical(row) + b"\n")
                    sessions.flush()
                    os.fsync(sessions.fileno())

                result = run_fn(development, target, spec["tick_p"], on_session=record)
            _, current_engine_hash, current_code_hashes = _resolve_engine_and_code(
                engine_path, code_files
            )
            require(
                result.get("engine_sha256") == identity["engine_sha256"]
                and current_engine_hash == identity["engine_sha256"],
                "engine changed after candidate registration",
            )
            require(
                split_manifest(development, validation, holdout) == splits,
                "registered dataset changed",
            )
            require(
                current_code_hashes == identity["code_sha256"],
                "registered code changed",
            )
            payload = {
                "status": outcome,
                "attempt_id": attempt_id,
                "experiment_id": receipt["experiment_id"],
                "logical_trial_id": receipt["logical_trial_id"],
                "candidate_sha256": candidate_hash,
                "session_log_sha256": file_sha256(attempt_path / "sessions.jsonl"),
                "report": result,
                "execution_mode": "SIMULATION_ONLY",
                "strategy_qualification": "UNQUALIFIED",
            }
            write_new(attempt_path / "result.json", payload)
            result_written = True
            transition_attempt(attempt_path, outcome, reason="execution_finished")
            return payload
        except Exception as error:
            if not result_written:
                failure_payload = {
                    "status": "FAILED",
                    "attempt_id": attempt_id,
                    "experiment_id": receipt["experiment_id"],
                    "logical_trial_id": receipt["logical_trial_id"],
                    "candidate_sha256": candidate_hash,
                    "reason": str(error),
                    "execution_mode": "SIMULATION_ONLY",
                    "strategy_qualification": "UNQUALIFIED",
                }
                if not (attempt_path / "failure.json").exists():
                    write_new(attempt_path / "failure.json", failure_payload)
                transition_attempt(
                    attempt_path, "FAILED", reason=str(error)[:512]
                )
            raise


def recover_stale_attempts(registry):
    """Mark unlocked RUNNING schema v2 attempts INTERRUPTED without touching active ones."""
    registry = Path(registry).resolve()
    recovered = []
    with registry_guard(registry):
        for attempt_path, receipt in registered_attempts(registry):
            if type(receipt.get("schema")) is not int or receipt.get("schema") != 2:
                continue
            try:
                lock_ctx = attempt_run_lock(attempt_path)
                lock_ctx.__enter__()
            except OSError:
                # Active worker holds OS advisory lock; never interrupt.
                continue
            try:
                try:
                    state = get_attempt_state(attempt_path)
                except (ValueError, OSError, json.JSONDecodeError):
                    continue
                if state != "RUNNING":
                    continue
                interrupted_path = attempt_path / "interrupted.json"
                if not interrupted_path.exists():
                    write_new(
                        interrupted_path,
                        {
                            "status": "INTERRUPTED",
                            "attempt_id": receipt["attempt_id"],
                            "experiment_id": receipt["experiment_id"],
                            "logical_trial_id": receipt["logical_trial_id"],
                            "candidate_sha256": receipt["candidate_sha256"],
                            "recovered_utc": _utc_now(),
                            "reason": "stale RUNNING attempt without active OS lock",
                            "strategy_qualification": "UNQUALIFIED",
                        },
                    )
                transition_attempt(
                    attempt_path, "INTERRUPTED", reason="stale_running_recovered"
                )
                recovered.append(receipt["attempt_id"])
            finally:
                lock_ctx.__exit__(None, None, None)
    return recovered


def summarize_registry(registry):
    """Compute durable history-derived counters directly from immutable attempt records."""
    registry = Path(registry).resolve()
    counts = {state.lower() + "_count": 0 for state in LIFECYCLE_STATES}
    logical_trials = set()
    by_experiment = {}
    execution_attempt_count = 0
    retry_count = 0
    legacy_count = 0

    for attempt_path, receipt in registered_attempts(registry):
        execution_attempt_count += 1
        if type(receipt.get("schema")) is not int or receipt.get("schema") != 2:
            legacy_count += 1
            continue
        exp_id = receipt["experiment_id"]
        trial_id = receipt["logical_trial_id"]
        logical_trials.add(trial_id)
        if receipt.get("is_retry"):
            retry_count += 1
        state = get_attempt_state(attempt_path)
        key = state.lower() + "_count"
        if key in counts:
            counts[key] += 1
        exp_entry = by_experiment.setdefault(
            exp_id,
            {"logical_trials": set(), "execution_attempts": 0, "retries": 0, "states": {}},
        )
        exp_entry["logical_trials"].add(trial_id)
        exp_entry["execution_attempts"] += 1
        if receipt.get("is_retry"):
            exp_entry["retries"] += 1
        exp_entry["states"][state] = exp_entry["states"].get(state, 0) + 1

    formatted_by_exp = {
        exp_id: {
            "logical_trial_count": len(info["logical_trials"]),
            "execution_attempt_count": info["execution_attempts"],
            "retry_count": info["retries"],
            "states": info["states"],
        }
        for exp_id, info in sorted(by_experiment.items())
    }
    return {
        "logical_trial_count": len(logical_trials),
        "execution_attempt_count": execution_attempt_count,
        "retry_count": retry_count,
        "legacy_count": legacy_count,
        **counts,
        "by_experiment": formatted_by_exp,
    }


def verify_manifest_integrity(
    attempt_path,
    *,
    development=None,
    validation=None,
    holdout=None,
    engine_path=None,
    code_files=None,
):
    """Verify manifest digest, lifecycle chain, artifacts, and optional drift checks."""
    attempt_path = Path(attempt_path)
    manifest_path = attempt_path / "manifest.json"
    if not manifest_path.is_file():
        return {"ok": False, "status": "MISSING_ARTIFACT", "schema": None, "issues": ["MISSING_MANIFEST"]}
    try:
        receipt = read_json(manifest_path, 2 * 1024 * 1024)
    except (ValueError, OSError, json.JSONDecodeError) as error:
        return {"ok": False, "status": "CORRUPTED", "schema": None, "issues": [f"MANIFEST_PARSE_ERROR: {error}"]}

    schema = receipt.get("schema")
    if type(schema) is not int:
        return {"ok": False, "status": "CORRUPTED", "schema": schema, "issues": ["UNSUPPORTED_SCHEMA"]}
    if schema == 1:
        return {
            "ok": True,
            "status": "LEGACY_UNAVAILABLE",
            "schema": 1,
            "issues": ["schema=1 legacy manifest lacks v2 integrity envelope"],
        }
    if schema != 2:
        return {"ok": False, "status": "CORRUPTED", "schema": schema, "issues": ["UNSUPPORTED_SCHEMA"]}

    corrupted = []
    missing = []
    drifted = []

    if receipt.get("attempt_id") != attempt_path.name:
        corrupted.append("ATTEMPT_ID_MISMATCH")

    recorded_manifest_sha = receipt.get("manifest_sha256")
    manifest_body = {k: v for k, v in receipt.items() if k != "manifest_sha256"}
    if not hex_digest(recorded_manifest_sha) or digest(manifest_body) != recorded_manifest_sha:
        corrupted.append("MANIFEST_SHA256_MISMATCH")

    identity = receipt.get("identity")
    if not isinstance(identity, dict) or digest(identity) != receipt.get("candidate_sha256"):
        corrupted.append("CANDIDATE_SHA256_MISMATCH")
    else:
        spec = identity.get("spec")
        splits = identity.get("splits")
        try:
            validate_spec(spec)
            if compute_experiment_id(spec, splits) != receipt.get("experiment_id"):
                corrupted.append("EXPERIMENT_ID_MISMATCH")
        except (ValueError, KeyError, TypeError) as error:
            corrupted.append(f"SPEC_INVALID: {error}")

    if receipt.get("execution_mode") != "SIMULATION_ONLY":
        corrupted.append("INVALID_EXECUTION_MODE")

    lifecycle_path = attempt_path / "lifecycle.jsonl"
    state = None
    if not lifecycle_path.is_file():
        missing.append("MISSING_LIFECYCLE")
    else:
        try:
            events = read_lifecycle(attempt_path)
            state = events[-1]["state"]
        except (ValueError, OSError, json.JSONDecodeError) as error:
            corrupted.append(f"LIFECYCLE_CORRUPTED: {error}")

    def _check_artifact_envelope(artifact, label, expected_status):
        if artifact.get("status") != expected_status:
            corrupted.append(f"{label}_STATUS_MISMATCH")
        if artifact.get("attempt_id") != receipt.get("attempt_id"):
            corrupted.append(f"{label}_ATTEMPT_ID_MISMATCH")
        if artifact.get("experiment_id") != receipt.get("experiment_id"):
            corrupted.append(f"{label}_EXPERIMENT_ID_MISMATCH")
        if artifact.get("logical_trial_id") != receipt.get("logical_trial_id"):
            corrupted.append(f"{label}_TRIAL_ID_MISMATCH")
        if artifact.get("candidate_sha256") != receipt.get("candidate_sha256"):
            corrupted.append(f"{label}_CANDIDATE_MISMATCH")
        if artifact.get("strategy_qualification") != "UNQUALIFIED":
            corrupted.append(f"{label}_QUALIFICATION_INVALID")

    if state in ("COMPLETED", "REJECTED"):
        result_path = attempt_path / "result.json"
        sessions_path = attempt_path / "sessions.jsonl"
        if not result_path.is_file():
            missing.append("MISSING_RESULT")
        if not sessions_path.is_file():
            missing.append("MISSING_SESSIONS")
        if result_path.is_file() and sessions_path.is_file():
            try:
                res = read_json(result_path, 16 * 1024 * 1024)
                _check_artifact_envelope(res, "RESULT", state)
                if res.get("session_log_sha256") != file_sha256(sessions_path):
                    corrupted.append("SESSIONS_SHA256_MISMATCH")
            except (ValueError, OSError, json.JSONDecodeError) as error:
                corrupted.append(f"RESULT_CORRUPTED: {error}")
    elif state == "FAILED":
        failure_path = attempt_path / "failure.json"
        if not failure_path.is_file():
            missing.append("MISSING_FAILURE")
        else:
            try:
                fail = read_json(failure_path, 16 * 1024 * 1024)
                _check_artifact_envelope(fail, "FAILURE", "FAILED")
            except (ValueError, OSError, json.JSONDecodeError) as error:
                corrupted.append(f"FAILURE_CORRUPTED: {error}")
    elif state == "INTERRUPTED":
        interrupted_path = attempt_path / "interrupted.json"
        if not interrupted_path.is_file():
            missing.append("MISSING_INTERRUPTED")
        else:
            try:
                intr = read_json(interrupted_path, 16 * 1024 * 1024)
                _check_artifact_envelope(intr, "INTERRUPTED", "INTERRUPTED")
            except (ValueError, OSError, json.JSONDecodeError) as error:
                corrupted.append(f"INTERRUPTED_CORRUPTED: {error}")

    if isinstance(identity, dict):
        if development is not None and validation is not None and holdout is not None:
            try:
                if split_manifest(development, validation, holdout) != identity.get("splits"):
                    drifted.append("DATASET_DRIFT")
            except (ValueError, OSError) as error:
                drifted.append(f"DATASET_DRIFT: {error}")
        if code_files is not None:
            expected_code = identity.get("code_sha256", {})
            for name, path in sorted(code_files.items()):
                try:
                    if file_sha256(Path(path)) != expected_code.get(name):
                        drifted.append(f"CODE_DRIFT:{name}")
                except OSError:
                    drifted.append(f"CODE_DRIFT:{name}")
        if engine_path is not None:
            try:
                if file_sha256(Path(engine_path)) != identity.get("engine_sha256"):
                    drifted.append("EXECUTABLE_DRIFT")
            except OSError:
                drifted.append("EXECUTABLE_DRIFT")

    issues = corrupted + missing + drifted
    if corrupted:
        status = "CORRUPTED"
        ok = False
    elif missing:
        status = "MISSING_ARTIFACT"
        ok = False
    elif drifted:
        status = "DRIFTED"
        ok = False
    else:
        status = "VALID"
        ok = True
    return {"ok": ok, "status": status, "schema": 2, "state": state, "issues": issues}


def require_valid_attempt(attempt_path, **kwargs):
    """Fail-closed gate blocking downstream comparison on invalid/corrupted/drifted attempts."""
    check = verify_manifest_integrity(attempt_path, **kwargs)
    require(check["ok"], f"attempt integrity failed ({check['status']}): {check['issues']}")
    return check


def register_and_run(spec, development, validation, holdout, registry, stage):
    validate_spec(spec)
    require(stage in ("validation", "holdout"), "invalid experiment stage")
    if type(spec["schema"]) is int and spec["schema"] == 2:
        attempt = register_experiment(spec, development, validation, holdout, registry, stage)
        execute_attempt(attempt, development, validation, holdout)
        return attempt
    # Exact schema v1 compatibility path.
    registry = _validate_registry_boundary(spec, registry)
    registry.mkdir(parents=True, exist_ok=True)
    splits = split_manifest(development, validation, holdout)
    engine = file_sha256(prebuilt_agent())
    code = {name: file_sha256(ROOT / name) for name in DEFAULT_CODE_FILES}
    identity = {
        "spec": spec,
        "splits": splits,
        "engine_sha256": engine,
        "code_sha256": code,
        "bootstrap": {"seed": BOOTSTRAP_SEED, "resamples": BOOTSTRAP_RESAMPLES},
        "method": "frozen-development-by-complete-session",
    }
    candidate_hash = digest(identity)
    holdout_hashes = {row["sha256"] for row in splits["holdout"]}
    with registry_guard(registry):
        validated = False
        for prior_path, prior in registered_attempts(registry):
            if stage != "holdout":
                continue
            if (
                prior["stage"] == "validation"
                and prior["candidate_sha256"] == candidate_hash
                and (prior_path / "result.json").is_file()
            ):
                prior_result = read_json(prior_path / "result.json", 16 * 1024 * 1024)
                validated |= (
                    prior_result.get("candidate_sha256") == candidate_hash
                    and prior_result.get("status") == "COMPLETED"
                )
            if prior["stage"] == "holdout":
                prior_hashes = {
                    row["sha256"] for row in prior["identity"]["splits"]["holdout"]
                }
                require(
                    not holdout_hashes.intersection(prior_hashes),
                    "holdout already attempted; sealed status lost",
                )
        if stage == "holdout":
            require(
                validated,
                "frozen candidate requires a completed validation attempt before holdout",
            )
        attempt = registry / f"attempt-{uuid.uuid4().hex}"
        attempt.mkdir()
        receipt = {
            "schema": 1,
            "candidate_sha256": candidate_hash,
            "identity": identity,
            "stage": stage,
            "created_utc": _utc_now(),
            "permission_verification": "OPERATOR_DECLARED",
            "strategy_qualification": "UNQUALIFIED",
        }
        write_new(attempt / "manifest.json", receipt)
    # The attempt exists before execution. Each completed session is appended
    # durably, including losing, locked, or unresolved reports. A failed or
    # interrupted attempt is preserved instead of silently discarded.
    try:
        target = validation if stage == "validation" else holdout
        with (attempt / "sessions.jsonl").open("xb") as sessions:
            def record(row):
                sessions.write(canonical(row) + b"\n")
                sessions.flush()
                os.fsync(sessions.fileno())

            result = evaluate(development, target, spec["tick_p"], on_session=record)
        require(
            result["engine_sha256"] == engine,
            "engine changed after candidate registration",
        )
        require(
            split_manifest(development, validation, holdout) == splits,
            "registered dataset changed",
        )
        require(
            all(file_sha256(ROOT / name) == value for name, value in code.items()),
            "registered code changed",
        )
        write_new(
            attempt / "result.json",
            {
                "status": "COMPLETED",
                "candidate_sha256": candidate_hash,
                "session_log_sha256": file_sha256(attempt / "sessions.jsonl"),
                "report": result,
                "strategy_qualification": "UNQUALIFIED",
            },
        )
    except (ValueError, OSError, KeyError, TypeError, OverflowError) as error:
        write_new(
            attempt / "failure.json",
            {
                "status": "FAILED",
                "candidate_sha256": candidate_hash,
                "reason": str(error),
                "strategy_qualification": "UNQUALIFIED",
            },
        )
        raise
    return attempt


@dataclass(frozen=True)
class ScheduledStrategy:
    strategy_id: str
    candidate_sha256: str
    experiment_id: str
    simulation_only: bool = True
    authorizes_live_trading: bool = False
    mutates_oms_or_risk: bool = False


@dataclass(frozen=True)
class SchedulerPlan:
    strategies: tuple[ScheduledStrategy, ...]
    skipped: tuple[dict[str, object], ...]
    max_strategies: int
    projection_generated_utc: str | None
    simulation_only: bool = True
    authorizes_live_trading: bool = False
    mutates_oms_or_risk: bool = False


def _parse_utc(value: str) -> dt.datetime:
    text = value.strip()
    if text.endswith("Z"):
        text = text[:-1] + "+00:00"
    parsed = dt.datetime.fromisoformat(text)
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=dt.UTC)
    return parsed.astimezone(dt.UTC)


def plan_qualified_strategies(
    projection: dict,
    *,
    max_strategies: int = 10,
    max_age_seconds: int | None = None,
    now_utc: str | None = None,
    already_evaluated: set[str] | None = None,
) -> SchedulerPlan:
    """Build a SIMULATION_ONLY plan from a qualification projection.

    This is pure planning: it does not execute experiments, place orders, or
    claim profitability. Qualified records with resolved identities and no live
    authority are selected once; duplicates, already-evaluated identities,
    stale projections, authority violations, and resource-limit overflow are
    recorded as skips rather than silently scheduled.
    """
    if type(max_strategies) is not int or max_strategies < 0:
        raise ValueError("max_strategies must be a non-negative int")
    if max_age_seconds is not None and (type(max_age_seconds) is not int or max_age_seconds < 0):
        raise ValueError("max_age_seconds must be a non-negative int or None")
    if now_utc is None:
        now = dt.datetime.now(dt.UTC)
    elif isinstance(now_utc, str) and now_utc.strip():
        now = _parse_utc(now_utc)
    else:
        raise ValueError("now_utc must be a non-empty ISO-8601 UTC string or None")

    skipped: list[dict[str, object]] = []
    if not isinstance(projection, dict):
        skipped.append({"reason": "malformed_projection", "detail": "projection must be a dict"})
        return SchedulerPlan((), tuple(skipped), max_strategies, None)

    generated = projection.get("generated_utc")
    generated_text = generated if isinstance(generated, str) else None
    try:
        generated_dt = _parse_utc(generated) if isinstance(generated, str) and generated.strip() else None
    except ValueError:
        generated_dt = None
    stale = False
    if max_age_seconds is not None:
        if generated_dt is None or generated_dt > now:
            stale = True
        else:
            stale = (now - generated_dt).total_seconds() > max_age_seconds

    if projection.get("schema_version") != "v1":
        skipped.append({"reason": "unsupported_schema_version", "detail": str(projection.get("schema_version"))})
        return SchedulerPlan((), tuple(skipped), max_strategies, generated_text)
    if projection.get("qualification_status") != "QUALIFIED":
        skipped.append({"reason": "projection_not_qualified", "detail": str(projection.get("qualification_status"))})
        return SchedulerPlan((), tuple(skipped), max_strategies, generated_text)

    plans: list[ScheduledStrategy] = []
    seen: set[tuple[str, str]] = set()
    seen_experiments: set[str] = set()
    evaluated = set(already_evaluated or ())
    experiments = projection.get("experiments")
    if not isinstance(experiments, list):
        skipped.append({"reason": "malformed_projection", "detail": "experiments must be a list"})
        return SchedulerPlan((), tuple(skipped), max_strategies, generated_text)

    for index, record in enumerate(experiments):
        experiment_id = record.get("experiment_id") if isinstance(record, dict) else None
        base = {"index": index, "experiment_id": experiment_id if isinstance(experiment_id, str) else None}
        if stale:
            skipped.append({**base, "reason": "stale_projection"})
            continue
        if not isinstance(record, dict):
            skipped.append({**base, "reason": "invalid_record"})
            continue
        if not isinstance(experiment_id, str) or not experiment_id.strip():
            skipped.append({**base, "reason": "invalid_experiment_id"})
            continue
        if record.get("outcome") != "QUALIFIED":
            skipped.append({**base, "reason": f"not_qualified:{record.get('outcome')}"})
            continue
        if record.get("identity_resolved") is not True:
            skipped.append({**base, "reason": "identity_unresolved"})
            continue
        if (
            record.get("simulation_only") is not True
            or record.get("authorizes_live_trading") is not False
            or record.get("mutates_oms_or_risk") is not False
        ):
            skipped.append({**base, "reason": "authority_violation"})
            continue
        identity = record.get("strategy_identity")
        strategy_id = identity.get("strategy_id") if isinstance(identity, dict) else None
        candidate_sha = record.get("candidate_sha256")
        if not isinstance(strategy_id, str) or not strategy_id.strip():
            skipped.append({**base, "reason": "invalid_identity"})
            continue
        if not hex_digest(candidate_sha):
            skipped.append({**base, "reason": "invalid_candidate_sha"})
            continue
        key = (strategy_id, candidate_sha)
        if key in seen or experiment_id in seen_experiments:
            skipped.append({**base, "reason": "duplicate_evaluation"})
            continue
        if experiment_id in evaluated or strategy_id in evaluated or candidate_sha in evaluated:
            skipped.append({**base, "reason": "already_evaluated"})
            continue
        if len(plans) >= max_strategies:
            skipped.append({**base, "reason": "resource_limit"})
            continue
        seen.add(key)
        seen_experiments.add(experiment_id)
        plans.append(
            ScheduledStrategy(
                strategy_id=strategy_id,
                candidate_sha256=candidate_sha,
                experiment_id=experiment_id,
            )
        )
    return SchedulerPlan(
        strategies=tuple(plans),
        skipped=tuple(skipped),
        max_strategies=max_strategies,
        projection_generated_utc=generated_text,
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("spec", type=Path)
    parser.add_argument("development", type=Path)
    parser.add_argument("validation", type=Path)
    parser.add_argument("holdout", type=Path)
    parser.add_argument("registry", type=Path)
    parser.add_argument("--stage", choices=("validation", "holdout"), required=True)
    args = parser.parse_args()
    try:
        attempt = register_and_run(
            read_json(args.spec, MAX_SPEC_BYTES),
            args.development,
            args.validation,
            args.holdout,
            args.registry,
            args.stage,
        )
        print(attempt)
    except (ValueError, OSError, KeyError, TypeError, OverflowError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
