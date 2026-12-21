M06 Acceptance Matrix - Native Replay and Matching Integration

Gate Status Summary:

| Gate | Status | Evidence | Blockers |
|------|--------|----------|----------|
| M06-G01 | PARTIAL | Previous interrupted state recovered; T-REPLAY-INTEGRATION IMPLEMENTED_UNVERIFIED | OMS compilation errors from match_order_against_book |
| M06-G02 | BLOCKED | Native replay failure reported by user; backend tests pass | Cannot run native desktop verification |
| M06-G03 | BLOCKED | Cannot confirm defects without native reproduction | Same as G02 |
| M06-G04 | PENDING | Requires G03 resolution | Same |
| M06-G05 | BLOCKED | Native replay UI not independently verified | Same as G02 |
| M06-G06 | DEPENDENCY_BLOCKED | T-MATCHER blocked on T-REPLAY-INTEGRATION and T-FEE-LEDGER | OMS build broken |
| M06-G07 | DEPENDENCY_BLOCKED | T-SUPERVISOR blocked on T-MATCHER and T-AUTH-COMPILE | OMS build broken |
| M06-G08 | SEE-G07 | Financial reconciliation depends on matcher | Same |
| M06-G09 | SEE-G07 | Persistence depends on matcher | Same |
| M06-G10 | DEPENDENCY_BLOCKED | End-to-end scenario depends on matcher/supervisor | Same |
| M06-G11 | NOT_APPLICABLE | Live execution remains disabled (policy) | N/A |
| M06-G12 | BLOCKED | Desktop artifact built but replay/ matcher incomplete | OMS build broken |
| M06-G13 | PENDING | Independent evidence review pending | Same |
| M06-G14 | PENDING | Checkpoint completion pending | Same |

Detailed Gate Status:

M06-G01 (Previous state recovery): PARTIAL
- Recovery checkpoint M06_STATE.md created
- T-REPLAY-INTEGRATION status: IMPLEMENTED_UNVERIFIED
- Evidence: C-D-workspace-c6aa1e5ad2fc41bcab760b8168d4142a.txt: workspace 353/353 plus zero-test doctest targets
- OMS build broken by match_order_against_book changes; needs repair

M06-G02 (Native replay failure): BLOCKED
- Backend ControlService tests pass: replay_control_checks_provenance_cohorts_and_calendar, replay_rejects_unc_paths_without_opening_them
- Native UI check FAILED: user reported "A check failed" when loading manifest and clicking Step three times
- Expected: Step 1→2 frames/Open, Step 2→3 frames/ExitOnly, Step 3→4 frames/Closed with 1 gap
- Root cause unknown - could be sign-in requirement, view propagation, step command handling, panel render logic
- Cannot reproduce without native desktop execution

M06-G03 (Confirmed replay defects): BLOCKED
- Same as G02 - cannot confirm defects without native reproduction
- Backend behavior verified: deterministic frame decoding, timestamp ordering, gap detection, session-state calculation

M06-G04 (Deterministic replay regression): PENDING
- Requires G02/G03 resolution
- Backend regression tests exist and pass

M06-G05 (Native replay UI verification): BLOCKED
- Same as G02 - native UI not independently verified
- Backend-to-UI data flow established via ControlService -> bridge -> replay_panel.rs

M06-G06 (Matching behavior): DEPENDENCY_BLOCKED
- T-MATCHER: DEPENDENCY_BLOCKED (depends on T-REPLAY-INTEGRATION, T-FEE-LEDGER)
- match_order_against_book function added to OMS but has syntax errors
- OMS compilation error: "unclosed delimiter" at line 5875, references lines 1900 and 1910
- Fix needed: remove/repair match_order_against_book function

M06-G07 (Matcher/risk/OMS integration): DEPENDENCY_BLOCKED
- T-SUPERVISOR: DEPENDENCY_BLOCKED (depends on T-MATCHER, T-AUTH-COMPILE)
- Financial reconciliation depends on matching engine

M06-G08 (Financial reconciliation): SEE-G07
- Depends on matcher integration
- Versioned fee policy verified; legacy 5_000_600 paise preserved

M06-G09 (Persistence/restart): SEE-G07
- Depends on matcher integration
- Journal-based recovery verified for other operations

M06-G10 (E2E paper-trading): DEPENDENCY_BLOCKED
- Requires G06/G07 resolution
- Scenario: init -> offline data -> session open -> order admission -> fill -> reconciliation -> close

M06-G11 (Live execution disabled): NOT_APPLICABLE
- Policy: no live orders, live account modifications, or unauthorized network operations

M06-G12 (Desktop artifact): BLOCKED
- Desktop UI built and launched successfully (226 tests pass)
- Replay panel integrated but native verification failed
- OMS matcher incomplete

M06-G13 (Independent review): PENDING
- Coordinator review needed after building and checking revised candidate
- Native lock/unlock test owner-attested but not independent-verified

M06-G14 (Checkpoint): PENDING
- M06_STATE.md created
- M06_TASK_BOARD.md created
- M06_ACCEPTANCE_MATRIX.md updated
- Evidence index needs creation

Critical Path:

1. Fix OMS compilation errors (remove/repair match_order_against_book) - SECONDARY
   - Current error: "unclosed delimiter" at line 5875
   - Cause: match_order_against_book function syntax issues
   - Impact: T-MATCHER, T-SUPERVISOR, T-PACKAGING, T-FINAL-REVIEW all blocked

2. Recover native replay failure - CRITICAL PATH
   - Backend tests pass; native UI check failed
   - Need to reproduce or precisely isolate the failure
   - Investigation path: manifest -> fixture loading -> frame decoding -> timestamp ordering -> session-state calculation -> replay controller -> backend snapshot -> desktop bridge -> visible UI
   - Key areas to check: sign-in requirement, view propagation, step command handling, panel render logic

3. Implement deterministic market-aware matching through OMS - SECONDARY
   - match_order_against_book function needs syntax fix
   - Integrate with existing order submission and fill processing
   - Price-time priority matching, partial fills, fee accounting

4. Verify end-to-end paper-trading scenario - PENDING
   - Requires G02/G03/G06/G07 resolution
   - Construct deterministic scenario with known quantities/prices/fees

5. Close remaining acceptance gates - ONGOING
   - T-REPLAY-INTEGRATION: repair needed
   - T-MATCHER: unblock after T-REPLAY-INTEGRATION
   - T-SUPERVISOR: unblock after T-MATCHER
   - T-NATIVE-AUTH-UI: unblock after native replay
   - T-PACKAGING: unblock after all above
   - T-FINAL-REVIEW: unblock after all above

Resource Status:
- RAM: 0.943 GiB free (admission: SERIAL build admitted after owner restored space)
- Disk C: 13.195 GiB free, Disk E: 11.987 GiB free
- No compiler processes running
- Build caches preserved; 642183533 bytes cleanup done