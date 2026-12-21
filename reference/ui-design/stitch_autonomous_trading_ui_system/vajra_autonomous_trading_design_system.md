---
name: "Vajra Autonomous Trading — Design System"
description: "Minimalist, high-contrast dark-graphite and optional light design system for an autonomous Indian market trading desktop application."
---

## Overview

Vajra combines the calm clarity of a modern personal banking application with the precision of an institutional trading workstation. The interface conceals algorithmic, market-microstructure, and execution complexity behind plain-English explanations while keeping capital exposure, net returns after all costs, and risk limits unmistakably visible.

- **Default Theme Polarity:** Dark graphite (`dark:` mode default on `<html>`), with full parity in an optional light theme.
- **Visual Direction:** Flat tonal layering with crisp 1px borders, generous whitespace, and large tabular financial numerals. Zero glassmorphism, zero backdrop blur, zero decorative gradients, and zero unnecessary animations.
- **Accessibility:** Never rely on color alone to communicate profit, loss, warnings, or system state—always pair semantic color with an icon, sign prefix (`+`/`-`), or text label.

## Colors

Neutral graphite surfaces form the quiet canvas so financial numbers and system states read at a glance.

- **Green (`success`):** Reserved strictly for positive net returns, profitable trades, and verified healthy connections.
- **Red (`error`):** Reserved strictly for financial losses, breached limits, critical failures, and the Emergency Stop control.
- **Amber (`warning`):** Reserved strictly for cautions, simulation mode indicators, stale data, and approaching risk thresholds.
- **Blue (`primary`):** Reserved for AI intelligence, autonomous system activity, and primary non-destructive actions.

```yaml
colors:
  light:
    primary: "#004AC6"
    on-primary: "#FFFFFF"
    primary-container: "#DBE1FF"
    on-primary-container: "#00174B"
    secondary: "#495C95"
    on-secondary: "#FFFFFF"
    secondary-container: "#EEF0FF"
    on-secondary-container: "#182D63"
    success: "#0F6B3A"
    on-success: "#FFFFFF"
    success-container: "#D3F4DF"
    on-success-container: "#063B1E"
    warning: "#8C5200"
    on-warning: "#FFFFFF"
    warning-container: "#FFEBCC"
    on-warning-container: "#4A2A00"
    error: "#BA1A1A"
    on-error: "#FFFFFF"
    error-container: "#FFDAD6"
    on-error-container: "#410002"
    background: "#F5F6FA"
    on-background: "#191B23"
    surface: "#F5F6FA"
    surface-container-lowest: "#FFFFFF"
    surface-container-low: "#EEF0F6"
    surface-container: "#E6E8F0"
    surface-container-high: "#DDE0EA"
    surface-container-highest: "#D4D7E2"
    on-surface: "#191B23"
    on-surface-variant: "#434655"
    outline: "#737686"
    outline-variant: "#C3C6D7"
  dark:
    primary: "#B4C5FF"
    on-primary: "#002A78"
    primary-container: "#1E3A8A"
    on-primary-container: "#DBE1FF"
    secondary: "#96A9E7"
    on-secondary: "#182D63"
    secondary-container: "#243054"
    on-secondary-container: "#DBE1FF"
    success: "#4ADE80"
    on-success: "#052E16"
    success-container: "#113822"
    on-success-container: "#BBF7D0"
    warning: "#FBBF24"
    on-warning: "#3B2000"
    warning-container: "#3B2809"
    on-warning-container: "#FDE68A"
    error: "#F87171"
    on-error: "#450A0A"
    error-container: "#4C1618"
    on-error-container: "#FECACA"
    background: "#11131B"
    on-background: "#E1E2ED"
    surface: "#11131B"
    surface-container-lowest: "#0C0E16"
    surface-container-low: "#191B23"
    surface-container: "#1D1F27"
    surface-container-high: "#282A32"
    surface-container-highest: "#32343D"
    on-surface: "#E1E2ED"
    on-surface-variant: "#B6B9C9"
    outline: "#8D90A0"
    outline-variant: "#323542"
```

## Typography

**Mona Sans** anchors large financial balances and section headings with clean grotesque geometry. **Commissioner** handles all plain-English explanations, labels, and tables with open counters for effortless scanning. **Fragment Mono** renders order IDs, timestamps, API key masks, and exact decimal figures. All financial numbers, percentages, and table figures use `tabular-nums`.

