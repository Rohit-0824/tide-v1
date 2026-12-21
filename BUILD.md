# Tide trading application build guide
Build a private Windows application for testing a long-only trading rule on NSE cash equities. Start with one symbol, virtual rupees and a recorded order book. Then run the same engine against an authorised read-only feed. Every screen must identify the data source and whether money is simulated.

**The central decision** is whether a rising bid and heavier buy-side depth predict enough additional movement to pay for both orders. With the illustrative Basic tariff, a ten-paise rise on 100 shares bought at ₹100 loses about ₹17.16 after charges. A ten-paise net gain per share needs a larger move. Section 3 shows the calculation.

## Instruction to the coding agent
Work in a fresh copy. Treat the included desktop workspace as the baseline and the lab as a test oracle. Complete the numbered tasks in section 14 in order. Run the smallest relevant checks after each change. Record actual results, blockers and the next command. Continue independent offline work if an external account is unavailable.

Keep real order submission out of the paper executable. If certainty is required, return NO_CERTAINTY for every entry. A separate research policy can trade virtual money after explicit selection. No observation of a public order book guarantees a profitable exit.

| Sections | What the implementer should take from them |
| --- | --- |
| 1 to 3 | Scope, evidence from three earlier builds and cost arithmetic |
| 4 to 6 | Signal, order simulation, accounting and risk controls |
| 7 to 10 | Code boundaries, data model, login and connectivity |
| 11 to 13 | Screen design, evaluation and the separate broker release |
| 14 to 16 | Build tasks, acceptance checks and primary references |

**Delivery boundary**  The accompanying package includes source, a runnable replay and a clickable design. The integrated desktop, authenticated feed and real execution require separate acceptance. Retail API timing offers no exchange latency guarantee. Treat frequency as a measured result.

**13 December 2026**   •   Personal research edition   •   INR in integer paise

---

# 2   How the three projects fit
The Windows desktop in E:\3 already connects a ledger, a risk engine, an order manager and market views. Extend its eight Rust packages. Tide is the working product name. The copied baseline still contains the earlier Vajra name. Preserve package names and database identities when changing visible text.

| Existing source | Evidence that affects this build |
| --- | --- |
| E:\1 Rust Shadow | STATE.md and reports/experiments.md record a maker study where a +0.47 basis point touch result became −0.396 after queue modelling. Another imbalance test had only two positive days out of seven. These were crypto studies. |
| E:\2 research app | PROGRESS.md reports that no tested average gross markout cleared the assumed 10 basis point cost in its three-day BTC study. The C++ tests cover scarce liquidity, fee conservation and duplicate fills. Recreate those cases using rupees. |
| E:\3 Vajra | STATE.md and reports/m05v/M05V_HANDOFF.md say M05 is partial. Compilation checks were reported, but the next runtime test was blocked by RAM. The desktop binary does not establish that the current source works. |

## What to keep and what to replace
Keep the event-time clock, checked fixed-point types, single writer, FIFO lots, emergency lock and nonblocking GUI bridge. Keep the old fixture simulator for its tests. Add a separate depth matcher. Its input must come from the normalizer. A test-supplied fill ratio cannot decide a research outcome.

The old fee constant is 20 paise per share per fill. At 100 shares each way that costs ₹40. Preserve that historical rule for legacy runs. Version the new tariff and migrate reservation, fills, accounting and recovery together. Do not import cryptocurrency taxes, quote units or historical balances.

## Package boundaries
desktop/ contains the Rust sources, manifests, root lockfile and two market fixtures. The copy redirects one crash-test directory into the new workspace. reference/source-hashes.tsv identifies the change. reference/legacy.md lists source paths and regression scenarios. Never open the old data directories, protected holdouts, signing materials or account databases.

---

# 3   What ten paise earns
Use **₹0.10 net per filled share** as the research target. A ten-paise price rise is a different test. At 100 shares the first asks for ₹10 after costs. If the intent is ₹0.10 total, choose an explicit per-order target of 10 paise instead of multiplying by quantity. Preserve both choices in the experiment manifest.

