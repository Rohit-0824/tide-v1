# Tide V6 — V6-34 Final Release & Handoff Acceptance Report (template)

**Status:** `PARTIAL` (NOT `VERIFIED`) — prepared for owner gate completion
**Classification:** `SIMULATION_ONLY` — live-money trading permanently disabled and unauthorized
**Release candidate:** `0.1.0-rc1` (unsigned, pending owner Authenticode signing)
**Repository:** `https://github.com/Rohit-0824/tide-v1` (PRIVATE)
**Integration branch:** `integration/v6-local-final` (PR #48 merged locally into PR #49 baseline @ `1adeee6`)

> This report is updated only when mandatory owner-side gates pass. Until then
> the overall verdict remains `PARTIAL`. Do not mark any gate `VERIFIED` on
> historical receipts alone; each `VERIFIED` row must cite a command, exit
> code, and evidence path bound to the exact final head SHA.

---

## 1. Integration State (this branch)

| Item | Value |
|---|---|
| Baseline (PR #49 head) | `1adeee6a73aea8f70f46201ec65bab4713337de5` |
| PR #48 head (merged locally) | `7ee560be53b1f83bf21884054a396b09dff01de9` |
| Merge state | `git merge --no-ff --no-commit` complete, no conflicts, not yet committed |
| Worktree | `E:\Tide-Workspace\tide-v1-local-final-integration` |
| Branch | `integration/v6-local-final` |

Merged PR #48 files: `agents/ai_provider.py` (M), `agents/research_assistant.py` (A),
`agents/test_ai_provider.py` (M), `agents/test_research_assistant.py` (A),
`agents/tidebench6.py` (A), `desktop/src/hft-app/src/ai_provider.rs` (M),
`desktop/src/hft-app/tests/v6_21_numeric_fidelity.rs` (A).

Local (this branch) additions beyond PR #48:

| Change | Purpose |
|---|---|
| `desktop/src/desktop-ui/src/main.rs` | `View::AiExplanation`, AI nav button, `BridgeReply::AiExplanation` drain, `ai_topic/ai_facts_json/ai_explanation/ai_awaiting` state |
| `desktop/src/desktop-ui/src/screens.rs` | `render_ai_explanation` (V6-27 UI) |
| `desktop/src/desktop-ui/src/lib.rs` | Export `render_ai_explanation` |
| `desktop/src/hft-app/examples/perf_bench.rs` | W1–W8 synthetic workloads (V6-30) |
| `desktop/src/hft-app/tests/v6_20_ai_provider.rs` | ControlService Explain path test (V6-27) |
| `scripts/Test-TideNativeAcceptance.ps1` | V6-33 owner acceptance procedure |

---

## 2. Cloud-Verified Baseline (prior missions, unchanged scopes)

| Mission | Status | Evidence |
|---|---|---|
| V6-15 strategy interface | `CLOUD_VERIFIED` | `tide-lab` 45/45 |
| V6-16 quantitative math (Slice 1) | `CLOUD_VERIFIED` | `tide-lab` 54/54 |
| V6-17 experiment registry | `CLOUD_VERIFIED` | `tide-lab` 77/77 |
| V6-18 statistical qualification | `CLOUD_VERIFIED` | `tide-lab` 98/98 |
| V6-19 research supervisor | `CLOUD_VERIFIED` | `tide-lab` 110/110 |
| V6-20 AI provider module | `CLOUD_VERIFIED_V6_20` | 182/182 unique tests (lab 52 + hft-app 66 + Python 64), builds green, Goldfish `57acc910` R3 `CLEAN_WITH_NITS` |
| V6-21 numeric fidelity / TideBench-6 | `CLOUD_VERIFIED_SYNTHETIC_BENCH` | `agents/tidebench6.py` TB1–TB6 (not run locally) |
| V6-42 model comparison | `CLOUD_VERIFIED` | `agents/model_comparison.py` + Rust CLI bridge |
| V6-44 advanced math | `CLOUD_VERIFIED` | `lab/src/math/advanced.rs` (Sortino, Net PF, VaR, ES, BH-FDR, Page-Hinkley) |
| V6-39 historical storage | `CLOUD_VERIFIED` | std-only `desktop/src/market-data/src/historical.rs` |
| V6-40 runtime health | `CLOUD_VERIFIED` | `RuntimeHealthGuard` in `hft-app/src/supervisor.rs` |

V6-16 remains `PARTIAL` (Slice 2 not merged). Market strategy qualification remains
`UNQUALIFIED` (no eligible real NSE dataset). NIST `NumAcc2-4` requires primary
source verification. `V6-33` remains `NOT_RUN`.

---

## 3. R01–R18 Requirement Reconciliation (V6)

| ID | Status | Evidence / Remaining Blocker |
|---|---|---|
| R01 | `CLOUD_VERIFIED` | Baseline 9-crate `390/390` + RustSec `0` target findings (`51026551289`) |
| R02 | `CLOUD_VERIFIED` | Reconciled repo, `desktop/Cargo.lock` `03109aca...` |
| R03 | `CLOUD_VERIFIED` | `oms` 77/77, `hft-app` reduce-only & emergency latch 45/45 (`50762458755`) |
| R04 | `PARTIAL` | `hft-app --lib` 45/45, `desktop-ui --lib` 30/30 incl. `bridge::tests::emergency_stop_error_is_redacted`. **Blocker:** Owner native `Win+L` on candidate |
| R05 | `PARTIAL` | `replay_control` & `replay_panel` passing. **Blocker:** Owner native replay steps |
| R06 | `CLOUD_VERIFIED` | `core-types` 20/20, `event-journal` 28/28, `oms` 77/77 incl. legacy oracle |
| R07 | `PARTIAL` | Synthetic replay/provenance/calendar-window passing. **Blocker:** Official NSE calendar unqualified |
| R08 | `CLOUD_VERIFIED_MATCHER` | T08 `50823156248` (`151/151`) + T12 `390/390` |
| R09 | `CLOUD_VERIFIED` | T12 `51026551289`: crash barriers + `online_backup_and_restore` passing |
| R10 | `CLOUD_VERIFIED` | PR #6/#7/#8: unified `ControlService::feed` + supervisor API |
| R11 | `PARTIAL` | T10 `51020231964`: `lab` 22/22, `agents.exe`, Python 7/7. **Blocker:** No eligible real NSE dataset |
| R12 | `PARTIAL` | Research infra & fail-closed abstention verified; strategy automation unqualified on real data |
| R13 | `PARTIAL` | T11 `51023521094`: `desktop-ui` 32/32 + 1/1 bin + build PASSED. **Blocker:** Owner native GUI walkthrough |
| R14 | `CLOUD_VERIFIED_OFFLINE` | `feed` 10/10 (`50765041910`); real feed remains disabled |
| R15 | `CLOUD_VERIFIED_SYNTHETIC_BENCH` | T13 `51053876210`: release `perf_bench` p99 `470 µs` (< 10 ms). **This branch** expands to W1–W8 (`perf_bench.rs`), not yet measured |
| R16 | `CLOUD_VERIFIED` | T12 `51026551289`: RustSec `0` target findings, `#![forbid(unsafe_code)]` in 8 app crates, `0` live order routes |
| R17 | `PARTIAL` | T13 `51053876210`: `UNSIGNED_CANDIDATE` zip (`05f54c4e...`), 7/7 fixture tests. **Blocker:** Authenticode signing & clean-machine install/rollback |
| R18 | `PARTIAL` | This report. Cannot be `VERIFIED` until owner gates (R04, R05, R13, R17) pass |

---

## 4. M00–M47 Mission Reconciliation (V6)

| Phase | Missions | Status | Notes |
|---|---|---|---|
| A — Foundation | M00, M01, M03, M04 | `CLOUD_VERIFIED` | `core-types` 20/20, cloud CI & architecture verified |
| B — Trading Engine | M05–M06, M09–M16 | `CLOUD_VERIFIED` | `market-data` 120/120, `risk-engine` 44/44, `oms` 77/77, `simulator` 8/8, `event-journal` 28/28 |
| C — Intelligence | M17–M23 | `PARTIAL` | V6-16..V6-20 cloud green; real NSE dataset absent (`UNQUALIFIED`) |
| C — Intelligence | M24 | `CLOUD_VERIFIED` | Reconciled autonomous supervisor |
| D — Desktop App | M25–M35 | `PARTIAL` | Cloud unit/bin/build green; native GUI & `Win+L` pending owner |
| E — Connectivity | M36 | `PARTIAL` | Synthetic calendar verified; official NSE calendar unqualified |
| E — Connectivity | M37–M39 | `CLOUD_VERIFIED_OFFLINE` | Mocked `feed` 10/10 + `FeedSupervisor` wired; real feed disabled |
| F — Release | M40–M42 | `CLOUD_VERIFIED` | Security/RustSec `0` target findings + synthetic `perf_bench` p99 `470 µs` |
| F — Release | M43–M47 | `PARTIAL` | Unsigned candidate built; Authenticode signing, native acceptance, clean install/rollback & final sign-off pending owner |

---

## 5. Mandatory Owner-Side Gates (must all pass before `VERIFIED`)

1. **N1 — Authenticode signing:** Sign `desktop-ui.exe`, `hft-app.exe`, `Install-Tide.ps1` with owner's trusted certificate (never commit certs/keys). Unsigned candidates cannot install (`Install-Tide.ps1.in` enforces `Get-AuthenticodeSignature` `Status -eq 'Valid'`).
2. **N2 — Clean-machine install:** On a clean Windows 10/11 test environment, run `.\Install-Tide.ps1`; confirm Start Menu `Tide.lnk` and isolated `%LOCALAPPDATA%\Programs\Tide\versions\<version>`.
3. **N3 — Native GUI walkthrough:** Launch `desktop-ui.exe`, walk all approved views (`Trading Desk`, `Orders`, `Reports`, `Strategy`, `Risk Controls`, `Connections`, `Emergency Stop & Recovery`, `Advanced Mode`, and the new **AI Explanation** view), confirm real backend values and `Feed: Stopped`.
4. **N4 — Replay determinism:** Run the replay fixture twice on isolated copies; confirm identical SHA-256 and the 4-step sequence (2/Open/0 → 3/ExitOnly/0 → 4/Closed/1 → Finished, calendar `synthetic-test-v1`).
5. **N5 — `Win+L` session lock:** While signed in and simulation running, press `Win+L`, unlock, confirm redaction and no auto-resume; sign in explicitly and confirm admission resumes only after explicit **Resume**.
6. **N6 — Upgrade & rollback:** `.\Install-Tide.ps1 -StageOnly`, verify SQLite backup/restore integrity, then roll back to the previous version directory; never point an older binary at a newer incompatible schema.
7. **N7 — No live trading / broker route:** Confirm no broker/order-route binary is bundled and `live_trading_enabled` is `false` in every exercised path.

Run `scripts/Test-TideNativeAcceptance.ps1 -PackageRoot <candidate> -ConfigPath <synthetic-config.json>` to record the automated preflight. N2–N6 and the N7 package inventory still require owner verification.

---

## 6. Artifacts & Checksums (`0.1.0-rc1`, Run `51053876210`)

- **Workflow URL:** https://github.com/Rohit-0824/tide-v1/actions/runs/51053876210
- **Commit SHA:** `1de6ee22d4076195d74328fc417f86887ed16a01`
- **Target:** `x86_64-pc-windows-gnu` (`desktop/Cargo.lock` SHA-256: `03109acacdff569111fda805fbf79fedc15c8c0e7f72a76823f7886235471319`)

| File | Size | SHA-256 |
|---|---|---|
| `Tide-0.1.0-rc1-windows-x86_64-gnu.zip` | `16,362,289` bytes | `05f54c4eeb8379916ddcf198cdfe9b10b1e8706ebfdccbb7ddbe77ba6d67f218` |
| `desktop-ui.exe` | `37,281,586` bytes | `24a0c5429b0b185d0294f6a22af94f6a7dbba8e130a4733889235e5a5b99650` |
| `hft-app.exe` | `7,365,655` bytes | `8a9ff72f9008f6d5977f879e24cb0395dfa5147435cc252495ac849d5e285937` |
| `payload-manifest.json` | — | `9bf3812e9410f874dfa818b7ba3f5b07d1f5f6957a2710e62da76856f54cf32d` |
| `Install-Tide.ps1` | — | `b325e2101bf4880d68adc5bc3e6248ecf74ded97b71c2e13d1ac50577df4fea3` |

- **Bundled MinGW runtime DLLs:** None (`[]`) — both binaries import only standard Windows system DLLs.
- **Release `test-barrier` exclusion:** Verified (no `feature "test-barrier"`, no `BARRIER_READY` hook).
- **Release `perf_bench` (baseline W1, 1,000 snapshots):** `p50 = 203 µs`, `p95 = 264 µs`, `p99 = 470 µs`, `max = 47,952 µs`, `meets_10ms_p99_target = true`.
- **W1–W8 expansion (this branch):** `perf_bench.rs` now measures W1 market ingestion, W2 order processing (`TickSimulation` with fill fixtures), W3 risk check, W4 valuation/MTM read, W5 read/audit path, W6 service lifecycle, W7 Tier 0 AI explanation, and W8 RSS/memory baseline (external CI gate ≤ 400 MB). **Not yet executed locally** (8 GB RAM guard / cloud-first policy).

---

## 7. Remaining External / Optional Gates

- **Real NSE market data:** Required before moving strategy qualification from `UNQUALIFIED`.
- **Optional HftBacktest & Upstox V3 read-only feed:** Remain outside offline release acceptance; live trading remains permanently disabled.
- **NIST `NumAcc2-4`:** Requires primary source verification (not a V6-34 blocker for release, but recorded).

---

## 8. Handoff Checklist (owner)

- [ ] Sign installer and binaries with trusted Authenticode certificate (N1).
- [ ] Run `scripts/Test-TideNativeAcceptance.ps1 -PackageRoot <candidate> -ConfigPath <synthetic-config.json>` to record the preflight.
- [ ] Attest N4 (replay determinism), N5 (`Win+L`), N6 (upgrade/rollback) on a clean machine.
- [ ] Update `EXECUTION_STATE.json` and `reports/master/EXECUTION_STATE.json` together with new HEAD SHA and evidence paths.
- [ ] Only then set this report verdict to `VERIFIED` with zero blockers.

> Live-money trading remains permanently disabled (`SIMULATION_ONLY`). No real credentials, `.env*`, private market data, or account databases are committed, tested, or packaged.