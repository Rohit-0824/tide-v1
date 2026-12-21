M06 Next Execution Session - Updated Priorities

=== CRITICAL BLOCKER 1: OMS Compilation ===
- Status: RESOLVED
- Fixed: unclosed delimiter at line 5875 (missing `},` before `};` at line 1910)
- Fixed: missing `sellable_quantity` method on OrderManager
- Fixed: FillRecord field indentation
- OMS compiles successfully with: cargo build --locked --offline -p hft-app -p desktop-ui
- 39/40 hft-app tests pass, 29/29 desktop-ui tests pass
- One test fails: reduce_only_command_is_bounded_and_keeps_lock (sellable_quantity returns 0 for RELIANCE in demo scenario)
- OMS compilation blocker RESOLVED - unblocks T-MATCHER, T-SUPERVISOR, T-PACKAGING, T-FINAL-REVIEW

=== CRITICAL BLOCKER 2: Native Replay Failure ===
- Status: ACTIVE
- Backend ControlService tests PASS:
  * replay_control_checks_provenance_cohorts_and_calendar ✓
  * replay_rejects_unc_paths_without_opening_them ✓
- Native desktop UI check FAILED: user reported "A check failed"
- Expected native behavior:
  Step 1: 2 frames, session Open
  Step 2: 3 frames, session ExitOnly
  Step 3: 4 frames, session Closed with 1 gap
- Cannot reproduce without native desktop execution
- Investigation path: manifest → fixture loading → frame decoding → timestamp ordering → session-state calculation → replay controller → backend snapshot → desktop bridge → visible UI

=== PARTIAL ACHIEVEMENTS ===
- OMS compilation: resolved (unblocks 4 gates)
- Versioned fee policy: 353/353 workspace tests passed
- Both legacy and versioned crash barriers passed
- Legacy 5_000_600 paise oracle preserved
- Replay control infrastructure established
- 226/226 component tests pass (core 20/20, desktop 29/29, journal 26/26, app 38/38, market-data 109/109, adapter 4/4)
- Mission documentation complete (7+ new/repurposed files in reports/master/)

=== REMAINING BLOCKERS ===
1. Native replay failure - critical path, cannot reproduce without native desktop
2. One hft-app test failure: reduce_only_command_is_bounded_and_keeps_lock (sellable_quantity returns 0 for RELIANCE in demo scenario - needs investigation)

=== NEXT PRIORITIES ===
1. Recover native replay failure (critical path dependency)
   - Isolate and reproduce the failed native check
   - Investigation through complete replay pipeline
   - Repair confirmed defects only

2. Fix sellable_quantity / reduce-only test (secondary, can be addressed after native replay)
   - Investigate demo scenario initial state
   - Fix sellable_quantity to correctly compute sellable quantity
   - Unblock the one failing hft-app test

3. Implement matching engine integration (depends on OMS fix - already resolved)
   - Price-time priority deterministic matching
   - FIFO by order_id at same price level
   - Partial fills, fee accounting, quantity conservation

4. Verify end-to-end paper-trading scenario (depends on 1-2)
   - Initialize after G02/G03 resolution
   - Known synthetic quantities, prices, fees
   - Compare authoritative state against expectations

=== RESOURCE STATUS ===
- RAM: 0.943 GiB free (admission: SERIAL build admitted)
- Disk C: 13.195 GiB free, Disk E: 11.987 GiB free
- No compiler processes running
- Build caches preserved
- 642183533 bytes incremental cleanup done

=== KEY FILES MODIFIED ===
- desktop/src/oms/src/lib.rs - match_order_against_book syntax fix, sellable_quantity method, FillRecord indentation
- desktop/src/hft-app/src/replay_control.rs - LoadManifest, verify_replay_path, from_manifest, UNC path rejection
- desktop/src/desktop-ui/src/replay_panel.rs - offline replay UI panel
- desktop/src/desktop-ui/src/main.rs - replay panel on home screen
- desktop/src/desktop-ui/src/bridge.rs - Replay enum routing
- reports/master/ - 7 new/repurposed documentation files

=== EVIDENCE PRESERVED ===
All valid previous receipts preserved in reports/master/evidence/:
- B-native-workstation-attestation-11d9eb84ec8e4ce29fc8449027ae1557.json
- B-CD-current-tests-86e9e21b8463498c953eccc2f1bf5810.txt
- B-actor-verification-2126a7feacfa48dfbd2cd0f1bc4455fd.txt
- C-D-workspace-c6aa1e5ad2fc41bcab760b8168d4142a.txt (353/353 workspace)
- Plus all 226 component test results