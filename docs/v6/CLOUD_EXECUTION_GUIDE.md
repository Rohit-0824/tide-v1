# Cloud Execution Guide — Tide V6

**Date:** 2026-12-22
**Program:** V6-04
**Repository:** `https://github.com/Rohit-0824/tide-v1` (PRIVATE)

All Rust compilation, Cargo test suites, Python test suites, release benchmarks, and Windows packaging run **exclusively on GitHub Actions**. Never run heavyweight local Cargo builds on the 8 GB Windows laptop.

---

## 1. Active Workflows (`.github/workflows/`)

| Workflow File | Purpose | Target | Typical Dispatch |
|---|---|---|---|
| `tide-rust-ci.yml` | Targeted crate tests, optional `desktop-ui`/`hft-app` build, optional `crash_test_helper`, optional RustSec audit | `x86_64-pc-windows-gnu` on `windows-latest` | Manual `workflow_dispatch` |
| `tide-python-tests.yml` | Python 3.11 tests for `feed`, `agents` (builds `lab/target/debug/agents.exe` first), and `agent-memory` | `windows-latest` | Manual `workflow_dispatch` |
| `verify.yml` | Fast smoke check (`core-types`, `oms`, `lab`) | `windows-latest` | Manual `workflow_dispatch` |
| `tide-package.yml` | Release build of `desktop-ui.exe` + `hft-app.exe`, DLL scan, startup smoke check, `cargo tree` `test-barrier` exclusion, `Test-TideReleasePackage.ps1`, release `perf_bench`, `UNSIGNED_CANDIDATE` ZIP | `x86_64-pc-windows-gnu` on `windows-latest` | Manual `workflow_dispatch` |

> **Docs-only PRs:** Because workflows are dispatch-gated, documentation/script PRs consume **0 CI minutes** unless explicitly dispatched.

---

## 2. Free-Tier Allowance Tracking

- **Pool:** GitHub Free private repository allowance (~`$12/month` compute equivalent reported in DR13; zero out-of-pocket charges permitted without owner authorization).
- **Cumulative Wave 4–5 usage:** 24 runs, `~137` minutes (`~$1.37` equivalent, `~11%` of monthly Free pool).
- **Before every dispatch:** verify remaining allowance in GitHub Billing UI or API, target the **smallest affected crate set**, and reuse valid existing receipts when code/lockfile hashes are unchanged.

---

## 3. Dispatch Examples (`gh` CLI)

```powershell
# Targeted crate verification
gh workflow run tide-rust-ci.yml -R Rohit-0824/tide-v1 --ref <branch> -f crates="oms,hft-app"

# Python agents / feed verification
gh workflow run tide-python-tests.yml -R Rohit-0824/tide-v1 --ref <branch>

# Unsigned Windows GNU release candidate
gh workflow run tide-package.yml -R Rohit-0824/tide-v1 --ref main -f version="0.1.0-rc1"
```

After any run completes, sync artifacts locally via [`ARTIFACT_SYNC_GUIDE.md`](ARTIFACT_SYNC_GUIDE.md).

---

## 4. Security & Future Linux-First Evaluation

- Workflows never receive real broker credentials or private market data — only synthetic, sanitized fixtures.
- Retain `windows-latest` GNU as the **authoritative** verification and packaging platform (SQLite locking, `session-lock` FFI, `crash_test_helper` Win32 behavior).
- Linux-first (`ubuntu-latest` + MinGW cross-compile, DR13/DR35) may be benchmarked separately as a fast **pre-check**, never as a substitute for native Windows execution.
