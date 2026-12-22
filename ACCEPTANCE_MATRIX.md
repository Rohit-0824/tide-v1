# Master acceptance matrix

Current proof is scoped to the recorded commands and inputs. No full-release gate is closed on historical evidence alone.

| Required final gate | State | Direct current evidence / remaining proof |
|---|---|---|
| Provenance/current repository | CLOUD_VERIFIED_WAVE2 | `Rohit-0824/tide-v1` `feat/wave2-t04-t07-verify` @ `3951649d`: **408/408 cloud tests passed** (`cloud-wave2-verification.json`), `cargo_lock_sha256` exact match (`03109aca...`), RustSec snapshot verified (`e794591a...`). |
| Owner auth/session | PARTIAL / CLOUD_VERIFIED | `hft-app --lib` 45/45 (`50762458755`), `desktop-ui --lib` 30/30 incl. `bridge::tests::emergency_stop_error_is_redacted` (`T04`), `hft-app --bins` 2/2 (`cli_config_modes_are_mutually_exclusive`), `session-lock` 4/4. Native Win+L lock/unlock on current release candidate and fresh independent review remain pending. |
| Journal/migration/backup/restore | PARTIAL / CLOUD_VERIFIED | `event-journal --lib` **27/27 passed** (`50762458755`, after `backup.rs::restore_to_new` Windows canonical-path fix), incl. `online_backup_and_restore`, `schema_v4_buy_lot`, and `runtime_sqlite_is_patched_and_configured`. Operator backup CLI/GUI workflow proof pending. |
| Clock/data/matcher/financial correctness | CLOUD_VERIFIED_MATCHER | `T08/R08` (`50823156248`, @ `43f3b9af`): `event-journal` 28/28 (schema v7 `matcher_cohorts`), `oms` 77/77 (`OrderManager::match_replay_cohort` price-time, partial fills, single-use liquidity, duplicate/tamper/gap/emergency guards + 3 crash barriers), `hft-app` 46/46 (`replay_run_id` persistence & session windows). Dead `match_order_against_book` removal, official NSE calendar, and native replay steps remain open. |
| Independent risk/emergency/cancel/reduce-only/crash | CLOUD_VERIFIED_LIB | `risk-engine` 44/44, `oms` 74/74 incl. all 3 crash-barrier tests (`50760104555`), `hft-app` reduce-only & emergency latch tests 45/45 (`50762458755`). Production matcher durability/crash integration pending `T08`. |
| Autonomous offline paper lifecycle | CLOUD_VERIFIED | PR #6 (`51013923075`, 249/249), PR #7 (`51018148899`, `oms` 77/77 / 0 warnings), PR #8 (`51019128995`, `hft-app` 56/56): single `ControlService::feed` + reconciled supervisor readiness/tick/stop-and-drain API verified in cloud CI. |
| Strategy compatibility/reproducibility and research | PARTIAL / INFRA_CLOUD_VERIFIED | T10 (`51020231964`, `cloud-T10-agents-51020231964.json`): `lab` 22/22 + freshly built `agents.exe` (`2d453959...`) + Python `agents` 7/7 (determinism, `SIMULATION_ONLY`, `UNQUALIFIED`, leakage rejection). Market strategy qualification remains `UNQUALIFIED` (no eligible real NSE dataset). |
| Native design and command parity | PARTIAL | Prior six-screen evidence and evaluator. Native authenticated lifecycle, controls, accessibility, flatten and actual current UI tests pending. |
| Local/no-fee/resources/security | PARTIAL | No paid input used; wrappers share exclusive lock. SQLite patch lock independently re-audited: 448 packages, 0 applicable advisories, 4 informational non-target warnings; archive checksums and bundled SQLite 3.55.0 verified. Full measurements and final independent audit pending. |
| No real-money route | PARTIAL | Existing paper-only architecture and offline test path. Final release route audit pending. |
| Packaging/install/rollback | PARTIAL | Guarded release targets prepared. Explicit CLI desktop configuration and shared path resolution authored, syntax parsed only. Installer, signing, runtime CLI/GUI account parity, release build, clean installation and upgrade/backup rollback acceptance remain open. |
| Independent final review | PARTIAL | Historical prior review accepted; fresh final review pending. |

Optional external HBT comparison and real read-only feed remain unqualified for current release. Strategy market qualification remains unproven. No live trading permission.
