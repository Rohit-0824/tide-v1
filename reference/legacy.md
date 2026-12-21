# Porting guide for the two earlier trading projects

Use this as an index when implementing a particular feature. Paths below are relative to the named reference root. Keep both originals read-only. Recreate the behavioral tests in Vajra and retain a single INR paise FIFO ledger. Running both old engines alongside the current engine would create three conflicting account histories.

This review covered source, selected plans, test assertions and prior experiment records. The five fixture files were hashed and compared with the desktop allowlist. Neither legacy workspace was built or executed for this review. Historical results below come from the named records.

## E:\1 · Rust Binance Spot Shadow

Start with AGENTS.md, STATE.md, Cargo.toml and .agent/project-map.md. The root workspace and the nested HFT_Planning_Package_v2/ are separate projects. The nested AGENTS.md records a pending charter, while E:\2 records an approved simulation charter. Neither describes authority to trade.

| Task | Read under crates/ | Recreate and test |
|---|---|---|
| Normalize units and levels | foundation/core-types/src/lib.rs and foundation/market-data/src/lib.rs | Keep Price and Qty distinct. Test zero depth, deleted levels, stale batches, gaps, overlap and crossed prices. Read tick size and lot size from versioned instrument metadata. |
| Handle reconnects | data/recorder/src/shadow_session.rs, especially Engine::accept_with_outcome and requires_bridge_rejects_gap_and_holds_inventory_on_restart | Restore inventory and latched breakers. Drop stale market state. For a sequenced delta feed, withhold decisions until a snapshot plus a valid linking update. For periodic full snapshots, validate each complete image against that vendor's contract. Never manufacture exchange sequence IDs. |
| Assess depth | foundation/market-data/src/lib.rs, order_book_imbalance and micro_price | Test bid 100, ask 102, quantities 3 and 1. Imbalance is 0.5 and the weighted price is 101.5 in the same price units. Treat either as a feature only. Incomplete books suppress decisions. |
| Model passive bids | data/simulator/src/shadow.rs, ShadowMaker::advance, reprice_allowed and on_trade | Measure displayed quantity ahead at simulated arrival. Reject a crossing maker quote. With 10 ahead and 3 requested, same-price eligible prints of 8 then 4 units fill 0 then 2. A touch alone fills zero. A trade cannot refresh stale depth. If the feed lacks usable prints or side evidence, label the model unsupported. |
| Reconcile and halt | execution/oms-risk/src/simulation_ledger.rs and execution/oms-risk/src/lib.rs | Replay repeated cumulative quantities once. Reject conflicting duplicates and overflows atomically. Persist a halt across restart. Test missing execution history, stale books and mismatches. |
| Explain the decision | strategy/decision-core/src/decision_core.rs and foundation/event-journal/src/lib.rs | Link the observation, strategy version, risk reason, fill and ledger effect. Prove duplicate reports change cash once. Use the durable application journal for financial events. The old event buffer can evict rows and log file errors without stopping. |

**Important differences.** The recorder requires a synchronized bridge even though L2OrderBook::tradable_top and the standalone simulation breaker permit SnapshotLoaded. Preserve the stronger session-level gate where applicable. ShadowMaker records unknown fees. Its old ledger uses half tick-lots and average cost, with FDUSD-specific risk inputs. Exclude the crypto conversions, tax assumptions, endpoint configuration and financial thresholds.

**Why a rising table is insufficient.** In reports/experiments.md, a one-second FDUSDUSDT maker-touch screen showed +0.47 basis points. Accounting for displayed queue ahead gave −0.396 basis points over 3,995 modeled full fills. A separate BTCFDUSD order-flow imbalance screen recorded −0.0593 basis points over 9,818 scored fills with two positive days out of seven. These figures measure signed subsequent price changes on development data. They cannot establish net returns on Indian shares. Keep the locked holdout closed.

## E:\2 · C++ and Python synthetic workstation

Read START_HERE.md for demos, TASKS.md for scope and PROGRESS.md for version-specific evidence. The consolidated design covers additional proposed features. The paths below identify existing implementation.

