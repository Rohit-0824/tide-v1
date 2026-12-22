# Module Registry — Tide V6

**Date:** 2026-12-22
**Program:** V6-03

Authoritative inventory of all existing Rust workspace crates (`desktop/src/*`), standalone modules (`lab/`, `agents/`, `feed/`, `scripts/`), and their 12 modular architectural attributes (per Section 9). Existing crate names under `desktop/src/` are preserved intact.

---

## 1. Desktop Workspace Crates (`desktop/src/`)

| Module (Layer) | Responsibility & Public Interface | Private Impl & Data Ownership | Direct Local Deps | Key Invariants & Safety | Config / Extension / Replacement | Failure Handling & Tests |
|---|---|---|---|---|---|---|
| **`core-types`** (L0) | Financial primitives (`Money`, `Price`, `Qty`, `OrderId`, `Symbol`), versioned `FeePolicy` (`fees.rs`). | Exact `i64` paise arithmetic; owns **no** mutable runtime state. | *(none)* | `#![forbid(unsafe_code)]`; checked math only; no float money. | Immutable per-order fee schedule structs; bump version for new rules. | Returns typed errors on overflow/invalid input. `20/20` lib tests (`51026551289`). |
| **`session-lock`** (L0) | OS workstation lock observer (`SessionLockWatcher` / `LockState`). | **Sole `unsafe` FFI boundary** confined strictly to `src/platform.rs` (`windows-sys 0.61.2`). | *(none)* | Fail-closed on lock or watcher fault; no trading logic. | Replaceable platform adapter via `platform.rs`. | Reports `Locked`/`Unavailable` conservatively. `4/4` lib tests (`51026551289`); native `Win+L` pending. |
| **`event-journal`** (L1) | Durable SQLite event store (`schema v7`, `matcher_cohorts`), ownership lock, online backup & restore (`backup.rs`, `ownership.rs`). | Owns SQLite DB file via bundled `rusqlite 0.44.0` / SQLite `3.55.0`. | `core-types` | `#![forbid(unsafe_code)]`; `WAL`, `synchronous=FULL`, `foreign_keys=1`. | Transactional schema migrations; planned pre-migration `VACUUM INTO` & OneDrive/UNC guard (V6-09). | Typed `JournalError`; `test-barrier` gated strictly to `dev-dependencies`. `28/28` tests (`51026551289`). |
| **`risk-engine`** (L1) | Pre-trade limits, daily loss, position exposure, reduce-only & emergency checks. | Pure state evaluation; owns no DB or network handles. | `core-types` | `#![forbid(unsafe_code)]`; fail-closed on missing/unknown data. | Config structs for limits; replaceable policy checks. | Rejects invalid orders before OMS mutation. `44/44` tests (`51026551289`). |
| **`simulator`** (L1) | Deterministic paper fill/matching mechanics & cost simulation. | Pure deterministic simulation kernel. | `core-types` | `#![forbid(unsafe_code)]`; finite liquidity; no look-ahead. | Planned `Conservative`/`Baseline`/`Stress` profiles (V6-14). | Returns explicit reject/no-fill when liquidity insufficient. `8/8` tests (`51026551289`). |
| **`market-data`** (L1) | Normalized book (`book.rs`), replay bundle loader/validator (`replay.rs`), feed contracts (`contracts.rs`, `feed.rs`), `feed_supervisor.rs`. | Owns immutable `GenerationSnapshot` bundles & bounded replay windows. | `core-types` | `#![forbid(unsafe_code)]`; causal ordering; provenance required. | Planned `MarketDataPort` trait (V6-10); swap offline/BYO-key adapters without touching strategies. | Rejects corrupt/gapped/stale bundles explicitly. `120/120` tests (`51026551289`). |
| **`oms`** (L2) | Single authoritative order lifecycle, FIFO lots, cash/sell reservations, `ledger.rs`, `replay_match_plan.rs`, atomic `match_replay_cohort`. | **Sole owner** of authoritative financial ledger & SQLite OMS tables (`rusqlite 0.44.0`). | `core-types`, `market-data`, `risk-engine`, `event-journal`, `simulator` | `#![forbid(unsafe_code)]`; **never duplicate ledger**; legacy `5,000,600` paise oracle; 0-paise reconciliation. | Replaceable `MarketDataPort`/`Simulator` inputs via L1 traits; schema versioned. | Atomic transactions + 3 `crash_test_helper` barrier tests. `77/77` tests (`51026551289`). |
| **`hft-app`** (L3) | Application service (`ControlService`), auth (`argon2 0.5.3`, `subtle`, `zeroize`), `authenticated_control.rs`, `replay_control.rs`, unified `ControlService::feed`, CLI (`main.rs`), `examples/perf_bench.rs`. | Owns actor thread, auth capability tokens, session lock wiring, supervisor state. | `core-types`, `risk-engine`, `oms`, `market-data`, `event-journal`, `simulator`, `session-lock` | `#![forbid(unsafe_code)]`; signed-out redaction; durable emergency latch; `SIMULATION_ONLY`. | Planned `LlmProviderPort` orchestration (V6-20); CLI/GUI share same service. | Fails closed on lock/timeout/DB fault. `56/56` tests (`51026551289`). |
| **`desktop-ui`** (L4) | `eframe/egui 0.36.2` presentation shell, `theme.rs`, `components/*`, `screens.rs`, `bridge.rs`, `evaluation.rs`, `replay_panel.rs`, `format.rs`. | Presentation-only view state; bounded bridge channels (`cap=8`). **Zero** direct OMS/DB ownership. | `core-types`, `hft-app`, `session-lock`, `tide-lab` (`../../../lab`) | `#![forbid(unsafe_code)]`; never invents financial numbers (`None` → `"Unavailable"`); live trading permanently locked. | Reusable components under `src/components/`; Light/Dark `DesignTokens`. | Redacts raw errors when signed out; async worker prevents UI freeze. `32/32` lib + `1/1` bin (`51023521094`). |

