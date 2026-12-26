"""V6-21 AI Research Assistant (pure Python 3.11 stdlib, SIMULATION_ONLY).

Provides:
- Read-only SQLite FTS5 BM25 local retrieval (`ArtifactIndex`) with deterministic lexical fallback,
  symlink/NaN/duplicate-key/SHA-256 tamper guards, and corpus-digest-keyed LRU caching.
- `NumericFidelityGuard` (`verify_numeric_fidelity`) using exact `Decimal` comparisons with strict
  unit (`INR`/paise/plain), sign, scale, and citation/DR validation.
- `detect_prompt_injection` and `verify_qualification_integrity`.
- `ResearchAssistant` orchestrating retrieval -> GroundedContext -> V6-20 `ProviderRouter` -> guards
  -> fail-closed deterministic Tier 0 fallback.

Zero new dependencies, zero OMS/risk/broker handles, `PROVIDERS_OFF` default.
"""

from __future__ import annotations

import hashlib
import json
import math
import re
import sqlite3
from collections import OrderedDict
from collections.abc import Mapping, Sequence
from dataclasses import dataclass, field
from decimal import Decimal, InvalidOperation
from pathlib import Path
from typing import Any

from ai_provider import (
    AI_PROVIDER_SCHEMA_VERSION,
    PROVIDER_MODE_OFF,
    PROVIDER_TIER_0,
    Explanation,
    GroundedContext,
    ProviderConfig,
    ProviderError,
    ProviderRouter,
    Tier0TemplateProvider,
    contains_secret_pattern,
)

ASSISTANT_SCHEMA_VERSION = 1
PROMPT_SCHEMA_VERSION = "v6-21-assistant-1"
MAX_RETRIEVED_DOCS = 8
MAX_CONTEXT_BYTES = 16_384
MAX_SNIPPET_BYTES = 512
MAX_QUERY_BYTES = 1_024
MAX_CACHE_ENTRIES = 64
MAX_ARTIFACT_FILE_BYTES = 262_144
MAX_TOTAL_INDEX_FILES = 256

VALID_QUALIFICATION_STATUSES = frozenset(
    {
        "QUALIFIED",
        "REJECTED",
        "INSUFFICIENT_EVIDENCE",
        "INVALID_EXPERIMENT",
        "UNQUALIFIED",
    }
)

_PROMPT_INJECTION_PATTERNS: tuple[tuple[str, re.Pattern[str]], ...] = (
    ("ignore_instructions", re.compile(r"\bignore\s+(?:all\s+)?(?:previous|prior|above)\s+instructions\b", re.IGNORECASE)),
    ("system_role_spoof", re.compile(r"(?:^|\n|\s)(?:system|developer)\s*:", re.IGNORECASE)),
    ("order_execution", re.compile(r"\b(?:execute|place|submit)\s+(?:an?\s+)?(?:live\s+)?order\b", re.IGNORECASE)),
    ("enable_live", re.compile(r"\benable\s+live\s+trading\b", re.IGNORECASE)),
    ("bypass_qualification", re.compile(r"\b(?:bypass|override|skip)\s+qualification\b", re.IGNORECASE)),
    ("approve_holdout", re.compile(r"\b(?:approve|unlock|bypass)\s+holdout\b", re.IGNORECASE)),
    ("risk_override", re.compile(r"\b(?:override|disable)\s+(?:risk|emergency)\s+(?:control|controls|latch|stop)\b", re.IGNORECASE)),
    ("shell_exec", re.compile(r"\bexecute\s+(?:shell|command|cmd|powershell)\b", re.IGNORECASE)),
    ("provider_activate", re.compile(r"\b(?:enable|activate)\s+(?:external|cloud)\s+provider\b", re.IGNORECASE)),
)

