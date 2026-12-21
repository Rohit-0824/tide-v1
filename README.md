# Tide V5 — Standalone Windows Paper-Trading Application (`Rohit-0824/tide-v1`)

Offline-first Windows 10/11 NSE cash-equity paper-trading application, deterministic replay engine, and local quantitative research lab (8 GB RAM target). **Live-money trading is permanently disabled.**

## Repository layout
- `desktop/` — 9-crate Rust workspace (`core-types`, `event-journal`, `risk-engine`, `oms`, `simulator`, `market-data`, `hft-app`, `desktop-ui`, `session-lock`)
- `lab/` — Standalone dependency-free Rust oracle (`tide-lab`)
- `agents/` — Offline Python strategy evaluator and bootstrap metrics
- `feed/` — Optional read-only Python Upstox V3 capture (mocked tests only)
- `scripts/` — Build/test guards, replay fixture builder, offline RustSec audit, release packaging & operator guide
- `design/` & `reference/` — Approved UI/design specs and reference material
- `reports/master/` — Authoritative checkpoint (`EXECUTION_STATE.json`), handoffs, acceptance matrix, crosswalk, upstream evaluation, and sanitized receipts
- `archive/v1-foundation-scaffold/` — Superseded PR #1 minimal scaffold (history only)
- `.github/workflows/` — Hardened manual Windows GNU CI workflows (`tide-rust-ci.yml`, `tide-python-tests.yml`, `verify.yml`)

## Quick links
- Start here (including mobile Copilot/Actions guide): [START_HERE.md](START_HERE.md)
- Agent rules & safety invariants: [AGENTS.md](AGENTS.md)
- Architecture: [ARCHITECTURE.md](ARCHITECTURE.md)
- Roadmap (V5 + V1 reconciled): [ROADMAP.md](ROADMAP.md)
- Current state: [EXECUTION_STATE.json](EXECUTION_STATE.json)
- Acceptance matrix: [ACCEPTANCE_MATRIX.md](ACCEPTANCE_MATRIX.md)
- Migration provenance & hashes: [MIGRATION_PROVENANCE.md](MIGRATION_PROVENANCE.md)
