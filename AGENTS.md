# Tide Agent Instructions

Authoritative repository for **Tide V6** (standalone Windows 10/11 paper-trading and quantitative research application for NSE cash equities). **Live-money trading is permanently disabled and unauthorized.**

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

## WORKSPACE IDENTITY AND STALE CONTEXT PREVENTION
1. **Verify repo identity before every operation:** Run `git -C <abs-path>` to confirm canonical root, `--git-common-dir`, remote (`Rohit-0824/tide-v1`), active branch, full HEAD SHA, worktree list, and clean status. Never infer repo identity from the shell CWD.
2. **Permanent STOP ORDER on stale V5:** `E:\Tide-Workspace\Tide` (`1c5c208`) is archived V5 and permanently off-limits as a baseline. Never resume PR #26, replay completed missions (`V6-13`/`V6-14`/`V6-15`), or read V5 checkpoints (`Tide/.agent-memory/*`, `Tide/reports/master/*`) for V6 work.
3. **Checkpoint authority order:** (1) Verified live GitHub remote and commit ancestry, (2) revision-matched mirrored checkpoints (`EXECUTION_STATE.json` byte-identical to `reports/master/EXECUTION_STATE.json`), (3) exact-head CI and review receipts, (4) clean local worktrees, (5) historical session memory. Quarantine conflicting checkpoints as `STALE`; never treat a local merge commit as proof of a remote merge.
4. **Post-compaction re-verification:** After any context compaction or session restart, re-verify repository root, HEAD SHA, live PR/remote state, and `EXECUTION_STATE.json` before dispatching edits or continuing a mission.
5. **Write-target revalidation & stop-on-mismatch:** Every subagent packet must pin authorized worktree, base SHA, and disjoint file ownership. Revalidate target path and HEAD SHA before any write, commit, push, or merge; stop immediately on `STATE_MISMATCH`.
6. **Preserve user files:** Prohibits `git reset --hard`, `git clean -fd`, force pushes, broad checkouts/restores, unapproved stashing, recursive deletions, or credential/auth mutations.

## MAXIMUM PARALLEL AGENT EXECUTION PROTOCOL (ADDENDUM)
1. **Free-model-first routing:** Discover actual configured models, effective input budgets (`contextWindow - maxOutputTokens`), free pricing, quotas, skills, and MCPs before each wave. Route subagents to verified free or included-quota models (preferring configured OpenRouter/OmniRoute non-Gemini endpoints when instructed) before primary Commander tokens; never incur unapproved paid usage or start local Ollama inference below the RAM guard.
2. **Capability-matched restrictions:** Restrict low-reliability toolcall models (e.g., ScaleDown) strictly to deterministic read-only shell inspection — never mathematical synthesis, coding, test design, or review. Route numerical correctness, architecture, and independent reviews to verified strong reasoning models.
3. **Dynamic parallel scheduling:** Track tasks through `QUEUED -> READY -> RUNNING -> REVIEW -> VERIFIED -> COMPLETE` (`BLOCKED`/`DEFERRED`/`NOT_RUN`). Refill freed slots immediately as dependencies clear using reactive notifications rather than polling loops, and stagger launches to reduce rate-limit contention.
4. **Bounded failover & outage recovery:** On HTTP `429`/`502`/`503` or quota exhaustion, stop retrying exhausted endpoints, fail over once to a healthy authorized model, preserve completed receipts, mark unexecuted independent reviews `NOT_RUN` (never fabricate), and record the exact reason whenever Commander performs direct fallback work.
5. **Skill discovery & repository-installation provenance registry:** Load only relevant installed skills verified in the target workspace (do not load unrelated domain skills). Classify external repositories strictly as `RESEARCHED`, `SHORTLISTED`, or `REFERENCE` versus `INSTALLED`, `VERIFIED_ACTIVE`, or `UNAVAILABLE`. Installing external skills or repositories requires source/commit pinning, checksum/license vetting, owner approval, and a recorded provenance receipt.
6. **Resource & cloud gates:** Enforce the `>= 1.0 GiB` free RAM guard before any local Cargo build/test (Windows 8 GB target); default to GitHub Actions (`workflow_dispatch`) for Rust verification after connectivity and exact-head checks. `SIMULATION_ONLY` remains permanent.

## TOKEN, CONTEXT & PERSISTENT MEMORY OPTIMIZATION (ADDENDUM)
1. **Four-level progressive reading:** Recover via (1) checkpoint summaries (`EXECUTION_STATE.json`), (2) targeted symbol/path search (`rg`), (3) focused line ranges, and (4) full files only when small or required for financial/security correctness — never dump entire repositories or raw CI logs.
2. **Deterministic tools before LLM synthesis:** Use Python/JSON validation, `ruff`, `check-arch-dag.py`, `gitleaks`, and `rtk` wrappers for structured checks, hashing, diffs, and counts rather than manual prose inspection.
3. **Three-level persistent memory & compaction discipline:** Keep (1) authoritative repo checkpoints (`EXECUTION_STATE.json` mirrored, backlog, register, evidence receipts), (2) compact resumable session ledger artifacts (branch, SHA, completed/pending, blockers, next action), and (3) minimal task packets in subagent context. Re-verify repo root, HEAD SHA, remote state, and ledger after every compaction.
4. **Task-stage skill activation:** Load only the specific skill instructions required for the current stage (do not bulk-load unused skill inventories or excluded domain skills).
5. **Measured-only efficiency reporting:** Report token, timing, and cost metrics only when directly observed; never fabricate telemetry or weaken mathematical accuracy, security, TDD, or independent review to save tokens.
