# Tide V5 milestone crosswalk

**Baseline (19 Dec 2026):** HEAD `1c5c208` plus uncommitted Gate B/C/D/K source changes. This registry uses the V5 stage mappings and BUILD.md sections 14–15. The standalone V4 roadmap file has not been located (searched `E:\Tide-Workspace`, `E:\4` and `reference/`), so exact original subgate reconciliation remains reconstructed from BUILD.md and the MISSION_CROSSWALK V5 stages rather than the missing V4 file.

| Stage | V4 / BUILD task | Mission | Current evidence / next dependency |
|---|---|---|---|
| A | T00A–T03 / 01 | M01–M04 | PARTIAL. Archive verified, historical receipts present, current replay artifact differs from receipt. Reconcile all current targets under shared guard. |
| B | T04–T05 / 02–03 | M04, M05.2 | PARTIAL. Auth actor, journal and adapter suites passed and the owner witnessed native lock/unlock on the isolated earlier desktop candidate. Independent review and protected CLI/native acceptance of the updated release candidate remain open. |
| C | T06 / 04 | M06–M08 | PARTIAL. Verified reader, clock, digest provenance, normalized cohorts, calendar-window reporting and gap handling through ControlService. Data-only CLI and UI inspection are wired; matching and official NSE calendar qualification remain open. Depends A. |
| D | T07 / 05 | M09 | PARTIAL. Versioned fees, exact FIFO basis, reservation, recovery/rollback and both crash barriers passed on v6. Legacy exact oracle retained. Matcher and independent final financial acceptance pending. Depends A/B. |
| E | T08–T10 / 06 | M10–M12 | PARTIAL. Existing fixture simulator; market-aware matching and compatibility intent integration pending. Depends C/D. |
| F | HBT01–04 | Optional comparator | BLOCKED for fresh runtime reproduction by resource admission; registered guide and probe located. Independent of core release. |
| G | T11–T13 / 06–07 | M13–M17 | PARTIAL. Lab 22/22, agent evaluator 6/6 and the M05.3A desktop Strategy adapter (29/29 desktop tests) exist; immutable experiments, eligible data, holdout and strategy qualification pending. Depends C–E. |
| H | T13 / 06 | M18–M22 | PARTIAL. ControlService exists; autonomous paper supervision and safety proof pending. Depends B–E/G. |
| I | T14–T15 / 07 | M05.2, M23–M26 | PARTIAL. Six workspaces and prior native receipts; sign-in, chart, controlled flatten and full lifecycle parity pending. Depends B/H. |
| J | T16–T17 / 08 | M27–M29 | PARTIAL / real feed DISABLED. Current pinned Python reader 10/10 mocked tests (`J-feed-offline-f7bcd69ce5ef48e7a1f47e83107297d9.json`). Integrated native transport, reconnect supervision and authorized optional real-feed qualification pending. Depends C/B. |
| K | T18 / 09 | M30–M31 | PARTIAL. Patched SQLite 3.55.0 runtime verified and earlier affected suites passed. Current qualification of revised sources, final dependency/security audit and resource/performance evidence still required. Latest guard denied physical RAM and commit; disk reserves passed. Depends A–I. |
| L | T19 / 09 | M32–M33 | PARTIAL. Release build, installer, clean-machine and rollback tests pending. Depends K/I. |
| M | BUILD §13 | Documentation only | PARTIAL. Future live dossier pending independent research and verification. |

All mandatory core/release gates are open until individually evidenced. Optional HBT and real feed do not grant trading authority. Live trading remains disabled.

## Tide V1 Master Mission (M00–M47) Reconciliation

Reconciliation date: 2026-12-22 (`main` @ `1de6ee22`). **Current authoritative Wave 5 reconciliation:** see [`FINAL_ACCEPTANCE_REPORT.md`](FINAL_ACCEPTANCE_REPORT.md) and `EXECUTION_STATE.json` (`430` cloud tests + `7/7` installer fixture tests passing; overall release readiness `PARTIAL` pending owner-side native GUI, `Win+L`, Authenticode signing, clean-machine install/rollback, and real NSE dataset gates). The historical 2026-12-21 snapshot table is retained below for provenance.

