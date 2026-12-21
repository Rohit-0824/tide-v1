M06 Task Board - Native Replay and Matching Integration

Current State:
- OMS: Compilation errors from match_order_against_book function (syntax issues in FillRecord construction, unclosed delimiter)
- Native replay: Backend tests pass (replay_control_checks_provenance_cohorts_and_calendar, replay_rejects_unc_paths_without_opening_them), but native UI check FAILED
- Tests: 226 component tests pass across 6 lib targets
- Build: desktop-ui and hft-app binaries built successfully before matching engine changes

Completed Work:
- M06_STATE.md recovery checkpoint created
- Matching engine match_order_against_book function added to OMS (has syntax errors needing fix)
- Replay control test infrastructure established (LoadManifest, Inspect, Step commands)
- Desktop UI replay panel integrated (replay_panel.rs, bridge.rs, main.rs)
- Versioned fee policy and crash barriers verified (353/353 workspace tests)
- Legacy 5_000_600 paise oracle preserved
- C-D-workspace-c6aa1e5ad2fc41bcab760b8168d4142a.txt: workspace 353/353 plus zero-test doctest targets

Blocking Issues:
1. OMS compilation errors: match_order_against_book function has FillRecord delimiter issues (missing comma at line 1909, unclosed delimiter at line 5875)
2. Native replay UI: Backend tests pass but native check failed - user reported "A check failed" when loading manifest and clicking Step three times
3. T-MATCHER: DEPENDENCY_BLOCKED (depends on T-REPLAY-INTEGRATION and T-FEE-LEDGER)
4. T-SUPERVISOR: DEPENDENCY_BLOCKED
5. T-NATIVE-AUTH-UI: DEPENDENCY_BLOCKED
6. T-PACKAGING: DEPENDENCY_BLOCKED
7. T-FINAL-REVIEW: DEPENDENCY_BLOCKED

Native Replay Failure Investigation:
- Backend ControlService replay tests pass with exact expected values:
  Step 1: frames_applied=2, last_receive_ms=Some(100), session_status=Open
  Step 2: frames_applied=3, gaps=0, session_status=ExitOnly
  Step 3: frames_applied=4, gaps=1, session_status=Closed
- Native UI check expects: Step 1→2 frames/Open, Step 2→3 frames/ExitOnly, Step 3→4 frames/Closed with 1 gap
- Failure point unknown - could be: sign-in requirement, view propagation, step command handling, panel render logic
- Need to reproduce or precisely isolate the failure

Next Steps Priorities:
1. Fix OMS compilation errors (remove/repair match_order_against_book)
2. Diagnose native replay failure (code analysis or deterministic reproduction using isolated fixture)
3. Repair confirmed defects in replay UI integration
4. Implement deterministic market-aware matching through OMS
5. Verify end-to-end paper-trading scenario
6. Close remaining acceptance gates

Resource Status:
- RAM: 0.943 GiB free (admission: SERIAL build admitted)
- Disk C: 13.195 GiB free, Disk E: 11.987 GiB free
- No compiler processes running
- Build caches preserved