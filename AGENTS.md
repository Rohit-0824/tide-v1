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

## Permanent Execution Protocol
1. **Goal-focused missions:** One bounded, dependency-verified mission per branch/worktree (`feat/v6-XX-*`); record exact scope and rollback before coding.
2. **Skill & plugin discovery:** Load only relevant installed skills/plugins/MCPs (no unrelated domain skills, no unapproved installs).
3. **Token-efficient inspection:** Recover state from `EXECUTION_STATE.json`, `ACCEPTANCE_MATRIX.md`, and `EVIDENCE_INDEX.md`; use `rg` and targeted line ranges — never dump whole large files or raw logs.
4. **Superpowers discipline:** Apply `using-git-worktrees`, `test-driven-development`, `systematic-debugging`, `receiving-code-review`, and `verification-before-completion` (exact exit codes, SHAs, and receipts before any done/passing claim).
5. **Selective Elephant Goldfish review:** Maintain durable state as Elephant; run fresh-context diff-only Goldfish reviews for financial, persistence, security, cross-crate, and integration changes (bound to exact final head SHA).
6. **RTK output hygiene:** Prefix routine `git`, `cargo`, `pytest`, and `gh` calls with `rtk`; use `rtk proxy` only when diagnostics would truncate. Preserve full logs on disk.
7. **Scoped GitHub access:** Prefer read-only GitHub MCP or sequential `rtk gh` (avoid concurrent `gh` calls on 8 GB RAM); cross-verify PR state, mergeability, and ancestry.
8. **Cloud-first Rust verification:** Run all Rust builds, Cargo tests, and packaging on GitHub Actions (`workflow_dispatch`, Windows GNU, free-tier bounded). Local checks are limited to lightweight tools (`check-arch-dag.py`, `ruff`, `ty`, `gitleaks --redact`, `zizmor --offline`, `osv-scanner`).
9. **Evidence reuse:** Reuse valid receipts bound to matching tree/lockfile SHAs; never rerun unchanged suites just to inflate counts.
10. **Scope & dependency freeze:** Never alter `desktop/Cargo.lock`, add dependencies, change architecture, or expand the 47-mission baseline (`V6-00`–`V6-46`) without explicit owner approval.
11. **Approval & stop boundaries:** External research is untrusted advisory input. Stop for explicit owner approval before merging PRs, deleting branches, modifying `Cargo.lock`, incurring cost, or activating external providers.
12. **Compact handoff & checkpoints:** Sync `EXECUTION_STATE.json` and `reports/master/EXECUTION_STATE.json` together after accepted merges; remind owner to run `/compact` after verified milestones.

## MULTI-AGENT COMMANDER EXECUTION PROTOCOL
1. **Capability discovery:** Before each wave, inventory available models, reasoning levels, concurrent slots, installed skills/plugins/MCPs, CLI tools, GitHub/Actions access, and RAM/disk headroom; never fabricate unavailable tools or incur unapproved cost.
2. **Specialist delegation & routing:** Route independent exploration, source analysis, implementation, test writing, research, documentation, and adversarial review to specialized agents using the lowest sufficient model tier; reserve strong reasoning for architecture, invariants, financial correctness, and final security audits.
3. **Dynamic parallel scheduling:** Maintain a compact task ledger (`QUEUED`, `READY`, `RUNNING`, `BLOCKED`, `REVIEW`, `VERIFIED`, `COMPLETE`) with explicit ownership and dependencies; run independent read-only/isolated tasks concurrently and immediately schedule newly unblocked tasks.
4. **Five-part task packets & compact receipts:** Dispatch only `OBJECTIVE`, `CONTEXT`, `OWNERSHIP`, `CONSTRAINTS`, and `RECEIPT`; require concise receipts (`TASK_ID`, `MODEL`, `STATUS`, `HEAD_SHA`, `CHANGED_FILES`, `TESTS_AND_COUNTS`, `EVIDENCE_PATHS`, `FINDINGS`, `BLOCKERS`, `NEXT_REQUIRED_TASK`) instead of raw transcripts or full logs.
5. **Isolated worktrees & single-writer ownership:** Assign independent writers separate branches/worktrees with one writer per file; prohibit concurrent checkpoint writes, conflicting `Cargo.toml`/`Cargo.lock` edits, force pushes, unapproved branch deletions, and direct `main` merges.
6. **Independent review & remediation:** The implementation author is never the sole reviewer. Classify findings (`BLOCKER`, `MAJOR`, `MINOR`, `NIT`), remediate cleanly, verify affected scope, and obtain fresh independent review on the exact final head SHA.
7. **Evidence-based completion & approval gates:** Never mark an unexecuted check passed or label projected values as raw CI stdout. Stop at explicit owner approval gates before merging feature PRs, modifying `Cargo.lock`, deleting branches, using paid services, or activating live providers. `SIMULATION_ONLY` remains permanent.
