"""Source discovery plus mechanics-only dependency and evidence extraction."""
from __future__ import annotations

import ast
import hashlib
import json
import os
import re
import tomllib
from pathlib import Path
from typing import Any

from .textutil import (
    EXCLUDED_DIRS,
    MAX_FILE_BYTES,
    kind_for,
    language_for,
    package_for,
    sanitize_rust,
    should_index,
)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def discover_files(root: Path) -> list[str]:
    found: list[str] = []
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = sorted(
            d for d in dirnames
            if d.lower() not in EXCLUDED_DIRS and not d.startswith(".git")
        )
        for name in sorted(filenames):
            full = Path(dirpath) / name
            if not full.is_file():
                continue
            rel = full.relative_to(root).as_posix()
            name_l = name.lower()
            if name_l == ".env" or name_l.startswith(".env.") or name_l.startswith(("credentials", "secrets")):
                continue
            if name_l.endswith((".pem", ".key")):
                continue
            suffix = full.suffix.lower()
            if name not in (".gitignore",) and suffix not in {
                ".rs", ".py", ".ps1", ".toml", ".md", ".json", ".jsonl", ".txt",
                ".html", ".css", ".js", ".ts", ".tsx", ".csv", ".yml", ".yaml",
                ".sh", ".bat", ".cmd", ".sql", ".lock",
            }:
                continue
            try:
                size = full.stat().st_size
            except OSError:
                continue
            if should_index(rel, size):
                found.append(rel)
    return sorted(found)


def _dep_record(root: Path, source: str, from_name: str, to_name: str,
                kind: str, verified: bool, evidence: str, extra: dict | None = None) -> dict:
    record = {
        "source": source,
        "from": from_name,
        "to": to_name,
        "kind": kind,
        "verified": bool(verified),
        "evidence": evidence,
        "method": "manifest_or_syntax_extraction",
    }
    if extra:
        record.update(extra)
    return record


def cargo_dependencies(rel: str, text: str, root: Path) -> list[dict]:
    try:
        data = tomllib.loads(text)
    except Exception:
        return []
    package = data.get("package") if isinstance(data.get("package"), dict) else {}
    from_name = package.get("name") or rel
    sections: list[tuple[str, dict]] = []
    for name in ("dependencies", "dev-dependencies", "build-dependencies"):
        value = data.get(name)
        if isinstance(value, dict):
            sections.append((name, value))
    target_table = data.get("target")
    if isinstance(target_table, dict):
        for cfg, cfg_value in target_table.items():
            if not isinstance(cfg_value, dict):
                continue
            for name in ("dependencies", "dev-dependencies", "build-dependencies"):
                value = cfg_value.get(name)
                if isinstance(value, dict):
                    sections.append((f"target.{cfg}.{name}", value))
    records: list[dict] = []
    base = (root / Path(rel).parent).resolve()
    for section, deps in sections:
        for dep_name, spec in deps.items():
            if not isinstance(spec, dict) or "path" not in spec:
                continue
            declared = Path(str(spec["path"]))
            target_abs = (base / declared / "Cargo.toml").resolve()
            try:
                target_rel = target_abs.relative_to(root).as_posix()
                inside = True
            except ValueError:
                target_rel = None
                inside = False
            verified = bool(inside and target_abs.is_file())
            records.append(_dep_record(
                root, rel, from_name, str(dep_name), f"cargo_{section}",
                verified, rel,
                {"target_manifest": target_rel, "verification": "target_manifest_exists"},
            ))
    return records


def rust_module_dependencies(rel: str, text: str, root: Path) -> list[dict]:
    sanitized_lines = sanitize_rust(text).splitlines()
    pattern = re.compile(r"^\s*(?:pub(?:\s*\([^)]*\))?\s+)?mod\s+(\w+)\s*;")
    base = Path(rel).parent
    stem = Path(rel).stem
    records: list[dict] = []
    for idx, line in enumerate(sanitized_lines, start=1):
        match = pattern.match(line)
        if not match:
            continue
        name = match.group(1)
        if stem in ("lib", "main", "mod"):
            candidates = [base / f"{name}.rs", base / name / "mod.rs"]
        else:
            candidates = [base / stem / f"{name}.rs", base / stem / name / "mod.rs"]
        target = next((c for c in candidates if (root / c).is_file()), None)
        if target is None:
            continue
        records.append(_dep_record(
            root, rel, rel, target.as_posix(), "rust_module", True,
            f"{rel}:{idx}", {"verification": "resolved_module_file_exists"},
        ))
    return records


