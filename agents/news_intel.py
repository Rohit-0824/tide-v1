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
from dataclasses import asdict, dataclass
from datetime import UTC, datetime
from pathlib import Path

SIMULATION_ONLY = True
PROVIDERS_OFF = True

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
        self._records: list[BiTemporalRecord] = []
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
        if not record_id.strip():
            raise ValueError("record_id must be non-empty")
        pub_dt = _parse_utc(published_at_utc)
        obs_dt = _parse_utc(observed_at_utc)
        norm_entities = tuple(sorted({e.strip().upper() for e in entities if e.strip()}))
        digest = compute_content_sha256(text)
        group_id = self._sha_to_group.setdefault(digest, f"grp-{digest[:16]}")
        clean_supersedes = supersedes_record_id.strip() if supersedes_record_id else None

        quarantined = False
        reason: str | None = None

        bad, bad_reason = is_untrusted_or_injection(text)
        if bad:
            quarantined = True
            reason = bad_reason
        elif pub_dt > obs_dt:
            quarantined = True
            reason = "FUTURE_PUBLISHED_TIMESTAMP"
        elif clean_supersedes is None:
            # Contradiction detection runs on non-correction claims so legitimate
            # later corrections (explicitly linked via supersedes_record_id) are
            # preserved as auditable revisions rather than falsely quarantined.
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
            record_id=record_id.strip(),
            source=source.strip() or "unknown",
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
        self._records.append(rec)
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
        eligible = [
            rec for rec in self._records if _parse_utc(rec.observed_at_utc) <= cutoff
        ]
        superseded_ids: set[str] = set()
        superseded_groups: set[str] = set()
        if resolve_corrections:
            by_id = {r.record_id: r for r in eligible}
            for rec in eligible:
                if not rec.quarantined and rec.supersedes_record_id:
                    target_rec = by_id.get(rec.supersedes_record_id)
                    if target_rec is not None and (
                        rec.source == target_rec.source
                        or set(rec.entities).intersection(target_rec.entities)
                    ):
                        superseded_ids.add(rec.supersedes_record_id)
                        superseded_groups.add(target_rec.dedup_group_id)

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
        for rec in self._records:
            payload = asdict(rec)
            payload["entities"] = list(rec.entities)
            lines.append(json.dumps(payload, sort_keys=True, ensure_ascii=False))
        data = ("\n".join(lines) + ("\n" if lines else "")).encode("utf-8")
        with tmp.open("wb") as f:
            f.write(data)
            f.flush()
            os.fsync(f.fileno())
        os.replace(tmp, target)
        return len(self._records)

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
                        if obj.get("supersedes_record_id")
                        else None
                    ),
                )
            except (KeyError, TypeError, ValueError, json.JSONDecodeError) as exc:
                now_utc = "1970-01-01T00:00:00Z"
                digest = compute_content_sha256(stripped)
                store._records.append(
                    BiTemporalRecord(
                        record_id=f"malformed-line-{idx}",
                        source="corrupt-jsonl",
                        published_at_utc=now_utc,
                        observed_at_utc=now_utc,
                        entities=(),
                        text="",
                        content_sha256=digest,
                        dedup_group_id=f"grp-{digest[:16]}",
                        quarantined=True,
                        quarantine_reason=f"MALFORMED_JSONL:{exc}",
                        supersedes_record_id=None,
                    )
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
            r for r in self._records if _parse_utc(r.observed_at_utc) <= cutoff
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
