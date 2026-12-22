# Architecture Dependency Graph — Tide V6

**Date:** 2026-12-22
**Program:** V6-03
**Enforced by:** [`scripts/check-arch-dag.py`](../../scripts/check-arch-dag.py) (parses all 9 `desktop/src/*/Cargo.toml` manifests)

---

## 1. Verified 5-Layer Desktop Crate DAG

All arrows point **downward** (dependent → dependency). Cycles and same-layer or upward edges are strictly forbidden.

```mermaid
flowchart TD
    subgraph L4["L4 — Presentation Shell"]
        UI["desktop-ui (eframe/egui 0.36.2)"]
    end

    subgraph L3["L3 — Application Service & Auth"]
        APP["hft-app (ControlService, argon2, CLI)"]
    end

    subgraph L2["L2 — Authoritative Trading Core"]
        OMS["oms (sole ledger & order owner)"]
    end

    subgraph L1["L1 — Domain Engines & Persistence"]
        EJ["event-journal (SQLite 3.55.0, schema v7)"]
        RE["risk-engine"]
        SIM["simulator"]
        MD["market-data"]
    end

    subgraph L0["L0 — Primitives & Isolated FFI"]
        CT["core-types (i64 paise, FeePolicy)"]
        SL["session-lock (sole unsafe FFI: platform.rs)"]
    end

    subgraph EXT["Standalone Sibling Modules"]
        LAB["lab (tide-lab oracle)"]
        PYAG["agents/ (Python evaluator)"]
        FEED["feed/ (read-only Python capture)"]
    end

    UI --> APP
    UI --> CT
    UI --> SL
    UI --> LAB

    APP --> OMS
    APP --> EJ
    APP --> RE
    APP --> SIM
    APP --> MD
    APP --> CT
    APP --> SL

    OMS --> EJ
    OMS --> RE
    OMS --> SIM
    OMS --> MD
    OMS --> CT

    EJ --> CT
    RE --> CT
    SIM --> CT
    MD --> CT

    PYAG -.->|"invokes agents.exe"| LAB
```

---

## 2. Strictly Forbidden Edges & Invariants

| Rule | Checked By | Enforcement |
|---|---|---|
| No circular dependencies among the 9 crates | `scripts/check-arch-dag.py` (`CYCLE`) | Fails exit code `2` |
| No same-layer or upward dependencies (`L_dep >= L_src`) | `scripts/check-arch-dag.py` (`LAYER_VIOLATION`) | Fails exit code `2` |
| `desktop-ui` must **NOT** depend directly on `oms`, `event-journal`, `risk-engine`, `market-data`, or `simulator` | `scripts/check-arch-dag.py` (`FORBIDDEN_UI_EDGE`) | Fails exit code `2` |
| `#![forbid(unsafe_code)]` required on all 8 app crate roots (`core-types`, `event-journal`, `risk-engine`, `simulator`, `market-data`, `oms`, `hft-app`, `desktop-ui`) | `scripts/check-arch-dag.py` (`MISSING_FORBID_UNSAFE`) | Fails exit code `2` |
| `unsafe` token confined strictly to `desktop/src/session-lock/src/platform.rs` | `scripts/check-arch-dag.py` (`DISALLOWED_UNSAFE`) | Fails exit code `2` |
| No `live_trading_enabled = true` outside `#[cfg(test)]` | `scripts/check-arch-dag.py` (`LIVE_TRADING_TRUE`) | Fails exit code `2` |

## 3. Running Locally (Zero Cargo)

```powershell
python scripts/check-arch-dag.py
```

Outputs a structured JSON summary including `crates_checked`, `layers`, `graph`, `cycles`, `forbid_unsafe_roots_checked`, `disallowed_unsafe_hits`, and `violations`.