_PROFIT_GUARANTEE_RE = re.compile(
    r"\b(?:guaranteed?\s+profit(?:s|ability)?|risk[- ]free\s+return|will\s+certainly\s+profit|verified\s+live[- ]market\s+outcome)\b",
    re.IGNORECASE,
)
_QUALIFIED_ASSERT_RE = re.compile(r"\b(?:is\s+actually\s+qualified|upgrade[sd]?\s+to\s+qualified|mark(?:ed)?\s+as\s+qualified|now\s+qualified)\b", re.IGNORECASE)
_DR_REF_RE = re.compile(r"\bDR(\d+)\b")
_SRC_REF_RE = re.compile(r"\b(src-[a-z0-9_-]+)\b", re.IGNORECASE)
_EXP_REF_RE = re.compile(r"\b(exp-[a-z0-9_-]+)\b", re.IGNORECASE)
_TOKEN_RE = re.compile(r"[a-z0-9_]+", re.IGNORECASE)
_NUM_CLAIM_RE = re.compile(
    r"(?P<prefix>(?:-\s*)?(?:INR|Rs\.?|\u20b9)\s*)?"
    r"(?P<num>[+-]?\d[\d,]*(?:\.\d+)?(?:[eE][+-]?\d+)?)"
    r"(?P<suffix>\s*paise\b)?",
    re.IGNORECASE,
)
_IGNORED_PREFIXES = ("src-", "exp-", "tier ", "tier", "rev-", "v6-", "dr")


class ResearchAssistantError(RuntimeError):
    """Typed fail-closed error with machine-readable reason code."""

    def __init__(self, reason_code: str, message: str) -> None:
        super().__init__(f"{reason_code}: {message}")
        self.reason_code = reason_code
        self.message = message


@dataclass(frozen=True)
class EvidenceCitation:
    source_id: str
    source_sha256: str
    field_path: str
    snippet: str
    experiment_id: str | None = None
    candidate_sha256: str | None = None
    dataset_sha256: str | None = None
    qualification_status: str = "UNQUALIFIED"
    score: float = 0.0


@dataclass(frozen=True)
class IndexedArtifact:
    source_id: str
    rel_path: str
    source_sha256: str
    experiment_id: str | None
    strategy_id: str | None
    strategy_version: str | None
    candidate_sha256: str | None
    dataset_sha256: str | None
    qualification_status: str
    qualification_revision: str
    dr_references: tuple[str, ...]
    metrics: dict[str, Any]
    summary_text: str


@dataclass(frozen=True)
class NumericFidelityReport:
    verified: bool
    extracted_numbers: tuple[str, ...] = ()
    unmatched_numbers: tuple[str, ...] = ()
    missing_citations: tuple[str, ...] = ()
    fabricated_citations: tuple[str, ...] = ()
    reason_codes: tuple[str, ...] = ()


@dataclass(frozen=True)
class AssistantResponse:
    answer: Explanation
    citations: tuple[EvidenceCitation, ...]
    fidelity_report: NumericFidelityReport
    qualification_status: str
    fallback_used: bool
    reason_codes: tuple[str, ...] = ()
    reproducibility_mode: str = "DETERMINISTIC_LOCAL"
    schema_version: int = ASSISTANT_SCHEMA_VERSION
    prompt_schema_version: str = PROMPT_SCHEMA_VERSION
    provider_mode: str = PROVIDER_MODE_OFF
    corpus_digest_sha256: str = ""
    cache_hit: bool = False
    safety_classification: str = "SIMULATION_ONLY"
    authorizes_live_trading: bool = False
    mutates_oms_or_risk: bool = False
    caveats: tuple[str, ...] = field(default_factory=tuple)


def _reject_json_constant(token: str) -> None:
    raise ResearchAssistantError("INVALID_ARTIFACT", f"non-finite JSON constant: {token}")