| Phase | V1 Mission IDs | V5 Stage / BUILD | R01–R18 Mapping | Status / Evidence |
|---|---|---|---|---|
| **A — Foundation** | M00 (Requirements & init) | A / BUILD 01 | R02 | PARTIAL — HEAD `1c5c2087` and dirty tree preserved; V5 docs reconciled. |
| **A — Foundation** | M01 (Architecture, Rust workspace & CI) | A, K / BUILD 01, 09 | R01, R02 | **BLOCKED** — Local repo on `master` at `1c5c2087f387e4aeddfcc7c78eead83aef73f379`, no git remote configured, `gh` not authenticated (`gh auth status` exit 1), no PR #1 locally. Prepared CI workflows exist in `E:\Tide-Workspace\github-ci-integration\workflows\`. Local physical RAM sampled at `0.698 GiB` (< `1.0 GiB` Cargo guard). |
| **A — Foundation** | M02 (Open-source repo evaluation) | M / Upstream eval | R02 | **VERIFIED** — All 7 required candidates evaluated and classified (`REFERENCE_ONLY` ×5, `REJECT` ×2) in `reports/master/UPSTREAM_EVALUATION.md`. |
| **A — Foundation** | M03 (Component selection & integration design) | A, M / BUILD 01 | R02 | PARTIAL — Existing Rust + `eframe/egui` + SQLite modular monolith retained; no external engine adopted. |
| **A — Foundation** | M04 (Checked financial types & instrument contracts) | D / BUILD 05 | R03, R06 | PARTIAL — `core-types` historical receipts exist; full current workspace requalification pending R01 admission. |
| **B — Trading Engine** | M05–M08 (Normalization, book, replay, clock) | C / BUILD 04 | R05, R07 | PARTIAL — Replay/clock wired in source; native reproduction and calendar qualification pending R01/R04. |
| **B — Trading Engine** | M09–M12 (Risk, OMS, price-time matching, fills/latency) | D, E / BUILD 05, 06 | R03, R08 | PARTIAL — W01 inventory review & W05 matcher review completed; production `match_replay_cohort` wiring and Cargo tests pending. |
| **B — Trading Engine** | M13–M16 (Fees/ledger, P&L, SQLite journal, crash/backup) | D, E, K / BUILD 03, 05, 09 | R06, R09 | PARTIAL — W02 fees/FIFO/v6 migration review completed; SQLite 3.55.0 runtime historically verified; current OMS crash/recovery runs pending. |
| **C — Intelligence & Research** | M17–M23 (Strategies, agents, backtest, stats, holdout, stress) | G / BUILD 06, 12 | R11, R12 | PARTIAL — Pure Python daily-net bootstrap 3/3 & evaluator 6/6 (prebuilt binary provenance unverified); market-aware stress & eligible data pending. |
| **C — Intelligence & Research** | M24 (Autonomous paper supervisor) | H / BUILD 06 | R10 | PARTIAL — `ControlService` exists; `T-SUPERVISOR` blocked on matcher/auth/durability. |
| **D — Desktop Application** | M25–M26 (Local auth, session security, control service/bridge) | B / BUILD 02, 03 | R04 | PARTIAL — W03 auth review completed (flagged signed-out `bridge.rs` raw error redaction gap for next Rust edit wave); guarded Rust & native Win+L re-verification pending. |
| **D — Desktop Application** | M27–M35 (UI design system, 6+ workspaces, full integration) | I / BUILD 07, 11 | R05, R13 | PARTIAL — Prior six-view receipts exist; full lifecycle parity and native replay step acceptance pending. |
| **E — Market Connectivity** | M36–M39 (NSE calendar, read-only adapter, supervision, E2E paper) | C, J / BUILD 04, 08, 10 | R07, R14 | PARTIAL — Mocked Python feed 10/10; W11 reviewed `feed_supervisor.rs` (unregistered in `market-data/src/lib.rs`); live trading remains disabled. |
| **F — Release** | M40–M42 (Financial/safety audit, security/deps, 8 GB perf opt) | K / BUILD 09, 15 | R15, R16 | PARTIAL — Lock audit snapshot 0 target findings; final runtime benchmarks and audit pending integrated candidate. |
| **F — Release** | M43–M47 (Native Win acceptance, installer, upgrade/rollback, review, V1 release) | L / BUILD 09 | R17, R18 | PARTIAL — `operator-guide.md` authored, `Test-TideReleasePackage.ps1` 7/7 passed; release builds, signing identity, clean install, rollback, and final review pending. |
