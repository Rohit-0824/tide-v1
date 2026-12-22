# Tide V5 — Wave 5 Final Acceptance & Reconciliation Report (T14)

**Date:** 2026-12-22
**Repository:** `https://github.com/Rohit-0824/tide-v1` (PRIVATE)
**Baseline `main` revision:** `1de6ee22d4076195d74328fc417f86887ed16a01` (prior to this docs-only PR #15)
**Release candidate:** `0.1.0-rc1` (`UNSIGNED_CANDIDATE`, `release_accepted: false`)
**Overall release readiness verdict:** **`PARTIAL` (NOT `VERIFIED`)**

> All cloud-executable engineering, testing, security, reliability, synthetic release benchmarking, and unsigned Windows packaging gates **PASSED** (`390/390` desktop workspace tests + `22/22` lab + `7/7` Python agents + `10/10` Python feed + `1/1` agent-memory = **430 cloud tests passed, 0 failed**, plus `7/7` installer fixture tests). Overall release readiness remains **`PARTIAL`** because mandatory owner-side native Windows verification, Authenticode signing, clean-machine installation/rollback, and eligible real NSE market data gates cannot be satisfied in cloud CI. **Live-money trading remains permanently disabled (`SIMULATION_ONLY`).**

---

## 1. Wave 5 Executed Pull Requests & Cloud Verification Summary

| PR | Mission | Branch / Commit | Cloud CI Run | Result |
|---|---|---|---|---|
| **PR #6** | Wave 4 supervised paper feed lifecycle + `emergency_interlock` fix | `wave4-supervisor-recovery` → merged `61e0d64` | [51013923075](https://github.com/Rohit-0824/tide-v1/actions/runs/51013923075) | `249/249` passed, build PASSED, 0 RustSec target findings (`cloud-wave4-pr6-51013923075.json`) |
| **PR #7** | Remove dead OMS helpers (`match_order_against_book`, `ord_filled`) | `chore/oms-remove-dead-matcher` → merged `695d3a9` | [51018148899](https://github.com/Rohit-0824/tide-v1/actions/runs/51018148899) | `oms --lib` `77/77`, `crash_test_helper` built (`57.46s`), **0 `oms` warnings** (`cloud-oms-cleanup-51018148899.json`) |
| **PR #8** | Reconcile missing non-overlapping supervisor API onto single `ControlService::feed` | `feat/t09-reconcile-supervisor-api` → merged `3e8fc00` | [51019128995](https://github.com/Rohit-0824/tide-v1/actions/runs/51019128995) | `hft-app` `56/56` (53 lib + 2 bin + 1 `emergency_interlock`) (`cloud-T09-reconciled-51019128995.json`) |
| **PR #9** | **T10** Strategy research CI (`lab` + built `agents.exe` + determinism/leakage tests) | `feat/t10-strategy-research-ci` → merged `6d1f5fa` | [51020231964](https://github.com/Rohit-0824/tide-v1/actions/runs/51020231964) | `lab` `22/22`, `agents.exe` (`2d453959...`), Python `agents` `7/7` (`cloud-T10-agents-51020231964.json`) |
| **PR #10** | **T11** Desktop UI backend parity (`feed_status`, emergency recovery, advanced mode) | `feat/t11-desktop-ui-parity` → merged `19fa493` | [51023521094](https://github.com/Rohit-0824/tide-v1/actions/runs/51023521094) | `desktop-ui` `32/32` lib + `1/1` bin + build PASSED (`hft-app` `56/56` on `51022304972`) (`cloud-T11-desktop-ui-51023521094.json`) |
| **PR #11** | **T12** Security, reliability, `examples/perf_bench.rs` + full 9-crate & RustSec audit | `feat/t12-security-reliability-perf` → merged `8d6d88a` | [51026551289](https://github.com/Rohit-0824/tide-v1/actions/runs/51026551289) | **All 9 crates `390/390`**, `crash_test_helper` built (`48.13s`), RustSec **0** target findings (`cloud-T12-security-perf-51026551289.json`) |
| **PR #12–#14** | **T13** Hardened Windows GNU unsigned packaging workflow + release `perf_bench` | `main` @ `1de6ee2` | [51053876210](https://github.com/Rohit-0824/tide-v1/actions/runs/51053876210) | `UNSIGNED_CANDIDATE` zip (`16.36 MB`), `0` extra DLLs, startup checks exit `0`, `7/7` fixture tests, release `perf_bench` **p99 `470 µs`** (`cloud-T13-packaging-51053876210.json`) |
| **PR #15** | **T14** Final acceptance report & full state reconciliation | `docs/t14-final-acceptance` | Docs-only (0 CI min) | Reconciled `R01–R18` & `M00–M47` |

**Preserved untouched:** `E:\Tide-Workspace\Tide` (`1c5c208` + uncommitted work), `E:\Tide-Workspace\tide-v1-integration`, and sibling branch `feat/t09-supervisor-t07-feed` (`c8b4b0e3`).

---

## 2. Release Candidate Artifacts & Checksums (`0.1.0-rc1`, Run `51053876210`)

- **Workflow URL:** https://github.com/Rohit-0824/tide-v1/actions/runs/51053876210
- **Commit SHA:** `1de6ee22d4076195d74328fc417f86887ed16a01`
- **Target:** `x86_64-pc-windows-gnu` (`desktop/Cargo.lock` SHA-256: `03109acacdff569111fda805fbf79fedc15c8c0e7f72a76823f7886235471319`)
- **Uploaded artifacts (1-day retention):**
  - `tide-package-receipts-51053876210`
  - `tide-unsigned-candidate-51053876210`

| File | Size | SHA-256 |
|---|---|---|
| `Tide-0.1.0-rc1-windows-x86_64-gnu.zip` | `16,362,289` bytes | `05f54c4eeb8379916ddcf198cdfe9b10b1e8706ebfdccbb7ddbe77ba6d67f218` |
| `desktop-ui.exe` | `37,281,586` bytes | `24a0c5429b0b185d0294f6a22af94f6a7dbba8e130a4733889235e5a5b99650` |
| `hft-app.exe` | `7,365,655` bytes | `8a9ff72f9008f6d5977f879e24cb0395dfa5147435cc252495ac849d5e285937` |
| `payload-manifest.json` | — | `9bf3812e9410f874dfa818b7ba3f5b07d1f5f6957a2710e62da76856f54cf32d` |
| `Install-Tide.ps1` | — | `b325e2101bf4880d68adc5bc3e6248ecf74ded97b71c2e13d1ac50577df4fea3` |
| `Cargo.lock` | — | `03109acacdff569111fda805fbf79fedc15c8c0e7f72a76823f7886235471319` |
| `operator-guide.md` | — | `9731e40bc445c102635b8f6aab86a2e8de0051a0bfeee5ca3611f554637c1768` |
| `test-log.txt` | — | `cb63bc186a80c4bf2c1e90a4581f565e7a4724bfbf3f90004642bf3c66349626` |

- **Bundled MinGW runtime DLLs:** None (`[]`) — both binaries import only standard Windows system DLLs.
- **Release `test-barrier` exclusion:** Verified by `cargo tree --edges features` (no `feature "test-barrier"`) AND binary scan (no `BARRIER_READY` hook).
- **Release `perf_bench` (1,000 synthetic `ApplyMarketEvents` snapshots):**
  - Run `51053876210`: `p50 = 203 µs`, `p95 = 264 µs`, **`p99 = 470 µs`**, `max = 47,952 µs`, `meets_10ms_p99_target = true`, `live_trading_enabled = false`.
  - Prior run `51034627469`: `p50 = 122 µs`, `p95 = 190 µs`, `p99 = 292 µs`, `max = 596 µs`.

---

## 3. R01–R18 Requirement Reconciliation

| ID | Status | Evidence / Remaining Blocker |
|---|---|---|
| R01 | `CLOUD_VERIFIED` | Wave 2 (`408/408`) + T12 (`390/390`, `51026551289`) on Windows GNU GitHub Actions |
| R02 | `CLOUD_VERIFIED` | Reconciled repo, `Cargo.lock` `03109aca...`, M02 `UPSTREAM_EVALUATION.md` `VERIFIED` |
| R03 | `CLOUD_VERIFIED` | `oms` `77/77` (`51026551289`), `hft-app` reduce-only & reservation tests passing |
| R04 | `PARTIAL` | `hft-app` `56/56`, `desktop-ui` `32/32` (`emergency_stop_error_is_redacted`), `session-lock` `4/4`. **Blocker:** Owner native `Win+L` lock/unlock on `0.1.0-rc1` |
| R05 | `PARTIAL` | `replay_control` & `replay_panel` passing (`51026551289`). **Blocker:** Owner native replay steps on `0.1.0-rc1` |
| R06 | `CLOUD_VERIFIED` | `core-types` `20/20`, `event-journal` `28/28`, `oms` `77/77` incl. legacy `5,000,600` oracle & versioned fee deltas |
| R07 | `PARTIAL` | Synthetic replay/provenance/calendar-window passing (`market-data` `120/120`). **Blocker:** Official NSE market calendar remains unqualified |
| R08 | `CLOUD_VERIFIED` | T08 `50823156248` (`151/151`) + T12 `51026551289` (`390/390`): atomic `match_replay_cohort` & schema v7 `matcher_cohorts` |
| R09 | `CLOUD_VERIFIED` | T12 `51026551289`: `crash_test_helper` built (`48.13s`), all 3 OMS crash barriers + `online_backup_and_restore` passing |
| R10 | `CLOUD_VERIFIED` | PR #6 (`51013923075`), PR #7 (`51018148899`), PR #8 (`51019128995`): unified `ControlService::feed` + supervisor API |
| R11 | `PARTIAL` | T10 `51020231964`: `lab` `22/22`, built `agents.exe` (`2d453959...`), Python `agents` `7/7`. **Blocker:** No eligible real NSE dataset (`UNQUALIFIED`) |
| R12 | `PARTIAL` | Research infra & fail-closed abstention verified; strategy automation remains unqualified on real data |
| R13 | `PARTIAL` | T11 `51023521094`: `desktop-ui` `32/32` + `1/1` bin + build PASSED. **Blocker:** Owner native GUI walkthrough on `0.1.0-rc1` |
| R14 | `CLOUD_VERIFIED_OFFLINE` | `feed` `10/10` (`50765041910`), `FeedSupervisor` + `ControlService::feed` verified; live feed remains disabled |
| R15 | `CLOUD_VERIFIED_SYNTHETIC_BENCH` | T13 `51053876210`: release `perf_bench` `p50=203 µs`, `p95=264 µs`, `p99=470 µs` (< 10 ms target). Optional local hardware UI profiling |
| R16 | `CLOUD_VERIFIED` | T12 `51026551289`: RustSec `0` target-resolved findings (`449/439/1643`), `#![forbid(unsafe_code)]` in all 8 app crates, `0` live order routes |
| R17 | `PARTIAL` | T13 `51053876210`: `UNSIGNED_CANDIDATE` zip (`05f54c4e...`), `0` extra DLLs, `7/7` fixture tests. **Blocker:** Authenticode signing & clean-machine install/rollback |
| R18 | `PARTIAL` | This report. Cannot be marked `VERIFIED` until mandatory owner-side gates (R04, R05, R13, R17) pass |

---

## 4. M00–M47 Mission Reconciliation

| Phase | V1 Missions | Status | Evidence / Notes |
|---|---|---|---|
| A — Foundation | M00, M01, M03, M04 | `CLOUD_VERIFIED` | `core-types` `20/20`, cloud CI & architecture verified (`51026551289`) |
| A — Foundation | M02 | `VERIFIED` | `reports/master/UPSTREAM_EVALUATION.md` (7/7 evaluated) |
| B — Trading Engine | M05–M06, M09–M16 | `CLOUD_VERIFIED` | `market-data` `120/120`, `risk-engine` `44/44`, `oms` `77/77`, `simulator` `8/8`, `event-journal` `28/28`, 3 crash barriers (`51026551289`) |
| B — Trading Engine | M07–M08 | `PARTIAL` | Replay/clock cloud-verified; native GUI replay walkthrough pending owner |
| C — Intelligence | M17–M23 | `PARTIAL` | T10 `51020231964` (`lab` `22/22`, `agents.exe`, Python `7/7`); real NSE dataset absent (`UNQUALIFIED`) |
| C — Intelligence | M24 | `CLOUD_VERIFIED` | PR #6/#7/#8 reconciled autonomous supervisor (`51013923075`, `51018148899`, `51019128995`) |
| D — Desktop App | M25–M35 | `PARTIAL` | Cloud unit/bin/build green (`51023521094`, `51026551289`); native GUI & `Win+L` pending owner |
| E — Connectivity | M36 | `PARTIAL` | Synthetic calendar verified; official NSE calendar unqualified |
| E — Connectivity | M37–M39 | `CLOUD_VERIFIED_OFFLINE` | Mocked `feed` `10/10` (`50765041910`) + `FeedSupervisor` wired; real feed disabled |
| F — Release | M40–M42 | `CLOUD_VERIFIED` | Security/RustSec `0` target findings (`51026551289`) + synthetic release `perf_bench` p99 `470 µs` (`51053876210`) |
| F — Release | M43–M47 | `PARTIAL` | Unsigned candidate `0.1.0-rc1` built (`51053876210`); Authenticode signing, native Windows acceptance, clean install/rollback & final release sign-off pending owner |

---

## 5. Exact Owner-Side Native Verification Instructions

> **Prerequisite:** Download the unsigned candidate within the 1-day artifact retention window (or re-dispatch `tide-package.yml` with `version=0.1.0-rc1`). Never enter real credentials or enable live trading.

### A. Download & Verify SHA-256 Checksums
```powershell
gh run download 51053876210 -R Rohit-0824/tide-v1 -n tide-unsigned-candidate-51053876210 -D "$env:TEMP\tide-rc1"
Get-FileHash "$env:TEMP\tide-rc1\Tide-0.1.0-rc1-windows-x86_64-gnu.zip" -Algorithm SHA256
# Expect: 05F54C4EEB8379916DDCF198CDFE9B10B1E8706EBFDCCBB7DDBE77BA6D67F218

Expand-Archive -Path "$env:TEMP\tide-rc1\Tide-0.1.0-rc1-windows-x86_64-gnu.zip" -DestinationPath "$env:TEMP\tide-rc1\unpacked" -Force
Get-Content "$env:TEMP\tide-rc1\unpacked\SHA256SUMS.txt" | ForEach-Object {
  $parts = $_ -split '\s+', 2
  $actual = (Get-FileHash (Join-Path "$env:TEMP\tide-rc1\unpacked" $parts[1]) -Algorithm SHA256).Hash.ToLowerInvariant()
  if ($actual -cne $parts[0]) { throw "MISMATCH: $($parts[1])" } else { "OK: $($parts[1])" }
}
```

### B. Native Desktop GUI & Synthetic Replay Fixture Walkthrough
```powershell
Set-Location E:\Tide-Workspace\tide-v1-pr6
$fixture = powershell -NoProfile -ExecutionPolicy Bypass -File scripts\New-TideNativeReplayFixture.ps1 | ConvertFrom-Json
$env:TIDE_DESKTOP_CONFIG = $fixture.desktop_config_path
& "$env:TEMP\tide-rc1\unpacked\desktop-ui.exe"
```
1. Enroll/sign in on the isolated test fixture (never use an existing personal account).
2. Walk all 6 workspaces (`Trading Desk`, `Orders`, `Reports`, `Strategy`, `Risk Controls`, `Connections`) and reference views (`Emergency Stop & Recovery`, `Advanced Mode`). Confirm real backend values and `Feed: Stopped`.
3. Open **Home → Offline replay**, paste `$fixture.manifest_path`, click **Load replay**, and press **Step** four times. Confirm:
   - Step 1: `2` frames / `Open` / `0` gaps
   - Step 2: `3` frames / `ExitOnly` / `0` gaps
   - Step 3: `4` frames / `Closed` / `1` gap
   - Step 4: `Finished`
   - Calendar: `synthetic-test-v1`

### C. Native Windows `Win+L` Session-Lock Verification
1. While signed in with the simulation running, press **`Win+L`**, then unlock Windows.
2. Confirm private views are redacted behind the sign-in screen and the session does **not** auto-resume.
3. Sign in explicitly, verify session state, and confirm admission resumes only after explicit **Resume**.

### D. Authenticode Signing, Clean Install, Upgrade & Rollback
1. Sign `desktop-ui.exe`, `hft-app.exe`, and `Install-Tide.ps1` with the owner's trusted Authenticode certificate (never commit certs/keys).
2. On a clean Windows 10/11 test environment, run `.\Install-Tide.ps1` and confirm clean start from Start Menu `Tide.lnk`.
3. Test staged upgrade (`.\Install-Tide.ps1 -StageOnly`), verify SQLite backup/restore integrity, and verify rollback to the previous version directory.

### E. Remaining External / Optional Gates
- **Real NSE market data:** Required before moving strategy qualification from `UNQUALIFIED`.
- **Optional HftBacktest & Upstox V3 read-only feed:** Remain outside offline release acceptance; live trading remains permanently disabled.
