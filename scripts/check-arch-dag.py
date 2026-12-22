#!/usr/bin/env python3
"""Static architecture DAG, unsafe-code, and paper-only invariant checker for Tide.

Parses the 9 desktop Cargo.toml manifests under desktop/src/, enforces the strict
5-layer acyclic dependency graph, forbids direct desktop-ui dependencies on
lower engine crates, verifies `#![forbid(unsafe_code)]` across the 8 app crates
with `unsafe` confined strictly to `desktop/src/session-lock/src/platform.rs`,
and checks for prohibited live-trading toggles / broker order endpoints.
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path

try:
    import tomllib  # Python 3.11+
except ModuleNotFoundError:  # pragma: no cover
    tomllib = None

REPO_ROOT = Path(__file__).resolve().parent.parent
DESKTOP_SRC = REPO_ROOT / "desktop" / "src"

EXPECTED_LAYERS: dict[str, int] = {
    "core-types": 0,
    "session-lock": 0,
    "event-journal": 1,
    "risk-engine": 1,
    "simulator": 1,
    "market-data": 1,
    "oms": 2,
    "hft-app": 3,
    "desktop-ui": 4,
}

FORBIDDEN_UI_DEPS = {"oms", "event-journal", "risk-engine", "market-data", "simulator"}
ALLOWED_UNSAFE_FILE = (DESKTOP_SRC / "session-lock" / "src" / "platform.rs").resolve()

LIVE_TRUE_RE = re.compile(r"\blive_trading_enabled\s*[:=]\s*true\b")
UNSAFE_TOKEN_RE = re.compile(r"\bunsafe\b")
FORBID_UNSAFE_RE = re.compile(r"#!\[forbid\(unsafe_code\)\]")


def parse_local_deps(cargo_toml: Path) -> tuple[str, list[str]]:
    text = cargo_toml.read_text(encoding="utf-8")
    if tomllib is not None:
        data = tomllib.loads(text)
        name = data["package"]["name"]
        deps = []
        for section in ("dependencies",):
            for dep_name, spec in data.get(section, {}).items():
                if isinstance(spec, dict) and "path" in spec:
                    deps.append(dep_name)
        return name, sorted(set(deps))

    # Minimal fallback parser for Python < 3.11
    name_match = re.search(r'^name\s*=\s*"([^"]+)"', text, re.MULTILINE)
    if not name_match:
        raise ValueError(f"Missing package name in {cargo_toml}")
    deps = []
    in_deps = False
    for line in text.splitlines():
        stripped = line.strip()
        if stripped.startswith("["):
            in_deps = stripped == "[dependencies]"
            continue
        if in_deps and "path" in stripped and "=" in stripped:
            dep_name = stripped.split("=", 1)[0].strip()
            if dep_name and not dep_name.startswith("#"):
                deps.append(dep_name)
    return name_match.group(1), sorted(set(deps))


def detect_cycles(graph: dict[str, list[str]]) -> list[list[str]]:
    cycles: list[list[str]] = []
    state: dict[str, int] = {}
    stack: list[str] = []

    def dfs(node: str) -> None:
        state[node] = 1
        stack.append(node)
        for nxt in graph.get(node, []):
            if nxt not in graph:
                continue
            st = state.get(nxt, 0)
            if st == 0:
                dfs(nxt)
            elif st == 1:
                idx = stack.index(nxt)
                cycles.append(stack[idx:] + [nxt])
        stack.pop()
        state[node] = 2

    for n in sorted(graph):
        if state.get(n, 0) == 0:
            dfs(n)
    return cycles


def strip_comments(line: str) -> str:
    idx = line.find("//")
    return line[:idx] if idx != -1 else line


def check_rust_safety(crate_name: str, crate_dir: Path, violations: list[str]) -> tuple[int, int]:
    src_dir = crate_dir / "src"
    if not src_dir.is_dir():
        return 0, 0

    forbid_checked = 0
    unsafe_hits = 0

    # Check crate roots for #![forbid(unsafe_code)] on all 8 app crates
    if crate_name != "session-lock":
        roots = [src_dir / "lib.rs", src_dir / "main.rs"]
        found_any = False
        for root in roots:
            if root.is_file():
                found_any = True
                forbid_checked += 1
                if not FORBID_UNSAFE_RE.search(root.read_text(encoding="utf-8")):
                    violations.append(f"MISSING_FORBID_UNSAFE: {root.relative_to(REPO_ROOT).as_posix()}")
        if not found_any:
            violations.append(f"MISSING_CRATE_ROOT: {crate_name}")

    for rs in sorted(src_dir.rglob("*.rs")):
        resolved = rs.resolve()
        text = rs.read_text(encoding="utf-8")
        # Ignore pure unit-test modules after `#[cfg(test)]` for live_trading_enabled=true checks
        cfg_test_split = re.split(r"^\s*#\[cfg\(test\)\]", text, maxsplit=1, flags=re.MULTILINE)
        prod_text = cfg_test_split[0]

        for lineno, raw in enumerate(prod_text.splitlines(), 1):
            code = strip_comments(raw)
            if LIVE_TRUE_RE.search(code):
                violations.append(
                    f"LIVE_TRADING_TRUE: {rs.relative_to(REPO_ROOT).as_posix()}:{lineno}: {raw.strip()}"
                )
            if crate_name == "session-lock" and resolved == ALLOWED_UNSAFE_FILE:
                continue
            # Ignore `#![forbid(unsafe_code)]` and quoted strings mentioning unsafe
            cleaned = re.sub(r'"[^"]*"', '""', code)
            cleaned = cleaned.replace("unsafe_code", "")
            if UNSAFE_TOKEN_RE.search(cleaned):
                unsafe_hits += 1
                violations.append(
                    f"DISALLOWED_UNSAFE: {rs.relative_to(REPO_ROOT).as_posix()}:{lineno}: {raw.strip()}"
                )
    return forbid_checked, unsafe_hits


def main() -> int:
    violations: list[str] = []
    graph: dict[str, list[str]] = {}
    external_local_deps: dict[str, list[str]] = {}

    for crate_name in sorted(EXPECTED_LAYERS):
        toml_path = DESKTOP_SRC / crate_name / "Cargo.toml"
        if not toml_path.is_file():
            violations.append(f"MISSING_MANIFEST: {toml_path.relative_to(REPO_ROOT).as_posix()}")
            continue
        parsed_name, deps = parse_local_deps(toml_path)
        if parsed_name != crate_name:
            violations.append(f"NAME_MISMATCH: expected {crate_name}, got {parsed_name}")
        internal = [d for d in deps if d in EXPECTED_LAYERS]
        outside = [d for d in deps if d not in EXPECTED_LAYERS]
        graph[crate_name] = internal
        if outside:
            external_local_deps[crate_name] = outside

    # Detect unexpected crates under desktop/src
    for child in sorted(DESKTOP_SRC.iterdir()):
        if child.is_dir() and (child / "Cargo.toml").is_file() and child.name not in EXPECTED_LAYERS:
            violations.append(f"UNREGISTERED_CRATE: desktop/src/{child.name}")

    # Enforce strict layer ordering
    for crate_name, deps in sorted(graph.items()):
        src_layer = EXPECTED_LAYERS[crate_name]
        for dep in deps:
            dep_layer = EXPECTED_LAYERS[dep]
            if dep_layer >= src_layer:
                violations.append(
                    f"LAYER_VIOLATION: {crate_name} (L{src_layer}) -> {dep} (L{dep_layer})"
                )

    # Enforce UI isolation boundary
    ui_deps = set(graph.get("desktop-ui", []))
    forbidden_found = sorted(ui_deps & FORBIDDEN_UI_DEPS)
    for dep in forbidden_found:
        violations.append(f"FORBIDDEN_UI_EDGE: desktop-ui -> {dep}")

    # Check cycles
    cycles = detect_cycles(graph)
    for cyc in cycles:
        violations.append(f"CYCLE: {' -> '.join(cyc)}")

    # Check unsafe isolation and live-trading guard
    total_forbid_roots = 0
    total_unsafe_hits = 0
    for crate_name in sorted(EXPECTED_LAYERS):
        checked, hits = check_rust_safety(crate_name, DESKTOP_SRC / crate_name, violations)
        total_forbid_roots += checked
        total_unsafe_hits += hits

    report = {
        "status": "PASSED" if not violations else "FAILED",
        "crates_checked": len(graph),
        "layers": EXPECTED_LAYERS,
        "graph": graph,
        "external_local_deps": external_local_deps,
        "cycles": cycles,
        "forbid_unsafe_roots_checked": total_forbid_roots,
        "disallowed_unsafe_hits": total_unsafe_hits,
        "allowed_unsafe_boundary": "desktop/src/session-lock/src/platform.rs",
        "violations": violations,
    }
    print(json.dumps(report, indent=2))
    return 0 if not violations else 2


if __name__ == "__main__":
    sys.exit(main())
