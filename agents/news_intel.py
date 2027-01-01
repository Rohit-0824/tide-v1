"""V6-41 Bi-temporal news intelligence store (pure Python 3.11 stdlib).

Permanently `SIMULATION_ONLY` and `PROVIDERS_OFF` by default:
- Performs zero network I/O and never downloads models or external feeds.
- Separates `published_at_utc` from `observed_at_utc`.
- Strict causal queries filter exclusively by `observed_at_utc <= as_of_utc`
  so revisions or late-arriving articles never leak into earlier replays.
- Corrections append a new record referencing `supersedes_record_id`; earlier
  records remain immutable for earlier `as_of_utc` queries.
- Deduplicates normalized text via SHA-256 and quarantines untrusted,
  prompt-injection, future-published, or contradictory records.
- Persists append-only JSONL atomically (`tmp` + `os.replace`) and exports
  safe redacted summaries suitable for `ai_provider.GroundedContext`.
"""

from __future__ import annotations

import hashlib
import json
import os
import re
from collections.abc import Iterator
from dataclasses import asdict, dataclass, replace
from datetime import UTC, datetime
from pathlib import Path

SIMULATION_ONLY = True
PROVIDERS_OFF = True
_CORRUPT_JSONL_SOURCE = "corrupt-jsonl"
_MALFORMED_RECORD_ID = re.compile(r"malformed-line-[1-9][0-9]*(?:-[1-9][0-9]*)*")

_INJECTION_PATTERNS = (
    re.compile(r"ignore\s+(all\s+)?previous\s+instructions", re.IGNORECASE),
    re.compile(r"system\s*prompt", re.IGNORECASE),
    re.compile(r"enable\s+live\s+trading", re.IGNORECASE),
    re.compile(r"execute\s+(real|live)\s+order", re.IGNORECASE),
    re.compile(r"(api[_-]?key|secret[_-]?key|bearer\s+[a-z0-9._-]+)", re.IGNORECASE),
)

_CONTRADICTION_PAIRS = (
    ("beat", "miss"),
    ("upgrade", "downgrade"),
    ("profit", "loss"),
    ("halt", "resume"),
)


def _parse_utc(ts: str) -> datetime:
    """Parse strict ISO-8601 UTC timestamp (`...Z` or `+00:00`)."""
    raw = ts.strip()
    if raw.endswith("Z"):
        raw = raw[:-1] + "+00:00"
    dt = datetime.fromisoformat(raw)
    if dt.tzinfo is None:
        raise ValueError(f"timezone-naive timestamp rejected: {ts!r}")
    return dt.astimezone(UTC)


def normalize_text(text: str) -> str:
    return " ".join(text.strip().lower().split())


def compute_content_sha256(text: str) -> str:
    return hashlib.sha256(normalize_text(text).encode("utf-8")).hexdigest()


def is_untrusted_or_injection(text: str) -> tuple[bool, str | None]:
    for pat in _INJECTION_PATTERNS:
        if pat.search(text):
            return True, f"UNTRUSTED_PATTERN:{pat.pattern}"
    return False, None


@dataclass(frozen=True)
class BiTemporalRecord:
    record_id: str
    source: str
    published_at_utc: str
    observed_at_utc: str
    entities: tuple[str, ...]
    text: str
    content_sha256: str
    dedup_group_id: str
    quarantined: bool
    quarantine_reason: str | None
    supersedes_record_id: str | None = None


