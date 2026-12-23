# DR96–DR105 Reconciliation (`V6-AUDIT-00`)

- **Source file:** `E:\Tide-Workspace\Research\Tide-V6-DR96-DR105.txt` (`161,931` bytes, `SHA-256: 46283d72f59026d5b195c149edc3e871a9002af737b08f505eb7265d99b74fb9`) — exact match.
- **Baseline:** 47 approved baseline missions (`V6-00`–`V6-46`); `V6-47`–`V6-52` remain deferred. Zero duplicate missions created or activated.
- **Main revision:** `b0adc7a01bb1ef307c8bd3cf6acfb053da562532` (after PR #30 `V6-13` merge).

## DR96–DR105 Crosswalk

| Research | Existing Baseline Owners | Key Delta / Requirement | Disposition |
|---|---|---|---|
| **DR96** Market data | `V6-10, V6-11, V6-12, V6-39` | Upstox v3 personal-use terms vs. Zerodha ToS restrictions; UDiFF `TradDt` holiday-200 & BSE `SC_TYPE == 'Q'` filters | `ADAPT_INTO_EXISTING_BASELINE` (provider activation deferred) |
| **DR97** Simulator | `V6-13, V6-14, V6-35, V6-36, V6-43` | `FidelityTier` (`OHLCV/L1/L2/L3`), L2 queue (`RiskAdverse`/`ProbQueueLinear`), 3 stress profiles (`Baseline/Conservative/Stressed`), overnight gap stops, Dec 7, 2026 CAS vs. 15:00–15:30 VWAP expiry | `NEXT_IMPLEMENTATION_V6_14` (V6-13 merged via PR #30) |
| **DR98** Accounting | `V6-05, V6-06, V6-07, V6-09, V6-35` | `NSE/FATAX/73524` (Apr 1, 2026 F&O STT), `NSE/FA/73061` (Mar 1, 2026 txn/IPFT), BSE `20261217-21`/`22` (Jan 1, 2027), Oracles O1–O6 (`O6`: cash `42,971,711`, inv `1,833,350`, fees `28,239`, gross realized loss `5,666,700`) | `ADDITIONAL_CRITERIA_V6_35` (keep separate from legacy `5,000,600` & lab `-2,533`) |
| **DR99** Architecture | `V6-02, V6-03, V6-29` | 9-crate monolith preserved (26 responsibilities mapped into internal modules); Rust single-writer SQLite ownership | `ALREADY_ALIGNED` (verified by `check-arch-dag.py`) |
| **DR100** AI | `V6-20, V6-21, V6-42` | Zero-AI Mode A default, cloud free tiers, optional `<=4B` local `llama.cpp`, numeric verification, compile-time execution isolation | `DEFERRED_TO_OWNING_MISSIONS` |
| **DR101** Quant validation | `V6-16, V6-17, V6-18, V6-44` | PIT ISIN universe, `announce_date` lag, DuckDB/Polars, configurable DSR/CPCV/PBO/drift (policy thresholds, not universal guarantees) | `DEFERRED_TO_OWNING_MISSIONS` |
| **DR102** Security & testing | `V6-04, V6-29, V6-31, V6-33, V6-37` | 5-layer gates, `cargo-deny`, `zizmor`, `gitleaks >= 8.30.1`, Windows Credential Manager, OS-process crash tests | `PARTIAL_ACTIVE` (`V6-13` OS-restart merged; CI hardening under `V6-04/V6-29`) |
| **DR103** Agent tooling | `V6-01, V6-04, V6-29` | Lean set: `rtk`, `superpowers`, read-only `github-mcp-server`, selective EGM; reject `context-mode`/`claude-mem` | `ADOPTED_IN_AGENTS_MD` |
| **DR104** Desktop UI | `V6-22..V6-28, V6-30, V6-33, V6-45` | `eframe` `wgpu`+`glow` fallback, `OHLC`/`MinMaxLTTB`, virtualized tables, serialized `egui_kittest` | `DEFERRED_TO_OWNING_MISSIONS` (`V6-33` remains `NOT_RUN`) |
| **DR105** Maintainability | `V6-09, V6-32, V6-34, V6-46` | `rusqlite_migration`, `VACUUM INTO`, MADR 4.0 ADRs, `cargo-auditable`/`cargo-dist`, SLSA attestations | `DEFERRED_TO_OWNING_MISSIONS` |

## Provisional Missions Disposition (`V6-AUDIT-00`, `V6-53`–`V6-62`)
All 11 provisional IDs are mapped onto the existing 47-mission baseline (`V6-00`–`V6-46`) without activating duplicate baseline missions — see `docs/v6/DEVELOPMENT_MISSION_BACKLOG.json` → `deferred_proposals.provisional_dr96_dr105_dispositions`.

## Security Delta (Verified against `desktop/Cargo.lock` `03109aca...` & `audit-report.json`)
- **`chrono` (`RUSTSEC-2026-0543`):** **ABSENT** from `Cargo.lock` — no migration needed.
- **`ws_stream_tungstenite` / `tungstenite` (`RUSTSEC-2026-0694`):** **ABSENT** from `Cargo.lock`.
- **`tokio` (`CVE-2026-115567` / `RUSTSEC-2026-0384`):** Resolved version is **`1.54.1` (patched)** AND **`target_resolved: false`** on `x86_64-pc-windows-gnu`.
- **`gitleaks` (`CVE-2026-63728`, `< 8.30.1`):** Local installed binary is **`8.30.1` (patched)**.
- **Existing 4 off-target RustSec/OSV advisories:** `ttf-parser 0.25.1`, `zvariant 5.15.1`, `zbus_names 4.3.5`, `zvariant_derive 5.15.1` (`unmaintained`, `target_resolved: false`, **`0` target-resolved findings**).
- **Baselines retained:** Gitleaks `2` confirmed SHA-256 receipt false positives; Zizmor `19` baseline workflow findings (routed to CI hardening mission `V6-04/V6-29`).

## Repository Shortlist Reconciliation (V6-14 Focus)
| Repository | License | Maintenance | V6-14 Disposition | Notes |
|---|---|---|---|---|
| `nkaz001/hftbacktest` | MIT | Active (rust-v0.9.4 / py-v2.4.4) | **REFERENCE (port concepts)** | Clean L2 `RiskAdverse` / `ProbQueue` cancel attribution & dual-clock latency math implemented natively in zero-dep Rust (`simulator/src/calibration.rs`). |
| `nautechsystems/nautilus_trader` | LGPL-3.0 | Very active (1.231 / 2.0rc) | **REFERENCE ONLY (do not embed)** | LGPL-3.0 linking constraints & heavy VS2022+Clang build exceed 8 GB baseline; used for backtest-to-paper parity design concepts. |
| `QuantConnect/Lean` | Apache-2.0 | Very active | **REJECT ADOPTION (concepts only)** | C#/.NET runtime incompatible with Tide's Rust + 8 GB Windows target. |
| AI / DB / UI / Quant crates (`jiff`, `rusqlite_migration`, `turmoil`, `kittest`, `egui_crates`, `skfolio`, `river`, `sqlite-vec`, `pydantic-ai`, `llama.cpp`) | MIT/Apache/BSD | Active | **DEFER TO OWNING MISSIONS** | Evaluated under `V6-09/20/22..28/39/42/44` when those gaps are scheduled; zero deps added now. |
