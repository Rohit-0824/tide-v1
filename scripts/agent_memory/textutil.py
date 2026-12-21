"""Text sanitizers and small deterministic helpers for the Tide memory index."""
from __future__ import annotations

import re
from pathlib import Path

EXCLUDED_DIRS = {
    ".git", ".agent-memory", "target", "node_modules", "__pycache__",
    ".venv", "venv", ".serena", ".tmp", ".worktrees", "dist",
}
ALLOWED_EXTENSIONS = {
    ".rs", ".py", ".ps1", ".toml", ".md", ".json", ".jsonl", ".txt",
    ".html", ".css", ".js", ".ts", ".tsx", ".csv", ".yml", ".yaml",
    ".sh", ".bat", ".cmd", ".sql", ".lock",
}
SPECIAL_NAMES = {".gitignore"}
MAX_FILE_BYTES = 2 * 1024 * 1024

LANGUAGE_BY_EXT = {
    ".rs": "rust", ".py": "python", ".ps1": "powershell", ".toml": "toml",
    ".md": "markdown", ".json": "json", ".jsonl": "jsonl", ".txt": "text",
    ".html": "html", ".css": "css", ".js": "javascript", ".ts": "typescript",
    ".tsx": "typescript", ".csv": "csv", ".yml": "yaml", ".yaml": "yaml",
    ".sh": "shell", ".bat": "batch", ".cmd": "batch", ".sql": "sql",
    ".lock": "lock", ".gitignore": "gitignore",
}
CODE_EXTS = {".rs", ".py", ".ps1", ".js", ".ts", ".tsx"}
DOC_EXTS = {".md", ".txt"}
CONFIG_EXTS = {".toml", ".json", ".jsonl", ".yml", ".yaml", ".lock"}
DATA_EXTS = {".csv", ".sql"}


def collapse(text: str, limit: int = 300) -> str:
    value = re.sub(r"\s+", " ", text).strip()
    return value[:limit]


def language_for(rel: str) -> str:
    name = Path(rel).name.lower()
    if name in SPECIAL_NAMES:
        return LANGUAGE_BY_EXT.get(name, "text")
    return LANGUAGE_BY_EXT.get(Path(rel).suffix.lower(), "text")


def package_for(rel: str) -> str:
    parts = rel.split("/")
    if len(parts) >= 3 and parts[0] == "desktop" and parts[1] == "src":
        return parts[2]
    return parts[0] if len(parts) > 1 else "root"


def kind_for(rel: str, ext: str | None = None) -> str:
    suffix = (ext if ext is not None else Path(rel).suffix).lower()
    parts = rel.lower().split("/")
    name = parts[-1]
    if "evidence" in parts:
        return "evidence"
    if "tests" in parts or name.startswith("test_") or name == "crash_test_helper.rs":
        return "test"
    if suffix in CODE_EXTS:
        return "test" if name.startswith("test-") or name.endswith(".tests.ps1") else "source"
    if suffix in DOC_EXTS:
        return "doc"
    if suffix in CONFIG_EXTS or suffix == ".gitignore" or Path(rel).name in SPECIAL_NAMES:
        return "config"
    if suffix in DATA_EXTS:
        return "data"
    return "text"


def should_index(rel: str, size: int) -> bool:
    parts = rel.lower().split("/")
    if any(part in EXCLUDED_DIRS for part in parts[:-1]):
        return False
    name = parts[-1]
    if name == ".env" or name.startswith(".env.") or name.startswith(("credentials", "secrets")):
        return False
    if name.endswith((".pem", ".key")):
        return False
    if size > MAX_FILE_BYTES:
        return False
    if name in SPECIAL_NAMES:
        return True
    return Path(rel).suffix.lower() in ALLOWED_EXTENSIONS


