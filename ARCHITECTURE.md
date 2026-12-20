# TIDE architecture

## Product and trust boundaries

TIDE is a standalone Windows 10/11 application for NSE cash-equity paper
trading, historical replay, and local strategy research. Real-money execution
is prohibited. Market-data inputs must be labeled synthetic, historical, or
authorized read-only. Strategies are experimental and cannot bypass the risk
engine or emergency interlock.

The target machine has 8 GB RAM. Prefer bounded, local workloads, SQLite for
durable state, and no required cloud service or paid API. The GUI is planned
with eframe/egui. Python may be used for research only when it materially helps;
Rust remains the application core.

## Planned dependency direction

```text
apps/tide-app (egui UI, composition root)
  -> application control service
       -> domain modules (types, market data, replay, risk, OMS, execution,
          ledger, journal, strategy, backtest, auth, recovery)
       -> infrastructure ports (SQLite, backup, file system, clock)
```

The application control service is the single owner of mutable account state.
The UI submits commands and renders snapshots; it does not mutate balances,
positions, reservations, or execution records. The independent risk engine
authorizes orders and emergency reduction without relying on AI or UI
responsiveness. Persistence changes use transactions and durable journal
records; startup reconciliation rejects unresolved discrepancies.

## Financial and safety invariants

- Monetary accounting uses checked integer paise, never floating point.
- FIFO cost basis, order reservations, partial fills, and versioned fees must
  reconcile through one ledger.
- Duplicate executions are idempotently rejected; fills cannot exceed the
  remaining order quantity.
- Position/loss limits, stale-data rejection, reduce-only orders, and an
  independent emergency interlock are enforced outside the strategy layer.
- No strategy is activated without chronological training, validation, and
  untouched holdout evaluation against both baseline and no-trade controls,
  with costs, partial fills, latency, slippage, and adverse conditions.
- Authentication secrets and private account data stay local. Backups must not
  contain credentials or be uploaded to CI.

## Module plan

1. Core financial types
2. Market-data normalizer
3. Historical replay engine
4. Order book
5. Risk engine
6. Order management system
7. Paper execution simulator
8. Financial ledger
9. Event journal
10. Strategy engine
11. Backtesting engine
12. Authentication
13. Application control service
14. Native desktop interface
15. Backup and recovery

The current workspace contains only a minimal app shell and a paper-only
execution policy; the modules above are planned, not implemented.

