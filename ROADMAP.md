# Tide Roadmap — Reconciled V5 (A–M / R01–R18) & V1 (M00–M47)

Authoritative task queue and dependencies live in `EXECUTION_STATE.json` (synced with `reports/master/EXECUTION_STATE.json`). Full historical crosswalk: `reports/master/MISSION_CROSSWALK.md`.

## Cloud migration & first verification priority
1. Merge this migration PR into `main` (owner review).
2. Run GitHub Actions `tide-rust-ci` (Windows GNU) on:
   - `oms` (`--lib`) and focused inventory/reservation/reduce-only/fee/replay tests
   - `hft-app` (`--lib` and `--bin`) and `desktop-ui` (`--lib` and `--bin`)
   - Optional `hft-app` + `desktop-ui` compile check and offline RustSec lockfile audit
3. Run `tide-python-tests` (`feed`, `agents`, `agent-memory`).
4. Update `EXECUTION_STATE.json` and `reports/master/evidence/` with actual cloud run URLs, commit SHA, exit codes, and test counts.

## Reconciled mission waves
| Phase / Wave | V5 Stage / BUILD | R01–R18 | V1 Missions | Status |
|---|---|---|---|---|
| **A — Foundation & CI** | A, K / BUILD 01, 09 | R01, R02 | M00–M04 | Migration PR open; M02 open-source eval `VERIFIED` (`UPSTREAM_EVALUATION.md`); cloud CI ready |
| **B — Auth & Emergency** | B / BUILD 02, 03 | R04 | M25–M26 | W03 review complete (`bridge.rs:237-244` signed-out raw error redaction queued); CI & native Win+L pending |
| **C — Replay & Calendar** | C / BUILD 04 | R05, R07 | M05–M08, M36 | Fixture built; native replay & calendar qualification pending |
| **D — Fees, FIFO & Inventory** | D / BUILD 05 | R03, R06 | M09–M10, M13–M14 | W01 & W02 reviews complete; awaiting first Windows GNU CI verification |
| **E — Matcher & Durability** | E, K / BUILD 06, 09 | R08, R09 | M11–M12, M15–M16 | W05 review complete (wire `match_replay_cohort` + durable cursor, remove dead `match_order_against_book`) |
| **F — Autonomous Supervisor** | H / BUILD 06 | R10 | M24 | Blocked on R04, R08, R09 |
| **G — Strategy & Research** | G / BUILD 06, 12 | R11, R12 | M17–M23 | Pure Python daily-net 3/3, evaluator 6/6 (rebuild `lab` in CI for provenance) |
| **H — Desktop UI Parity** | I / BUILD 07, 11 | R13 | M27–M35 | Prior six-view receipts; full lifecycle & native acceptance pending |
| **I — Read-Only Feed Adapter** | J / BUILD 08, 10 | R14 | M37–M39 | Mocked feed 10/10; W11 reviewed `feed_supervisor.rs` (register in `market-data/src/lib.rs` + 4 edge tests) |
| **J — Audit, Perf & Release** | K, L / BUILD 09, 15 | R15–R18 | M40–M47 | `operator-guide.md` + package fixture tests 7/7; release builds, Authenticode signing, clean install, rollback, final review pending |

**Note:** Remote GitHub Actions passes certify cloud compilation/tests only. Native Windows GUI, `Win+L` session-lock, Authenticode signing, and clean-machine install acceptance remain owner-side gates.
