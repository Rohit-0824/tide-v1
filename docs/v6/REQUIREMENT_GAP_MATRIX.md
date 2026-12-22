# Requirement & Gap Matrix — Tide V6

**Date:** 2026-12-22
**Program:** V6-02

Reconciles V6 missions (`V6-00`–`V6-34`) against Wave 5 requirements (`R01`–`R18`), V1 missions (`M00`–`M47`), Wave 4/5 tasks (`T01`–`T14`), and advisory research (`DR01`–`DR36`).

> **Legend:** `CLOUD_VERIFIED` = passed on GitHub Actions against recorded SHA; `PARTIAL` = cloud verified with open native/signing/data gate; `PLANNED` = not yet implemented for V6 enhancement; `ACCEPTED` = owner-accepted.

| V6 Mission | Domain | Maps To (R / M / T / DR) | Current State | Concrete Gap to Close |
|---|---|---|---|---|
| **V6-00** | Release preservation | R17 / M43 / T13 / DR13 | `CLOUD_VERIFIED` | All 17 live artifacts archived to `E:\Tide-Workspace\Cloud-Artifacts\`; `0.1.0-rc1` inner `7/7` checksums verified. Owner native run still pending. |
| **V6-01** | Hybrid workspace sync | R02 / M01 / — / DR26 | `IMPLEMENTED` | 4 PS1 scripts written in PR #16 (`Sync`, `Get-CloudArtifacts`, `Verify`, `Get-MissionStatus`); awaiting owner PR review. |
| **V6-02** | Research reconciliation | R02 / M02 / — / DR01–DR36 | `IMPLEMENTED` | `MASTER_RESEARCH_INDEX.md`, `RESEARCH_REQUIREMENT_REGISTER.json` (36 items), `RESEARCH_CONFLICT_RESOLUTION.md`, and this matrix. |
| **V6-03** | Modular contracts & DAG | R01 / M03 / — / DR01, DR19, DR20, DR24, DR25, DR32 | `IMPLEMENTED` | `MODULE_REGISTRY.md`, `MODULE_CONTRACTS.md`, `ARCHITECTURE_DEPENDENCY_GRAPH.md`, and `scripts/check-arch-dag.py`. |
| **V6-04** | Cloud CI & guides | R01 / M04 / — / DR13, DR14, DR16, DR22, DR23, DR26, DR35 | `IMPLEMENTED` | Roadmap, backlog JSON, cloud/artifact/verification guides in PR #16. Future slice: evaluate Linux-first MinGW pre-check. |
| **V6-05** | Financial domain types | R06 / M03 / T-FEE-LEDGER / DR02, DR07 | `CLOUD_VERIFIED` (baseline) / `PARTIAL` (2026 rules) | Verify `PaperOnlyProof` marker, instrument IDs, precision, and primary-source 2026 fee/tick effective dates. |
| **V6-06** | Accounting & FIFO ledger | R06 / M11–M12 / T-FEE-LEDGER / DR07, DR31 | `CLOUD_VERIFIED` (baseline) | Add `NaiveReferenceLedger` + `proptest-state-machine` differential suite against `oms/src/ledger.rs`. |
| **V6-07** | Order management | R03 / M10 / T-INVENTORY-INTEGRITY / DR07, DR31 | `CLOUD_VERIFIED` (baseline) | Preserve 77/77 `oms`; expand property/idempotency tests for edge partial fills & cancels. |
| **V6-08** | Risk & emergency controls | R04, R10 / M13–M14 / T09 / DR07, DR11, DR33 | `PARTIAL` | Cloud verified; add `dwMemoryLoad` guard & owner native `Win+L` acceptance on `0.1.0-rc1`. |
| **V6-09** | Persistence & recovery | R09 / M15–M16 / T-SQLITE-* / DR11, DR21, DR33 | `CLOUD_VERIFIED` (baseline) | Add OneDrive/UNC path rejection, pre-migration `VACUUM INTO`, and v1→v7 upgrade fixture matrix. |
| **V6-10** | Market-data adapters | R14 / M37–M39 / T07 / DR27 | `CLOUD_VERIFIED_OFFLINE` | Define `MarketDataPort` trait; verify BYO-key API terms (Upstox V3 etc.) before any real read-only adapter. |
| **V6-11** | Historical data & quality | R07 / M05–M06 / — / DR27 | `PARTIAL` | Add bounded storage quota, duplicate/gap audit report, and provenance UI badge. |
| **V6-12** | Market rules & corp actions | R07 / M36 / — / DR02 | `PARTIAL` | Verify official NSE/BSE calendar, 6-tier tick table, CAS, and corporate-action adjustment fixtures. |
| **V6-13** | Deterministic replay & match | R05, R08 / M07–M08 / T08 / DR03, DR28 | `PARTIAL` | `match_replay_cohort` cloud-verified (`151/151`, `390/390`); owner native replay + dual-clock checks pending. |
| **V6-14** | Simulator calibration | R08 / M09 / T08 / DR03, DR28 | `CLOUD_VERIFIED` (baseline) | Add selectable `Conservative`, `Baseline`, and `Stress` profiles + queue-uncertainty disclosures. |
| **V6-15** | Strategy interface/registry | R11 / M17 / T10 / DR05, DR20 | `PARTIAL` | Formalize `StrategyPort` trait, versioned config schema, and data-requirement declarations. |
| **V6-16** | Quantitative mathematics | R11 / M18 / T10 / DR04 | `PLANNED` | Pure-Rust DSR, MinBTL, Sharpe/Sortino/drawdown verified against independent reference calculations. |
| **V6-17** | Research laboratory | R11 / M19–M21 / T10 / DR05, DR29 | `PARTIAL` | T10 `lab` `22/22` + `agents.exe` + Python `7/7`; add versioned experiment manifests & result storage. |
| **V6-18** | Statistical validation | R12 / M22–M23 / T10 / DR04, DR06, DR29 | `PARTIAL` | Leakage tests pass; add Purged K-Fold/CPCV, PBO, Hansen Step-SPA, Thresholdout, single-touch Holdout Vault. |
| **V6-19** | Autonomous research supv. | R12 / M24 / T09, T10 / DR08, DR29 | `PLANNED` | Bounded `PreRegistrationLedger`, iteration/time budgets, fail-closed rejection logs. |
| **V6-20** | AI provider module | — / — / — / DR08, DR20, DR30 | `PLANNED` | `LlmProviderPort`: Tier 0 deterministic templates (0 MB) default + optional Tier 1 `≤1.7B Q4_K_M` (`dwMemoryLoad < 82%`) + optional BYO-key cloud. |
| **V6-21** | AI research assistant | — / — / — / DR08, DR30, DR34 | `PLANNED` | Hybrid RAG (FTS5/`sqlite-vec`), `NumericFidelityGuard`, TideBench-6 evaluation harness. |
| **V6-22** | UI/UX design system | R13 / M25 / T11 / DR10 | `IMPLEMENTED` | `docs/ui/` complete in PR #16 grounded in `stitch_autonomous_trading_ui_system (4).zip`; audit WCAG 2.1 AA contrast ratios & Okabe-Ito tokens. |
| **V6-23** | Desktop shell & nav | R13 / M26–M27 / T11 / DR10 | `PARTIAL` | Cloud verified (`32/32`); reconcile missing shell assets, loading/offline/error states, keyboard focus. |
| **V6-24** | Dashboard & market desk | R13 / M28–M29 / T11 / DR10 | `PARTIAL` | Add interactive price/depth visualizations driven strictly by `GenerationSnapshot` / `BookAnalyticsSnapshot`. |
| **V6-25** | Strategy lab UI | R13 / M30 / T11 / DR10, DR34 | `PARTIAL` | Connect `evaluation.rs` to new V6-17/V6-18 experiment manifests, comparison table, and rejection codes. |
| **V6-26** | Orders/positions/P&L UI | R13 / M31–M33 / T11 / DR10, DR34 | `PARTIAL` | Add gross-to-net fee waterfall (`PnlWaterfallBuilder`), reservation breakdown, and exportable reports. |
| **V6-27** | AI & explainability UI | R13 / — / — / DR34 | `PLANNED` | Q-driven explanation drawer, uncertainty disclosures (50-dot dotplots/HOPs), zero gamification. |
| **V6-28** | Settings/onboarding/a11y | R13 / M34–M35 / T11 / DR10 | `PARTIAL` | Complete `First-Time Setup` wizard, beginner/advanced toggle, keyboard nav, privacy & provider settings. |
| **V6-29** | Security & correctness | R16 / M40–M41 / T12 / DR09, DR11, DR31 | `CLOUD_VERIFIED` (baseline) | RustSec `0` target findings (`51026551289`); add STRIDE T1–T10 regression matrix and DPAPI key store when V6-10/20 land. |
| **V6-30** | Perf & resource opt. | R15 / M42 / T12, T13 / DR01, DR12, DR35 | `CLOUD_VERIFIED_SYNTHETIC_BENCH` | `perf_bench` p99 `470 µs`; add W1–W8 workloads incl. measured native desktop RSS ≤400 MB baseline. |
| **V6-31** | Integration & resilience | R09, R10 / M16, M41 / T12 / DR14, DR24, DR33 | `CLOUD_VERIFIED` (baseline) | Expand 10-mode FMEA & cross-module contract tests for new V6 ports. |
| **V6-32** | Windows distribution | R17 / M43–M44 / T13 / DR13 | `PARTIAL` | Unsigned `0.1.0-rc1` built & archived (`7/7` checksums OK); Authenticode signing pending owner cert. |
| **V6-33** | Native acceptance | R04, R05, R13, R17 / M45–M46 / T14 / DR14 | `NOT_RUN` (on `0.1.0-rc1`) | Owner executes GUI walkthrough, replay fixture, `Win+L`, clean install, and rollback. |
| **V6-34** | Final release & handoff | R18 / M47 / T14 / DR36 | `PARTIAL` | Updated final acceptance report & maintenance guide once mandatory native/signing gates pass. |