| Task | Read | Recreate and test |
|---|---|---|
| Strategy admission | cpp/src/strategy/strategy.cpp, cpp/src/risk/risk_gate.cpp and cpp/src/oms/oms.cpp | The baseline posts both sides. Build a long-only variant separately. Both manual and automated actions must pass one gate. Reserve worst-case fees and principal together, reject conflicts, and prevent competing submissions from consuming the same funds or shares. |
| Simulated matching | cpp/src/sim/matching.cpp and cpp/tests/unit/fr_11_test.cpp | External events win equal-time ties. Two orders for two units each can receive only 2 and 1 units from a three-unit eligible trade. Replay the same trade again and fill zero additional units. Map fixture cursor delays to explicit timestamps in the new engine. |
| Accounting | cpp/src/ledger/ledger.cpp, cpp/src/ledger/cost_engine.cpp and cpp/tests/unit/fr_12_test.cpp | Test FIFO, half-up rounding at a boundary, overselling, fee shortfall, overflow and missing marks. A pending order or missing mark can make terminal net unavailable. Preserve the distinction between zero and unknown. |
| Manual ticket | tests/manual_ticket.py and cpp/src/book/order_book.cpp | In the matching fixture, submit 3,BUY,1,2020. No fill can occur at event 3. For 2,BUY,51,2020 expect QUANTITY_LIMIT and no order. These are synthetic ticks and limits. |
| Comparison and evidence | python/research/sensitivity.py, manifest.py and run_archive.py in the same directory | Pair each candidate with a no-trade run using the same initial account, data and delay. Keep failed pairs. Freeze inputs and code hashes, then reproduce traces in a clean temporary directory. Exclude wall-clock telemetry from deterministic hashes. |
| Operator interface | python/desktop/workstation.py, web/operations/index.html, tests/desktop.py and tests/drawdown.py | Distinguish cursor positions from terminal P&L. Show risk reasons, fill fees, source quality and active simulation mode. Select a decision to navigate to its evidence. |
| Identity and rights | python/api/app.py, tests/replay_api.py and python/research/synthetic_rights.py | The legacy GET service uses a random local bearer token on loopback. It provides neither account login nor broker authentication. Implement both independently. Keep an explicit dataset permission and provenance registry. |

### Two distinct ten paisa checks

1. **Accounting only.** In fr_12_test.cpp, charge_conservation begins flat with ₹300.00. The instrument in cpp/include/hft/data/instrument.hpp has a five-paise tick. Buy one unit at 2020 ticks (₹101.00) and sell at 2022 (₹101.10). The illustrative one-basis-point fee in cpp/include/hft/ledger/cost_engine.hpp rounds to one paisa per fill. Assert 10 paise gross, 2 charges, 8 net, ₹300.08 cash and zero units. Replace this schedule for every real-market study.
2. **Arrival sensitivity.** Under fixtures/synthetic/good/, matching_v1.tsv has nine events. Its desktop replay starts with ₹100,000 and ten units at 2020 ticks. START_HERE.md records two fills at 0 ms and none at 6 ms. Check the terminal reconciliation flag before accepting P&L. PROGRESS.md records a subsequent 0 ms window lagging no-trade by one paisa. Positive prior performance alone was insufficient.

The desktop recognizes matching_v1.tsv, continuous_bid_v1.tsv, one_sided_fill_v1.tsv and tight_spread_fee_drag_v1.tsv by hash. The separate order_depth_v1.tsv is a CLI fixture outside that list. A synthetic hash conveys no external-feed rights. HUMAN_REVIEW.md and REGULATORY_REQUIREMENTS.md are review checklists. Recheck the current exchange, data-provider and broker terms before any new connection.

### Optional legacy reproduction

Only use an isolated, authorized working copy if exact parity is needed. These PowerShell commands address the earlier projects, independently of the new application's tests. Use the Rust workspace's documented 1.85.0 toolchain and standard features. For the C++ project use its existing MSYS2 MinGW64 build environment and Python 3.11 or later.

~~~powershell
# From the Rust copy
. .\scripts\enter_dev_shell.ps1
cargo +1.85.0 test --locked -p market-data -- --skip gate0::
cargo +1.85.0 test --locked -p oms-risk -- --skip gate0::

# From the C++ copy
.\scripts\build.ps1 -WithRiskTests
.\build\fr_11_test.exe
.\build\fr_12_test.exe
python -B .\python\research\sensitivity.py
python -B .\tests\manual_ticket.py
~~~
