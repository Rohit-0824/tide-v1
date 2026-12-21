"""Mechanical symbol and summary extraction (no full call graph)."""
from __future__ import annotations

import ast
import re
from pathlib import Path

from .textutil import (
    brace_end,
    collapse,
    find_header_end,
    sanitize_clike,
    sanitize_powershell,
    sanitize_rust,
)

RUST_FN_RE = re.compile(
    r"^\s*(?P<vis>pub(?:\s*\([^)]*\))?\s+)?"
    r"(?:(?:default|const|async|unsafe|extern(?:\s+\w+)?)\s+)*"
    r"fn\s+(?P<name>[A-Za-z_]\w*)\b"
)
RUST_ITEM_RE = re.compile(
    r"^\s*(?P<vis>pub(?:\s*\([^)]*\))?\s+)?"
    r"(?:unsafe\s+)?(?P<kind>struct|enum|trait|mod|type)\s+(?P<name>[A-Za-z_]\w*)\b"
)
RUST_CONST_RE = re.compile(
    r"^\s*(?P<vis>pub(?:\s*\([^)]*\))?\s+)?"
    r"(?P<kind>const|static)\s+(?:mut\s+)?(?P<name>[A-Za-z_]\w*)\b"
)
RUST_IMPL_RE = re.compile(r"^\s*(?:unsafe\s+)?impl\b(?P<rest>.*)$")
RUST_MACRO_RE = re.compile(r"^\s*macro_rules!\s*(?P<name>\w+)")
TEST_ATTR_RE = re.compile(r"#\s*\[\s*(?:[\w:]+::)?test\b")


def _record(
    rel: str, pkg: str, sha: str, language: str, symbol: str, kind: str,
    start_line: int, end_line: int, signature: str = "", parent: str | None = None,
    visibility: str | None = None,
) -> dict:
    return {
        "symbol": symbol,
        "kind": kind,
        "path": rel,
        "package": pkg,
        "language": language,
        "start_line": int(start_line),
        "end_line": int(max(start_line, end_line)),
        "signature": signature[:300],
        "parent": parent,
        "visibility": visibility,
        "references": None,
        "source_sha256": sha,
    }


def _rust_summary(lines: list[str]) -> str | None:
    doc: list[str] = []
    for line in lines[:40]:
        stripped = line.strip()
        if stripped.startswith("//!"):
            doc.append(stripped[3:].strip())
        elif doc:
            break
    return collapse(" ".join(doc), 240) or None


def extract_rust(rel: str, text: str, pkg: str, sha: str) -> tuple[list[dict], str | None]:
    lines = text.splitlines()
    san = sanitize_rust(text).splitlines()
    if len(san) < len(lines):
        san.extend([""] * (len(lines) - len(san)))
    records: list[dict] = []
    active: list[tuple[int, str, str]] = []

    for i in range(len(lines)):
        s = san[i]
        kind = None
        name = None
        vis = None
        match = RUST_FN_RE.match(s)
        if match:
            kind = "fn"
            name = match.group("name")
            vis = collapse(match.group("vis") or "", 40) or "private"
        else:
            match = RUST_ITEM_RE.match(s)
            if match:
                kind = match.group("kind")
                name = match.group("name")
                vis = collapse(match.group("vis") or "", 40) or "private"
            else:
                match = RUST_IMPL_RE.match(s)
                if match:
                    rest = match.group("rest").strip()
                    header_end = find_header_end(san, i)
                    header_san = collapse(" ".join(san[k].strip() for k in range(i, header_end + 1)), 240)
                    rest = re.sub(r"^(?:<[^>]*>\s*)?", "", rest, count=1).strip()
                    name = collapse(header_san.replace("unsafe impl", "impl", 1), 120)
                    if "{" in rest:
                        rest = rest.split("{", 1)[0]
                    rest = re.sub(r"\bwhere\b.*$", "", rest).strip(" :")
                    name = "impl " + collapse(rest, 100) if rest else "impl"
                    kind = "impl"
                else:
                    match = RUST_CONST_RE.match(s)
                    if match:
                        kind = match.group("kind")
                        name = match.group("name")
                        vis = collapse(match.group("vis") or "", 40) or "private"
                    else:
                        match = RUST_MACRO_RE.match(s)
                        if match:
                            kind = "macro"
                            name = match.group("name")
        if not kind or not name:
            continue
        header_end = find_header_end(san, i)
        end_line = brace_end(san, i, header_end)
        if kind == "fn":
            attrs = "\n".join(lines[max(0, i - 4):i])
            if TEST_ATTR_RE.search(attrs):
                kind = "test"
        while active and active[-1][0] < i:
            active.pop()
        parent = active[-1][2] if active else None
        raw_header = collapse(" ".join(lines[k].strip() for k in range(i, header_end + 1)), 300)
        records.append(_record(rel, pkg, sha, "rust", name, kind, i + 1, end_line + 1, raw_header, parent, vis))
        active.append((end_line, kind, name))
    return records, _rust_summary(lines)


def _python_header(lines: list[str], node: ast.AST) -> str:
    start = getattr(node, "lineno", 1) - 1
    body = getattr(node, "body", None) or []
    body_line = getattr(body[0], "lineno", start + 1) if body else start + 1
    end = start if body_line <= start + 1 else body_line - 2
    end = max(start, min(end, start + 7, len(lines) - 1))
    return collapse(" ".join(lines[k].strip() for k in range(start, end + 1)), 300)