---

## 2. Standalone Modules & Tooling

| Module | Responsibility & Public Interface | Data Ownership / Deps | Key Invariants | Verification Evidence |
|---|---|---|---|---|
| **`lab/`** (`tide-lab`) | Standalone deterministic replay/evaluation oracle (`lib.rs`, `agents.rs`, `main.rs`, `fixtures/rounds.csv`). | Pure Rust, self-contained (`lab/Cargo.lock` `ada77866...`). No desktop DB access. | Exact deterministic output; BUILD §15 oracle `-2,533` paise on explicit paper run. | `22/22` tests (`12` lib + `10` replay) & built `agents.exe` (`2d453959...`) in run `51020231964`. |
| **`agents/`** | Python strategy evaluation & experiment harness (`evaluate.py`, `experiments.py`, `test_evaluate.py`). | Calls built `lab/target/debug/agents.exe`; owns only temporary experiment outputs. | Rejects leakage/look-ahead; emits `SIMULATION_ONLY` & `UNQUALIFIED` when no real data. | Python `7/7` tests (`51020231964`). |
| **`feed/`** | Read-only Python market-data capture (`capture.py`, `wire.py`, `requirements.txt`). | Offline/mocked capture; zero order-submission endpoints. | Read-only strictly; obeys provider ToS. | Python `10/10` mocked tests (`50765041910`). |
| **`scripts/`** | Build, packaging, artifact sync, workspace sync, mission status, lock audit, static DAG guard. | Repo-local & `E:\Tide-Workspace\Cloud-Artifacts\`. | Never touches `E:\Tide-Workspace\Tide`; never exposes tokens. | `Test-TideReleasePackage.ps1` `7/7`; V6-01 scripts verified locally in PR #16. |

---

## 3. Exclusive Worker Ownership Zones

To enable conflict-free parallel execution (DR23), assign at most one write owner per zone:
- **Zone A (Financial Core):** `desktop/src/core-types/`, `desktop/src/oms/`, `desktop/src/risk-engine/`
- **Zone B (Persistence & Lock):** `desktop/src/event-journal/`, `desktop/src/session-lock/`
- **Zone C (Market & Sim):** `desktop/src/market-data/`, `desktop/src/simulator/`, `feed/`
- **Zone D (App Service):** `desktop/src/hft-app/`
- **Zone E (Desktop UI):** `desktop/src/desktop-ui/`
- **Zone F (Research Lab):** `lab/`, `agents/`
- **Zone G (CI, Scripts & Docs):** `.github/workflows/`, `scripts/`, `docs/`, `reports/master/`
