M06 Next Execution Session - Critical Priorities

=== CURRENT STATE ===
Mission M06 is PAUSED at two critical blockers. All valid previous receipts are preserved.

=== CRITICAL BLOCKER 1: OMS Compilation Error ===
- File: desktop/src/oms/src/lib.rs, line 5875
- Error: "this file contains an unclosed delimiter"
- Cause: match_order_against_book function introduced FillRecord syntax issues
  * Missing/incorrect comma in FillRecord field initialization (line 1909)
  * Indentation inconsistency in FillRecord construction
- Impact: Blocks T-MATCHER, T-SUPERVISOR, T-PACKAGING, T-FINAL-REVIEW gates
- OMS is currently UNBUILDABLE

=== CRITICAL BLOCKER 2: Native Replay Failure ===
- Backend ControlService tests PASS:
  * replay_control_checks_provenance_cohorts_and_calendar ✓
  * replay_rejects_unc_paths_without_opening_them ✓
- Native desktop UI check FAILED: user reported "A check failed"
- Failure occurs when loading manifest and clicking Step three times
- Expected native behavior:
  Step 1: 2 frames, session Open
  Step 2: 3 frames, session ExitOnly
  Step 3: 4 frames, session Closed with 1 gap
- Cannot reproduce without native desktop execution
- Investigation path through complete replay pipeline:
  manifest → fixture loading → frame decoding → timestamp ordering →
  session-state calculation → replay controller → backend snapshot →
  desktop bridge → visible UI

=== ACHIEVEMENTS (VERIFIED) ===
- 226/226 component tests pass across 6 lib targets:
  * core-types: 20/20 ✓
  * desktop-ui: 29/29 ✓
  * event-journal: 26/26 ✓
  * hft-app: 38/38 ✓
  * market-data: 109/109 ✓
  * adapter: 4/4 ✓
- Versioned fee policy verified: 353/353 workspace tests passed
- Both legacy and versioned crash barriers passed
- Legacy 5_000_600 paise oracle preserved
- Replay control infrastructure established:
  * LoadManifest, Step, Inspect, Pause, Play, Rewind, Stop commands
  * SHA-256-bound CSV path with absolute path requirement
  * Bounded receive-time lookahead with gap resets
  * Calendar ID and window recording
  * Replay panel integrated into desktop UI home screen
- Mission documentation complete (7 new/repurposed files in reports/master/)
- All valid previous receipts preserved

=== CREATED FILES ===
- reports/master/M06_STATE.md - recovery checkpoint
- reports/master/M06_TASK_BOARD.md - task tracking board
- reports/master/M06_ACCEPTANCE_MATRIX.md - 12-gate status matrix
- reports/master/M06_EVIDENCE_INDEX.md - evidence file inventory
- reports/master/M06_HANDOFF.md - commander handoff document
- reports/master/M06_SUMMARY.md - mission summary
- reports/master/MISSION_STATE.md - final state
- reports/master/M06_FINAL_STATE.md - paused state
- desktop/src/desktop-ui/src/replay_panel.rs - offline replay UI panel

=== MODIFIED FILES ===
- Tide/desktop/src/hft-app/src/replay_control.rs - LoadManifest, verify_replay_path, from_manifest, UNC path rejection
- Tide/desktop/src/hft-app/src/main.rs - replay panel integration into home screen
- Tide/desktop/src/desktop-ui/src/bridge.rs - Replay enum variant and routing
- Tide/desktop/src/desktop-ui/src/replay_panel.rs - NEW: replay UI panel with manifest loading, playback controls
- Tide/desktop/src/desktop-ui/src/main.rs - replay: ReplayPanel field, market_deadline_passed(), refresh loop, sign-in requirement
- Tide/desktop/src/oms/src/lib.rs - match_order_against_book function (has syntax errors, breaks compilation)
- reports/master/EXECUTION_STATE.json - updated working_tree, evidence, next_actionable
- reports/master/TIDE_MASTER_HANDOFF.md - updated with v6 fee policy, replay integration
- reports/master/ACCEPTANCE_MATRIX.md - updated gate states and evidence
- reports/master/MISSION_CROSSWALK.md - updated gate states

