# Verification & Acceptance Plan — Tide V6

**Date:** 2026-12-22
**Program:** V6-04

Defines Tide's evidence taxonomy, receipt schema, cloud vs native verification boundary, immutable financial oracles, and release acceptance checklist.

---

## 1. Stage Taxonomy (Section 14)

- **`PLANNED`** — Specified in backlog; no code written.
- **`IMPLEMENTED`** — Code/docs written on branch; not yet integrated or cloud-verified.
- **`INTEGRATED`** — Merged to `main` via reviewed PR.
- **`CLOUD_VERIFIED`** — Automated checks passed on GitHub Actions against exact commit SHA and lockfile.
- **`NATIVE_VERIFIED`** — Verified on target Windows 10/11 desktop hardware by the owner.
- **`ACCEPTED`** — Signed off by owner for release inclusion.
- **`PARTIAL`** — Cloud checks pass, but one or more mandatory native/signing/data gates remain open.
- **`BLOCKED`** — Stopped on external dependency, permission, billing, or owner decision.
- **`NOT_RUN`** — Test procedure exists but has not been executed on the current candidate.

Never collapse `CLOUD_VERIFIED` into `NATIVE_VERIFIED` or `ACCEPTED`.

---

## 2. Standard Execution Receipt Schema

Every verification receipt under `reports/master/evidence/` records:
- `mission_id` (e.g., `V6-06`, `T13`)
- `git_revision` (exact 40-char SHA)
- `cargo_lock_sha256` (e.g., `03109acacdff569111fda805fbf79fedc15c8c0e7f72a76823f7886235471319` for `desktop/Cargo.lock`)
- `workflow_run_id` & `workflow_url`
- `platform` & `target` (e.g., `windows-latest` / `x86_64-pc-windows-gnu`)
- `command` & `exit_code`
- `passed`, `failed`, `ignored` counts
- `build_result`
- `artifacts` (name, inner bytes, inner SHA-256)
- `limitations` (e.g., synthetic dataset, unsigned binary, cloud-only)
- `local_archive_path` (under `E:\Tide-Workspace\Cloud-Artifacts\`)

Historical receipts apply **only** when source revision and lockfile equivalence are established.

---

## 3. Immutable Financial & Safety Oracles

- **Legacy desktop oracle:** `5,000,600` paise cash, `400` paise fees, `+600` paise net P&L (`oms` + `core-types`).
- **Lab BUILD §15 oracle:** `-2,533` paise explicit paper run (default policy flat).
- **Safety invariants:** `#![forbid(unsafe_code)]` on all 8 app crates (`unsafe` solely in `desktop/src/session-lock/src/platform.rs`), zero `live_trading_enabled = true` outside `#[cfg(test)]`, zero live broker order endpoints, `test-barrier` excluded from release binaries (`cargo tree` + `BARRIER_READY` scan).

---

## 4. Cloud vs Native Verification Boundary

| Gate | Cloud CI (`windows-latest`) | Owner Native Windows 10/11 |
|---|---|---|
| Crate compilation, unit tests, `crash_test_helper` barriers | Authoritative | Optional |
| `lab`, Python `agents` (`agents.exe`), mocked `feed` | Authoritative | Optional |
| `scripts/check-arch-dag.py`, JSON/AST checks, secret scan | Local lightweight or CI | Local lightweight |
| RustSec lockfile audit (`0` target findings) | Authoritative | Optional |
| Release binary build, DLL dep check, startup exit `0`, `perf_bench` | Authoritative (synthetic) | Confirm actual RAM/RSS ≤400 MB |
| Native `desktop-ui.exe` rendering, visual parity, DPI, keyboard nav | **NOT sufficient** | **Mandatory** |
| Native `Win+L` workstation lock/unlock capability revocation | **NOT sufficient** | **Mandatory** |
| Authenticode signing (`Install-Tide.ps1`, `desktop-ui.exe`) | **NOT available in CI** | **Mandatory (owner cert)** |
| Clean-machine install, upgrade preservation & rollback | Fixture-tested (`7/7`) | **Mandatory** |
| Eligible real NSE historical market data | **NOT permitted in CI** | **Owner ToS-verified** |

---

## 5. Release Acceptance Checklist (Before Marking `VERIFIED`)

1. All mandatory cloud suites pass on the exact release commit SHA.
2. `Verify-TideArtifact.ps1` reports `CHECKSUMS_VERIFIED`, `7/7`, `installer_manifest_bound: true`.
3. Authenticode signature status is `Valid` (`SIGNED_CANDIDATE`).
4. Owner completes [`docs/ui/UI_ACCEPTANCE_CHECKLIST.md`](../ui/UI_ACCEPTANCE_CHECKLIST.md) and native `Win+L` / replay / install-rollback checks on the signed candidate.
5. Zero unresolved target-resolved RustSec advisories and zero `check-arch-dag.py` violations.
6. Release notes clearly disclose remaining simulator/data limitations (`SIMULATION_ONLY`).
