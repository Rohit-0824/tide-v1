# Start Here — Tide V5 (Cloud Development Edition)

Tide is an offline-first Windows 10/11 paper-trading and quantitative research application for NSE cash equities (8 GB RAM target). **Live-money trading is disabled.**

This repository (`Rohit-0824/tide-v1`, **PRIVATE**) hosts the migrated **Tide V5** implementation plus hardened Windows GNU GitHub Actions workflows so development, compilation, and testing can continue from mobile via **GitHub Copilot** and **GitHub Actions** without requiring the laptop to stay online.

## Quick orientation
1. `AGENTS.md` — non-negotiable safety, financial, and CI rules.
2. `EXECUTION_STATE.json` — authoritative checkpoint (synced with `reports/master/EXECUTION_STATE.json`).
3. `ACCEPTANCE_MATRIX.md` — gate status and remaining proofs.
4. `ROADMAP.md` — reconciled Tide V5 (A–M / R01–R18) and V1 (M00–M47) roadmap.
5. `ARCHITECTURE.md` — 9-crate `desktop/` workspace, `lab/`, `agents/`, `feed/`, and safety invariants.
6. `PROJECT_INDEX.md` — fast file/entry-point lookup map.
7. `EVIDENCE_INDEX.md` — sanitized historical evidence vs current cloud verification status.
8. `MIGRATION_PROVENANCE.md` — exact baseline commit, hashes, archived PR #1 scaffold, and exclusions.

## Mobile workflow (GitHub app / browser)
1. **Assign work:** Open a focused issue or GitHub Copilot coding-agent task referencing a single mission/gate (e.g., `R03 / OMS inventory` or `W03 bridge.rs redaction fix`), linking `EXECUTION_STATE.json` and the exact crate paths.
2. **Review pull requests:** Confirm changes stay within scope, preserve `#![forbid(unsafe_code)]`, keep live trading disabled, and never modify financial oracles without proof.
3. **Trigger Windows CI:** Go to **Actions** → choose a workflow → **Run workflow**:
   - `tide-rust-ci` — targeted Windows GNU (`x86_64-pc-windows-gnu`) Cargo tests, optional exact `--exact` filter, optional `hft-app`/`desktop-ui` build, optional offline RustSec lockfile audit.
   - `tide-python-tests` — Python 3.11 tests for `feed`, `agents`, or `agent-memory`.
   - `verify` — targeted `core-types`, `oms`, and `lab` smoke verification.
4. **Download verification artifacts:** Open the completed workflow run → **Artifacts** → download `tide-rust-logs` or `tide-python-logs` (retained for 1 day to stay within free-tier storage).
5. **Recover state:** Always inspect the latest `EXECUTION_STATE.json` and `reports/master/evidence/` before dispatching the next task. Note that remote CI compilation/test logs do **not** replace native desktop UI or Windows `Win+L` session-lock acceptance.