```yaml
typography:
  display-lg:
    fontFamily: "Mona Sans"
    fontSize: 44px
    fontWeight: 600
    lineHeight: 52px
    letterSpacing: -0.75px
  display-lg-mobile:
    fontFamily: "Mona Sans"
    fontSize: 32px
    fontWeight: 600
    lineHeight: 40px
    letterSpacing: -0.5px
  display-md:
    fontFamily: "Mona Sans"
    fontSize: 36px
    fontWeight: 600
    lineHeight: 44px
    letterSpacing: -0.5px
  display-md-mobile:
    fontFamily: "Mona Sans"
    fontSize: 28px
    fontWeight: 600
    lineHeight: 36px
    letterSpacing: -0.25px
  headline-lg:
    fontFamily: "Mona Sans"
    fontSize: 28px
    fontWeight: 600
    lineHeight: 36px
    letterSpacing: -0.25px
  headline-md:
    fontFamily: "Mona Sans"
    fontSize: 22px
    fontWeight: 600
    lineHeight: 28px
    letterSpacing: -0.15px
  headline-sm:
    fontFamily: "Mona Sans"
    fontSize: 18px
    fontWeight: 600
    lineHeight: 24px
    letterSpacing: 0px
  title-lg:
    fontFamily: "Commissioner"
    fontSize: 18px
    fontWeight: 600
    lineHeight: 24px
    letterSpacing: 0px
  title-md:
    fontFamily: "Commissioner"
    fontSize: 16px
    fontWeight: 600
    lineHeight: 22px
    letterSpacing: 0px
  title-sm:
    fontFamily: "Commissioner"
    fontSize: 14px
    fontWeight: 600
    lineHeight: 20px
    letterSpacing: 0.1px
  body-lg:
    fontFamily: "Commissioner"
    fontSize: 16px
    fontWeight: 400
    lineHeight: 24px
    letterSpacing: 0px
  body-md:
    fontFamily: "Commissioner"
    fontSize: 14px
    fontWeight: 400
    lineHeight: 20px
    letterSpacing: 0px
  body-sm:
    fontFamily: "Commissioner"
    fontSize: 12px
    fontWeight: 400
    lineHeight: 18px
    letterSpacing: 0.1px
  label-lg:
    fontFamily: "Commissioner"
    fontSize: 14px
    fontWeight: 500
    lineHeight: 20px
    letterSpacing: 0.1px
  label-md:
    fontFamily: "Commissioner"
    fontSize: 12px
    fontWeight: 500
    lineHeight: 16px
    letterSpacing: 0.2px
  label-sm:
    fontFamily: "Commissioner"
    fontSize: 11px
    fontWeight: 500
    lineHeight: 14px
    letterSpacing: 0.3px
  mono-md:
    fontFamily: "Fragment Mono"
    fontSize: 13px
    fontWeight: 400
    lineHeight: 18px
    letterSpacing: 0px
  mono-sm:
    fontFamily: "Fragment Mono"
    fontSize: 11px
    fontWeight: 400
    lineHeight: 16px
    letterSpacing: 0px
```

## Layout & Spacing

Desktop-first application shell with a persistent 240px left navigation sidebar, a 64px top status bar (housing Trading Mode, Market Status, Broker Connectivity, and the always-accessible **Emergency Stop** button), and a fluid 12-column content canvas (`max-w-[1440px]`). Built on a strict 4px/8px grid so all cards, tables, and metric rows align cleanly without visual jitter.

```yaml
spacing:
  gutter-xs: 4px
  gutter-sm: 8px
  gutter-md: 16px
  gutter-lg: 24px
  gutter-xl: 32px
  section: 32px
  page-margin: 24px
```

## Elevation & Depth

Hierarchy is established exclusively through **tonal surface steps** (`surface` → `surface-container-low` → `surface-container` → `surface-container-high`) paired with **1px low-contrast outlines** (`outline-variant`). Drop shadows, neon glows, and backdrop blurs are strictly prohibited to maximize rendering performance on 8 GB RAM Windows 11 desktops and maintain calm readability.

### Windows 11 Desktop (8 GB RAM) Implementation Guidance
- **Offline-First Local Assets:** Production desktop builds must bundle CSS, minimal local font subsets, and icon sprites locally (no runtime CDN dependencies).
- **Bounded Data & Virtualization:** Downsample charts, virtualize long transaction/audit tables, and cap in-memory ring buffers. Target UI memory (`< 180 MB`) and batch intervals (`500 ms`–`1000 ms`) are design budgets, not verified benchmarks.
- **Event-Driven Updates:** Update only changed DOM regions via shared state subscriptions rather than polling or full-tree re-renders.

## Shapes

Restrained, utilitarian corner radii keep the interface crisp like a financial ledger while remaining approachable.

```yaml
rounded:
  sm: 4px
  DEFAULT: 8px
  md: 10px
  lg: 12px
  xl: 16px
  full: 9999px
```

## Motion & Micro-interaction

Motion is minimal and strictly functional—instantaneous state feedback on buttons and toggles (`100ms`), with zero looping animations, zero decorative transitions, and zero layout-shifting motion.

```yaml
motion:
  state-change:
    duration: 100ms
    delay: 0ms
    timingFunction: ease-out
  surface-enter:
    duration: 150ms
    delay: 0ms
    timingFunction: cubic-bezier(0.2, 0, 0, 1)
```

## Voice & Content Strategy

- **Tone of Voice:** Calm, transparent, and plain-spoken. Explain what the system is doing in everyday language without finance or programming jargon (e.g., "Waiting for a low-risk price gap on NSE Nifty 50 stocks" instead of "HFT mean-reversion alpha signal below threshold").
- **Financial Transparency:** Always show net profit or loss **after** brokerage, STT, exchange fees, and GST. Never promise future profits or claim stop-loss orders guarantee loss prevention.
- **Explicit Uncertainty:** If market data, broker connectivity, or a balance is unavailable, display `"Unavailable"` or `"Pending reconciliation"`—never fabricate or interpolate a figure, and never display green healthy indicators when state is unknown or degraded.
- **Formatting:** Indian Rupee (`₹`) with Indian numbering commas (`₹12,50,000.00`) and IST timestamps (`14:32:08 IST`).
- **Keyboard & Screen-Reader Accessibility:** All interactive controls require visible `focus-visible` outlines, explicit `<label>` associations, `aria-live` status announcements, and `Escape` key dismissal for non-critical dialogs.

## Components

Component implementations live as individual HTML sticker sheet files in
`components/`. Each file contains the canonical, styled HTML components with
`<!-- COMPONENT: name -->` comment markers. Read each file before use.

- **Badge** → `@components/badge.html` — `badge-numeric`, `badge-dot`
- **Banner** → `@components/banner.html` — `banner-info`, `banner-with-action`, `banner-dismissible`
- **Button** → `@components/button.html` — `button-primary`, `button-icon`, `button-with-icon`
- **Card** → `@components/card.html` — `card-elevated`, `card-action`, `card-interactive`, `card-interactive-2`
- **Table** → `@components/table.html` — `table-standard`, `table-interactive`, `table-selectable`