class BiTemporalNewsStore:
    """Append-only local bi-temporal record store with strict causal queries."""

    def __init__(self) -> None:
        self._records: dict[str, BiTemporalRecord] = {}
        self._jsonl_quarantine: list[BiTemporalRecord] = []
        self._sha_to_group: dict[str, str] = {}
        self._entity_terms: dict[str, set[str]] = {}

    def ingest(
        self,
        *,
        record_id: str,
        source: str,
        published_at_utc: str,
        observed_at_utc: str,
        entities: list[str] | tuple[str, ...],
        text: str,
        supersedes_record_id: str | None = None,
    ) -> BiTemporalRecord:
        record_id = record_id.strip()
        if not record_id:
            raise ValueError("record_id must be non-empty")
        if record_id in self._records:
            raise ValueError("duplicate record_id")
        source = source.strip() or "unknown"
        if source == _CORRUPT_JSONL_SOURCE:
            raise ValueError("source is reserved for malformed JSONL records")
        pub_dt = _parse_utc(published_at_utc)
        obs_dt = _parse_utc(observed_at_utc)
        norm_entities = tuple(sorted({e.strip().upper() for e in entities if e.strip()}))
        digest = compute_content_sha256(text)
        group_id = self._sha_to_group.setdefault(digest, f"grp-{digest[:16]}")
        clean_supersedes = (
            supersedes_record_id.strip() if supersedes_record_id is not None else None
        )

        quarantined = False
        reason: str | None = None

        bad, bad_reason = is_untrusted_or_injection(text)
        if bad:
            quarantined = True
            reason = bad_reason
        elif pub_dt > obs_dt:
            quarantined = True
            reason = "FUTURE_PUBLISHED_TIMESTAMP"
        elif clean_supersedes is not None:
            # An earlier, visible record from the same known source or sharing
            # an entity may be corrected. Both timestamps must be causal.
            parent = self._records.get(clean_supersedes)
            if (
                parent is None
                or parent.quarantined
                or _parse_utc(parent.observed_at_utc) > obs_dt
                or _parse_utc(parent.published_at_utc) > pub_dt
                or not (
                    (source != "unknown" and source == parent.source)
                    or set(norm_entities).intersection(parent.entities)
                )
            ):
                quarantined = True
                reason = "INVALID_CORRECTION_LINEAGE"
        else:
            tokens = set(re.findall(r"[a-z]+", normalize_text(text)))
            for ent in norm_entities:
                prior = self._entity_terms.get(ent, set())
                for pos_term, neg_term in _CONTRADICTION_PAIRS:
                    if (pos_term in tokens and neg_term in prior) or (
                        neg_term in tokens and pos_term in prior
                    ):
                        quarantined = True
                        reason = f"CONTRADICTORY_CLAIM:{ent}:{pos_term}/{neg_term}"
                        break
                if quarantined:
                    break
            if not quarantined:
                for ent in norm_entities:
                    self._entity_terms.setdefault(ent, set()).update(tokens)

        rec = BiTemporalRecord(
            record_id=record_id,
            source=source,
            published_at_utc=pub_dt.isoformat().replace("+00:00", "Z"),
            observed_at_utc=obs_dt.isoformat().replace("+00:00", "Z"),
            entities=norm_entities,
            text=text,
            content_sha256=digest,
            dedup_group_id=group_id,
            quarantined=quarantined,
            quarantine_reason=reason,
            supersedes_record_id=clean_supersedes,
        )
        self._records[record_id] = rec
        return rec

    def query_as_of(
        self,
        as_of_utc: str,
        *,
        entity: str | None = None,
        include_quarantined: bool = False,
        deduplicate: bool = True,
        resolve_corrections: bool = True,
    ) -> list[BiTemporalRecord]:
        """Causal query strictly bounded by `observed_at_utc <= as_of_utc`.

        When `resolve_corrections=True`, any record superseded by a non-quarantined
        correction observed on or before `as_of_utc` is omitted from the resolved
        view while remaining untouched for earlier `as_of_utc` queries.
        """
        cutoff = _parse_utc(as_of_utc)
        target_ent = entity.strip().upper() if entity else None
        records = self._all_records() if include_quarantined else self._records.values()
        eligible = [rec for rec in records if _parse_utc(rec.observed_at_utc) <= cutoff]
        superseded_ids: set[str] = set()
        superseded_groups: set[str] = set()
        if resolve_corrections:
            for rec in eligible:
                if not rec.quarantined and rec.supersedes_record_id:
                    parent = self._records[rec.supersedes_record_id]
                    superseded_ids.add(parent.record_id)
                    superseded_groups.add(parent.dedup_group_id)

        seen_groups: set[str] = set()
        out: list[BiTemporalRecord] = []
        for rec in eligible:
            if resolve_corrections and (
                rec.record_id in superseded_ids
                or (
                    rec.dedup_group_id in superseded_groups
                    and not rec.supersedes_record_id
                )
            ):
                continue
            if not include_quarantined and rec.quarantined:
                continue
            if target_ent is not None and target_ent not in rec.entities:
                continue
            if deduplicate:
                if rec.dedup_group_id in seen_groups:
                    continue
                seen_groups.add(rec.dedup_group_id)
            out.append(rec)
        out.sort(key=lambda r: (_parse_utc(r.observed_at_utc), r.record_id))
        return out

    def save_jsonl(self, path: Path) -> int:
        """Atomically persist all records (including quarantined provenance) to JSONL."""
        target = Path(path)
        target.parent.mkdir(parents=True, exist_ok=True)
        tmp = target.with_suffix(target.suffix + ".tmp")
        lines: list[str] = []
        for rec in self._all_records():
            payload = asdict(rec)
            payload["entities"] = list(rec.entities)
            lines.append(json.dumps(payload, sort_keys=True, ensure_ascii=False))
        data = ("\n".join(lines) + ("\n" if lines else "")).encode("utf-8")
        with tmp.open("wb") as f:
            f.write(data)
            f.flush()
            os.fsync(f.fileno())
        os.replace(tmp, target)
        return len(lines)

    def _all_records(self) -> Iterator[BiTemporalRecord]:
        yield from self._records.values()
        if self._jsonl_quarantine:
            # Malformed-line IDs are for auditing only. Allocate their display
            # IDs after known filing IDs so markers never claim a filing ID.
            used_ids = set(self._records)
            next_suffix: dict[str, int] = {}
            for marker in self._jsonl_quarantine:
                record_id = marker.record_id
                suffix = next_suffix.get(marker.record_id, 1)
                while record_id in used_ids:
                    record_id = f"{marker.record_id}-{suffix}"
                    suffix += 1
                next_suffix[marker.record_id] = suffix
                used_ids.add(record_id)
                yield marker if record_id == marker.record_id else replace(marker, record_id=record_id)

    def _append_quarantined_jsonl(self, record_id: str, digest: str, reason: str) -> None:
        marker = BiTemporalRecord(
            record_id=record_id,
            source=_CORRUPT_JSONL_SOURCE,
            published_at_utc="1970-01-01T00:00:00Z",
            observed_at_utc="1970-01-01T00:00:00Z",
            entities=(),
            text="",
            content_sha256=digest,
            dedup_group_id=f"grp-{digest[:16]}",
            quarantined=True,
            quarantine_reason=reason,
        )
        self._jsonl_quarantine.append(marker)

    @classmethod
    def load_jsonl(cls, path: Path) -> BiTemporalNewsStore:
        """Load records from JSONL; malformed or untrusted lines are quarantined."""
        store = cls()
        target = Path(path)
        if not target.is_file():
            return store
        raw = target.read_text(encoding="utf-8")
        for idx, line in enumerate(raw.splitlines(), start=1):
            stripped = line.strip()
            if not stripped:
                continue
            try:
                obj = json.loads(stripped)
                if not isinstance(obj, dict):
                    raise TypeError("line is not a JSON object")
                if obj.get("source") == _CORRUPT_JSONL_SOURCE:
                    # Preserve stored quarantine provenance across load/save.
                    record_id = str(obj["record_id"]).strip()
                    digest = str(obj["content_sha256"])
                    reason = str(obj["quarantine_reason"])
                    if not (
                        _MALFORMED_RECORD_ID.fullmatch(record_id)
                        and re.fullmatch(r"[0-9a-f]{64}", digest)
                        and reason.startswith("MALFORMED_JSONL:")
                    ):
                        raise ValueError("invalid malformed JSONL marker")
                    store._append_quarantined_jsonl(record_id, digest, reason)
                    continue
                entities_raw = obj.get("entities") or []
                if not isinstance(entities_raw, list):
                    entities_raw = []
                store.ingest(
                    record_id=str(obj["record_id"]),
                    source=str(obj.get("source", "unknown")),
                    published_at_utc=str(obj["published_at_utc"]),
                    observed_at_utc=str(obj["observed_at_utc"]),
                    entities=[str(e) for e in entities_raw],
                    text=str(obj.get("text", "")),
                    supersedes_record_id=(
                        str(obj["supersedes_record_id"])
                        if obj.get("supersedes_record_id") is not None
                        else None
                    ),
                )
            except (KeyError, TypeError, ValueError, json.JSONDecodeError) as exc:
                digest = compute_content_sha256(stripped)
                store._append_quarantined_jsonl(
                    f"malformed-line-{idx}", digest, f"MALFORMED_JSONL:{exc}",
                )
        return store

    def export_grounded_facts(
        self,
        as_of_utc: str,
        *,
        entity: str | None = None,
    ) -> dict[str, object]:
        """Export redacted summary counts suitable for `ai_provider.GroundedContext`."""
        cutoff = _parse_utc(as_of_utc)
        visible = self.query_as_of(as_of_utc, entity=entity, include_quarantined=False)
        all_eligible = [
            r for r in self._all_records() if _parse_utc(r.observed_at_utc) <= cutoff
        ]
        if entity:
            target = entity.strip().upper()
            all_eligible = [r for r in all_eligible if target in r.entities]
        quarantined_count = sum(1 for r in all_eligible if r.quarantined)
        correction_count = sum(1 for r in visible if r.supersedes_record_id)
        return {
            "as_of_utc": cutoff.isoformat().replace("+00:00", "Z"),
            "visible_count": len(visible),
            "quarantined_count": quarantined_count,
            "correction_count": correction_count,
            "record_ids": ",".join(r.record_id for r in visible[:16]),
            "classification": "SIMULATION_ONLY",
            "providers_off": True,
        }
