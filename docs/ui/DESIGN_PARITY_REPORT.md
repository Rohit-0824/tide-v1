# Design Parity Report — Tide V6

**Date:** 2026-12-22
**Reference Archive:** `stitch_autonomous_trading_ui_system (4).zip` (SHA-256 `19f2d48e09cd271dcaa478e95ce04497c883b74b949ec4ab51402a9d6a54fa2d`)  
**Current Implementation:** `desktop/src/desktop-ui/` (`eframe/egui 0.36.2`, cloud-verified run `51023521094`)

---

## 1. Overall Assessment

- **Design System & Token Fidelity:** **`HIGH`** — `theme.rs` implements complete Dark & Light `DesignTokens`, spacing scale (`4–32 px`), radii (`4–16 px`), typography scale (`11–44 px`), `240 px` sidebar, `64 px` top bar, and `790 px` responsive breakpoint matching `DESIGN_CONTRACT.md`.
- **Screen Coverage:** **`8 / 9`** reference HTML screens have implemented `render_*` entry points in `screens.rs`; **1** screen (`AI Intelligence`) is intentionally deferred to V6-20/V6-21/V6-27 because no grounded AI provider exists yet.
- **Visual Comparison Status:** **`SOURCE_ONLY_PENDING_NATIVE`** — No native Windows screenshots exist yet because heavyweight rendering runs only on native hardware or owner acceptance; **do not claim pixel parity** until native screenshots are compared side-by-side against the 9 HTML reference files.

---

## 2. Documented Deviations (For Owner Review)

| Screen / Element | Reference HTML | Tide Implementation | Reason |
|---|---|---|---|
| **Live Trading Authorization** | Mock HTML includes authorization flow UI | Locked permanently to `LIVE TRADING UNAVAILABLE` (`SIMULATION_ONLY`) | Non-negotiable paper-only requirement; no live broker order execution permitted. |
| **Hardcoded demonstration numbers** | HTML mocks display illustrative currency/return figures | Replaced with authoritative `Option<Money>` / `Option<Price>` (`None` → `"Unavailable"`) | Never display invented financial values or unverified return claims. |
| **Missing unbundled assets** | Design `.md` docs mention `assets/js/` and `components/*.html` | Not present in supplied ZIP (`21` entries only) | Implemented natively in Rust `eframe/egui` components under `src/components/`. |
| **AI Intelligence** | Mock HTML screen present | Deferred to V6-27 (`PLANNED`) | Requires V6-20 `LlmProviderPort` (Tier 0 templates default) + `NumericFidelityGuard` first so it never hallucinates financial metrics. |
| **Framework** | HTML/CSS prototypes | Native Rust `eframe/egui 0.36.2` | Preserves lightweight standalone Windows binary (`0` extra MinGW DLLs, 8 GB RAM baseline) per Section 11. |

---

## 3. Next Steps to Close Parity

1. Capture native Windows screenshots of `0.1.0-rc1` across Dark/Light modes and `<790 px` / `≥1280 px` widths (owner acceptance).
2. Execute V6-23..V6-28 slices for interactive charts (`egui_plot`), depth ladder, gross-to-net fee waterfall, guided `First-Time Setup`, WCAG 2.1 AA contrast audit, and grounded AI explanation drawer.
