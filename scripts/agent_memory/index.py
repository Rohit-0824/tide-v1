"""Incremental update and indexed lookup for the Tide repository memory."""
from __future__ import annotations

import json
import os
import time
from collections import defaultdict
from datetime import datetime, timezone
from pathlib import Path

from .sources import (
    discover_files,
    extract_dependencies,
    extract_evidence,
    sha256_bytes,
)
from .symbols import extract_symbols
from .textutil import collapse, kind_for, language_for, package_for, should_index

MEMORY_DIR = ".agent-memory"
INDEX_VERSION = 1
MAX_QUERY_LIMIT = 200


def load_jsonl(path: Path) -> list[dict]:
    if not path.is_file():
        return []
    records: list[dict] = []
    with path.open("r", encoding="utf-8") as handle:
        for line in handle:
            line = line.strip()
            if not line:
                continue
            try:
                record = json.loads(line)
            except json.JSONDecodeError:
                continue
            if isinstance(record, dict):
                records.append(record)
    return records


def _atomic_write(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    temp = path.with_name(path.name + ".tmp")
    with temp.open("w", encoding="utf-8", newline="\n") as handle:
        handle.write(text)
    last_error: Exception | None = None
    for _ in range(6):
        try:
            os.replace(temp, path)
            return
        except PermissionError as exc:
            last_error = exc
            time.sleep(0.05)
    try:
        temp.unlink(missing_ok=True)
    except OSError:
        pass
    assert last_error is not None
    raise last_error


def _write_jsonl(path: Path, records: list[dict]) -> None:
    lines = [
        json.dumps(record, ensure_ascii=False, sort_keys=True, separators=(",", ":"))
        for record in records
    ]
    _atomic_write(path, "\n".join(lines) + ("\n" if lines else ""))


def _utc_now() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def update_index(root: Path, force: bool = False) -> dict:
    root = Path(root).resolve()
    memory = root / MEMORY_DIR
    memory.mkdir(parents=True, exist_ok=True)

    old_files = {
        record["path"]: record
        for record in load_jsonl(memory / "FILES.jsonl")
        if isinstance(record.get("path"), str)
    }
    old_symbols: dict[str, list[dict]] = defaultdict(list)
    for record in load_jsonl(memory / "SYMBOLS.jsonl"):
        if isinstance(record.get("path"), str):
            old_symbols[record["path"]].append(record)
    old_deps: dict[str, list[dict]] = defaultdict(list)
    for record in load_jsonl(memory / "DEPENDENCIES.jsonl"):
        if isinstance(record.get("source"), str):
            old_deps[record["source"]].append(record)
    old_evidence = {
        record["path"]: record
        for record in load_jsonl(memory / "EVIDENCE_INDEX.jsonl")
        if isinstance(record.get("path"), str)
    }

    stats = {
        "index_version": INDEX_VERSION,
        "last_update_utc": _utc_now(),
        "files_total": 0,
        "files_new": 0,
        "files_changed": 0,
        "files_removed": 0,
        "files_rehashed": 0,
        "files_mtime_reused": 0,
        "files_content_reused": 0,
        "files_touched_same_content": 0,
        "files_skipped_binary": 0,
        "bytes_hashed": 0,
        "source_bytes_total": 0,
        "source_bytes_reused_without_read": 0,
        "symbols_total": 0,
        "dependencies_total": 0,
        "evidence_records_total": 0,
    }

    new_files: dict[str, dict] = {}
    symbols_by_path: dict[str, list[dict]] = {}
    deps_by_path: dict[str, list[dict]] = {}
    decoded_evidence: dict[str, tuple[str, str, int]] = {}

    for rel in discover_files(root):
        path = root / rel
        try:
            stat = path.stat()
        except OSError:
            continue
        if not should_index(rel, stat.st_size):
            continue
        previous = old_files.get(rel)
        if (
            previous
            and not force
            and previous.get("size") == stat.st_size
            and previous.get("mtime_ns") == stat.st_mtime_ns
            and previous.get("sha256")
        ):
            new_files[rel] = previous
            symbols_by_path[rel] = old_symbols.get(rel, [])
            deps_by_path[rel] = old_deps.get(rel, [])
            stats["files_mtime_reused"] += 1
            stats["source_bytes_reused_without_read"] += stat.st_size
            continue
        try:
            data = path.read_bytes()
        except OSError:
            continue
        if b"\x00" in data[:4096]:
            stats["files_skipped_binary"] += 1
            continue
        stats["files_rehashed"] += 1
        stats["bytes_hashed"] += len(data)
        sha = sha256_bytes(data)

        if previous and previous.get("sha256") == sha:
            record = dict(previous)
            record["size"] = stat.st_size
            record["mtime_ns"] = stat.st_mtime_ns
            new_files[rel] = record
            symbols_by_path[rel] = old_symbols.get(rel, [])
            deps_by_path[rel] = old_deps.get(rel, [])
            stats["files_content_reused"] += 1
            if previous.get("mtime_ns") != stat.st_mtime_ns or previous.get("size") != stat.st_size:
                stats["files_touched_same_content"] += 1
            continue

        text = data.decode("utf-8", errors="replace")
        language = language_for(rel)
        package = package_for(rel)
        kind = kind_for(rel)
        symbols, summary = extract_symbols(rel, text, language, package, sha)
        dependencies = extract_dependencies(rel, text, root)
        top_symbols = [
            symbol.get("symbol")
            for symbol in symbols
            if symbol.get("parent") is None and symbol.get("symbol")
        ][:15]
        record = {
            "path": rel,
            "size": stat.st_size,
            "mtime_ns": stat.st_mtime_ns,
            "sha256": sha,
            "language": language,
            "package": package,
            "kind": kind,
            "summary": summary,
            "top_symbols": top_symbols,
            "symbol_count": len(symbols),
        }
        new_files[rel] = record
        symbols_by_path[rel] = symbols
        deps_by_path[rel] = dependencies
        if previous:
            stats["files_changed"] += 1
        else:
            stats["files_new"] += 1
        if kind == "evidence":
            decoded_evidence[rel] = (text, sha, stat.st_size)

    for rel in old_files:
        if rel not in new_files:
            stats["files_removed"] += 1

    evidence_records: list[dict] = []
    for rel in sorted(new_files):
        record = new_files[rel]
        if record.get("kind") != "evidence":
            continue
        previous = old_evidence.get(rel)
        if previous and previous.get("sha256") == record.get("sha256"):
            evidence_records.append(previous)
            continue
        if rel not in decoded_evidence:
            try:
                data = (root / rel).read_bytes()
                decoded_evidence[rel] = (
                    data.decode("utf-8", errors="replace"),
                    str(record.get("sha256")),
                    int(record.get("size", len(data))),
                )
            except OSError:
                continue
        text, sha, size = decoded_evidence[rel]
        evidence_records.append(extract_evidence(rel, text, sha, size))

    files_records = [new_files[rel] for rel in sorted(new_files)]
    symbols_records: list[dict] = []
    for rel in sorted(symbols_by_path):
        symbols_records.extend(
            sorted(
                symbols_by_path[rel],
                key=lambda item: (
                    int(item.get("start_line", 0)),
                    str(item.get("symbol", "")),
                    str(item.get("kind", "")),
                ),
            )
        )
    dependencies_records: list[dict] = []
    seen_dependencies: set[str] = set()
    for rel in sorted(deps_by_path):
        for record in deps_by_path[rel]:
            key = json.dumps(record, ensure_ascii=False, sort_keys=True, separators=(",", ":"))
            if key not in seen_dependencies:
                seen_dependencies.add(key)
                dependencies_records.append(record)

    _write_jsonl(memory / "FILES.jsonl", files_records)
    _write_jsonl(memory / "SYMBOLS.jsonl", symbols_records)
    _write_jsonl(memory / "DEPENDENCIES.jsonl", dependencies_records)
    _write_jsonl(memory / "EVIDENCE_INDEX.jsonl", evidence_records)

    stats["files_total"] = len(files_records)
    stats["symbols_total"] = len(symbols_records)
    stats["dependencies_total"] = len(dependencies_records)
    stats["evidence_records_total"] = len(evidence_records)
    stats["source_bytes_total"] = sum(int(item.get("size", 0)) for item in files_records)
    stats["index_file_bytes"] = {
        name: (memory / name).stat().st_size
        for name in ("FILES.jsonl", "SYMBOLS.jsonl", "DEPENDENCIES.jsonl", "EVIDENCE_INDEX.jsonl")
    }
    _atomic_write(
        memory / "INDEX_STATS.json",
        json.dumps(stats, ensure_ascii=False, indent=2, sort_keys=True) + "\n",
    )
    return stats


def query_symbols(
    root: Path, name: str, *, exact: bool = False, kind: str | None = None, limit: int = 20,
) -> tuple[list[dict], str, dict]:
    root = Path(root).resolve()
    memory = root / MEMORY_DIR
    symbols = load_jsonl(memory / "SYMBOLS.jsonl")
    files = {record["path"]: record for record in load_jsonl(memory / "FILES.jsonl") if "path" in record}
    needle = name.lower()
    matches: list[dict] = []
    for symbol in symbols:
        symbol_name = str(symbol.get("symbol", ""))
        matched = symbol_name.lower() == needle if exact else needle in symbol_name.lower()
        if not matched:
            continue
        if kind and symbol.get("kind") != kind:
            continue
        matches.append(symbol)
    matches.sort(key=lambda item: (str(item.get("path", "")), int(item.get("start_line", 0)), str(item.get("symbol", ""))))
    total_matches = len(matches)
    capped = max(0, min(int(limit), MAX_QUERY_LIMIT))
    shown = matches[:capped] if capped else []
    lines: list[str] = []
    for symbol in shown:
        parent = f" parent={symbol.get('parent')}" if symbol.get("parent") else ""
        signature = collapse(str(symbol.get("signature", "")), 180)
        lines.append(
            f"{symbol.get('path')}:{symbol.get('start_line')}-{symbol.get('end_line')} "
            f"[{symbol.get('kind')}] {symbol.get('symbol')}{parent} | {signature}"
        )
    output = "\n".join(lines) + ("\n" if lines else "")
    unique_files = {str(symbol.get("path")) for symbol in shown}
    full_file_bytes = sum(int(files.get(path, {}).get("size", 0)) for path in unique_files)
    output_bytes = len(output.encode("utf-8"))
    stats = {
        "query": name,
        "exact": exact,
        "kind": kind,
        "total_matches": total_matches,
        "shown_matches": len(shown),
        "unique_files": len(unique_files),
        "output_bytes": output_bytes,
        "full_file_bytes_if_read": full_file_bytes,
        "byte_reduction_ratio": round(full_file_bytes / output_bytes, 2) if output_bytes and full_file_bytes else None,
        "note": "Measured bytes only; not token telemetry.",
    }
    return shown, output, stats


def query_file(root: Path, rel: str) -> tuple[dict | None, str]:
    root = Path(root).resolve()
    rel = rel.replace("\\", "/")
    if rel.startswith("./"):
        rel = rel[2:]
    memory = root / MEMORY_DIR
    files = {record["path"]: record for record in load_jsonl(memory / "FILES.jsonl") if "path" in record}
    record = files.get(rel)
    if not record:
        return None, ""
    symbols = [
        symbol for symbol in load_jsonl(memory / "SYMBOLS.jsonl")
        if symbol.get("path") == rel
    ]
    symbols.sort(key=lambda item: (int(item.get("start_line", 0)), str(item.get("symbol", ""))))
    lines = [
        f"{rel} | {record.get('kind')} | {record.get('language')} | package={record.get('package')} "
        f"| lines_symbols={record.get('symbol_count')} | bytes={record.get('size')} | sha256={record.get('sha256')}",
    ]
    if record.get("summary"):
        lines.append(f"summary: {record.get('summary')}")
    for symbol in symbols:
        lines.append(
            f"  {symbol.get('start_line')}-{symbol.get('end_line')} [{symbol.get('kind')}] {symbol.get('symbol')}"
        )
    return record, "\n".join(lines) + "\n"