def python_import_dependencies(rel: str, text: str, root: Path) -> list[dict]:
    try:
        tree = ast.parse(text)
    except SyntaxError:
        return []
    base = Path(rel).parent
    records: list[dict] = []
    seen: set[str] = set()

    def add(module: str, line: int) -> None:
        if not module or module in seen:
            return
        candidate = base / (module.split(".")[0] + ".py")
        if not (root / candidate).is_file():
            return
        seen.add(module)
        records.append(_dep_record(
            root, rel, rel, candidate.as_posix(), "python_local_import", True,
            f"{rel}:{line}", {"verification": "local_module_file_exists"},
        ))

    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            for alias in node.names:
                add(alias.name, node.lineno)
        elif isinstance(node, ast.ImportFrom) and node.level == 0 and node.module:
            add(node.module, node.lineno)
    return records


def extract_dependencies(rel: str, text: str, root: Path) -> list[dict]:
    suffix = Path(rel).suffix.lower()
    if Path(rel).name == "Cargo.toml":
        return cargo_dependencies(rel, text, root)
    if suffix == ".rs":
        return rust_module_dependencies(rel, text, root)
    if suffix == ".py":
        return python_import_dependencies(rel, text, root)
    return []


def _evidence_component(path: str) -> str | None:
    lowered = Path(path).name.lower()
    mapping = [
        ("core-types", "core-types"), ("market-data", "market-data"),
        ("hft-app", "hft-app"), ("hftapp", "hft-app"), ("desktop-ui", "desktop-ui"),
        ("session-lock", "session-lock"), ("journal", "event-journal"),
        ("oms", "oms"), ("risk", "risk-engine"), ("simulator", "simulator"),
        ("desktop", "desktop-ui"), ("lab", "lab"), ("python", "python"),
        ("feed", "feed"), ("sqlite", "event-journal"),
    ]
    for token, component in mapping:
        if token in lowered:
            return component
    return None


def extract_evidence(rel: str, text: str, sha: str, size: int) -> dict:
    passed = 0
    failed = 0
    ignored = 0
    result_lines = 0
    for match in re.finditer(
        r"test result:\s*\w+\.\s*(\d+)\s+passed;\s*(\d+)\s+failed;\s*(\d+)\s+ignored",
        text,
    ):
        result_lines += 1
        passed += int(match.group(1))
        failed += int(match.group(2))
        ignored += int(match.group(3))
    exit_match = re.search(r"(?i)(?:exit\s*code|exit_code)[\"\s:=]+(-?\d+)", text)
    command = None
    command_match = re.search(
        r"(?im)^\s*(?:PS[^>\r\n]*>|\$)?\s*((?:cargo\s+(?:test|build|run)|python|pytest|pwsh|powershell|\.\\?[\w.\-]+\.ps1|\.\\?Check-[\w\-]+\.ps1)[^\r\n]{0,200})",
        text,
    )
    if command_match:
        command = command_match.group(1).strip()
    receipt = re.search(r"([0-9a-fA-F]{32})(?=\.[A-Za-z0-9]+$)", Path(rel).name)
    if result_lines == 0:
        status = "UNKNOWN"
    elif failed > 0:
        status = "FAIL"
    elif passed > 0:
        status = "PASS"
    else:
        status = "UNKNOWN"
    return {
        "path": rel,
        "size": size,
        "sha256": sha,
        "component": _evidence_component(rel),
        "command": command,
        "exit_code": int(exit_match.group(1)) if exit_match else None,
        "test_result_lines": result_lines,
        "tests_passed": passed if result_lines else None,
        "tests_failed": failed if result_lines else None,
        "tests_ignored": ignored if result_lines else None,
        "log_status": status,
        "receipt_id": receipt.group(1) if receipt else None,
        "source_fingerprint": None,
        "acceptance_status": "see_authoritative_execution_state",
    }