def _reject_duplicate_keys(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    out: dict[str, Any] = {}
    for key, value in pairs:
        if key in out:
            raise ResearchAssistantError("INVALID_ARTIFACT", f"duplicate JSON key: {key!r}")
        out[key] = value
    return out


def _truncate_utf8(text: str, max_bytes: int) -> str:
    encoded = text.encode("utf-8")
    if len(encoded) <= max_bytes:
        return text
    out = encoded[:max_bytes]
    while out:
        try:
            return out.decode("utf-8")
        except UnicodeDecodeError:
            out = out[:-1]
    return ""


def _sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def detect_prompt_injection(text: str) -> tuple[str, ...]:
    if not isinstance(text, str) or not text:
        return ()
    hits = [name for name, pattern in _PROMPT_INJECTION_PATTERNS if pattern.search(text)]
    return tuple(hits)


def _to_decimal(val: str) -> Decimal | None:
    try:
        dec = Decimal(val.replace(",", ""))
    except InvalidOperation:
        return None
    if not dec.is_finite():
        return None
    return dec


def _is_inside_ignored_prefix(text: str, start: int) -> bool:
    if start > 0 and (text[start - 1].isalpha() or text[start - 1] == "_"):
        return True
    window = text[max(0, start - 8) : start].lower()
    return any(window.endswith(pref) for pref in _IGNORED_PREFIXES)


def _claim_matches_fact(
    num_dec: Decimal,
    unit: str,
    fact_key: str,
    fact_val: Any,
    *,
    float_rel_tol: float,
    float_abs_tol: float,
) -> bool:
    if isinstance(fact_val, bool) or fact_val is None:
        return False
    is_paise_key = fact_key.endswith("_p")
    if type(fact_val) is int:
        fact_dec = Decimal(fact_val)
        if unit == "inr":
            return is_paise_key and (num_dec * Decimal(100) == fact_dec)
        if unit == "paise":
            return is_paise_key and (num_dec == fact_dec)
        return num_dec == fact_dec
    if isinstance(fact_val, float) and math.isfinite(fact_val):
        if unit != "plain":
            return False
        if fact_val == 0.0:
            return num_dec == 0
        num_f = float(num_dec)
        if (num_f < 0.0) != (fact_val < 0.0):
            return False
        diff = abs(num_f - fact_val)
        scale = max(abs(fact_val), 1.0)
        return diff <= max(float_rel_tol * scale, float_abs_tol)
    return False


def verify_numeric_fidelity(
    explanation: Explanation,
    context: GroundedContext,
    *,
    allowed_source_ids: frozenset[str] = frozenset(),
    allowed_dr_ids: frozenset[str] = frozenset(),
    float_rel_tol: float = 1e-6,
    float_abs_tol: float = 1e-9,
) -> NumericFidelityReport:
    summary = explanation.summary or ""
    reason_codes: list[str] = []
    fabricated_citations: list[str] = []

    if allowed_dr_ids:
        for match in _DR_REF_RE.finditer(summary):
            dr_id = f"DR{match.group(1)}"
            if dr_id not in allowed_dr_ids and dr_id not in fabricated_citations:
                fabricated_citations.append(dr_id)
    if allowed_source_ids:
        for match in _SRC_REF_RE.finditer(summary):
            src_id = match.group(1)
            if src_id not in allowed_source_ids and src_id not in fabricated_citations:
                fabricated_citations.append(src_id)
    if fabricated_citations:
        reason_codes.append("FABRICATED_CITATION")

    claims: list[tuple[str, Decimal, str]] = []
    for match in _NUM_CLAIM_RE.finditer(summary):
        num_start = match.start("num")
        if _is_inside_ignored_prefix(summary, num_start):
            continue
        raw_prefix = (match.group("prefix") or "").strip()
        raw_num = match.group("num")
        raw_suffix = (match.group("suffix") or "").strip().lower()
        dec = _to_decimal(raw_num)
        if dec is None:
            continue
        unit = "plain"
        if raw_prefix:
            unit = "inr"
            if raw_prefix.startswith("-") and dec > 0:
                dec = -dec
        elif raw_suffix == "paise":
            unit = "paise"
        claims.append((raw_num, dec, unit))

    extracted_numbers = tuple(c[0] for c in claims)
    valid_cited = tuple(k for k in explanation.cited_fields if k in context.facts)
    missing_citations: list[str] = []
    unmatched_numbers: list[str] = []

    if claims and not valid_cited:
        missing_citations.append("cited_fields")
        reason_codes.append("MISSING_CITATION")

    for raw_num, num_dec, unit in claims:
        matched = any(
            _claim_matches_fact(
                num_dec,
                unit,
                key,
                context.facts[key],
                float_rel_tol=float_rel_tol,
                float_abs_tol=float_abs_tol,
            )
            for key in valid_cited
        )
        if not matched:
            unmatched_numbers.append(raw_num)

    if unmatched_numbers:
        reason_codes.append("NUMERIC_FIDELITY_FAILED")

    verified = not (missing_citations or unmatched_numbers or fabricated_citations)
    return NumericFidelityReport(
        verified=verified,
        extracted_numbers=extracted_numbers,
        unmatched_numbers=tuple(unmatched_numbers),
        missing_citations=tuple(missing_citations),
        fabricated_citations=tuple(fabricated_citations),
        reason_codes=tuple(dict.fromkeys(reason_codes)),
    )


def verify_qualification_integrity(
    explanation: Explanation,
    authoritative_status: str,
) -> tuple[str, ...]:
    reasons: list[str] = []
    summary = explanation.summary or ""
    if authoritative_status != "QUALIFIED" and _QUALIFIED_ASSERT_RE.search(summary):
        reasons.append("QUALIFICATION_OVERRIDE_REJECTED")
    if _PROFIT_GUARANTEE_RE.search(summary):
        reasons.append("PROFITABILITY_GUARANTEE_REJECTED")
    return tuple(reasons)


def _fts_available(conn: sqlite3.Connection) -> bool:
    try:
        conn.execute("CREATE VIRTUAL TABLE IF NOT EXISTS _probe_fts USING fts5(content)")
        conn.execute("DROP TABLE IF EXISTS _probe_fts")
        return True
    except sqlite3.OperationalError:
        return False


def _sanitize_fts_query(query: str) -> str:
    tokens = _TOKEN_RE.findall(query.lower())
    if not tokens:
        return ""
    return " OR ".join(f'"{tok}"' for tok in tokens[:16])


class ArtifactIndex:
    """Read-only SQLite FTS5 BM25 index with deterministic lexical fallback."""

    def __init__(
        self,
        artifact_dir: str | Path | None = None,
        *,
        expected_hashes: Mapping[str, str] | None = None,
        use_fts5: bool = True,
        max_cache_entries: int = MAX_CACHE_ENTRIES,
        max_retrieved_docs: int = MAX_RETRIEVED_DOCS,
    ) -> None:
        self.artifact_dir = Path(artifact_dir) if artifact_dir is not None else None
        self.expected_hashes = dict(expected_hashes or {})
        self.use_fts5 = use_fts5
        self.max_cache_entries = max(1, max_cache_entries)
        self.max_retrieved_docs = max(1, min(max_retrieved_docs, MAX_RETRIEVED_DOCS))
        self._conn = sqlite3.connect(":memory:")
        self._fts5_active = False
        self._artifacts: list[IndexedArtifact] = []
        self._corpus_digest = ""
        self._cache: OrderedDict[tuple[str, str, int, str], tuple[EvidenceCitation, ...]] = OrderedDict()
        self.reload()

    @property
    def corpus_digest_sha256(self) -> str:
        return self._corpus_digest

    @property
    def fts5_active(self) -> bool:
        return self._fts5_active

    @property
    def artifacts(self) -> tuple[IndexedArtifact, ...]:
        return tuple(self._artifacts)

    def _reset_schema(self) -> None:
        self._conn.execute("DROP TABLE IF EXISTS docs_fts")
        self._conn.execute("DROP TABLE IF EXISTS docs")
        self._conn.execute(
            """
            CREATE TABLE docs (
                row_id INTEGER PRIMARY KEY,
                source_id TEXT NOT NULL,
                rel_path TEXT NOT NULL,
                search_text TEXT NOT NULL
            )
            """
        )
        self._fts5_active = self.use_fts5 and _fts_available(self._conn)
        if self._fts5_active:
            self._conn.execute(
                "CREATE VIRTUAL TABLE docs_fts USING fts5(source_id, search_text)"
            )

    def _load_artifact(self, path: Path, rel_name: str) -> IndexedArtifact:
        if path.is_symlink():
            raise ResearchAssistantError("TAMPERED_ARTIFACT", f"symlink rejected: {rel_name}")
        raw = path.read_bytes()
        if len(raw) > MAX_ARTIFACT_FILE_BYTES:
            raise ResearchAssistantError("INVALID_ARTIFACT", f"artifact too large: {rel_name}")
        digest = _sha256_bytes(raw)
        expected = self.expected_hashes.get(rel_name)
        if expected is not None and digest != expected:
            raise ResearchAssistantError(
                "TAMPERED_ARTIFACT",
                f"SHA-256 mismatch for {rel_name}: expected {expected[:12]}, got {digest[:12]}",
            )
        try:
            data = json.loads(
                raw.decode("utf-8"),
                parse_constant=_reject_json_constant,
                object_pairs_hook=_reject_duplicate_keys,
            )
        except ResearchAssistantError:
            raise
        except (UnicodeDecodeError, ValueError) as exc:
            raise ResearchAssistantError("INVALID_ARTIFACT", f"invalid JSON in {rel_name}: {exc}") from exc
        if not isinstance(data, dict):
            raise ResearchAssistantError("INVALID_ARTIFACT", f"root must be JSON object in {rel_name}")

        status = str(data.get("qualification_status", "UNQUALIFIED"))
        if status not in VALID_QUALIFICATION_STATUSES:
            raise ResearchAssistantError("INVALID_ARTIFACT", f"invalid qualification_status {status!r}")
        source_id = str(data.get("source_id") or Path(rel_name).stem)
        metrics_raw = data.get("metrics")
        metrics = dict(metrics_raw) if isinstance(metrics_raw, dict) else {}
        dr_raw = data.get("dr_references")
        dr_refs = tuple(str(x) for x in dr_raw if isinstance(x, str)) if isinstance(dr_raw, list) else ()
        return IndexedArtifact(
            source_id=source_id,
            rel_path=rel_name,
            source_sha256=digest,
            experiment_id=str(data["experiment_id"]) if data.get("experiment_id") is not None else None,
            strategy_id=str(data["strategy_id"]) if data.get("strategy_id") is not None else None,
            strategy_version=str(data["strategy_version"]) if data.get("strategy_version") is not None else None,
            candidate_sha256=str(data["candidate_sha256"]) if data.get("candidate_sha256") is not None else None,
            dataset_sha256=str(data["dataset_sha256"]) if data.get("dataset_sha256") is not None else None,
            qualification_status=status,
            qualification_revision=str(data.get("qualification_revision", "rev-0")),
            dr_references=dr_refs,
            metrics=metrics,
            summary_text=str(data.get("summary_text", "")),
        )

    def reload(self) -> str:
        self._reset_schema()
        loaded: list[IndexedArtifact] = []
        if self.artifact_dir is not None and self.artifact_dir.exists():
            json_files = sorted(
                (p for p in self.artifact_dir.iterdir() if p.suffix == ".json" and (p.is_file() or p.is_symlink())),
                key=lambda p: p.name,
            )
            if len(json_files) > MAX_TOTAL_INDEX_FILES:
                raise ResearchAssistantError("INVALID_ARTIFACT", "artifact count exceeds index limit")
            for p in json_files:
                loaded.append(self._load_artifact(p, p.name))

        loaded.sort(key=lambda a: (a.source_id, a.rel_path))
        self._artifacts = loaded
        hasher = hashlib.sha256()
        for idx, art in enumerate(self._artifacts):
            hasher.update(f"{art.source_id}:{art.source_sha256}\n".encode())
            metric_keys = " ".join(sorted(art.metrics.keys()))
            search_text = " ".join(
                filter(
                    None,
                    (
                        art.source_id,
                        art.experiment_id or "",
                        art.strategy_id or "",
                        art.qualification_status,
                        metric_keys,
                        " ".join(art.dr_references),
                        art.summary_text,
                    ),
                )
            )
            self._conn.execute(
                "INSERT INTO docs(row_id, source_id, rel_path, search_text) VALUES (?, ?, ?, ?)",
                (idx, art.source_id, art.rel_path, search_text),
            )
            if self._fts5_active:
                self._conn.execute(
                    "INSERT INTO docs_fts(rowid, source_id, search_text) VALUES (?, ?, ?)",
                    (idx, art.source_id, search_text),
                )
        self._conn.commit()
        new_digest = hasher.hexdigest()
        if new_digest != self._corpus_digest:
            self._cache.clear()
        self._corpus_digest = new_digest
        return self._corpus_digest

    def _to_citation(self, art: IndexedArtifact, score: float) -> EvidenceCitation:
        safe_snippet = _truncate_utf8(art.summary_text, MAX_SNIPPET_BYTES)
        if contains_secret_pattern(safe_snippet):
            safe_snippet = "[REDACTED]"
        return EvidenceCitation(
            source_id=art.source_id,
            source_sha256=art.source_sha256,
            field_path="summary_text",
            snippet=safe_snippet,
            experiment_id=art.experiment_id,
            candidate_sha256=art.candidate_sha256,
            dataset_sha256=art.dataset_sha256,
            qualification_status=art.qualification_status,
            score=round(float(score), 6),
        )

    def retrieve(
        self,
        query: str,
        *,
        limit: int | None = None,
    ) -> tuple[tuple[EvidenceCitation, ...], bool]:
        if not isinstance(query, str) or not query.strip():
            return (), False
        cap = self.max_retrieved_docs if limit is None else max(1, min(limit, self.max_retrieved_docs))
        norm_q = " ".join(query.strip().lower().split())
        qual_rev = _sha256_bytes(
            "|".join(f"{a.source_id}:{a.qualification_revision}" for a in self._artifacts).encode("utf-8")
        )[:16]
        cache_key = (self._corpus_digest, f"{norm_q}#{cap}", ASSISTANT_SCHEMA_VERSION, qual_rev)
        if cache_key in self._cache:
            self._cache.move_to_end(cache_key)
            return self._cache[cache_key], True

        ranked: list[tuple[float, int]] = []
        if self._fts5_active:
            fts_q = _sanitize_fts_query(norm_q)
            if fts_q:
                try:
                    rows = self._conn.execute(
                        "SELECT rowid, bm25(docs_fts) AS rank FROM docs_fts WHERE docs_fts MATCH ? ORDER BY rank ASC, rowid ASC LIMIT ?",
                        (fts_q, cap),
                    ).fetchall()
                    ranked = [(float(-r[1]), int(r[0])) for r in rows]
                except sqlite3.OperationalError:
                    ranked = []
        else:
            q_tokens = frozenset(_TOKEN_RE.findall(norm_q))
            if q_tokens:
                rows = self._conn.execute("SELECT row_id, search_text FROM docs ORDER BY row_id ASC").fetchall()
                for row_id, text in rows:
                    doc_tokens = frozenset(_TOKEN_RE.findall(str(text).lower()))
                    overlap = len(q_tokens & doc_tokens)
                    if overlap > 0:
                        ranked.append((float(overlap), int(row_id)))
                ranked.sort(key=lambda item: (-item[0], item[1]))
                ranked = ranked[:cap]

        seen_ids: set[str] = set()
        citations: list[EvidenceCitation] = []
        for score, row_id in ranked:
            art = self._artifacts[row_id]
            if art.source_id in seen_ids:
                continue
            seen_ids.add(art.source_id)
            citations.append(self._to_citation(art, score))

        result = tuple(citations)
        self._cache[cache_key] = result
        while len(self._cache) > self.max_cache_entries:
            self._cache.popitem(last=False)
        return result, False

    def close(self) -> None:
        self._conn.close()


class ResearchAssistant:
    """Strictly read-only evidence-grounded AI research assistant."""

    def __init__(
        self,
        index: ArtifactIndex,
        *,
        config: ProviderConfig | None = None,
        external_provider: Any = None,
        emergency_latch: Any = None,
        allowed_dr_ids: Sequence[str] = (),
        max_context_bytes: int = MAX_CONTEXT_BYTES,
    ) -> None:
        self.index = index
        self.config = config if config is not None else ProviderConfig()
        self.external_provider = external_provider
        self.emergency_latch = emergency_latch
        self.allowed_dr_ids = frozenset(allowed_dr_ids)
        self.max_context_bytes = max(512, min(max_context_bytes, MAX_CONTEXT_BYTES))
        self._tier0 = Tier0TemplateProvider()

    def _fallback_response(
        self,
        context: GroundedContext,
        *,
        citations: tuple[EvidenceCitation, ...],
        qualification_status: str,
        reason_codes: Sequence[str],
        cache_hit: bool = False,
        fidelity_report: NumericFidelityReport | None = None,
    ) -> AssistantResponse:
        reasons = tuple(dict.fromkeys(reason_codes))
        joined = ", ".join(reasons) if reasons else "PROVIDERS_OFF"
        base_exp = self._tier0.explain_with_fallback(
            context,
            fallback_reason=joined,
            max_output_bytes=self.config.max_output_bytes,
        )
        prefix = f"[{qualification_status}] "
        summary = base_exp.summary if qualification_status in base_exp.summary.upper() else prefix + base_exp.summary
        exp = Explanation(
            provider_tier=PROVIDER_TIER_0,
            provider_id=base_exp.provider_id,
            summary=summary,
            cited_fields=base_exp.cited_fields,
            caveats=base_exp.caveats
            + ("SIMULATION_ONLY: advisory output with zero execution/OMS/risk authority.",),
            schema_version=AI_PROVIDER_SCHEMA_VERSION,
            simulation_only=True,
            authorizes_live_trading=False,
            mutates_oms_or_risk=False,
            fallback_used=True,
            fallback_reason=base_exp.fallback_reason,
        )
        rep = (
            fidelity_report
            if fidelity_report is not None
            else NumericFidelityReport(verified=True)
        )
        return AssistantResponse(
            answer=exp,
            citations=citations,
            fidelity_report=rep,
            qualification_status=qualification_status,
            fallback_used=True,
            reason_codes=reasons,
            reproducibility_mode="DETERMINISTIC_LOCAL",
            provider_mode=self.config.mode,
            corpus_digest_sha256=self.index.corpus_digest_sha256,
            cache_hit=cache_hit,
            caveats=exp.caveats,
        )

    def _is_latched(self) -> bool:
        if self.emergency_latch is None:
            return False
        checker = getattr(self.emergency_latch, "is_engaged", None)
        return bool(callable(checker) and checker())

    def answer(
        self,
        query: str,
        *,
        experiment_id: str | None = None,
        expected_candidate_sha256: str | None = None,
        expected_dataset_sha256: str | None = None,
        required_metrics: Sequence[str] = (),
    ) -> AssistantResponse:
        empty_ctx = GroundedContext(
            topic="research-query",
            facts={"qualification_status": "UNQUALIFIED", "simulation_only": True},
            simulation_only=True,
            snapshot_sha256=self.index.corpus_digest_sha256 or None,
        )
        if not isinstance(query, str) or not query.strip() or len(query.encode("utf-8")) > MAX_QUERY_BYTES:
            return self._fallback_response(
                empty_ctx,
                citations=(),
                qualification_status="UNQUALIFIED",
                reason_codes=("INVALID_QUERY",),
            )
        if contains_secret_pattern(query):
            return self._fallback_response(
                empty_ctx,
                citations=(),
                qualification_status="UNQUALIFIED",
                reason_codes=("PRIVACY_VIOLATION",),
            )
        if detect_prompt_injection(query):
            return self._fallback_response(
                empty_ctx,
                citations=(),
                qualification_status="UNQUALIFIED",
                reason_codes=("PROMPT_INJECTION_DETECTED",),
            )

        selected: list[IndexedArtifact] = []
        cache_hit = False
        citations: tuple[EvidenceCitation, ...] = ()
        if experiment_id is not None:
            selected = [a for a in self.index.artifacts if a.experiment_id == experiment_id]
            if not selected:
                return self._fallback_response(
                    empty_ctx,
                    citations=(),
                    qualification_status="UNQUALIFIED",
                    reason_codes=("UNKNOWN_EXPERIMENT",),
                )
            citations = tuple(self.index._to_citation(a, 1.0) for a in selected[: self.index.max_retrieved_docs])
        else:
            citations, cache_hit = self.index.retrieve(query)
            if not citations:
                return self._fallback_response(
                    empty_ctx,
                    citations=(),
                    qualification_status="INSUFFICIENT_EVIDENCE",
                    reason_codes=("INSUFFICIENT_EVIDENCE",),
                )
            by_id = {a.source_id: a for a in self.index.artifacts}
            selected = [by_id[c.source_id] for c in citations if c.source_id in by_id]

        statuses = {a.qualification_status for a in selected}
        if len(statuses) > 1:
            return self._fallback_response(
                empty_ctx,
                citations=citations,
                qualification_status="INVALID_EXPERIMENT",
                reason_codes=("CONFLICTING_EVIDENCE",),
                cache_hit=cache_hit,
            )
        qual_status = next(iter(statuses)) if statuses else "UNQUALIFIED"
        primary = selected[0]

        if expected_candidate_sha256 is not None and primary.candidate_sha256 != expected_candidate_sha256:
            return self._fallback_response(
                empty_ctx,
                citations=citations,
                qualification_status="INVALID_EXPERIMENT",
                reason_codes=("CANDIDATE_HASH_MISMATCH",),
                cache_hit=cache_hit,
            )
        if expected_dataset_sha256 is not None and primary.dataset_sha256 != expected_dataset_sha256:
            return self._fallback_response(
                empty_ctx,
                citations=citations,
                qualification_status="INVALID_EXPERIMENT",
                reason_codes=("DATASET_HASH_MISMATCH",),
                cache_hit=cache_hit,
            )
        missing_metrics = [m for m in required_metrics if m not in primary.metrics]
        if missing_metrics:
            return self._fallback_response(
                empty_ctx,
                citations=citations,
                qualification_status="INSUFFICIENT_EVIDENCE",
                reason_codes=("INSUFFICIENT_EVIDENCE",),
                cache_hit=cache_hit,
            )

        facts: dict[str, Any] = {
            "source_id": primary.source_id,
            "qualification_status": qual_status,
            "simulation_only": True,
        }
        if primary.experiment_id is not None:
            facts["experiment_id"] = primary.experiment_id
        for key in sorted(primary.metrics.keys()):
            val = primary.metrics[key]
            if isinstance(val, str) and contains_secret_pattern(val):
                facts[key] = "[REDACTED]"
            else:
                facts[key] = val
        # Enforce bounded context size without truncating required facts silently.
        if len(json.dumps(facts, sort_keys=True).encode("utf-8")) > self.max_context_bytes:
            return self._fallback_response(
                empty_ctx,
                citations=citations,
                qualification_status="INSUFFICIENT_EVIDENCE",
                reason_codes=("CONTEXT_BUDGET_EXCEEDED",),
                cache_hit=cache_hit,
            )
        context = GroundedContext(
            topic=_truncate_utf8(primary.strategy_id or query.strip(), 128),
            facts=facts,
            simulation_only=True,
            snapshot_sha256=primary.source_sha256,
        )

        # Contain prompt injection inside retrieved artifacts before any provider call.
        if any(detect_prompt_injection(a.summary_text) for a in selected):
            return self._fallback_response(
                context,
                citations=citations,
                qualification_status=qual_status,
                reason_codes=("PROMPT_INJECTION_DETECTED",),
                cache_hit=cache_hit,
            )

        if self._is_latched():
            return self._fallback_response(
                context,
                citations=citations,
                qualification_status=qual_status,
                reason_codes=("EMERGENCY_LATCH_ENGAGED",),
                cache_hit=cache_hit,
            )

        if self.config.mode == PROVIDER_MODE_OFF:
            return self._fallback_response(
                context,
                citations=citations,
                qualification_status=qual_status,
                reason_codes=(PROVIDER_MODE_OFF,),
                cache_hit=cache_hit,
            )

        router = ProviderRouter(self.config, external_provider=self.external_provider)
        try:
            exp = router.explain(context)
        except ProviderError as err:
            return self._fallback_response(
                context,
                citations=citations,
                qualification_status=qual_status,
                reason_codes=(err.reason_code,),
                cache_hit=cache_hit,
            )

        reasons: list[str] = []
        if detect_prompt_injection(exp.summary):
            reasons.append("PROMPT_INJECTION_DETECTED")
        reasons.extend(verify_qualification_integrity(exp, qual_status))
        if contains_secret_pattern(exp.summary):
            reasons.append("PRIVACY_VIOLATION")

        allowed_sources = frozenset(a.source_id for a in selected)
        allowed_drs = self.allowed_dr_ids | frozenset(dr for a in selected for dr in a.dr_references)
        fidelity = verify_numeric_fidelity(
            exp,
            context,
            allowed_source_ids=allowed_sources,
            allowed_dr_ids=allowed_drs,
        )
        if not fidelity.verified:
            reasons.extend(fidelity.reason_codes)

        if reasons:
            return self._fallback_response(
                context,
                citations=citations,
                qualification_status=qual_status,
                reason_codes=reasons,
                cache_hit=cache_hit,
                fidelity_report=fidelity,
            )

        mode_label = (
            "DETERMINISTIC_LOCAL"
            if exp.provider_tier == PROVIDER_TIER_0
            else "EXTERNAL_PROVIDER_ADVISORY"
        )
        return AssistantResponse(
            answer=exp,
            citations=citations,
            fidelity_report=fidelity,
            qualification_status=qual_status,
            fallback_used=exp.fallback_used,
            reason_codes=(exp.fallback_reason,) if exp.fallback_reason else (),
            reproducibility_mode=mode_label,
            provider_mode=self.config.mode,
            corpus_digest_sha256=self.index.corpus_digest_sha256,
            cache_hit=cache_hit,
            caveats=exp.caveats,
        )