def extract_python(rel: str, text: str, pkg: str, sha: str) -> tuple[list[dict], str | None]:
    try:
        tree = ast.parse(text)
    except SyntaxError:
        return [], None
    lines = text.splitlines()
    records: list[dict] = []

    def visit(node: ast.AST, parent: str | None) -> None:
        for child in ast.iter_child_nodes(node):
            if isinstance(child, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
                if isinstance(child, ast.ClassDef):
                    kind = "class"
                elif child.name.startswith("test_"):
                    kind = "test"
                else:
                    kind = "function"
                parent_name = parent
                if isinstance(child, ast.FunctionDef) and any(isinstance(d, ast.Name) and d.id == "property" for d in child.decorator_list):
                    kind = "method"
                records.append(_record(
                    rel, pkg, sha, "python", child.name, kind,
                    child.lineno, getattr(child, "end_lineno", child.lineno),
                    _python_header(lines, child), parent_name, None,
                ))
                visit(child, child.name)
            else:
                visit(child, parent)

    visit(tree, None)
    summary = collapse(ast.get_docstring(tree, clean=True) or "", 240) or None
    return records, summary


def extract_powershell(rel: str, text: str, pkg: str, sha: str) -> tuple[list[dict], str | None]:
    lines = text.splitlines()
    san = sanitize_powershell(text).splitlines()
    if len(san) < len(lines):
        san.extend([""] * (len(lines) - len(san)))
    pattern = re.compile(r"^\s*(?:function|filter)\s+(?P<name>[A-Za-z0-9_\-]+)\b", re.IGNORECASE)
    records: list[dict] = []
    for i, s in enumerate(san):
        m = pattern.match(s)
        if not m:
            continue
        header_end = find_header_end(san, i)
        end_line = brace_end(san, i, header_end)
        sig = collapse(" ".join(lines[k].strip() for k in range(i, header_end + 1)), 300)
        records.append(_record(rel, pkg, sha, "powershell", m.group("name"), "function", i + 1, end_line + 1, sig, None, None))
    doc = [line.strip().lstrip("#").strip() for line in lines[:15] if line.strip().startswith("#")]
    return records, collapse(" ".join(doc), 240) or None


def extract_javascript(rel: str, text: str, pkg: str, sha: str, language: str) -> tuple[list[dict], str | None]:
    lines = text.splitlines()
    san = sanitize_clike(text).splitlines()
    if len(san) < len(lines):
        san.extend([""] * (len(lines) - len(san)))
    patterns = [
        ("function", re.compile(r"^\s*(?:export\s+)?(?:default\s+)?(?:async\s+)?function\s+(?P<name>\w+)")),
        ("class", re.compile(r"^\s*(?:export\s+)?(?:default\s+)?class\s+(?P<name>\w+)")),
        ("function", re.compile(r"^\s*(?:export\s+)?(?:const|let|var)\s+(?P<name>\w+)\s*=\s*(?:async\s*)?(?:function\b|\([^)]*\)\s*=>|\w+\s*=>)")),
        ("type", re.compile(r"^\s*(?:export\s+)?(?:interface|type)\s+(?P<name>\w+)")),
    ]
    records: list[dict] = []
    for i, s in enumerate(san):
        for kind, pattern in patterns:
            m = pattern.match(s)
            if not m:
                continue
            header_end = find_header_end(san, i)
            end_line = brace_end(san, i, header_end)
            sig = collapse(" ".join(lines[k].strip() for k in range(i, header_end + 1)), 300)
            records.append(_record(rel, pkg, sha, language, m.group("name"), kind, i + 1, end_line + 1, sig, None, None))
            break
    return records, None


def extract_markdown(rel: str, text: str, pkg: str, sha: str) -> tuple[list[dict], str | None]:
    lines = text.splitlines()
    headings: list[tuple[int, int, str]] = []
    for i, line in enumerate(lines):
        m = re.match(r"^(#{1,6})\s+(.*?)\s*#*\s*$", line)
        if m:
            headings.append((i + 1, len(m.group(1)), m.group(2).strip()))
    records: list[dict] = []
    for idx, (line_no, level, title) in enumerate(headings):
        end_line = len(lines)
        for next_line, next_level, _ in headings[idx + 1:]:
            if next_level <= level:
                end_line = next_line - 1
                break
        parent = None
        for prev_line, prev_level, prev_title in reversed(headings[:idx]):
            if prev_level < level:
                parent = prev_title
                break
        records.append(_record(
            rel, pkg, sha, "markdown", title[:160], "heading", line_no, end_line,
            lines[line_no - 1].strip(), parent, None,
        ))
    summary = None
    if headings:
        summary = collapse(headings[0][2], 200)
    else:
        for line in lines[:20]:
            if line.strip() and not line.strip().startswith("|"):
                summary = collapse(line.strip().lstrip("#-* "), 200)
                break
    return records, summary or None


def extract_symbols(rel: str, text: str, language: str, pkg: str, sha: str) -> tuple[list[dict], str | None]:
    suffix = Path(rel).suffix.lower()
    if suffix == ".rs":
        return extract_rust(rel, text, pkg, sha)
    if suffix == ".py":
        return extract_python(rel, text, pkg, sha)
    if suffix == ".ps1":
        return extract_powershell(rel, text, pkg, sha)
    if suffix in (".js", ".ts", ".tsx"):
        return extract_javascript(rel, text, pkg, sha, language)
    if suffix == ".md":
        return extract_markdown(rel, text, pkg, sha)
    return [], None
