# Evidence Index — Tide V5

Sanitized historical receipts live under `reports/master/evidence/`. **Historical receipts only certify the exact input/lock/artifact fingerprints recorded inside them — they do NOT certify newer source edits.**

## Cloud CI verification (active on `Rohit-0824/tide-v1`)
| Receipt / Run | Scope / Result | Classification |
|---|---|---|
| `cloud-v6-13-51376347407.json` ([run 51376347407](https://github.com/Rohit-0824/tide-v1/actions/runs/51376347407)) | **PR #30** `feat/v6-13-deterministic-replay` @ `a9fbe9a8` -> **`main` @ `b0adc7a0`** (**V6-13**): **464/464** unique Rust tests across all 9 crates (`0` failed, `0` ignored), `hft-app` + `desktop-ui` build passed, offline RustSec **0** target-resolved (`4` off-target), `Cargo.lock` unchanged (`03109aca...`), **true OS-process abrupt-kill restart Paths A/B verified**, Goldfish `3c776faf` **`CLEAN`**. | CLOUD_VERIFIED_V6_13 |
| `cloud-phase-bc-51310464203.json` ([run 51310464203](https://github.com/Rohit-0824/tide-v1/actions/runs/51310464203)) | **PR #28** `integration/v6-phase-b-c` @ `1e0212fd` -> **`main` @ `38bddb44`** (incorporates PRs `#17–#27`): **448/448** Rust tests passed (`0` failed, `0` ignored), `hft-app` + `desktop-ui` build passed, offline RustSec **0** target-resolved (`4` off-target), `Cargo.lock` unchanged (`03109aca...`). Goldfish `b19084fa`: **`APPROVE_FOR_MAIN_MERGE`** (`0` blockers, `0` majors). | CLOUD_VERIFIED_PHASE_BC |
| `cloud-feed-51310475116.json` ([run 51310475116](https://github.com/Rohit-0824/tide-v1/actions/runs/51310475116)) | **PR #28** `integration/v6-phase-b-c` @ `1e0212fd` -> **`main` @ `38bddb44`**: Python `feed` **10/10** passed (`0.461s`). | CLOUD_VERIFIED_FEED |
| `cloud-V6-09-51144388561.json` ([run 51144388561](https://github.com/Rohit-0824/tide-v1/actions/runs/51144388561)) | PR #21 `feat/v6-09-sqlite-resilience` @ `25b0ab40`: `event-journal --all-targets` **34/34** (6 new resilience tests: UNC/cloud guard, `VACUUM INTO`, pre-migration backup, corruption, `SQLITE_FULL`, concurrent `AlreadyHeld`) | CLOUD_VERIFIED_V6_09 |
| `cloud-V6-08-51144669777.json` ([run 51144669777](https://github.com/Rohit-0824/tide-v1/actions/runs/51144669777)) | PR #20 `feat/v6-08-risk-emergency` @ `e1df55d8`: `risk-engine` **44/44** + `hft-app` **53+2+1+2** (**102/102** passed, 0 failed) | CLOUD_VERIFIED_V6_08 |
| `cloud-V6-07-51115455522.json` ([run 51115455522](https://github.com/Rohit-0824/tide-v1/actions/runs/51115455522)) | PR #19 `feat/v6-07-oms-lifecycle` @ `3e2f2025`: `oms --lib` **77/77** + `order_lifecycle_invariants` **5/5** (**82/82** passed, 0 failed) | CLOUD_VERIFIED_V6_07 |
| `cloud-V6-06-51114383212.json` ([run 51114383212](https://github.com/Rohit-0824/tide-v1/actions/runs/51114383212)) | PR #18 `feat/v6-06-ledger-differential` @ `565c1b25`: `oms --lib` **77/77** + `reference_ledger_differential` **5/5** (**82/82** passed, 0 failed) | CLOUD_VERIFIED_V6_06 |
| `cloud-V6-05-51112585266.json` ([run 51112585266](https://github.com/Rohit-0824/tide-v1/actions/runs/51112585266)) | PR #17 `feat/v6-05-financial-domain` @ `9cc8bd25`: `core-types` **28/28** + `simulator` **10/10** (**38/38** passed, 0 failed) | CLOUD_VERIFIED_V6_05 |
| `cloud-T13-packaging-51053876210.json` ([run 51053876210](https://github.com/Rohit-0824/tide-v1/actions/runs/51053876210)) | `main` @ `1de6ee22`: `0.1.0-rc1` `UNSIGNED_CANDIDATE` zip (`16.36 MB`, SHA-256 `05f54c4e...`), `0` extra DLLs, startup checks exit `0`, `cargo tree` no `test-barrier`, `7/7` installer fixture tests, release `perf_bench` p50 `203 µs` / p95 `264 µs` / **p99 `470 µs`** | UNSIGNED_CANDIDATE |
| `cloud-T12-security-perf-51026551289.json` ([run 51026551289](https://github.com/Rohit-0824/tide-v1/actions/runs/51026551289)) | `feat/t12-security-reliability-perf` @ `778f5f1e`: single-revision **all 9 crates 390/390** (`crash_test_helper` built), RustSec **0** target findings, static unsafe/live-route clean | CLOUD_VERIFIED_T12 |
| `cloud-T11-desktop-ui-51023521094.json` ([run 51023521094](https://github.com/Rohit-0824/tide-v1/actions/runs/51023521094)) | `feat/t11-desktop-ui-parity` @ `3833c3b4`: `desktop-ui` **32/32** lib + **1/1** bin + `hft-app`/`desktop-ui` build PASSED (`hft-app` 56/56 on `51022304972`) | CLOUD_VERIFIED_T11 |
| `cloud-T10-agents-51020231964.json` ([run 51020231964](https://github.com/Rohit-0824/tide-v1/actions/runs/51020231964)) | `feat/t10-strategy-research-ci` @ `264be1c2`: `lab` **22/22** (12 lib + 10 replay), built `agents.exe` (`2d453959...`), Python `agents` **7/7** (determinism, `SIMULATION_ONLY`, `UNQUALIFIED`, leakage rejection) | CLOUD_VERIFIED_T10_INFRA |
| `cloud-T09-reconciled-51019128995.json` ([run 51019128995](https://github.com/Rohit-0824/tide-v1/actions/runs/51019128995)) | `feat/t09-reconcile-supervisor-api` @ `f3e531e7`: `hft-app` **56/56** (53 lib incl. 4 supervisor tests + 2 bin + 1 `emergency_interlock`) | CLOUD_VERIFIED_T09 |
| `cloud-oms-cleanup-51018148899.json` ([run 51018148899](https://github.com/Rohit-0824/tide-v1/actions/runs/51018148899)) | `chore/oms-remove-dead-matcher` @ `2eaea6cc`: `crash_test_helper` built, `oms --lib` **77/77**, **0 `oms` warnings** | CLOUD_VERIFIED_OMS_CLEANUP |
| `cloud-wave4-pr6-51013923075.json` ([run 51013923075](https://github.com/Rohit-0824/tide-v1/actions/runs/51013923075)) | `wave4-supervisor-recovery` @ `c9d90955`: `hft-app` 49+2+1, `market-data` 120, `oms` 77 (**249/249**), desktop build PASSED, RustSec **0** target findings | CLOUD_VERIFIED_WAVE4 |
| `cloud-T08-matcher-50823156248.json` ([run 50823156248](https://github.com/Rohit-0824/tide-v1/actions/runs/50823156248)) | `feat/t08-market-aware-matcher` @ `43f3b9af`: single-revision acceptance across `event-journal` **28/28** (schema v7 `matcher_cohorts`), `oms` **77/77** (3 new `match_replay_cohort` tests + all 3 crash barriers), `hft-app` **46/46** (`replay_paper_matching_persists_run_id_and_respects_session_window`) — **151/151 passed, 0 failed** | CLOUD_VERIFIED_T08 |
| `cloud-wave2-verification.json` | Wave 2 rollup across **all 9 desktop crates + `hft-app`/`desktop-ui` bins + `lab` + `feed` + `agent-memory`**: **408/408 passed, 0 failed, 0 ignored**, **16/16 `continuation.focused_tests` green**, `cargo_lock_sha256` exact match (`03109aca...`) | CLOUD_VERIFIED_WAVE2 |
| `cloud-T01-oms-50760104555.json` ([run 50760104555](https://github.com/Rohit-0824/tide-v1/actions/runs/50760104555)) | `fix/ci-windows-gnu-mingw` @ `7654657a`: `oms --lib` **74/74 passed** (incl. all 3 crash barriers w/ `crash_test_helper`), RustSec audit `0` target findings (`4` off-target unmaintained, `0` unsupported) | CLOUD_VERIFIED_OMS |
| [run 50762458755](https://github.com/Rohit-0824/tide-v1/actions/runs/50762458755) | `feat/wave2-t04-t07-verify` @ `3951649d`: `core-types` 20/20, `event-journal` 27/27 (backup/restore fix), `risk-engine` 44/44, `simulator` 8/8, `market-data` 120/120 (incl. 11/11 `feed_supervisor`), `session-lock` 4/4, `hft-app` 45/45, `desktop-ui` 30/30 (incl. `emergency_stop_error_is_redacted`) + `cargo build -p hft-app -p desktop-ui` PASSED | CLOUD_VERIFIED_LIBS_BUILD |
| [run 50765037642](https://github.com/Rohit-0824/tide-v1/actions/runs/50765037642) | `desktop-ui --bins` 1/1 (`matching_replay_reply_clears_timeout_but_preserves_command_error`), `hft-app --bins` 2/2 (`cli_config_modes_are_mutually_exclusive`) | CLOUD_VERIFIED_BINS |
| [run 50765041910](https://github.com/Rohit-0824/tide-v1/actions/runs/50765041910) | `feed` Python 3.11: **10/10 passed** (0.752s) | CLOUD_VERIFIED_FEED |
| [run 50766247026](https://github.com/Rohit-0824/tide-v1/actions/runs/50766247026) | `lab --all-targets`: **22/22 passed** (lib 12 + replay integration 10) | CLOUD_VERIFIED_LAB |
| [run 50766252785](https://github.com/Rohit-0824/tide-v1/actions/runs/50766252785) | `agent-memory` Python 3.11: **1/1 passed** (0.282s) | CLOUD_VERIFIED_INDEXER |

*Note: Remote CI passes certify cloud compilation/tests only; native Windows GUI, `Win+L` session-lock, Authenticode signing, and clean-machine install acceptance remain owner-side gates.*

## Local Cloud Artifact Archive (V6-00, 2026-12-22)
- **Archive root:** `E:\Tide-Workspace\Cloud-Artifacts\` (`manifests\artifact-archive-index.json`)
- **Live artifacts archived:** **36 total indexed** (`SYNC_COMPLETE`, `failed: []`) downloaded from `Rohit-0824/tide-v1` including Phase B+C runs `51310464203` & `51310475116`.
- **Research archives preserved:** `E:\Tide-Workspace\Research\Tide_Master_Research_DR01-DR80.zip` (`155,909` B, SHA-256 `DD4193A594E6D0901A1D2ED49D12BC622F78C37FA1D059FADFBE3D2CBCFF8DA7`, `39` docs extracted to `DR01-DR80-20261222\`) and `E:\Tide-Workspace\Research\Tide-V6-GitHub-Kit.zip` (SHA-256 `d82ac02ff9abc94bd496f30736e7a9f0febaeff7a6c2046959de80979e922fe0`, `67` files extracted to `Tide-V6-GitHub-Kit\`, reconciling `DR81–DR95`).
- **Preserved candidate:** `E:\Tide-Workspace\Cloud-Artifacts\releases\0.1.0-rc1-1de6ee22-run51053876210\`
  - Outer ZIP: `Tide-0.1.0-rc1-windows-x86_64-gnu.zip` (`16,362,289` B, SHA-256 `05f54c4eeb8379916ddcf198cdfe9b10b1e8706ebfdccbb7ddbe77ba6d67f218`)
  - Inner `SHA256SUMS.txt`: **7/7** files verified (`Cargo.lock`, `desktop-ui.exe`, `hft-app.exe`, `Install-Tide.ps1`, `operator-guide.md`, `payload-manifest.json`, `test-log.txt`)
  - `Install-Tide.ps1` binds `payload-manifest.json` SHA-256 `9bf3812e9410f874dfa818b7ba3f5b07d1f5f6957a2710e62da76856f54cf32d` (`UNSIGNED_CANDIDATE`).
- **UI design archive preserved:** `stitch_autonomous_trading_ui_system (4).zip` (`196,568` B, SHA-256 `19f2d48e09cd271dcaa478e95ce04497c883b74b949ec4ab51402a9d6a54fa2d`, `21` entries).

## Key sanitized historical receipts retained (`reports/master/evidence/`)
| Receipt | Scope / Result | Classification |
|---|---|---|
| `rustsec-osv-98943a5e675c.zip` | Pinned RustSec OSV archive (`98943a5e675cbcdedc51e90fd69cbb66abbaef2f`, SHA-256 `e794591a53abce8da52228cae0ca136ddb8e194a1c2f2e126a25266ea91064b6`) | PINNED_AUDIT_INPUT |
| `K-lock-audit-current-a6bc7255317642e4b927b197d5ab3733.json` | Offline GNU lock audit (`03109aca`, 449 pkgs, 0 target findings) | PRELIMINARY_CURRENT_LOCK |
| `J-feed-offline-f7bcd69ce5ef48e7a1f47e83107297d9.json` | Python 3.11.5 mocked feed tests: 10/10 passed | HISTORICAL_VALID |
| `G-daily-net-63b2b33ad178410e97acdb5b72d37807.json` | Pure Python daily-net bootstrap: 3/3 passed | HISTORICAL_VALID |
| `G-evaluator-runtime-561676fb03584841afd6207ec7ec250f.json` | Synthetic evaluator: 6/6 (prebuilt exe provenance unverified) | SCOPED_COMPAT |
| `release-package-fixture-tests.json` | `Test-TideReleasePackage.ps1`: 7/7 passed | CURRENT_SCRIPT_TEST |
| `evidence-receipt-handling-tests.json` | `Test-EvidenceReceiptHandling.ps1`: 7/7 passed | HISTORICAL_VALID |
| `B-native-workstation-attestation-11d9eb84ec8e4ce29fc8449027ae1557.json` | Owner-attested Win+L lock/unlock on earlier native artifact | HISTORICAL_OWNER_ATTESTED |
| `C-D-workspace-c6aa1e5ad2fc41bcab760b8168d4142a.txt` | Earlier workspace suite: 353/353 (invalidated by newer OMS/auth edits) | HISTORICAL_INVALIDATED |
| `oms-evidence-attempt-20261220T211728172-22736-045a4cbbf49f44fcaf3f5b7232b2c599.json` | Local guard denial (0.997 GiB RAM < 1.0 GiB, `cargo_started=false`) | GUARD_DENIAL |

## Static read-only worker reviews completed (2026-12-20)
- `W11` (`feed_supervisor.rs`): BUILD §10 state machine complete in isolation; needs `lib.rs` registration + 4 edge tests + actor wiring.
- `W05` (`replay_match_plan.rs`): deterministic price-time planning verified; dead `match_order_against_book` flagged for removal; durable cohort cursor & `match_replay_cohort` transaction still needed.
- `W01` (`oms` inventory): all 16 `continuation.focused_tests` verified present; `checked_sellable_quantity` / reduce-only math sound at source level.
- `W02` (`fees.rs` / `ledger.rs` / `event-journal`): legacy oracle (`5,000,600` / `400` / `+600`), monotonic reserves, `extra_cost_qty` basis, and schema v6 migration verified at source level.
- `W03` (`hft-app` auth / `session-lock` / `desktop-ui`): flagged signed-out `bridge.rs:237-244` raw emergency error forwarding and CLI mirror-file gap for next Rust edit wave.
