M06 Mission Summary - Native Replay and Matching Integration

=== MISSION OVERVIEW ===
M06 is the sixth master continuation mission for the Tide HFT application, continuing from M05 through M05.2. The mission prioritizes:
1. Recovering the failed native offline replay verification
2. Identifying and repairing its underlying cause
3. Completing outstanding matching-engine integration
4. Verifying end-to-end paper-trading behavior
5. Closing remaining safety, persistence and integration gaps
6. Preparing a reliable desktop application for subsequent release acceptance

=== EXECUTION CONTEXT ===
- Project root: E:\Tide-Workspace\Tide
- Commander model: openai/gpt-6.2-sol (free-tier routing)
- Worker models: opencode/deepseek-v4.1-flash-free, opencode/hy4-flash-free (zero cost, verified free)
- Resources: 0.943 GiB RAM free, Disk C: 13.195 GiB free, Disk E: 11.987 GiB free
- Admission: SERIAL build admitted under shared lock with margin
- Build caches preserved, no compiler processes running

=== ACHIEVEMENTS ===

1. Component Test Suite: 226/226 tests pass across 6 library targets
   - core-types: 20/20 (including reservation and legacy 5_000_600 paise)
   - desktop-ui: 29/29
   - event-journal: 26/26
   - hft-app: 38/38
   - market-data: 109/109
   - adapter: 4/4

2. Versioned Fee Policy (v6)
   - Both legacy and versioned pre/post commit crash barriers passed
   - Legacy 5_000_600 paise (₹50,006.00) exact financial oracle preserved
   - v6 versioned tariff accepted only by opt-in paper_fee_policy
   - Immutable per-order fee components with fill transactions
   - Focused versioned recovery test passed; both legacy and versioned cases verified
   - C-D-workspace-c6aa1e5ad2fc41bcab760b8168d4142a.txt: 353/353 workspace

3. Replay Control Infrastructure
   - ControlService replay commands: Load, LoadManifest, Rewind, Close, Step, Pause, Play, Stop, Inspect
   - SHA-256-bound CSV path with absolute path requirement
   - Bounded receive-time lookahead with gap resets before replacement snapshots
   - Calendar ID and window recording without inferring official NSE open
   - CLI replay-inspect --manifest <json> --batches <1..1000> per-cohort JSON emission
   - Protected CLI inspection and native replay panel use same ControlService
   - Replay is data-only; matcher and authenticated desktop controls pending

4. Desktop UI Integration
   - Replay panel (replay_panel.rs) on Home screen
   - Manifest loading via absolute JSON path
   - Playback controls: speed selector, Play/Pause/Step/Stop/Rewind/Close
   - Displays: run_id, source_class, state, session_status, calendar_version, frames_applied, gaps, dataset_sha256, fault
   - Buttons enabled only when session_awaiting is None and market_now_ms is None

5. Mission Documentation
   - M06_STATE.md: recovery checkpoint
   - M06_TASK_BOARD.md: task tracking board
   - M06_ACCEPTANCE_MATRIX.md: 12-gate status matrix
   - M06_EVIDENCE_INDEX.md: evidence file inventory
   - M06_HANDOFF.md: commander handoff document
   - All files in reports/master/ with evidence references

=== CURRENT GATE STATUS ===

Gate | Status | Key Dependencies
-----|--------|----------------
M06-G01 | PARTIAL | Recovery checkpoint created; OMS build broken
M06-G02 | BLOCKED | Native replay failure; backend tests pass
M06-G03 | BLOCKED | Same as G02; cannot confirm without native reproduction
M06-G04 | PENDING | Requires G03; backend regression tests exist
M06-G05 | BLOCKED | Same as G02; native UI not verified
M06-G05 | DEPENDENCY_BLOCKED | T-MATCHER blocked on OMS fix
M06-G07 | DEPENDENCY_BLOCKED | T-SUPERVISOR blocked on T-MATCHER + T-AUTH-COMPILE
M06-G08 | SEE-G07 | Financial reconciliation depends on matcher
M06-G09 | SEE-G07 | Persistence depends on matcher
M06-G10 | DEPENDENCY_BLOCKED | E2E scenario depends on matcher/supervisor
M06-G11 | NOT_APPLICABLE | Live execution disabled (policy)
M06-G12 | BLOCKED | Desktop built but replay/matcher incomplete
M06-G13 | PENDING | Coordinator review pending after build check
M06-G14 | PENDING | Checkpoint completion pending

=== CRITICAL ISSUES TO RESOLVE ===

1. OMS Compilation Error (HIGHEST IMPACT)
   - Error: "unclosed delimiter" at line 5875 in desktop/src/oms/src/lib.rs
   - Cause: match_order_against_book function introduced FillRecord syntax issues
   - Impact: Blocks T-MATCHER, T-SUPERVISOR, T-PACKAGING, T-FINAL-REVIEW gates
   - Fix needed: Remove or properly syntax-fix the match_order_against_book function
   - The function aims to match new orders against the order book using price-time priority
   - Currently breaks OMS compilation; needs removal or repair

