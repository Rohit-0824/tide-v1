# Project Index — Tide V5

Fast entry-point index for mobile Copilot tasks and targeted file reads.

## Authoritative state & docs
- `EXECUTION_STATE.json` (synced copy of `reports/master/EXECUTION_STATE.json`) — sole checkpoint
- `ACCEPTANCE_MATRIX.md` (synced copy of `reports/master/ACCEPTANCE_MATRIX.md`) — gate statuses
- `ROADMAP.md` & `reports/master/MISSION_CROSSWALK.md` — V5/V1 roadmap mapping
- `reports/master/TIDE_MASTER_HANDOFF.md` & `reports/master/CODEX_WORK_HANDOVER.md` — detailed history
- `reports/master/UPSTREAM_EVALUATION.md` — M02 open-source evaluation & admitted deps
- `MIGRATION_PROVENANCE.md` — local→GitHub provenance, hashes, archives, exclusions
- `BUILD.md` — original V5 build & acceptance specification
- `PROGRESS.md` — chronological progress ledger

## Source entry points
- **Core types & fees:** `desktop/src/core-types/src/lib.rs`, `desktop/src/core-types/src/fees.rs`
- **Event journal & backup:** `desktop/src/event-journal/src/lib.rs`, `backup.rs`, `ownership.rs`
- **Risk engine:** `desktop/src/risk-engine/src/lib.rs`
- **OMS & ledger:** `desktop/src/oms/src/lib.rs`, `ledger.rs`, `replay_match_plan.rs`, `crash_test_helper.rs`
- **Simulator:** `desktop/src/simulator/src/lib.rs`
- **Market data & replay:** `desktop/src/market-data/src/lib.rs`, `replay.rs`, `contracts.rs`, `book.rs`, `feed.rs`, `feed_supervisor.rs` (unregistered draft)
- **App service, auth & CLI:** `desktop/src/hft-app/src/lib.rs`, `auth.rs`, `authenticated_control.rs`, `replay_control.rs`, `main.rs`
- **Desktop GUI:** `desktop/src/desktop-ui/src/main.rs`, `bridge.rs`, `replay_panel.rs`
- **Windows session lock:** `desktop/src/session-lock/src/lib.rs`, `platform.rs` (isolated FFI)
- **Standalone lab oracle:** `lab/src/main.rs`, `lab/src/lib.rs`, `lab/src/agents.rs`, `lab/fixtures/`
- **Python strategy evaluator:** `agents/evaluate.py`, `agents/test_evaluate.py`
- **Read-only Python feed:** `feed/capture.py`, `feed/requirements.txt`
- **Scripts & packaging:** `scripts/Invoke-TideLabBuild.ps1`, `scripts/audit-lockfile.py`, `scripts/New-TideNativeReplayFixture.ps1`, `scripts/New-TideReleasePackage.ps1`, `scripts/Test-TideReleasePackage.ps1`, `scripts/release/Install-Tide.ps1.in`, `scripts/release/operator-guide.md`

## CI workflows (`.github/workflows/`)
- `tide-rust-ci.yml` — targeted Windows GNU (`x86_64-pc-windows-gnu`) Cargo tests, optional build & RustSec audit
- `tide-python-tests.yml` — Python 3.11 tests (`feed`, `agents`, `agent-memory`)
- `verify.yml` — targeted smoke check (`core-types`, `oms`, `lab`)

## Archived
- `archive/v1-foundation-scaffold/` — superseded PR #1 scaffold (do not edit)
