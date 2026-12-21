# Tide V5 Architecture

Tide V5 is a modular Rust monolith (`desktop/`) with an independent deterministic oracle (`lab/`), offline strategy evaluator (`agents/`), optional read-only Python feed capture (`feed/`), and guarded build/packaging automation (`scripts/`).

## Desktop workspace (`desktop/Cargo.toml` — 9 crates)
| Crate | Path | Responsibility |
|---|---|---|
| `core-types` | `desktop/src/core-types` | Checked integer-paise money/qty types, instruments, versioned fee policies (`fees.rs`). |
| `event-journal` | `desktop/src/event-journal` | Bundled SQLite 3.55.0 event journal (WAL, `synchronous=FULL`, `foreign_keys=1`), schema v6 migration, online backup/restore (`backup.rs`), single-owner file lock. |
| `risk-engine` | `desktop/src/risk-engine` | Independent risk checks, loss/exposure limits, reduce-only exit evaluation. |
| `oms` | `desktop/src/oms` | Authoritative `OrderManager`, confirmed FIFO lot inventory (`ledger.rs`), sell reservations, `process_fill`, recovery, test-only `replay_match_plan.rs`. |
| `simulator` | `desktop/src/simulator` | Deterministic paper simulator (legacy oracle: cash `5,000,600`, fees `400`, net `+600` paise). |
| `market-data` | `desktop/src/market-data` | Market contracts, order book, normalizer, analytics, streaming CSV replay & clock (`replay.rs`), draft `feed_supervisor.rs` (unregistered pending W11 integration). |
| `hft-app` | `desktop/src/hft-app` | Serial `ControlService` actor, local owner auth (`auth.rs`, Argon2id), `authenticated_control.rs`, `replay_control.rs`, CLI (`main.rs`, `--desktop-config` / legacy `--config`). |
| `desktop-ui` | `desktop/src/desktop-ui` | Native `eframe/egui` desktop application, bridge (`bridge.rs`), screens, `replay_panel.rs`, sign-in & emergency controls. |
| `session-lock` | `desktop/src/session-lock` | Isolated Windows workstation lock/unlock (`WTS`) monitor. **Sole approved FFI boundary (`platform.rs`).** |

## Supporting packages
- **`lab/` (`tide-lab`):** Dependency-free standalone Rust oracle (`fixtures/rounds.csv`, `expected.txt`: explicit paper run `-2,533` paise; default flat).
- **`agents/`:** Offline Python strategy evaluation, 10,000-resample whole-session bootstrap intervals, immutable experiment registry.
- **`feed/`:** Optional read-only Python Upstox V3 capture (mocked tests only; no order endpoints; live feed disabled by default).
- **`scripts/`:** Guarded local build wrapper (`Invoke-TideLabBuild.ps1`), native replay fixture builder, offline RustSec audit (`audit-lockfile.py`), release packaging (`New-TideReleasePackage.ps1`, `release/Install-Tide.ps1.in`, `release/operator-guide.md`).
- **`archive/v1-foundation-scaffold/`:** Superseded PR #1 minimal scaffold retained for history only.

## Core safety invariants
1. **No live trading:** Live broker order routing does not exist anywhere in Tide.
2. **Unsafe boundary:** `#![forbid(unsafe_code)]` in app crates; FFI isolated in `session-lock/src/platform.rs`.
3. **Single authoritative owner:** One OMS, risk engine, ledger, normalizer, and serial `ControlService` actor.
4. **Fail-closed recovery & emergency:** Checked FIFO lots minus unresolved sell remainders; emergency stop cancels active orders and latches journal + independent mirror; `Win+L` revokes authorization with no auto-resume.
5. **Versioned fee & SQLite durability:** Immutable per-order fee policy, cumulative fee deltas, `extra_cost_qty` exact basis, transactional fills/lots/account/risk/migrations.