## Worked round trip
Buy 100 at ₹100 and sell all at ₹100.10 in two executed orders. B is ₹10,000, S is ₹10,010 and T is their sum. Use [Upstox Basic intraday charges](https://upstox.com/brokerage-charges/) as an illustrative schedule. Keep fractional paise until the final estimate.

| Component | Formula in rupees | Amount |
| --- | --- | --- |
| Brokerage | Each side costs min(20, value × 0.001) | 20.010000 |
| NSE and IPFT | T × 0.0000307 | 0.614307 |
| SEBI turnover | T × 0.000001 | 0.020010 |
| GST | 18% of brokerage plus NSE and IPFT fees | 3.712375 |
| Stamp and STT | B × 0.00003 plus S × 0.00025 | 2.802500 |
| Estimated net | ₹10 gross less about ₹27.16 | −17.16 |

## Find an executable target
For positive tick t, search valid bids p in ascending order. Stop at the upper band. The first price with (p − entry) × quantity − cost(entry,p,quantity) ≥ 10 × quantity is the target in paise. Reject an unreachable target. Recompute after each partial execution using actual turnover, remaining shares and fees already paid.

| Tick in paise | First positive sale | First sale earning at least ₹10 net |
| --- | --- | --- |
| 1 | ₹100.28 | ₹100.38 gives about ₹10.80 |
| 5 | ₹100.30 | ₹100.40 gives about ₹12.80 |

The model smooths sell-side STT across turnover. Contract-note rounding, tariff offers, extra orders and slippage change results. Verify [account charges](https://upstox.com/developer/api-documentation/get-brokerage/) and [API pricing](https://upstox.com/trading-api/) before using them. Reconcile daily. Deduct overhead separately. Never charge a spread twice when actual fill prices already include it.

---

# 4   How the strategy decides
Version 1 tests one precise meaning of a rising table. Read three consecutive valid best bids on the same instrument and connection. Require b₁ < b₂ < b₃. A flat or falling best bid breaks the rise. The last trade, candle colour and bids on other instruments cannot substitute for these observations.

## Entry sequence
1. Reject an invalid tick, nonpositive size, bid at or above ask, future timestamp or crossed session boundary. Reject a quote older than 500 ms. On a gap above 500 ms or reconnect, clear the window, revoke unfilled paper entries and warm up again.
2. At the third quote, let B and A be the displayed share quantities at best bid and ask. Require (B − A) / (B + A) ≥ 0.30. Evaluate 10 × (B − A) ≥ 3 × (B + A) in checked wide integers. Quantities 300 and 100 give 0.50.
3. Require spread at most two ticks and at least 100 shares at the ask. Require a flat position, no pending intent, a completed cooldown and all section 6 checks. Certainty policy always abstains. Paper research must be explicitly selected.
4. Propose a buy limit at ask plus one tick. This tests a capped aggressive purchase. A passive bid belongs to a different experiment because it may never trade.

## Decision example
| Elapsed ms | Bid and ask in ₹ | Result with 300 bid and 100 ask |
| --- | --- | --- |
| 0 | 99.97 and 99.98 | First sample |
| 100 | 99.98 and 99.99 | Second sample |
| 200 | 99.99 and 100.00 | Paper buy intent capped at ₹100.01 |
| 300 | 99.99 and 100.00 | Simulated purchase at ₹100 |
| 400 | 100.10 and 100.11 | Hold since fees exceed the gain |
| 500 and 600 | 100.38 and 100.39 | Target observed, then simulated sale |

A decline can occur between intent and fill. Recheck the bid against the signal, depth, cap and spread on arrival. Cancel a missed paper entry. A future external order can fill before cancellation. Account for every such fill.

---

# 5   Execution and replay
Use lab/src/lib.rs and lab/fixtures/rounds.csv for the reference path. It is a single-session, full-size top-of-book model. The desktop must also handle partial fills, delayed acknowledgements, competing orders, clock-only events and persistent recovery. Keep a compatibility test that reproduces the lab exactly.

## Order timing
An intent at time d cannot match on the decision event. Match on the first subsequent fresh observation from d + 50 ms through d + 250 ms inclusive. Apply the external book before an arrival at the same time. An expired entry misses. Use receive time for decisions and the provider timestamp to detect stale input.

For a purchase, fill only at the eligible ask at or below the cap. For a target sale, require enough executable bid size and the cost-adjusted target again on arrival. If price has slipped below it, reassess the position immediately. A new stop takes priority. Never assign a fill because the chart touched a line.

## Exit priority
| Condition in order of precedence | Required action |
| --- | --- |
| Lock, end of session or loss breach | Block entries. Keep exit management active under the emergency policy. |
| Bid at least 8 paise below fill | Request an exit against available bids. The stop is a trigger and cannot cap the realised loss. |
| Five seconds since first buy fill | Exit even at a loss. A timer must run during quote silence. Wait for a usable book to price the fill. |
| Estimated net reaches target | Request a sale under the limit rule above. Otherwise hold and re-evaluate. |

## More realistic matching
Apply each displayed size once per eligible book change. Walk levels in price order only within the limit, subtract simulated consumption and record any remainder. Reserve exit shares before another order can claim them. For passive tests, place the visible quantity ahead of the order. Ten ahead plus prints of eight and four can fill two shares. Without trustworthy trade direction, label that scenario unsupported.

At end of file, an open position or pending intent means UNRESOLVED. Report closed net separately and never create a closing trade. Disconnects must stop entries even when no new packet arrives.

---

# 6   Risk and accounting
All numbers below are **paper test parameters**. They do not recommend a trading size. Read them once at session start, validate against hard ceilings and hash the policy. The UI and strategy may request a stricter limit. Neither can grant approval.

| Check | Initial value and action |
| --- | --- |
| Capital and holdings | ₹50,000 simulated cash. One symbol, one long position, 100 shares maximum. No leverage, shorts or averaging down. |
| Order and position | ₹12,000 each. Reserve cap × quantity plus a fee allowance. Recheck free cash and all outstanding reservations atomically. |
| Loss and drawdown | Halt at loss of ₹100 versus opening equity or ₹100 below the intraday peak, including estimated liquidation costs. Persist both triggers. |
| Frequency | At most 20 filled entries per day. Deduplicate pending buys. Cool down 3 seconds after closing. Apply message limits to attempts separately. |
| Trading window | Ordinary NSE days only. Start after 09:15 IST and normal status. Block entries by 15:00, start exit by 15:05 and escalate by 15:10 or earlier on a shorter day. |

## Post a fill once
Within one SQLite transaction validate order identity and monotone cumulative quantity. Derive the incremental shares from the previous cumulative quantity. A matching duplicate has no effect. Conflicting duplicate, negative delta, excessive fill or mismatched side locks the account for review.

For buys debit principal and allocated fees, release the corresponding reserve and append a FIFO lot. For sells consume oldest available lots, credit proceeds less fees and post realised net. Track the buy fee allocation so it is counted once. Recalculate each order’s cumulative charge and book only the difference. Retain the final small rounding residual on the last fill.

## Prove the balance
For a flat run, ending cash minus opening cash must equal realised net. For an open long, liquidation equity equals cash plus sale proceeds at available bids less remaining exit charges. Reservations reduce spendable cash only. If the mark is stale or depth is insufficient, show unavailable and deny entry. Preserve the last valid peak. A locked account may reduce confirmed exposure through a separate constrained path.

---

# 7   Code and service boundaries
Use Rust 2021, an eframe and egui desktop, a local SQLite journal and one worker that owns the mutable account. The UI needs no HTTP server, inbound port or cloud account. The optional Python reader is a reference for the network boundary. The shipped app should own its data connection in a separate adapter.

| Under desktop/src | Responsibility and change |
| --- | --- |
| core-types | Keep Price, Qty and Money. Add typed Tick, EventId and checked conversions using i128 for products. |
| market-data | Extend contracts.rs, instrument.rs, book.rs and feed.rs. Add a distinct PrivateUpstox source. The current enum accepts only synthetic or local history. Never disguise live input. |
| hft-app | Keep ControlService as owner. Add strategy.rs, runtime.rs and commands for authentication, source selection, step, run, pause, cancellation, flatten and recovery. |
| risk-engine | Use evaluate_order_with_validated_mtm. Enforce limits in the service even for manual tickets and re-evaluate after every mark. |
| oms and simulator | Extend submit_order_validated and ledger.rs. Introduce DepthMatcher and typed execution events. Keep the old FillFixture path test-only for new modes. |
| event-journal | Migrate transactionally. Persist immutable runs, decisions, fee versions and recovery state. Preserve ownership.rs and the durable emergency interlock. |
| desktop-ui | Extend bridge.rs, screens.rs, theme.rs and main.rs. Treat every displayed field as a projection of service state. |

## One event path
Feed or replay → normalizer → validated book → risk observation → strategy intent → risk approval → order reservation → simulator → committed fill → account snapshot. Only publish the generation after commit. The existing ApplyMarketEvents command is read-only with respect to orders. Introduce a dedicated ProcessPaperEvent path behind authentication.

Keep UI reads on the existing bounded bridge. Never wait for paint, disk export, web calls or an AI response inside strategy logic. A full market queue invalidates continuity. Persist a gap, stop entries and obtain a new baseline. Coalesce only superseded UI reads. Preserve dedicated emergency capacity.

---

# 8   Durable records and recovery
Use a fresh, owner-only data folder outside the code and release directories. Treat the copied schema as v3. Never migrate the original database in place. Stage a consistent backup with the SQLite backup API, prove it opens, then upgrade a disposable copy and compare totals before switching.

| Proposed v4 additions | Minimum fields and constraints |
| --- | --- |
| profiles | profile_id, canonical_name UNIQUE, password_phc, failed_count, locked_until_ms, disabled. Store no broker credential here. |
| runs | run_id, session_id, profile_id, mode, policy_hash, fee_id, data_hash, decoder_id, start_ms, end_ms, status. Require SIMULATION_ONLY for money. |
| book_events | Primary key (run_id, ordinal), instrument, source_ms, recv_ms, epoch, event_kind, payload_hash, file_offset. Record gaps and timer events. |
| decisions | Primary key (run_id, ordinal, strategy_id), feature values, reason, proposed side, cap, quantity, settings hash, decision clock. |
| requests | Unique (run_id, request_id), payload_hash, order_id, state, response. Same key and different hash means conflict. |
| charge_lines | fill_id, component, version, amount in scaled units, estimate flag. Unique by fill, component and revision. |
| checkpoints | run_id, last_ordinal, durable offset, engine version, state hash and committed generation. Save after a completed transaction. |

## Transaction and restart
Acquire exclusive writer ownership. In BEGIN IMMEDIATE, re-read the emergency latch, run generation, reservation and request identity. Insert the order, idempotency mapping and reserve together. On a fill, update fills, lots, ledger, risk state and audit in the same transaction. Roll back completely on error and lock entry. Publishing before commit can show a balance that disappears after restart.

Check integrity and foreign keys on recovery. Recompute cash, lots, fees, reservations and peaks from committed records. Compare with the checkpoint. Persist discrepancies and remain locked. Start paused with empty quote history even when recovery succeeds.

The copied dependency uses SQLite 3.46.0 in its local bundled header. Resolve the [SQLite WAL reset issue](https://sqlite.org/wal.html) with a patched build such as 3.51.3 or later. Assert sqlite_version() in CI. Use local disk, WAL, synchronous FULL and foreign keys on every connection.

---

# 9   Login and operator controls
## First launch
Create a single owner profile bound to the Windows user. Require matching passphrase entries, permit password managers and long phrases, reject common values and cap input bytes before hashing. Use a random salt per account. Store the PHC string for Argon2id. Start at 19 MiB, two iterations and one lane per [OWASP guidance](https://cheatsheetseries.owasp.org/cheatsheets/Password_Storage_Cheat_Sheet.html). Benchmark on the target machine and strengthen if feasible.

Keep the password check on a worker. After five failures wait at least 30 seconds and exponentially extend repeated lockouts to 15 minutes. Persist the counter. Return the same failure text for missing and invalid profiles. Clear sensitive buffers. A local app password protects the UI. Windows access control and disk protection must also protect the database.

## Session lifecycle
Generate a random 32-byte in-memory session capability. Bind it to the owner, expire after 15 minutes of inactivity or eight hours total and revoke on logout, OS lock or restart. Require reauthentication to change credentials, raise a paper limit within the ceiling or release a lock. Never allow a reset to clear holdings or daily loss. On forgotten password, use a pre-enrolled one-time recovery code stored only as a hash or create a separate empty profile. Keep the prior ledger intact.

| Service action | Rule |
| --- | --- |
| Open or read account | Require authenticated owner. A locked screen reveals no balance or token. |
| StartPaper and ChangePolicy | Check capability, request ID and expected generation. Change parameters only while paused and flat. |
| Pause and SignOut | Block entries, cancel outstanding buys and retain exit handling. Revoke access before clearing views. |
| EngageEmergencyLock | Always available locally. Persist stop before acknowledgement. No release through this command. |
| Flatten and Recover | Show actual exposure, require owner confirmation and enforce reduce-only checks. Reconcile before returning to paused. |

Store an optional read-only token with [Windows DPAPI](https://learn.microsoft.com/en-us/windows/win32/api/dpapi/nf-dpapi-cryptprotectdata) scoped to the current user through a maintained safe wrapper. Default to session-only memory. Never keep broker passwords, OTPs, tokens or signed URLs in traces, crash reports or model prompts.

---

# 10   Real time market data
Use the [Upstox usage policy](https://upstox.com/developer/api-documentation/api-usage-policy/) for this private, single-owner design. It allows private analysis and paper trading. Do not redistribute the feed or expose quotes to other users. [Kite terms](https://kite.trade/terms/) exclude virtual trading with that API. Any hosted or multi-user product requires a new data-rights review.

## Connection sequence
1. The owner generates an [Analytics Token](https://upstox.com/developer/api-documentation/analytics-token/) in Developer Apps. It is read-only. Check instrument master date, NSE_EQ segment, ISIN, tick in paise, lot, price bands, suspension and intraday eligibility. Resolve the holiday and session calendar for Asia/Kolkata.
2. Use authenticated HTTPS GET on api.upstox.com at /v3/feed/market-data-feed/authorize. See [authorisation response](https://upstox.com/developer/api-documentation/get-market-data-feed-authorize-v3/). Validate TLS, host, path and the single-use WSS URL. Never forward the bearer to a redirect. Keep only one active connection.
3. Send a UTF-8 binary subscription with method sub, unique guid, mode full and the selected instrumentKeys array inside data. Decode the [V3 Protobuf stream](https://upstox.com/developer/api-documentation/v3/get-market-data-feed/). Require market_info, NSE_EQ NORMAL_OPEN, a full book snapshot and fresh updates. Use currentTs for message age. A last trade timestamp cannot refresh a book.
4. For the selected key read fullFeed.marketFF.marketLevel.bidAskQuote. Convert bidP and askP to exact paise and bidQ and askQ to whole shares. Reject off-tick levels. Assign a local arrival ordinal. Never present it as an exchange sequence.

## Loss of connectivity
Use monotonic timers for a 500 ms freshness deadline and a separate transport heartbeat. A ping does not make a stale book current. Drop stale generations, revoke entry intents, retain positions and show the last good time. Reconnect after 1, 2, 4, 8, 16 and at most 30 seconds with jitter. Reauthorise the socket and warm up before resuming. A 401 or 403 needs fresh operator action. Honour Retry-After on 429.

The supplied capture utility stops on errors. The integrated adapter must add the reconnect loop and supervision. Use capped buffers, a second network only when authorised and an explicit disconnected state. A live quote must never change the simulated money label.

---

# 11   Desktop design and interaction
Open design/index.html locally. It uses the Stitch reference from E:\3 and fictional prices. The prototype opens mid-session so losses, mark-to-market and an active position are visible together. Use the exit icon to preview demo sign-in. The release must start signed out.
![Tide desk showing a synthetic session](design/desk.png)
**Example screen**  Two closed trades net −₹25.33. Selling the open lot immediately would add an estimated −₹21.15. The displayed session change is therefore −₹46.48. Reloading this demonstration resets its state.

## Screen contract
Keep the source, PAPER badge, connection status, IST clock and emergency stop visible. Use the design file’s graphite and light palettes, tabular figures, 8 px spacing increments and text alongside colours. Collapse navigation at 1040 px and stack panels below 790 px. Keyboard focus must reach all commands. Confirm destructive actions with the instrument and quantity.

**Desk and Orders** show quote age, best prices, depth, reason, remaining size, status history and charges. **Strategy and Reports** compare settings, gross, costs, realised net and open estimates. **Risk and Connections** control the latch, separate flattening, token removal and recovery. Empty data reads Unavailable. Replace every demo value and JavaScript decision with a service snapshot.

---

# 12   Test whether an edge exists
## What the research supports
[Gould and Bonart](https://arxiv.org/abs/1512.03492) examined whether best-queue imbalance predicted the next mid-price direction in Nasdaq stocks. [Cont, Kukanov and Stoikov](https://arxiv.org/abs/1011.6402) studied changes in supply and demand at the best quotes in US equities. Both motivate features. Neither tests this tariff, feed, holding period or NSE execution path.

Compare abstention, the three-bid rule alone, the rule plus imbalance, and a separate order-flow variant. To build the last, add current bid size when bid is unchanged or higher and subtract previous bid size when unchanged or lower. Subtract current ask size when ask is unchanged or lower and add previous ask size when unchanged or higher. Sum the signed events over one second. Reset after gaps. Snapshot samples can miss intervening events, so label this an approximation.

## Evaluation protocol
1. Record consecutive eligible sessions including quiet, volatile and losing days. Hash raw input, instrument metadata, policy, cost model, calendar, version and decoder. Keep data private. Reject missing or reordered events. A run with unresolved exposure must be reported separately.
2. As a starting design, use 40 sessions for development, 10 for validation and the next 10 as a sealed test. Roll forward by whole sessions. Never leak later prices into features. Freeze parameters before viewing the final block. Reusing a failed holdout turns it into development data.
3. Compare identical sessions at delays of 50, 100 and 200 ms. Add one and two ticks adverse movement per side, partial depth, missing quotes, higher costs and a 500 ms delay that should miss a 250 ms order. Preserve every failed run.
4. Report signals, rejected reasons, fill rate, net per completed trade and per session, worst loss, turnover, drawdown, open exposure and latency percentiles. Bootstrap whole sessions with a fixed seed and 10,000 resamples to report a 95% interval for mean daily net.

**Decision rule**  If the lower bound is nonpositive, stress performance fails, results depend on one day or evidence is sparse, keep research paused. Even a positive interval cannot guarantee future results. If winners earn ₹10.80 and losers cost ₹36.13, roughly 77% wins are required just to break even under that two-outcome example.

---

# 13   Separate broker execution release
The paper build ends at virtual execution. For later broker connectivity, create an isolated sandbox client, then a separately reviewed execution project. A UI setting, model output or successful backtest must never enable real submissions. Start with real quantity zero.

## Conditions before deployment
Check the [SEBI retail algorithm framework](https://www.sebi.gov.in/legal/circulars/feb-2025/safer-participation-of-retail-investors-in-algorithmic-trading_91614.html) and [NSE circular 77559](https://nsearchives.nseindia.com/content/circulars/INSP77559.pdf) with the broker. The technical-client undertaking matters when another person or a coding model helps develop the algorithm. Obtain the applicable client or provider classification, registration, tagging, approved hosting and IP requirements. Never self-certify eligibility on the user’s behalf.

Use [broker-hosted OAuth](https://upstox.com/developer/api-documentation/authentication/) with an exact callback URI and one-use random state. Verify account identity and current egress IP. Expiry, change of account or unregistered failover blocks sending. Require explicit, expiring approval tied to a reviewed build, limits and session. Keep access to the independent broker interface.

## Order handling
| Stage | Mandatory outcome |
| --- | --- |
| Admission | Check trading status, margin, cash, circuit bands, lot, freeze quantity, current exposure and rate budget. Reserve before dispatch. |
| Send | Use an approved priced LIMIT DAY order with product I and unique tag. Persist intent before sending. An ID confirms receipt only. |
| Timeout | Mark Unknown and retain reserve. Compare broker orders, trades and positions. Never retry blindly. A correlation tag cannot guarantee uniqueness. |
| Cancel or replace | Apply late fills, wait for terminal status and recompute uncovered shares before any replacement. |
| Stop | Latch, block new buys, reconcile outstanding orders and confirm position. Flatten separately. Escalate unfilled exits through the native platform. |

[Upstox regular order limits](https://upstox.com/developer/api-documentation/rate-limiting/) combine operations at 10 per second, 500 per minute and 2,000 per 30 minutes. Recheck before release. Set lower internal ceilings and reserve cancellation capacity. Retail API access cannot promise colocation speed. See reference/broker.md for the full preflight and endpoint mapping.

---

# 14   Implementation sequence
Work from the extracted package. Read one row, its referenced sections, the target module and its tests. Add a failing test, implement the smallest complete change, then record command, exit status and actual result in PROGRESS.md. Use one Cargo job on a low-memory machine. Keep toolchain and dependency changes in separate commits.

| Task | Files and definition of done |
| --- | --- |
| 01 Baseline | Validate lab and feed using section 15. In desktop, verify lockfile and toolchain, build the crash helper and run the eight package suites serially. Preserve failures. Resolve the SQLite patch before a release. |
| 02 Identity | Add hft-app/src/auth.rs and profile storage. Bind every sensitive command to a session. Test restart, lockout, revoked capability and emergency access. |
| 03 Storage | Extend event-journal using section 8. Test interrupted migration, integrity, writer contention and duplicate request handling. Restoring an old account must preserve its fee schedule. |
| 04 Replay | Add a reader over validated snapshots with step, pause, rewind into a new run and 1× playback. Inject the clock. Equal inputs must produce identical decision and ledger hashes. |
| 05 Costs | Port lab fees to core-types. Update oms/src/ledger.rs, reservations, execution and recovery. Verify every section 3 boundary including split orders. |
| 06 Trading | Implement the section 4 policy and section 5 matcher separately. Route intents through section 6 risk. Match the lab trace before enabling partial fills as another model. |
| 07 Interface | Implement sign-in and the six views from section 11. Test from a cold launch through a losing run, stop, restart and recovery. Eliminate fixture values from real views. |
| 08 Streaming | Build a read-only adapter. Run fake socket tests before an owner-operated session. Verify no broker order URL is reachable. Do not store real quotes in the repository. |
| 09 Release | Test backup restore, signed package, clean-machine install and rollback. Deliver debug-free binaries, checksums, dependency list, operator instructions and a test log. |

The separate sandbox and broker review in section 13 starts only after a paper release. An unfinished task stays open with its reproduction command. Do not replace missing functionality with success messages.

---

# 15   Reproduce the acceptance tests
From the extracted folder use PowerShell, a working Rust linker and Python 3.11. The lab has no external Rust dependencies. The feed tests need feed/requirements.txt in a private virtual environment. All test data below are synthetic.

## Reference commands
~~~powershell
Set-Location lab
cargo test --locked --offline -j 1
Get-Content fixtures/rounds.csv | cargo run --locked --offline -q
Get-Content fixtures/rounds.csv | cargo run --locked --offline -q -- --paper 1
Set-Location ..
python -B -m unittest discover -s feed -v
~~~

Ten lab tests and ten offline feed tests passed in the preparation environment. The default policy must finish flat with zero entries. The explicit paper replay buys twice. Its first result is +1,080 paise and the second is −3,613 paise. Final closed net is **−2,533 paise**. Match lab/fixtures/expected.txt line by line. A nonzero exit invalidates the run.

## Desktop verification still required
Run the following in desktop after dependency checks. The preparation pass validated Cargo metadata for eight packages. It did not certify this desktop build. If dependencies are absent, fetch the pinned versions on the build machine before switching to offline checks.

~~~powershell
cargo metadata --locked --no-deps --format-version 1
cargo build --locked -j 1 -p oms --features test-barrier --bin crash_test_helper
cargo test --locked -j 1 --workspace -- --test-threads=1
cargo run --locked -j 1 -p desktop-ui
~~~

Test a kill before commit and a restart after commit. Expect respectively zero and one financial effect. Run a second process against the same journal and require it to refuse ownership. Inject disk-full, a missing instrument, stale quotes, an unfillable exit and a delayed emergency reply. No test may show a false flat account.

## Release evidence
Capture p50, p95 and p99 for quote age, decode, decision, journal commit and UI delay using monotonic timestamps. Begin with a 10 ms p99 local decision budget excluding network and commit. Report the hardware, sample size, peak memory, dropped frames and gaps. Treat this as an engineering target only.

---

# 16   Sources and operating checklist
Use these primary resources together with the linked sources in each section. Recheck external terms and tariffs for the actual account and date. Keep all credentials and private observations out of the archive delivered to an agent.

## Broker and market resources
[Upstox instrument files](https://upstox.com/developer/api-documentation/instruments/) supply the keys and security metadata. Use [holidays](https://upstox.com/developer/api-documentation/get-market-holidays/), [market timings](https://upstox.com/developer/api-documentation/get-market-timings/) and [square-off changes](https://upstox.com/announcements/revised-timings/) for daily preflight. The ordinary broker cutoff referenced here is 15:20 IST. Move earlier when required. Unknown sessions stay closed.

[Feed schema](https://assets.upstox.com/feed/market-data-feed/v3/MarketDataFeed.proto) defines message fields. Compare the pinned decoder with it before upgrading. [Upstox Sandbox](https://upstox.com/developer/api-documentation/sandbox/) is for isolated API checks. The [order interface](https://upstox.com/developer/api-documentation/v3/place-order/), [order book](https://upstox.com/developer/api-documentation/get-order-book/), [trades](https://upstox.com/developer/api-documentation/get-trade-history/) and [positions](https://upstox.com/developer/api-documentation/get-positions/) support the separate execution design.

## Engineering references
Use [Cargo testing](https://doc.rust-lang.org/cargo/commands/cargo-test.html) for package checks, [egui](https://docs.rs/egui/) for views, [SQLite backup](https://www.sqlite.org/backup.html) for consistent copies and [OWASP secret management](https://cheatsheetseries.owasp.org/cheatsheets/Secrets_Management_Cheat_Sheet.html) for credential handling. Use versions matching the lockfile.

## Daily operating checklist
**Before opening**  Verify the build hash, local login, private data rights, token status, system clock, current tariff, calendar and instrument definition. Recover the journal, confirm outstanding exposure and test the stop in simulation. Start in abstention mode.

**During the run**  Inspect source, quote age, outstanding orders, available cash, loss budget and connection status. If status is uncertain, pause admissions. Keep order cancellation separate from closing a position. Never restart to erase a loss.

**At close**  Reconcile every order and fill. Resolve or flag open inventory. Save a private evidence bundle containing the run ID, configuration hash, versioned rate assumptions, fills, gross and net totals, latency distribution and incidents. Back up, verify restore, lock the session and review exceptions before another run.

**Success means** the system can explain each action, reproduce every financial change and stop safely when evidence is missing. Profitability remains an empirical question.