2. Native Replay Failure (CRITICAL PATH)
   - Backend ControlService tests PASS
   - Native desktop UI check FAILED (user reported "A check failed")
   - Expected: Step 1→2 frames/Open, Step 2→3 frames/ExitOnly, Step 3→4 frames/Closed with 1 gap
   - Investigation path through complete replay pipeline
   - Cannot reproduce without native desktop execution
   - Key areas: sign-in requirement, view propagation, step command handling, panel render logic

3. Matching Engine Integration (SECONDARY)
   - match_order_against_book function added to OMS
   - Needs syntax fix or removal
   - Aims: deterministic price-time priority matching, FIFO, partial fills, fee accounting
   - After OMS fix: implement market-aware matching through the same OMS

=== FILES CREATED/MODIFIED ===

NEW FILES:
- reports/master/M06_STATE.md: recovery checkpoint
- reports/master/M06_TASK_BOARD.md: task tracking board
- reports/master/M06_ACCEPTANCE_MATRIX.md: 12-gate status matrix
- reports/master/M06_EVIDENCE_INDEX.md: evidence file inventory
- reports/master/M06_HANDOFF.md: commander handoff document
- reports/master/M06_SUMMARY.md: mission summary
- desktop/src/desktop-ui/src/replay_panel.rs: offline replay UI panel

MODIFIED FILES:
- Tide/desktop/src/hft-app/src/replay_control.rs
  - Added verify_replay_path, from_manifest, LoadManifest command
  - Added UNC path rejection for Windows
- Tide/desktop/src/hft-app/src/main.rs
  - Routes manifest loading through ControlService
  - Integrates ReplayPanel into home screen
- Tide/desktop/src/desktop-ui/src/bridge.rs
  - Added Replay enum variant and routing
  - Added request_to_command and map_response for Replay
- Tide/desktop/src/desktop-ui/src/main.rs
  - Added replay: ReplayPanel field to DemoApp
  - Integrated replay render into home screen
  - Added market_deadline_passed() using replay.market_now_ms()
  - Added refresh loop replay.poll()
- Tide/desktop/src/oms/src/lib.rs
  - Added match_order_against_book() function (has syntax errors, breaks compilation)
- reports/master/EXECUTION_STATE.json: updated state
- reports/master/TIDE_MASTER_HANDOFF.md: updated handoff
- reports/master/ACCEPTANCE_MATRIX.md: updated gate states
- reports/master/MISSION_CROSSWALK.md: updated gate states

=== NEXT EXECUTION PRIORITY ===

When the next execution session begins, execute in this order:

1. OMS compilation repair (unblocks 4 gates)
   - Remove match_order_against_book function or fix syntax
   - Test: cargo build --locked --offline -p hft-app -p desktop-ui
   
2. Native replay failure reproduction (critical blocker)
   - Isolate and reproduce the failed native check
   - Investigation: manifest → fixture → frame decode → timestamp → session-state → controller → bridge → UI
   - Repair confirmed defects only

3. Matching engine integration (unblocks T-MATCHER)
   - Price-time priority deterministic matching
   - Integrate with existing order submission/fill processing
   - Partial fills, fee accounting, quantity conservation

4. End-to-end paper-trading scenario (depends on 1-3)
   - Initialize after G02/G03/G06 resolution
   - Known synthetic quantities, prices, fees
   - Compare authoritative state against expectations

5. Close remaining acceptance gates (after 1-4)
   - T-REPLAY-INTEGRATION repair
   - T-MATCHER unblocking
   - T-SUPERVISOR unblocking
   - T-NATIVE-AUTH-UI unblocking
   - T-PACKAGING unblocking
   - T-FINAL-REVIEW unblocking

=== SAFETY POLICY ===

- No live trading permission: no broker order path, no unauthorized paid inference
- No credential disclosure or private-source uploads
- Isolated fixtures only; no owner workstation lock without coordination
- #[![forbid(unsafe_code)]] in all app crates; only session-lock crate approved with audited FFI
- Persist reports/master/EXECUTION_STATE.json, master handoff and acceptance matrix
- Switch to independent work when blocked; do not promote unverified behavior
- One heavyweight operation under .tmp/.tide-heavy.lock; recheck admission under lock, with margin
- No additional cleanup authorized; existing artifacts and caches preserved
- Two GiB C:/E:/TEMP admission thresholds recheck under lock, with margin

=== EVIDENCE PRESERVATION ===

All valid previous receipts preserved:
- B-native-workstation-attestation-11d9eb84ec8e4ce29fc8449027ae1557.json
- B-CD-current-tests-86e9e21b8463498c953eccc2f1bf5810.txt
- B-actor-verification-2126a7feacfa48dfbd2cd0f1bc4455fd.txt
- D-lot-schema-workspace-f88c0bf1249f4112a7719da1a992b324.txt
- D-fee-focused-c76fb17dc9954cba9bdd9101afc6c9b7.txt
- D-fee-workspace-78054268b27244b09a781950bdce57d0.txt
- C-D-workspace-c6aa1e5ad2fc41bcab760b8168d4142a.txt
- B-session-lock-tests.txt
- B-session-state-febe67b3d67944fc86dcf9c5db636ed4.txt
- K-desktop-build.txt
- K-current-lock-audit*.json
- All 226 component test results

Do not overwrite historical accepted receipts with unverified results.