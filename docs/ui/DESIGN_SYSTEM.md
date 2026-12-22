# Design System — Tide V6

**Date:** 2026-12-22
**Source of Truth in Code:** [`desktop/src/desktop-ui/src/theme.rs`](../../desktop/src/desktop-ui/src/theme.rs)  
**Visual Reference:** `reference/ui-design/stitch_autonomous_trading_ui_system/vajra_autonomous_trading_design_system.md` + `DESIGN_CONTRACT.md`

---

## 1. Layout & Spacing Tokens

| Token Constant | Value (px) | Usage |
|---|---:|---|
| `SIDEBAR_WIDTH` | `240.0` | Fixed primary navigation sidebar |
| `TOP_BAR_HEIGHT` | `64.0` | Top status & `SIMULATION_ONLY` / emergency bar |
| `PAGE_MARGIN` | `24.0` | Outer content margin |
| `CONTENT_MAX_WIDTH` | `1440.0` | Centered workstation max width |
| Responsive break | `790.0` | Stack summary cards vertically below `790 px`; two equal columns at/above `790 px` |
| `SPACING_XS` / `SM` / `MD` / `LG` / `XL` | `4` / `8` / `16` / `24` / `32` | Consistent spacing grid |
| `RADIUS_SM` / `DEFAULT` / `MD` / `LG` / `XL` | `4` / `8` / `10` / `12` / `16` | Corner radii |

---

## 2. Typography Scale

| Constant | Size (pt/px) | Role |
|---|---:|---|
| `TYPE_DISPLAY_LG` | `44.0` | Hero metric display |
| `TYPE_HEADLINE_LG` | `28.0` | Primary page heading |
| `TYPE_HEADLINE_MD` | `22.0` | Section title / top bar |
| `TYPE_HEADLINE_SM` | `18.0` | Card heading |
| `TYPE_TITLE_MD` | `16.0` | Panel subtitle |
| `TYPE_BODY_MD` | `14.0` | Default body text |
| `TYPE_BODY_SM` | `12.0` | Secondary metadata & badges |
| `TYPE_LABEL_SM` | `11.0` | Compact table/axis labels |
| `TYPE_MONO_MD` | `13.0` | Tabular financial values, prices, quantities, IDs |

---

## 3. Color Tokens (`DesignTokens`: Dark Default & Light)

| Token | Dark Mode (`DARK_TOKENS`) | Light Mode (`LIGHT_TOKENS`) |
|---|---|---|
| `primary` / `on_primary` | `#B4C5FF` / `#002A78` | `#004AC6` / `#FFFFFF` |
| `primary_container` / `on` | `#1E3A8A` / `#DBE1FF` | `#DBE1FF` / `#00174B` |
| `secondary` / `on_secondary` | `#96A9E7` / `#182D63` | `#495C95` / `#FFFFFF` |
| `secondary_container` / `on` | `#243054` / `#DBE1FF` | `#EEF0FF` / `#182D63` |
| `success` / `on_success` | `#4ADE80` / `#052E16` | `#0F6B3A` / `#FFFFFF` |
| `success_container` / `on` | `#113822` / `#BBF7D0` | `#D3F4DF` / `#063B1E` |
| `warning` / `on_warning` | `#FBBF24` / `#3B2000` | `#8C5200` / `#FFFFFF` |
| `warning_container` / `on` | `#3B2809` / `#FDE68A` | `#FFEBCC` / `#4A2A00` |
| `error` / `on_error` | `#F87171` / `#450A0A` | `#BA1A1A` / `#FFFFFF` |
| `error_container` / `on` | `#4C1618` / `#FECACA` | `#FFDAD6` / `#410002` |
| `background` / `on_background` | `#11131B` / `#E1E2ED` | `#F5F6FA` / `#191B23` |
| `surface` | `#11131B` | `#F5F6FA` |
| `surface_container_lowest` | `#0C0E16` | `#FFFFFF` |
| `surface_container_low` | `#191B23` | `#EEF0F6` |
| `surface_container` | `#1D1F27` | `#E6E8F0` |
| `surface_container_high` | `#282A32` | `#DDE0EA` |
| `surface_container_highest` | `#32343D` | `#D4D7E2` |
| `on_surface` / `on_surface_variant` | `#E1E2ED` / `#B6B9C9` | `#191B23` / `#434655` |
| `outline` / `outline_variant` | `#8D90A0` / `#323542` | `#737686` / `#C3C6D7` |

---

## 4. Accessibility & Financial Integrity Rules (DR10, DR34)

- **WCAG 2.1 AA target:** Minimum `4.5:1` contrast for normal text and `3:1` for large text/controls (formal contrast audit scheduled in V6-28).
- **Colorblind safety:** Never encode profit/loss or risk state by red/green hue alone — always pair with sign (`+`/`-`), text status (`OK`, `LOCKED`, `ERROR`, `UNAVAILABLE`), or icon/shape; reserve Okabe-Ito palette for multi-series charts (V6-24/V6-27).
- **No fabricated values:** Missing or unavailable `Option<Money>` / `Option<Price>` values always render `"Unavailable"`, never `₹0.00`.
- **No gamification:** Zero confetti, streak badges, or promotional return projections.
- **Persistent safety bar:** `SIMULATION_ONLY` badge and `Emergency Stop` control stay visible across every primary view.
