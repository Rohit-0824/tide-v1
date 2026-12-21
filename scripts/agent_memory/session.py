"""Compact session recovery output; never reads historical conversation exports."""
from __future__ import annotations

import json
import shutil
import subprocess
from collections import Counter
from pathlib import Path

MEMORY_DIR = ".agent-memory"
AUTHORITATIVE_STATE = "reports/master/EXECUTION_STATE.json"


def _git_summary(root: Path) -> list[str]:
    git = shutil.which("git")
    if not git and Path(r"C:\Program Files\Git\cmd\git.exe").is_file():
        git = r"C:\Program Files\Git\cmd\git.exe"
    if not git:
        return ["- git unavailable; inspect changed paths with the host tools."]
    try:
        proc = subprocess.run(
            [git, "-C", str(root), "status", "--short", "--untracked-files=all"],
            capture_output=True, text=True, timeout=8, encoding="utf-8", errors="replace",
        )
    except Exception as exc:  # pragma: no cover - environment dependent
        return [f"- git status unavailable: {type(exc).__name__}"]
    if proc.returncode != 0:
        return [f"- git status exited {proc.returncode}"]
    lines = [line for line in proc.stdout.splitlines() if line.strip()]
    tracked = [line for line in lines if not line.startswith("??")]
    untracked = [line for line in lines if line.startswith("??")]
    untracked_code = [
        line for line in untracked
        if any(token in line for token in (" desktop/", " lab/", " feed/", " scripts/"))
    ]
    output = [
        f"- tracked modified: {len(tracked)}; untracked paths: {len(untracked)}; "
        f"untracked code/config under desktop/lab/feed/scripts: {len(untracked_code)}"
    ]
    for line in tracked[:15]:
        output.append(f"  {line}")
    if len(tracked) > 15:
        output.append(f"  ... {len(tracked) - 15} more tracked entries")
    for line in untracked_code[:15]:
        output.append(f"  {line}")
    if len(untracked_code) > 15:
        output.append(f"  ... {len(untracked_code) - 15} more untracked code paths")
    return output


def session_start(root: Path) -> str:
    root = Path(root).resolve()
    memory = root / MEMORY_DIR
    project_file = memory / "PROJECT.md"
    project_text = (
        project_file.read_text(encoding="utf-8").strip()
        if project_file.is_file()
        else "_PROJECT.md missing; run installation or read reports/master/TIDE_MASTER_HANDOFF.md._"
    )

    state_path = root / AUTHORITATIVE_STATE
    state: dict = {}
    if state_path.is_file():
        try:
            state = json.loads(state_path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError):
            state = {}
    tasks = state.get("tasks") if isinstance(state.get("tasks"), list) else []
    counts = Counter(str(task.get("status", "UNKNOWN")) for task in tasks if isinstance(task, dict))
    open_tasks = [
        task for task in tasks
        if isinstance(task, dict) and task.get("status") not in ("VERIFIED", "DONE", "COMPLETE")
    ]

    stats: dict = {}
    stats_path = memory / "INDEX_STATS.json"
    if stats_path.is_file():
        try:
            stats = json.loads(stats_path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError):
            stats = {}

    lines: list[str] = [
        "# Tide compact session recovery (no conversation history read)",
        "",
        "## Project overview",
        project_text,
        "",
        "## Authoritative checkpoint",
        f"- source: `{AUTHORITATIVE_STATE}`",
        f"- mission: {state.get('mission', 'UNKNOWN')} | updated: {state.get('updated', 'UNKNOWN')}",
        "- task status counts: " + (", ".join(f"{key}={value}" for key, value in sorted(counts.items())) or "UNKNOWN"),
    ]
    for task in open_tasks:
        lines.append(f"- open: {task.get('id', 'UNKNOWN')}: {task.get('status', 'UNKNOWN')}")
    if state.get("next_actionable"):
        lines.append(f"- next actionable: {state.get('next_actionable')}")
    lines += [
        "",
        "## Working tree snapshot",
        *_git_summary(root),
        "",
        "## Index and evidence pointers",
        f"- index stats: files={stats.get('files_total', '?')}, symbols={stats.get('symbols_total', '?')}, "
        f"dependencies={stats.get('dependencies_total', '?')}, evidence receipts={stats.get('evidence_records_total', '?')}, "
        f"updated={stats.get('last_update_utc', '?')}",
        "- reading policy: `.agent-memory/POLICY.md` | decisions: `.agent-memory/DECISIONS.md`",
        "- symbol lookup: `python scripts/agent-memory.py query-symbol <name>`",
        "- receipts: `.agent-memory/EVIDENCE_INDEX.jsonl` (metadata only; authoritative acceptance is the checkpoint above)",
    ]
    if state.get("human_decisions_required"):
        lines.append("- human decisions required: " + ", ".join(str(item) for item in state["human_decisions_required"]))
    return "\n".join(lines) + "\n"
