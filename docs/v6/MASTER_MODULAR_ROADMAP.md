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
| **V6-05** | Financial domain types | V6-03 | `CLOUD_VERIFIED` *(PR #17 open)* | `OrderId`/`ExecutionId`, `PaperOnlyProof`, 6-variant `TradingMode`, NSE 6-tier `rules.rs`, simulator fill guards (`51112585266`, `38/38`) |
| **V6-06** | Accounting & portfolio ledger | V6-05 | `CLOUD_VERIFIED` *(PR #18 open)* | Test-only `NaiveReferenceLedger` 500-op differential + recovery + oracle (`51114383212`, `82/82`) |
| **V6-07** | Order management | V6-06 | `CLOUD_VERIFIED` *(PR #19 open)* | Cancel/fill races, contention, recovery/unlock blocking, reduce-only (`51115455522`, `82/82`) |
| **V6-08** | Risk & emergency controls | V6-07 | `CLOUD_VERIFIED` *(PR #20 open; native `Win+L` pending)* | Stale feed auto-pause, emergency latch cancel/drain/persist (`51144669777`, `102/102`) |
| **V6-09** | Persistence & recovery | V6-03 | `CLOUD_VERIFIED` *(PR #21 open)* | UNC/cloud DB path guard, `VACUUM INTO`, pre-migration backup, 6 resilience tests (`51144388561`, `34/34`) |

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

## Wave G — Advanced Expansion (`V6-35`–`V6-46`, Reconciled From `DR01–DR80` Archive)

> Research-proposed crate paths (`crates/tide-*`) and workflow names (`ci-dag.yml`) are advisory; map every slice onto existing `desktop/src/*` crates and `.github/workflows/tide-rust-ci.yml`. Avoid duplicating `V6-05`–`V6-34`.

| Mission | Priority | Title | Depends On | Overlap / Integration Note | Stage |
|---|---|---|---|---|---|
| **V6-35** | P0 | Indian Microstructure, Post-April 2026 Fee Engine & CAS 2.0 | V6-00 | Tick rules started in **V6-05** (PR #17); adds CAS 2.0 & delivery/F&O cost tariffs | `PLANNED` |
| **V6-36** | P0 | Provider-Neutral Broker SPI, Binary Feeds & MockBrokerServer | V6-35 | Pairs with **V6-10** `MarketDataPort` (sandbox/mock only) | `PLANNED` |
| **V6-37** | P0 | Compile-Time Dual Execution Isolation & Crash-Safe OMS | V6-35, V6-36 | Builds on **V6-05** `PaperOnlyProof`/`TradingMode` & **V6-06..09** | `PLANNED` |
| **V6-38** | P0 | Production Capital Protection, Compliance Gates C1–C7 & Playbooks | V6-37 | Extends **V6-08** w/ SEBI `2025/0000013` Static IP/2FA/Algo ID/MPP gates | `PLANNED` |
| **V6-39** | P1 | Hot/Cold Polyglot Storage (Parquet + DuckDB/Polars) & Feed Integrity | V6-36 | Extends **V6-11** without bloating transactional SQLite | `PLANNED` |
| **V6-40** | P1 | Supervised 9-Actor Runtime, Windows Power/DPAPI & Optional Relay | V6-37, V6-38 | Extends `ControlService::feed` & `supervisor.rs` + DPAPI vault | `PLANNED` |
| **V6-41** | P1 | Quarantined Financial News Intelligence (`RBI`/`BSE` RSS, Reg-30) | V6-35, V6-40 | Strictly read-only, untrusted input quarantine | `PLANNED` |
| **V6-42** | P1 | Quarantined Multi-Model AI Provider (ONNX FinBERT + LightGBM + Cloud) | V6-41 | Extends **V6-20..21** w/ `dwMemoryLoad < 82%` RAM guard | `PLANNED` |
| **V6-43** | P1 | Event-Driven Backtester, Live Paper Parity & Stage 1–2 Strategy Pack | V6-37, V6-39, V6-42 | Extends **V6-13..17** | `PLANNED` |
| **V6-44** | P1 | Financial Math Engine, BARL Research Lab & 9-Stage Qualification | V6-43 | Extends **V6-16..19** (`DSR`/`PBO`/`CPCV`/`Holdout`) | `PLANNED` |
| **V6-45** | P1 | Additive Stitch-Consistent 22-Screen Desktop UI & LTTB Charts | V6-40, V6-41, V6-42, V6-44 | Extends **V6-23..28** preserving `eframe/egui` tokens | `PLANNED` |
| **V6-46** | P1 | Cloud CI, Local Sync, Gate C Soak & Live Readiness Review | V6-45 | Extends **V6-29..34**; live stays locked without all gates + owner approval | `PLANNED` |
