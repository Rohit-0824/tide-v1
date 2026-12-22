# Master Modular Roadmap — Tide V6 (V6-00 to V6-34)

**Date:** 2026-12-22
**Program:** Tide V6 Master Development Program
**Baseline `main`:** `4ca159a9d071087127ec98f6f673ef4cbd9090a1`
**Current Candidate:** `0.1.0-rc1` (`UNSIGNED_CANDIDATE`, run `51053876210`, archived locally with `7/7` checksums verified)

Stage labels follow Section 14: `PLANNED`, `IMPLEMENTED`, `INTEGRATED`, `CLOUD_VERIFIED`, `NATIVE_VERIFIED`, `ACCEPTED`, `PARTIAL`, `BLOCKED`, `NOT_RUN`.  
Machine-readable copy: [`DEVELOPMENT_MISSION_BACKLOG.json`](DEVELOPMENT_MISSION_BACKLOG.json).

---

## Wave A — Foundation, Preservation & Governance (Current PR #16)

| Mission | Title | Stage | Maps To | Key Outcome / Next Gate |
|---|---|---|---|---|
| **V6-00** | Existing release preservation | `CLOUD_VERIFIED` | R17 / M43 / T13 | All 17 live artifacts archived under `E:\Tide-Workspace\Cloud-Artifacts\`; `0.1.0-rc1` `7/7` inner checksums verified. |
| **V6-01** | Hybrid workspace synchronization | `IMPLEMENTED` | R02 / M01 | 4 PowerShell scripts (`Sync-TideWorkspace`, `Get-TideCloudArtifacts`, `Verify-TideArtifact`, `Get-TideMissionStatus`). |
| **V6-02** | Unified research reconciliation | `IMPLEMENTED` | R02 / M02 / DR01–DR36 | Research index, 36-item JSON register, 9 conflict resolutions, gap matrix. |
| **V6-03** | Modular contracts & DAG guard | `IMPLEMENTED` | R01 / M03 / DR19–DR25 | Module registry, contracts, Mermaid DAG, `scripts/check-arch-dag.py`. |
| **V6-04** | Cloud CI & documentation guides | `IMPLEMENTED` | R01 / M04 / DR13–DR16 | This roadmap, backlog JSON, cloud/artifact/verification guides. |

## Wave B — Core Financial, Risk & Persistence Hardening

| Mission | Title | Depends On | Stage | Summary |
|---|---|---|---|---|
| **V6-05** | Financial domain types | V6-03 | `PARTIAL` | Add `PaperOnlyProof`; verify primary-source 2026 fee/tick rules (`DR02`). |
| **V6-06** | Accounting & portfolio ledger | V6-05 | `CLOUD_VERIFIED` *(base)* | Add `NaiveReferenceLedger` + `proptest-state-machine` differential checks (`DR31`). |
| **V6-07** | Order management | V6-06 | `CLOUD_VERIFIED` *(base)* | Expand partial-fill, reduce-only, cancel & idempotency property tests. |
| **V6-08** | Risk & emergency controls | V6-07 | `PARTIAL` | Add `dwMemoryLoad` guard; owner native `Win+L` pending on `0.1.0-rc1`. |
| **V6-09** | Persistence & recovery | V6-03 | `CLOUD_VERIFIED` *(base)* | OneDrive/UNC DB path guard, pre-migration `VACUUM INTO`, v1→v7 upgrade tests (`DR21`, `DR33`). |

## Wave C — Market Data, Rules & Deterministic Replay Calibration

| Mission | Title | Depends On | Stage | Summary |
|---|---|---|---|---|
| **V6-10** | Market-data adapters | V6-03 | `PARTIAL` | `MarketDataPort` trait; verify BYO-key API terms (`DR27`) before any real read-only adapter. |
| **V6-11** | Historical data & quality | V6-10 | `PARTIAL` | Bounded storage quota, duplicate/gap audit, provenance flags. |
| **V6-12** | Market rules & corporate actions | V6-05, V6-11 | `PARTIAL` | Verified effective-date NSE/BSE calendar, tick tiers, CAS & corp-action fixtures. |
| **V6-13** | Deterministic replay & matching | V6-07, V6-12 | `PARTIAL` | `match_replay_cohort` cloud-verified; add dual-clock checks + owner native replay. |
| **V6-14** | Simulator calibration | V6-13 | `CLOUD_VERIFIED` *(base)* | `Conservative`, `Baseline`, and `Stress` profiles + queue-uncertainty disclosures (`DR28`). |

## Wave D — Quantitative Research & Bounded Autonomous AI

| Mission | Title | Depends On | Stage | Summary |
|---|---|---|---|---|
| **V6-15** | Strategy interface & registry | V6-03 | `PARTIAL` | `StrategyPort` trait, versioned config & data-requirement declarations. |
| **V6-16** | Quantitative mathematics | V6-15 | `PLANNED` | Pure-Rust DSR, MinBTL, Sharpe/Sortino/drawdown vs independent reference calcs (`DR04`). |
| **V6-17** | Research laboratory | V6-14, V6-16 | `PARTIAL` | Versioned `ExperimentManifest`, deterministic backtests & results storage (`DR29`). |
| **V6-18** | Statistical strategy validation | V6-17 | `PARTIAL` | Purged K-Fold/CPCV, PBO, Hansen Step-SPA, Thresholdout, single-touch Holdout Vault (`DR06`, `DR29`). |
| **V6-19** | Autonomous research supervisor | V6-18 | `PLANNED` | Bounded `PreRegistrationLedger`, iteration/time caps, fail-closed rejection log. |
| **V6-20** | AI provider module | V6-03 | `PLANNED` | `LlmProviderPort`: Tier 0 templates (0 MB) default + optional Tier 1 `≤1.7B Q4_K_M` (`dwMemoryLoad < 82%`) + optional BYO-key cloud (`DR30`). |
| **V6-21** | AI research assistant | V6-17, V6-20 | `PLANNED` | FTS5/`sqlite-vec` Hybrid RAG, `NumericFidelityGuard`, TideBench-6 eval harness (`DR30`). |

## Wave E — Modular Desktop UI/UX & Accessibility

| Mission | Title | Depends On | Stage | Summary |
|---|---|---|---|---|
| **V6-22** | UI/UX research & design system | V6-02 | `IMPLEMENTED` | Full `docs/ui/` suite grounded in `stitch_autonomous_trading_ui_system (4).zip`. |
| **V6-23** | Desktop application shell | V6-22 | `PARTIAL` | Loading/offline/error states, keyboard focus, navigation polish. |
| **V6-24** | Dashboard & market workstation | V6-23, V6-13 | `PARTIAL` | Price/depth visuals driven strictly by backend `GenerationSnapshot`. |
| **V6-25** | Strategy laboratory UI | V6-23, V6-18 | `PARTIAL` | Experiment setup, comparison views, validation gates & rejection reason codes. |
| **V6-26** | Orders, positions & reporting UI | V6-23, V6-07 | `PARTIAL` | Gross-to-net fee waterfall (`PnlWaterfallBuilder`), reservations, exportable reports. |
| **V6-27** | AI & explainability UI | V6-21, V6-26 | `PLANNED` | Q-driven explanation drawer, uncertainty dotplots/HOPs, zero gamification (`DR34`). |
| **V6-28** | Settings, onboarding & a11y | V6-22, V6-23 | `PARTIAL` | `First-Time Setup` wizard, beginner/advanced toggle, WCAG 2.1 AA contrast & privacy controls. |

## Wave F — Independent Verification, Performance & Release

| Mission | Title | Depends On | Stage | Summary |
|---|---|---|---|---|
| **V6-29** | Security & correctness audit | V6-08, V6-09, V6-20 | `CLOUD_VERIFIED` *(base)* | STRIDE T1–T10 regression tests, DPAPI credential hygiene, fresh RustSec audit. |
| **V6-30** | Performance & resource opt. | V6-24 | `PARTIAL` | Expand `perf_bench` to W1–W8 workloads incl. measured native desktop RSS ≤400 MB (`DR35`). |
| **V6-31** | System integration & resilience | V6-09, V6-14, V6-26 | `CLOUD_VERIFIED` *(base)* | Cross-module contract suite & 10-mode FMEA recovery tests (`DR24`, `DR33`). |
| **V6-32** | Windows distribution | V6-29, V6-31 | `PARTIAL` | Cloud-built candidate, installer, checksums; Authenticode signing pending owner cert. |
| **V6-33** | Native acceptance | V6-32 | `NOT_RUN` | Owner native GUI, replay, `Win+L`, clean install & rollback on candidate. |
| **V6-34** | Final release & handoff | V6-33 | `PARTIAL` | Reconcile all mandatory gates; issue `VERIFIED` only when zero blockers remain (`DR36`). |
