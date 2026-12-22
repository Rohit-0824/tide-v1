# UI ↔ Backend Contracts — Tide V6

**Date:** 2026-12-22
**Bridge Module:** [`desktop/src/desktop-ui/src/bridge.rs`](../../desktop/src/desktop-ui/src/bridge.rs)

`desktop-ui` **never** imports `oms`, `event-journal`, `risk-engine`, `market-data`, or `simulator` (enforced by `scripts/check-arch-dag.py`). All trading, auth, replay, risk, and feed state flows exclusively through `hft-app` snapshots and bounded channels.

---

## 1. Async Bridge Mechanics

- **`GuiBridge`** runs a background worker thread communicating via bounded channels:
  - `BRIDGE_REQUEST_CAPACITY = 8`
  - `BRIDGE_REPLY_CAPACITY = 8`
  - `WORKER_IDLE_POLL_MS = 50`
- **Messages:** `BridgeRequest` → `BridgeReply`
- **UI thread guarantee:** Never blocks on SQLite, hashing (`argon2`), replay matching, or `lab` evaluation (`EvaluationHandle`).
- **Signed-out error redaction:** When unauthenticated, raw internal/emergency errors are redacted before display (verified by `emergency_stop_error_is_redacted`).
- **Timeout preservation:** Matching replay replies clear stale timeouts while preserving explicit command errors (verified by bin test `matching_replay_reply_clears_timeout_but_preserves_command_error`).

---

## 2. Authoritative View-Model Snapshots (from `hft-app`)

| View / Panel | Authoritative Backend Type | `None` / Missing Display Rule |
|---|---|---|
| Trading Desk account summary | `AccountSnapshot` (`account_equity`, `available_funds`, `cash_balance`, `reserved_funds`, `net_pnl`, `risk_status`, `emergency_lock`, `session_state`, `storage_health`, `feed_status`) | Renders `"Unavailable"`, never `₹0.00` or `"healthy"` |
| Risk summary & Safety screen | `RiskStateView` (`risk_status`, `max_daily_loss`, `max_position_exposure`, `available_funds`) | Only `emergency_lock == false && risk_status == "healthy"` renders green `OK` |
| Market status & visual | `GenerationSnapshot` (`trading_classification`, freshness via `DataFreshness`) | `None` renders `"Unavailable (no generation snapshot loaded)"` |
| Book analytics | `BookAnalyticsSnapshot` | Never invents bid/ask quotes when absent |
| Returns & history | `FinancialHistory`, `FinancialHistoryEntry` | Exact `i64` paise formatted via `format.rs`; gross vs net separated |
| Offline feed demo | `OfflineFeedDemoResult` | Disabled while pending or emergency-locked |
| Lab evaluation | `tide-lab` via `EvaluationRequest` / `EvaluationResult` / `EvaluationStatus` | Max `2 MiB` / `100,000` rows; strictly off OMS ledger |

---

## 3. Planned V6 UI Contracts

- **`ExperimentManifestView`** *(V6-25)*: Exposes seed, commit SHA, fee profile, DSR, PBO, Hansen p-value, holdout status, and explicit rejection reason codes.
- **`ExplanationView`** *(V6-27)*: Returns structured explanation, cited backend fields, provenance (`Tier 0 Template` / `Tier 1 Local` / `Tier 2 Cloud` / `Unavailable`), and `NumericFidelityGuard` verification badge.
