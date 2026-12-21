# Tide Agent Instructions

Authoritative repository for **Tide V5** (standalone Windows 10/11 paper-trading and quantitative research application for NSE cash equities). **Live-money trading is permanently disabled and unauthorized.**

## Non-negotiable rules
- **Paper-only safety:** No live-money trading, broker order routes, real credentials, `.env*`, private market data, or account databases in source control, tests, or workflows.
- **Unsafe boundary:** Preserve `#![forbid(unsafe_code)]` across app crates. Windows FFI is isolated strictly to `desktop/src/session-lock/src/platform.rs`.
- **Single source of truth:** One authoritative OMS, risk engine, financial ledger, quote normalizer, and owning serial actor (`ControlService`). Integer-paise checked arithmetic only.
- **Financial oracles:**
  - Legacy desktop oracle: closing cash **5,000,600 paise**, fees **400 paise**, net **+600 paise**.
  - Separate lab BUILD §15 fixture oracle: **−2,533 paise** explicit paper run (first +1,080, second −3,613); default policy stays flat/no entries.
- **Evidence discipline:** Historical receipts do not certify newer source fingerprints. Never fabricate tests, weaken acceptance criteria, or treat remote compilation as native desktop/Win+L acceptance.
- **Cost & CI safety:** Manual `workflow_dispatch` only, standard GitHub-hosted runners, free-tier budgets, short artifact retention (1 day), no shell interpolation of uncontrolled inputs.

## Mandatory recovery order (token-efficient)
1. Read `EXECUTION_STATE.json` (synced with `reports/master/EXECUTION_STATE.json`).
2. Read `ACCEPTANCE_MATRIX.md` and `ROADMAP.md` (crosswalk: `reports/master/MISSION_CROSSWALK.md`).
3. Use targeted symbol/path searches (`rg`) and small line-range reads under `desktop/src/`, `lab/`, `agents/`, `feed/`, and `scripts/`.
4. Record every test receipt bound to git revision, lockfile hash, command, exit code, and test counts under `reports/master/evidence/`.
5. Update `EXECUTION_STATE.json` and `reports/master/EXECUTION_STATE.json` together before finishing a mission.

## Archived scaffold
The superseded minimal foundation scaffold from PR #1 is preserved under `archive/v1-foundation-scaffold/` for history only. Do not develop or duplicate trading logic there.