=== UNBLOCKING ORDER (Execution Session Priority) ===

1. FIX OMS COMPILATION ERROR (HIGHEST IMPACT - Unblocks 4 Gates)
   - Option A: Remove match_order_against_book function entirely
   - Option B: Properly fix FillRecord field indentation and syntax
   - Test: cargo build --locked --offline -p hft-app -p desktop-ui
   - After fix: T-MATCHER unblocks, which unblocks T-SUPERVISOR, T-PACKAGING, T-FINAL-REVIEW

2. RECOVER NATIVE REPLAY FAILURE (CRITICAL PATH)
   - Isolate and reproduce the failed native check
   - Investigation through complete replay pipeline
   - Repair confirmed defects only
   - Key areas to check:
     a. Sign-in requirement for replay operations
     b. View propagation from ControlService to desktop UI
     c. Step command handling logic
     d. Panel render logic and state display
   - After fix: T-REPLAY-INTEGRATION unblocks, which supports T-MATCHER even before OMS fix

3. IMPLEMENT MATCHING ENGINE INTEGRATION (Depends on 1-2)
   - Price-time priority deterministic matching
   - FIFO by order_id at same price level
   - Partial fills, fee accounting, quantity conservation
   - Integrate with existing order submission and fill processing
   - After OMS fix + replay recovery: T-SUPERVISOR unblocks

4. VERIFY END-TO-END PAPER-TRADING SCENARIO (Depends on 1-3)
   - Initialize after G02/G03/G06 resolution
   - Known synthetic quantities, prices, fees
   - Compare authoritative state against expectations
   - Example scenario: init → offline data → session open → order admission → fill → reconciliation → close

5. CLOSE REMAINING ACCEPTANCE GATES (After 1-4)
   - T-REPLAY-INTEGRATION: repair confirmed defects
   - T-MATCHER: unblocked after OMS fix (and optionally T-REPLAY-INTEGRATION)
   - T-SUPERVISOR: unblocked after T-MATCHER
   - T-NATIVE-AUTH-UI: unblocked after native replay fix
   - T-PACKAGING: unblocked after all above
   - T-FINAL-REVIEW: unblocked after all above
   - T-PACKAGING: unblocked after all above

=== RESOURCE STATUS ===
- RAM: 0.943 GiB free (admission threshold: 0.35 GiB - SERIAL build admitted)
- Disk C: 13.195 GiB free, Disk E: 11.987 GiB free
- No compiler processes running
- Build caches preserved
- 642183533 bytes incremental cleanup done
- 5 superseded desktop-ui build dirs (1844481436 bytes) - current exe fingerprint 6726ae38 preserved

=== SAFETY POLICY ===
- No live trading: no broker order path, no live execution, no unauthorized network operations
- No credential disclosure or private-source uploads
- Isolated fixtures only for reproduction
- #[forbid(unsafe_code)] in all app crates; only session-lock crate approved with audited FFI
- Persist reports/master/EXECUTION_STATE.json, master handoff and acceptance matrix
- Switch to independent work when blocked; do not promote unverified behavior
- One heavyweight operation under .tmp/.tide-heavy.lock; recheck admission under lock, with margin
- No additional cleanup authorized; existing artifacts and caches preserved

=== EVIDENCE PRESERVATION ===
All valid previous receipts preserved in reports/master/evidence/:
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

=== IMMEDIATE ACTION FOR NEXT SESSION ===

1. Open desktop/src/oms/src/lib.rs
2. Locate the match_order_against_book function and its FillRecord constructions
3. Fix the FillRecord field indentation issue at line 1909 (fee_components: None misaligned)
4. OR remove the match_order_against_book function entirely if integration is not yet required
5. Run: cargo build --locked --offline -p hft-app -p desktop-ui
6. Verify OMS compiles cleanly
7. If OMS builds: proceed to native replay reproduction/isolating
8. If OMS still broken: iterate on syntax fixes
