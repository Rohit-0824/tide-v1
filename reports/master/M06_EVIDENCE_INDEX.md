M06 Evidence Index - Native Replay and Matching Integration

Recent Evidence Files:

1. C-replay-desktop-7c3fbc5617df4a67b046255af144db95.txt
   - SHA256: 5f4962e68fa8372a1041e0422fdce60a54345a0cfccabf91da2c5e833b663fad
   - Build + test receipt for hft-app (40 tests) and desktop-ui (29 tests)
   - Replay control tests: replay_control_checks_provenance_cohorts_and_calendar (PASS),
     replay_rejects_unc_paths_without_opening_them (PASS)
   - Backend replay provenance, cohorts, and calendar verification

2. B-native-workstation-attestation-11d9eb84ec8e4ce29fc8449027ae1557.json
   - Owner-attested native Windows lock/unlock on isolated fixture
   - PID 37812, no corroborating Windows Security events found
   - Tide returned to sign-in with no account panels after lock/unlock
   - Fresh sign-in and explicit Resume required for resume

3. B-session-lock-tests.txt
   - Session lock test results and observations

4. B-session-state-febe67b3d67944fc86dcf9c5db636ed4.txt
   - Session state observations

5. C-D-workspace-c6aa1e5ad2fc41bcab760b8168d4142a.txt
   - Workspace 353/353 across unit and integration targets
   - Zero-test doctest targets at fingerprints
   - Both legacy and versioned pre/post commit barriers passed
   - Helper rebuilt; both crash tests pass
   - Later desktop replay manifest and panel changes require scoped reruns

6. D-fee-focused-c76fb17dc9954cba9bdd9101afc6c9b7.txt
   - Fee workspace details

7. D-fee-workspace-78054268b27244b09a781950bdce57d0.txt
   - Fee workspace details

8. D-lot-schema-workspace-f88c0bf1249f4112a7719da1a992b324.txt
   - Lot schema workspace details

9. A-opencode-W06.jsonl
   - Worker W06 task log

10. A-opencode-W07.jsonl
    - Worker W07 task log

11. A-opencode-worker-wave1.json
    - Worker wave 1 summary

12. A-cache-candidates.json
    - Cache candidate tracking

13. A-lab-current.txt
    - Lab fixture current state

14. A-lab-source-parse*.txt
    - Source parse evidence

15. A-opencode-command-task.jsonl
    - Commander task log

16. A-oracles-current.txt
    - Oracle state

17. K-current-lock-audit*.json
    - Lock audit snapshots

18. K-core-types-suite.txt
    - Core types test suite

19. K-crash-postcommit-test.txt
    - Crash post-commit test results

20. K-current-lock-audit.json
    - Current lock audit

21. K-current-lock-audit-C02.json
    - C02 lock audit

22. K-current-lock-audit-C02-independent.json
    - C02 independent lock audit

23. K-desktop-build.txt
    - Desktop build records

24. K-desktop-ui-tests.txt
    - Desktop UI test results

25. K-event-journal-suite.txt
    - Event journal test suite

26. K-hftapp-suite.txt
    - hft-app test suite

27. K-market-data-suite.txt
    - Market data test suite

28. K-oms-suite.txt
    - OMS test suite

29. K-risk-engine-suite.txt
    - Risk engine test suite

30. K-simulator-suite.txt
    - Simulator test suite

31. K-sqlite-package-C02.txt
    - SQLite package C02

32. K-sqlite-runtime-test.txt
    - SQLite runtime test

33. K-sqlite-lock-update.txt
    - SQLite lock update

34. K-sqlite-package-C02.txt
    - SQLite package C02

OMS Matching Engine Changes:

- match_order_against_book function added to OrderManager impl
- Syntax errors introduced: FillRecord field indentation inconsistency
- Error: "unclosed delimiter" at line 5875, references lines 1900 and 1910
- Function aims to match new orders against existing order book using price-time priority
- Currently blocks T-MATCHER, T-SUPERVISOR, T-PACKAGING, T-FINAL-REVIEW gates
- Needs: remove or properly syntax-fix the function

Native Replay Failure:

- Backend ControlService replay tests PASS
  - replay_control_checks_provenance_cohorts_and_calendar
  - replay_rejects_unc_paths_without_opening_them
- Native UI check FAILED user report
- Expected native behavior:
  Step 1: 2 frames, session Open
  Step 2: 3 frames, session ExitOnly
  Step 3: 4 frames, session Closed with 1 gap
- Failure point unknown - cannot reproduce without native desktop execution
- Investigation path: manifest -> fixture loading -> frame decoding ->
  timestamp ordering -> session-state calculation -> replay controller ->
  backend snapshot -> desktop bridge -> visible UI

Worker Receipts (M06):

- W01: Native replay failure diagnosis - in progress
- W02: Replay manifest and fixture validation - pending
- W03: Replay session-state transitions - pending
- W04: Desktop UI event and state propagation - pending
- W05: Matching-engine implementation gap analysis - OMS changes added but syntax-breaking
- W06: OMS and matching integration - blocked on OMS compilation
- W07: Risk and emergency-interlock verification - pending
- W08: Financial reconciliation and persistence - pending (T-FEE-LEDGER: COMPONENT_VERIFIED)
- W09: Resource, storage and performance optimization - VERIFIED
- W10: Independent acceptance and evidence review - PENDING

Status Keys:
- PASS: Verified working
- FAIL: Verified broken
- PARTIAL: Partially working, some aspects verified
- BLOCKED: Cannot proceed due to dependency/issues
- DEPENDENCY_BLOCKED: Blocked on upstream gate
- NOT_APPLICABLE: Not relevant to this mission phase