def sanitize_rust(text: str) -> str:
    """Replace Rust comments/strings with spaces, preserving line numbers."""
    out: list[str] = []
    i = 0
    n = len(text)
    block = 0

    def ident(ch: str) -> bool:
        return ch.isalnum() or ch == "_"

    while i < n:
        c = text[i]
        if block:
            if text.startswith("/*", i):
                block += 1
                out.append("  ")
                i += 2
            elif text.startswith("*/", i):
                block -= 1
                out.append("  ")
                i += 2
            else:
                out.append("\n" if c == "\n" else " ")
                i += 1
            continue
        if text.startswith("//", i):
            while i < n and text[i] != "\n":
                out.append(" ")
                i += 1
            continue
        if text.startswith("/*", i):
            block = 1
            out.append("  ")
            i += 2
            continue
        raw_len = 0
        if c == "r" and (i == 0 or not ident(text[i - 1])):
            raw_len = 1
        elif c == "b" and i + 1 < n and text[i + 1] == "r" and (i == 0 or not ident(text[i - 1])):
            raw_len = 2
        if raw_len:
            j = i + raw_len
            hashes = 0
            while j < n and text[j] == "#":
                hashes += 1
                j += 1
            if j < n and text[j] == '"':
                j += 1
                end_seq = '"' + "#" * hashes
                out.extend(" " * raw_len)
                while j < n and not text.startswith(end_seq, j):
                    out.append("\n" if text[j] == "\n" else " ")
                    j += 1
                # prefix, hash marks, opening and closing quotes
                for k in range(i + raw_len, min(j + len(end_seq), n)):
                    if k >= j:
                        out.append(" ")
                if j < n:
                    j += len(end_seq)
                i = j
                continue
        if c == "'":
            close = None
            if i + 2 < n and text[i + 1] != "\n" and text[i + 1] != "\\" and text[i + 2] == "'":
                close = i + 2
            elif i + 1 < n and text[i + 1] == "\\":
                k = i + 2
                while k < n and k < i + 12 and text[k] not in ("'", "\n"):
                    k += 1
                if k < n and text[k] == "'":
                    close = k
            if close is not None:
                out.extend(" " * (close + 1 - i))
                i = close + 1
                continue
            out.append(c)
            i += 1
            continue
        if c == '"':
            out.append(" ")
            i += 1
            while i < n:
                ch = text[i]
                if ch == "\\" and i + 1 < n:
                    out.append(" ")
                    out.append("\n" if text[i + 1] == "\n" else " ")
                    i += 2
                elif ch == '"':
                    out.append(" ")
                    i += 1
                    break
                else:
                    out.append("\n" if ch == "\n" else " ")
                    i += 1
            continue
        out.append(c)
        i += 1
    return "".join(out)


def sanitize_clike(text: str) -> str:
    """Strip //, /* */ comments and quoted strings for brace matching (JS/TS)."""
    out: list[str] = []
    i = 0
    n = len(text)
    while i < n:
        c = text[i]
        if text.startswith("//", i):
            while i < n and text[i] != "\n":
                out.append(" ")
                i += 1
            continue
        if text.startswith("/*", i):
            i += 2
            out.append("  ")
            while i < n and not text.startswith("*/", i):
                out.append("\n" if text[i] == "\n" else " ")
                i += 1
            if i < n:
                out.append("  ")
                i += 2
            continue
        if c in ("'", '"', "`"):
            quote = c
            out.append(" ")
            i += 1
            while i < n:
                ch = text[i]
                if ch == "\\" and i + 1 < n:
                    out.append(" ")
                    out.append("\n" if text[i + 1] == "\n" else " ")
                    i += 2
                elif ch == quote:
                    out.append(" ")
                    i += 1
                    break
                else:
                    out.append("\n" if ch == "\n" else " ")
                    i += 1
            continue
        out.append(c)
        i += 1
    return "".join(out)


def sanitize_powershell(text: str) -> str:
    out: list[str] = []
    i = 0
    n = len(text)
    while i < n:
        c = text[i]
        if text.startswith("<#", i):
            i += 2
            out.append("  ")
            while i < n and not text.startswith("#>", i):
                out.append("\n" if text[i] == "\n" else " ")
                i += 1
            if i < n:
                out.append("  ")
                i += 2
            continue
        if c == "#":
            while i < n and text[i] != "\n":
                out.append(" ")
                i += 1
            continue
        if c in ("'", '"'):
            quote = c
            out.append(" ")
            i += 1
            while i < n:
                ch = text[i]
                if quote == '"' and ch == "`" and i + 1 < n:
                    out.append("  ")
                    i += 2
                elif quote == "'" and ch == "'" and i + 1 < n and text[i + 1] == "'":
                    out.append("  ")
                    i += 2
                elif ch == quote:
                    out.append(" ")
                    i += 1
                    break
                else:
                    out.append("\n" if ch == "\n" else " ")
                    i += 1
            continue
        out.append(c)
        i += 1
    return "".join(out)


def brace_end(sanitized_lines: list[str], start: int, header_end: int) -> int:
    """Return closing line for a declaration whose header spans start..header_end."""
    header = " ".join(sanitized_lines[start:header_end + 1])
    if "{" not in header:
        return header_end
    depth = 0
    seen = False
    for line_no in range(start, len(sanitized_lines)):
        line = sanitized_lines[line_no]
        depth += line.count("{") - line.count("}")
        if "{" in line:
            seen = True
        if seen and depth <= 0:
            return line_no
    return len(sanitized_lines) - 1


def find_header_end(sanitized_lines: list[str], start: int, max_lines: int = 8) -> int:
    end_limit = min(len(sanitized_lines), start + max_lines)
    for line_no in range(start, end_limit):
        line = sanitized_lines[line_no]
        if "{" in line or ";" in line:
            return line_no
    return min(start + max_lines - 1, len(sanitized_lines) - 1)
