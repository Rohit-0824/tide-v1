# Module Contracts & Adapter Ports — Tide V6

**Date:** 2026-12-22
**Program:** V6-03

Documents **current versioned interfaces** verified on `main` (`4ca159a9`) alongside **planned V6 trait ports** (compile-time first; Tier B Wasmtime deferred post-V6 per DR32).

---

## 1. Current Active Contracts (Implemented)

| Contract Boundary | Producer → Consumer | Key Types / Entry Points | Schema / Version | Guarantees & Invariants |
|---|---|---|---|---|
| **UI ↔ App Service** | `hft-app` → `desktop-ui` | `GuiBridge` (`BRIDGE_REQUEST_CAPACITY=8`, `BRIDGE_REPLY_CAPACITY=8`, `WORKER_IDLE_POLL_MS=50`), `BridgeRequest`, `BridgeReply`, `AccountSnapshot`, `RiskStateView`, `GenerationSnapshot`, `BookAnalyticsSnapshot`, `FinancialHistory`, `OfflineFeedDemoResult` | Rust crate API (`0.1.0`) | Async bounded mpsc; **no** direct `oms`/`event-journal` imports in `desktop-ui`; signed-out errors redacted; `None` financial fields render `"Unavailable"`. |
| **App Service ↔ Feed** | `ControlService::feed` → `market-data` | Unified `ControlService::feed` supervisor lifecycle (`PR #6` / `PR #8`) | `FeedSupervisor` state machine | Single authoritative feed lifecycle path; fail-closed on lock or emergency. |
| **App Service ↔ Replay** | `hft-app` (`replay_control.rs`) → `market-data` (`replay.rs`) + `oms` (`replay_match_plan.rs`) | Atomic `match_replay_cohort` transaction, durable `matcher_cohorts` table | SQLite **schema v7** | Stale candidates discarded; authorization rechecked after validation; deterministic price-time cohort execution. |
| **OMS ↔ Event Journal** | `oms` → `event-journal` | Transactional event appends, lot/reservation persistence, `online_backup_and_restore` | SQLite **schema v7** (`3.55.0`) | `WAL` + `synchronous=FULL` + `foreign_keys=1`; 3 crash-barrier tests pass (`crash_test_helper`). |
| **Session Lock ↔ App** | `session-lock` → `hft-app` / `desktop-ui` | `LockState` / `platform.rs` (Windows WTS) | Rust crate API (`0.1.0`) | Sole `unsafe` FFI boundary; revokes active capability on workstation lock. |
| **UI ↔ Lab Oracle** | `tide-lab` (`lab/`) → `desktop-ui` (`evaluation.rs`) | `EvaluationRequest`, `EvaluationResult`, `EvaluationStatus`, `LabPolicyChoice`, `DatasetChoice`, `BUNDLED_FIXTURE` (`MAX_DATASET_BYTES=2 MiB`, `MAX_DATASET_ROWS=100,000`) | Deterministic CSV fixture | Runs off UI thread (`EvaluationHandle`); never mutates OMS ledger. |
| **Python Agents ↔ `agents.exe`** | `lab/target/debug/agents.exe` → `agents/evaluate.py` | CLI JSON/CSV output verified in CI run `51020231964` | Deterministic fixture schema | Rejects look-ahead leakage; labels outputs `SIMULATION_ONLY` & `UNQUALIFIED`. |
| **Release Package Contract** | `New-TideReleasePackage.ps1` → `Install-Tide.ps1` & `Verify-TideArtifact.ps1` | `payload-manifest.json` (5 exact files), `SHA256SUMS.txt` (7 entries), `ExpectedManifestSha256` | **`schema: 1`**, `classification: "SIMULATION_ONLY"` | Refuses reparse points, refuses overwriting existing versions, refuses unsigned `Install-Tide.ps1`. |

---

## 2. Planned V6 Adapter Ports (Target Missions)

These traits define clean replacement boundaries **without** modifying OMS accounting invariants or adding circular dependencies:

1. **`PaperOnlyProof`** *(V6-03/V6-05, `core-types`)*
   - Zero-sized marker type required by OMS order submission and simulation APIs.
   - Prevents accidental introduction of a live-execution constructor at compile time.
2. **`MarketDataPort`** *(V6-10, `market-data`)*
   - Provider-neutral read-only interface returning normalized, provenance-tagged `MarketEvent` batches + `DataQualityReport`.
   - Implementations: `SyntheticReplayAdapter` (default, 100% offline), `CsvFixtureAdapter` (offline), optional vetted BYO-key read-only adapter (only after ToS verification in DR27).
   - **Rule:** Strategies and matcher consume only normalized events — never provider SDK types.
3. **`StrategyPort`** *(V6-15, `lab`)*
   - Declares strategy ID, SemVer, required data granularity, parameter schema, warm-up window, and pure deterministic `on_event(&state, &event) -> SignalDecision`.
   - **Rule:** No filesystem, network, or clock side effects inside `on_event`; versioned `ExperimentManifest` (`schema: 1`) records exact seed, commit SHA, fee profile, and holdout lock status.
4. **`LlmProviderPort`** *(V6-20, `hft-app`)*
   - Stateless structured-output assistant interface (`explain(context: &GroundedContext) -> Result<Explanation, ProviderUnavailable>`).
   - Implementations:
     - **Tier 0 (Default, 0 MB):** Deterministic Rust template engine (always available offline).
     - **Tier 1 (Optional):** Loopback sidecar `≤1.7B Q4_K_M` gated by `dwMemoryLoad < 82%` (auto-evicts on RAM pressure).
     - **Tier 2 (Optional):** User-supplied BYO-key cloud endpoint (credentials via Windows DPAPI; never logged or committed).
   - **Rule:** All numeric figures in output must pass `NumericFidelityGuard` against the authoritative backend snapshot; AI never mutates OMS, risk, or ledger state.

---

## 3. Versioning & Backward Compatibility Rules (DR25, DR32)

- Every persisted artifact, JSON manifest, replay bundle, and SQLite schema carries an explicit integer `schema` version.
- Additive optional fields stay backward-compatible within the same major schema version.
- Breaking changes bump `schema` and retain a read-only migration/upcaster test fixture from the previous version (`vN-1 → vN`).
- External dependencies are added only after an M02-style review matching `reports/master/UPSTREAM_EVALUATION.md`.
