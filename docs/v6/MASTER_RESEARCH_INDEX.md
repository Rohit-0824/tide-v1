# Master Research Index — Tide V6 (DR01–DR105)

**Date:** 2026-12-22
**Program:** Tide V6 Master Development Program (V6-02)
**Status:** Reconciled advisory register — **research reports are advisory inputs, not authoritative descriptions of private source code or verified legal/regulatory advice.**

## Source Blueprints

| Phase | Topics | Source URL | Extracted Metrics | Extraction Notes |
|---|---|---|---|---|
| **Phase 1** | DR01–DR26 (26 topics) | https://share.gemini.google/HZSThcEQiief | 218 citations, 181,855 chars | Read via browser session. Standalone bodies for `03_MARKET_MICROSTRUCTURE.md` (DR03), `08_AI_RESEARCH_SYSTEM.md` (DR08), and `09_OPEN_SOURCE_EVALUATION.md` (DR09) **did not render** in the shared DOM (present only via Master Index & cross-references). DR04, DR10, DR13 rendered without filename `h2` headers. DR09 is already covered independently by `reports/master/UPSTREAM_EVALUATION.md`. |
| **Phase 2** | DR27–DR36 (10 topics) | https://share.gemini.google/lpo0PO7XgRsk | 272 citations, 148,596 chars | Full bodies rendered and reconciled. |
| **Phases 3–4 (Consolidated)** | DR37–DR80 (44 new topics inside 80-record archive) | `E:\Tide-Workspace\Research\Tide_Master_Research_DR01-DR80.zip` (SHA-256 `DD4193A594E6D0901A1D2ED49D12BC622F78C37FA1D059FADFBE3D2CBCFF8DA7`) | `39` docs, `80` records, `47` missions | Copied & verified from Downloads; extracted to `E:\Tide-Workspace\Research\DR01-DR80-20261222\Tide_Master_Research\`. Research-proposed crate paths (`crates/tide-*`) and workflow names (`ci-dag.yml`) are advisory and mapped onto existing `desktop/src/*` and `.github/workflows/tide-rust-ci.yml`. |
| **Phase 5** | DR81–DR95 (15 topics) | `E:\Tide-Workspace\Research\Tide-V6-GitHub-Kit.zip` (SHA-256 `d82ac02ff9abc94bd496f30736e7a9f0febaeff7a6c2046959de80979e922fe0`) | `67` files, `DR01–DR95` map | Reconciled from `docs/Research-map.md`. Mapped onto existing 47-mission baseline (`V6-00`–`V6-46`); proposed `V6-47`–`V6-52` retained outside baseline as `DEFERRED_OUTSIDE_BASELINE`. |
| **Phase 6** | DR96–DR105 (10 tracks) | `E:\Tide-Workspace\Research\Tide-V6-DR96-DR105.txt` (`161,931` B, SHA-256 `46283d72f59026d5b195c149edc3e871a9002af737b08f505eb7265d99b74fb9`) | `44` repo entries, Oracles `O1–O6`, 10 readiness tracks | Reconciled in [`DR96_DR105_RECONCILIATION.md`](DR96_DR105_RECONCILIATION.md). Mapped onto existing 47-mission baseline; `V6-AUDIT-00` & `V6-53`–`V6-62` kept outside baseline as non-duplicate dispositions. |

## Primary-Source Verifications Completed (2026-12-22)

- **SEBI Retail Algo Trading (`SEBI/HO/MIRSD/MIRSD-PoD/P/CIR/2025/0000013`, Feb 4, 2025; rollout Apr 1, 2026):** Mandatory Static IP whitelisting for API order placement, daily 2FA/OAuth, generic/approved Algo ID (`≤10` OPS retail exempt from strategy registration; `>10` OPS requires exchange-approved Algo ID), mandatory Market Price Protection (MPP).
- **NSE Equity Cash 6-Tier Tick Size (`NSE/CMTR/62174` May 24, 2024; `NSE/CMTR/67133` / Ref `33/2025` Mar 13, 2025, effective Apr 15, 2025 — corrects earlier doc typo `66133`):** Implemented & tested in `desktop/src/core-types/src/rules.rs` (PR #17/#28, V6-05).
- **NSE Closing Auction Session (CAS 2.0):** `NSE/CMTR/77355` (detailed modalities) & `NSE/CMTR/77754` (Dec 3, 2026 implementation notice, eff. Dec 7, 2026).
- **BSE Transaction Charges (pending `V6-35`):** `20261217-21` (cash group A, eff. Jan 1, 2027, ₹300 per ₹1 crore/side) vs `20261217-22` (derivatives — never cross-apply).
- **NSE Cash Statutory Fees (`SEBI/HO/MRD/TPD-1/P/CIR/2024/92` + `NSE/FA/64232` eff. Oct 1, 2024 + Finance Act 2024/2026):** Exchange `0.00297%` + IPFT `0.0001%` = `0.00307%` (exact match to `fees.rs` `307`); equity intraday STT `0.025%` sell-side & delivery `0.1%` both sides unchanged in Finance Act 2026.
- **SEBI/NSE Closing Auction Session (CAS):** `SEBI/HO/47/11/11(3)2025-MRD-POD2/I/2765/2026` (Jan 16, 2026), `HO/47/11/11(3)2025-MRD-POD2/I/23843/2026` (Oct 15, 2026), `NSE/CMTR/73362` (Mar 18, 2026).
- **Broker APIs:** Upstox API v3 permits personal local market-data storage (no retention cap) & private paper trading (no redistribution/public paper apps), has Sandbox, Static IP + `X-Algo-Name` + 10 req/s retail order bucket. Zerodha Kite Connect (`₹500/mo`) has no native sandbox/paper trading and restricts permanent raw feed warehousing.
- **News/Regulatory Feeds:** RBI provides free public RSS (`https://rbi.org.in/pressreleases_rss.xml`); BSE provides corporate announcement RSS (non-redistribution ToS); NSE automated web JSON sits behind anti-bot layers and licensed feeds come from NSE Data & Analytics / authorized vendors.

Machine-readable register: [`RESEARCH_REQUIREMENT_REGISTER.json`](RESEARCH_REQUIREMENT_REGISTER.json)  
Conflict resolutions: [`RESEARCH_CONFLICT_RESOLUTION.md`](RESEARCH_CONFLICT_RESOLUTION.md)  
Gap matrix: [`REQUIREMENT_GAP_MATRIX.md`](REQUIREMENT_GAP_MATRIX.md)

## Topic Index — Phase 1 (DR01–DR26)

| ID | Topic | Key Advisory Finding | Decision | Target Mission(s) |
|---|---|---|---|---|
| DR01 | Executive Summary | ≤400 MB RSS target, compile-time `PaperOnlyProof`, projected ~$7.14/mo CI inside $12/mo Free pool | `ADAPT` | V6-03, V6-04, V6-30 |
| DR02 | Market Foundations (India) | UDiFF, Dec 2026 CAS, 6-tier NSE tick table, 2026 cost stack (₹307.22 delivery / ₹93.89 intraday on ₹1.3L; ₹38.19 / ₹11.15 on ₹10k) | `REQUIRES_VERIFICATION` | V6-05, V6-12 |
| DR03 | Market Microstructure | **Standalone DOM body unrendered** — referenced via Master Index only (no invented claims) | `REQUIRES_VERIFICATION` | V6-13, V6-14 |
| DR04 | Quantitative Math | MinBTL/DSR (`0.9375` @ N=100 vs `0.780` @ N=1000), dual statistical + economic gate | `ADOPT` | V6-16, V6-18 |
| DR05 | Strategy Families | 11 strategy families, 4-stage research evaluation | `ADAPT` | V6-15, V6-17 |
| DR06 | Auto-Rejection & Validation | 5-gate auto-rejection pipeline, Purged K-Fold/CPCV, single-touch Final Vault Holdout | `ADOPT` | V6-18 |
| DR07 | Hexagonal Monolith & OMS | 8-state OMS, `ShadowBookOverlay`, `RiskAverseQueueModel`, 6-stage risk, 0-paise FIFO ledger | `ADAPT` | V6-03, V6-06, V6-07, V6-08 |
| DR08 | AI Research System | **Standalone DOM body unrendered** — referenced via Master Index only (supplemented by DR30) | `REQUIRES_VERIFICATION` | V6-19, V6-20, V6-21 |
| DR09 | Open-Source Evaluation | **Standalone DOM body unrendered** — already independently verified in `reports/master/UPSTREAM_EVALUATION.md` (7/7) | `ADAPT` | V6-03, V6-29 |
| DR10 | UI/UX Architecture | 15 UI views, WCAG 2.1 AA, Okabe-Ito palette, `egui_table` / `egui_plot` deferred to M4 | `ADAPT` | V6-22..V6-28 |
| DR11 | Security & Resilience | STRIDE T1–T10, DPAPI, `WTS_SESSION_LOCK`, SQLite ≥3.51.3 (already 3.55.0) | `ADOPT` | V6-08, V6-09, V6-29 |
| DR12 | 8 GB RAM Budget | Bounded caches, no heavy sidecars during active session, memory headroom monitoring | `ADOPT` | V6-30 |
| DR13 | Cloud CI Economics | 2026 GitHub Free $12/mo pool, MinGW cross-compile evaluation, SLSA provenance | `ADAPT` | V6-04, V6-32 |
| DR14 | Verification Taxonomy | L1–L4 taxonomy, 11-tier testing pyramid | `ADOPT` | V6-04, V6-31 |
| DR15 | Gap Matrix (G1–G10) | Prior gap list baseline | `ADAPT` | V6-02 |
| DR16 | Roadmap (V5-00..V5-09) | Prior phased roadmap baseline | `ADAPT` | V6-04 |
| DR17 | 20-Week Curriculum | Free quantitative learning curriculum | `DEFER` | Post-V6 |
| DR18 | Reference Library | Curated papers and documentation links | `ADOPT` | V6-02 |
| DR19 | Modular Architecture | Strict Ports & Adapters boundaries, no circular deps | `ADOPT` | V6-03 |
| DR20 | 9 Plugin Axes | Trait-based extension points (compile-time first) | `ADAPT` | V6-03, V6-15, V6-20 |
| DR21 | Storage & Migrations | Schema migration safety (`rusqlite_migration` evaluation; existing schema v7 preserved) | `ADAPT` | V6-09 |
| DR22 | Dependency-Aware CI | Path-filtered and crate-targeted cloud CI | `ADOPT` | V6-04 |
| DR23 | Parallel Execution Waves | Exclusive file ownership per worker wave | `ADOPT` | V6-04 |
| DR24 | Contract Testing | Cross-module contract tests | `ADOPT` | V6-03, V6-31 |
| DR25 | Versioning Policy | SemVer + versioned event/snapshot schemas | `ADOPT` | V6-03 |
| DR26 | Documentation Topology | Single central index + machine-readable state | `ADOPT` | V6-04 |

## Topic Index — Phase 2 (DR27–DR36)

| ID | Topic | Key Advisory Finding | Decision | Target Mission(s) |
|---|---|---|---|---|
| DR27 | Indian Market Data | Upstox V3 ₹0 BYO-key candidate (verify terms); Zerodha restricts permanent DB/virtual trading; NSE L1 ₹23.90–24.40L/yr; SEBI Jul 2026 30-day lag | `REQUIRES_VERIFICATION` | V6-10, V6-11 |
| DR28 | Simulator Calibration | Dual-clock replay, Almgren-Chriss impact, Realistic/Conservative/Stress profiles, AlgoTest P90 111–293 ms, 2026 STT / 2027 BSE fees | `ADAPT` | V6-13, V6-14 |
| DR29 | Pure-Rust Research Lab | 10-stage lab, `PreRegistrationLedger`, DSR ≥0.95, PBO ≤0.25, Hansen Step-SPA p ≤0.05, Thresholdout, single-touch Holdout Vault | `ADAPT` | V6-17, V6-18, V6-19 |
| DR30 | Local/Cloud AI Research | Qwen3-1.7B `Q4_K_M` (~1.47 GB w/ `Q8_0` KV), Chronos-3-Tiny 49.5 MB ONNX, SQLite FTS5+`sqlite-vec` Hybrid RAG, `NumericFidelityGuard`, TideBench-6 | `ADAPT` | V6-20, V6-21 |
| DR31 | Formal Ledger Verification | I-1..I-8 invariants, `NaiveReferenceLedger`, `proptest-state-machine`, Kani, Stateright, `TideVopr` DST | `ADOPT` | V6-06, V6-07, V6-29 |
| DR32 | Maintainability & Extensions | Rust 2024/dep-guard, `UpcasterChain`, Tier A traits / Tier B post-V5.1 Wasmtime, concise `AGENTS.md` | `ADAPT` | V6-03, V6-04 |
| DR33 | Resilience & Recovery | SQLite WAL+`synchronous=FULL`, `VACUUM INTO`, OneDrive/UNC block, `QueryUnbiasedInterruptTime`, 10-mode FMEA, OOM eviction at `dwMemoryLoad ≥ 82%` | `ADOPT` | V6-08, V6-09, V6-31 |
| DR34 | Explainable AI (XAI) | SEBI Aug 2026 87.7% retail F&O loss study (`REQUIRES_VERIFICATION`), Miller/Liao Q-driven drawer, 50-dot Quantile Dotplots/HOPs, `PnlWaterfallBuilder`, zero gamification | `ADAPT` | V6-25, V6-27 |
| DR35 | Benchmarks & Win11 Headroom | W1–W8 workloads, Win11 26H2 ~3.5 GB free vs 25H2 ~2.3 GB free, $5.63/mo Linux-first CI projection | `ADAPT` | V6-04, V6-30 |
| DR36 | Competitive Matrix & ADRs | 3 ADRs, Milestones A–E / M1–M12 reconciliation | `ADAPT` | V6-04, V6-34 |

## Focused Deep-Research Areas (Section 8 A–I Coverage)

- **A. Indian market data** → DR02, DR27 (`REQUIRES_VERIFICATION` on official circulars, license terms, and fee schedules before adapter coding in V6-10).
- **B. Financial engineering** → DR02, DR07, DR31 (existing `core-types/src/fees.rs` + `oms/src/ledger.rs` already enforce exact `i64` paise arithmetic and legacy `5,000,600` oracle).
- **C. Simulation fidelity** → DR03 *(unrendered)*, DR07, DR28 (queue uncertainty, finite liquidity, Conservative/Baseline/Stress profiles).
- **D. Quantitative research** → DR04, DR05, DR06, DR29 (DSR, PBO, Hansen Step-SPA, Purged K-Fold/CPCV, Thresholdout, single-touch Holdout).
- **E. Autonomous AI research** → DR08 *(unrendered)*, DR29, DR30 (Tier 0 deterministic templates default, optional Tier 1 `≤1.7B Q4_K_M` gated by `dwMemoryLoad < 82%`, `NumericFidelityGuard`).
- **F. Software architecture** → DR07, DR19, DR20, DR21, DR24, DR25, DR32 (strict 5-layer DAG enforced by `scripts/check-arch-dag.py`).
- **G. UI/UX and accessibility** → DR10, DR34 + owner's supplied `stitch_autonomous_trading_ui_system (4).zip` (see `docs/ui/`).
- **H. Security and resilience** → DR11, DR31, DR33 (STRIDE, SQLite `3.55.0`, OneDrive/UNC guard, `WTS_SESSION_LOCK`, emergency latch).
- **I. Performance and cloud efficiency** → DR01, DR12, DR13, DR22, DR35 (measured release `perf_bench` p99 `470 µs` on synthetic workload; ~$1.37 of $12/mo Free pool used across Wave 4–5).
