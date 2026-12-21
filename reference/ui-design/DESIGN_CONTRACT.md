# TIDE Permanent Design Contract — Registration (T00A)

- DESIGN_SOURCE = stitch_autonomous_trading_ui_system (4).zip
- DESIGN_SHA256 = 19f2d48e09cd271dcaa478e95ce04497c883b74b949ec4ab51402a9d6a54fa2d (verified on preserved copy in this folder and on original at E:\3\stitch_autonomous_trading_ui_system (4).zip)
- DESIGN_FIDELITY = HIGH; DESIGN_REPLACEMENT = PROHIBITED; APPLICATION_BRAND = TIDE
- Status in T00A: preserved, verified, inventoried only. No interface implemented, no desktop compiled, no browser automation/tools installed.

## Inventory (21 zip entries: 9 code.html, 2 md, 10 directories)

Screens (code.html): home, returns, ai_intelligence, safety, settings,
first_time_setup, live_trading_authorization, emergency_stop_recovery, advanced_mode.

Docs: vajra_autonomous_trading_design_system.md,
v2_state_matrix_desktop_performance_architecture.md (references a shared
assets/js/ architecture that is NOT present in the archive; no components/
directory is present either — do not claim they exist).

## Preserved tokens (from supplied contract)

Sidebar 240px; top bar 64px; fluid 12-column grid, max 1440px; spacing 4/8px;
Mona Sans (headings), Commissioner (body), Fragment Mono (technical);
dark bg #11131B, surface #1D1F27, primary #B4C5FF, success #4ADE80,
warning #FBBF24, error #F87171. No glassmorphism/blur/gradients/neon/CDN runtime
deps. Never colour alone for safety/financial status.

## Binding rules carried forward

HTML files are primary visual references; docs are secondary where they conflict.
UI binds only to verified backend contracts; unknown financial state stays unknown.
Paper-trading only; Emergency Stop accessible everywhere; reconnect never
auto-resumes trading. Fidelity verification (screenshots vs HTML at equivalent
viewport) is a later desktop-release gate, not T00A.

Note: TIDE_Master_Build_Plan_V4.md was not found in Tide-AI-Strategy.zip
(74 entries inspected) nor in a depth-4 search of E:\1..E:\4; this registration
plus reports/t00a/T00A_HANDOFF.md carry the contract until that file is supplied.
