M06 Recovery Checkpoint - Native Replay and Matching Integration

Current State:
- Build: desktop-ui and hft-app compiled successfully (exit 0)
- Tests: 226 component tests pass across 6 lib targets (core 20/20, desktop 29/29, journal 26/26, app 38/38, market-data 109/109, adapter 4/4)
- Replay backend: ControlService replay tests pass (replay_control_checks_provenance_cohorts_and_calendar, replay_rejects_unc_paths_without_opening_them)
- Native UI replay: FAILED - user reported check failure when loading manifest and clicking Step three times
- Expected native behavior: Step 1 → 2 frames/Open, Step 2 → 3 frames/ExitOnly, Step 3 → 4 frames/Closed with 1 gap
- Matcher integration: DEPENDENCY_BLOCKED (depends on T-REPLAY-INTEGRATION and T-FEE-LEDGER)
- Supervisor: DEPENDENCY_BLOCKED
- Native auth UI: DEPENDENCY_BLOCKED

Modified files (since last checkpoint):
- Tide/desktop/src/hft-app/src/replay_control.rs: Added verify_replay_path, from_manifest, LoadManifest command
- Tide/desktop/src/hft-app/src/main.rs: Routes manifest loading through ControlService
- Tide/desktop/src/desktop-ui/src/bridge.rs: Added Replay enum variant and routing
- Tide/desktop/src/desktop-ui/src/replay_panel.rs: New file for offline replay UI panel
- Tide/desktop/src/desktop-ui/src/main.rs: Integrated replay panel into home screen
- Tide/reports/master/EXECUTION_STATE.json: Updated execution state
- Tide/reports/master/TIDE_MASTER_HANDOFF.md: Updated handoff documentation
- Tide/reports/master/ACCEPTANCE_MATRIX.md: Updated acceptance matrix
- Tide/reports/master/MISSION_CROSSWALK.md: Updated mission crosswalk

Root cause investigation needed:
- Backend replay tests pass, but native UI check failed
- Possible issues: sign-in requirement, view propagation, step command handling, panel render logic
- Need to reproduce or precisely isolate the failure

Next steps:
1. Diagnose native replay failure (code analysis or deterministic reproduction)
2. Repair confirmed defects in replay UI integration
3. Implement deterministic market-aware matching through OMS
4. Verify end-to-end paper-trading scenario
5. Close remaining acceptance gates

Resource status:
- RAM: 0.943 GiB free (admission threshold: 0.35 GiB - ADMITTED)
- Disk C: 13.195 GiB free, E: 11.987 GiB free
- Build caches preserved, no compiler processes running