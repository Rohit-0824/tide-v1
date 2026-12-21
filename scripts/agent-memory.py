#!/usr/bin/env python3
"""Launcher: python scripts/agent-memory.py <update|query-symbol|query-file|session-start>."""
from __future__ import annotations

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from agent_memory.cli import main  # noqa: E402

if __name__ == "__main__":
    raise SystemExit(main())
