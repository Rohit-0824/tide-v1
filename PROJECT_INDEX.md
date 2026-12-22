# Project Index — Tide V5

Fast entry-point index for mobile Copilot tasks and targeted file reads.

## Authoritative state & docs
- `EXECUTION_STATE.json` (synced copy of `reports/master/EXECUTION_STATE.json`) — sole checkpoint
- `ACCEPTANCE_MATRIX.md` (synced copy of `reports/master/ACCEPTANCE_MATRIX.md`) — gate statuses
- `ROADMAP.md` & `reports/master/MISSION_CROSSWALK.md` — V5/V1 roadmap mapping
- `reports/master/TIDE_MASTER_HANDOFF.md` & `reports/master/CODEX_WORK_HANDOVER.md` — detailed history
- `reports/master/FINAL_ACCEPTANCE_REPORT.md` — T14 Wave 5 reconciliation (10/18 cloud verified, 8/18 partial)
- `reports/master/UPSTREAM_EVALUATION.md` — M02 open-source evaluation & admitted deps
- `MIGRATION_PROVENANCE.md` — local→GitHub provenance, hashes, archives, exclusions
- `BUILD.md` — original V5 build & acceptance specification
- `PROGRESS.md` — chronological progress ledger

## Tide V6 Program & Modular Architecture (`docs/v6/`)
- `docs/v6/MASTER_RESEARCH_INDEX.md` — DR01–DR36 index & Section 8 A–I coverage
- `docs/v6/RESEARCH_REQUIREMENT_REGISTER.json` — machine-readable 36-item research register
- `docs/v6/RESEARCH_CONFLICT_RESOLUTION.md` — 9 resolved conflicts & epistemic caveats
- `docs/v6/REQUIREMENT_GAP_MATRIX.md` — unified DR/R/M/T → V6-00..V6-34 gap matrix
- `docs/v6/MODULE_REGISTRY.md` — 9 crates + lab/agents/feed/scripts + worker zones
- `docs/v6/MODULE_CONTRACTS.md` — active interfaces & planned V6 adapter ports
- `docs/v6/ARCHITECTURE_DEPENDENCY_GRAPH.md` — verified 5-layer DAG (`scripts/check-arch-dag.py`)
- `docs/v6/MASTER_MODULAR_ROADMAP.md` & `docs/v6/DEVELOPMENT_MISSION_BACKLOG.json` — V6-00..V6-34 roadmap
- `docs/v6/CLOUD_EXECUTION_GUIDE.md` — GitHub Actions workflows & free-tier usage
- `docs/v6/ARTIFACT_SYNC_GUIDE.md` — `E:\Tide-Workspace\Cloud-Artifacts\` sync system
- `docs/v6/VERIFICATION_AND_ACCEPTANCE_PLAN.md` — stage taxonomy, receipt schema, release checklist

## Mandatory UI/UX Integration (`docs/ui/`)
- `docs/ui/UI_DESIGN_INVENTORY.md` — `stitch_autonomous_trading_ui_system (4).zip` (`19f2d48e...`) inventory
- `docs/ui/DESIGN_SYSTEM.md` & `docs/ui/UI_UX_MASTER_SPECIFICATION.md` — tokens, nav, state contract
- `docs/ui/SCREEN_IMPLEMENTATION_MATRIX.md` & `docs/ui/COMPONENT_REGISTRY.md` — parity & component tracking
- `docs/ui/UI_BACKEND_CONTRACTS.md`, `docs/ui/UI_ACCEPTANCE_CHECKLIST.md`, `docs/ui/DESIGN_PARITY_REPORT.md`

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
- **V6 sync, verification & arch guard:** `scripts/Sync-TideWorkspace.ps1`, `scripts/Get-TideCloudArtifacts.ps1`, `scripts/Verify-TideArtifact.ps1`, `scripts/Get-TideMissionStatus.ps1`, `scripts/check-arch-dag.py`

## CI workflows (`.github/workflows/`)
- `tide-rust-ci.yml` — targeted Windows GNU (`x86_64-pc-windows-gnu`) Cargo tests, optional build & RustSec audit
- `tide-python-tests.yml` — Python 3.11 tests (`feed`, `agents`, `agent-memory`)
- `verify.yml` — targeted smoke check (`core-types`, `oms`, `lab`)
- `tide-package.yml` — unsigned Windows GNU release candidate packaging & `perf_bench`

## Archived
- `archive/v1-foundation-scaffold/` — superseded PR #1 scaffold (do not edit)
