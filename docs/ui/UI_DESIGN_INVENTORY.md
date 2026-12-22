# UI Design Inventory — Tide V6

**Date:** 2026-12-22
**Program:** Mandatory UI/UX Integration (V6-22)

---

## 1. Original Supplied Archive (Preserved Unchanged)

| Property | Value |
|---|---|
| **Archive filename** | `stitch_autonomous_trading_ui_system (4).zip` *(referenced as `(4)(1).zip` in task prompt; identical file)* |
| **Preserved locations** | `E:\Tide-Workspace\design refrencr\stitch_autonomous_trading_ui_system (4).zip`, `E:\Tide-Workspace\Tide\reference\ui-design\`, and `C:\Users\syroh\Downloads\stitch_autonomous_trading_ui_system (4).zip` (all 3 byte-identical; no `(4)(1).zip` file exists locally) |
| **Size** | `196,568` bytes |
| **SHA-256** | `19f2d48e09cd271dcaa478e95ce04497c883b74b949ec4ab51402a9d6a54fa2d` |
| **Zip entries** | `21` total (`10` directories, `9` HTML screens, `2` Markdown design specs) |
| **Extracted reference copy** | `reference/ui-design/stitch_autonomous_trading_ui_system/` (version-controlled in repo; Git CRLF checkout produces slightly larger byte counts than raw LF ZIP entries below) |

---

## 2. Complete File Inventory

| Relative Path | ZIP Bytes (LF) | Repo Checkout Bytes (CRLF) | Repo SHA-256 (12) | Original LF SHA-256 (12) | Asset Type |
|---|---:|---:|---|---|---|
| `home_vajra_autonomous_trading/code.html` | `120,152` | `122,247` | `01449526c0b4` | `3ee657010ce1` | Reference screen HTML |
| `returns_vajra_autonomous_trading/code.html` | `105,723` | `107,646` | `004dba75f2a2` | `a9c056b8ff69` | Reference screen HTML |
| `ai_intelligence_vajra_autonomous_trading/code.html` | `93,210` | `94,998` | `62906dbc011f` | `ee3092e6a610` | Reference screen HTML |
| `safety_vajra_autonomous_trading/code.html` | `99,323` | `101,176` | `daf6abc80eb5` | `0ff87cec5d52` | Reference screen HTML |
| `settings_vajra_autonomous_trading/code.html` | `90,357` | `92,123` | `59ffc0ba984b` | `fa4e303d61a3` | Reference screen HTML |
| `first_time_setup_vajra_autonomous_trading/code.html` | `106,489` | `108,536` | `1a6fd8a97900` | `55f2d45476ac` | Reference screen HTML |
| `live_trading_authorization_vajra_autonomous_trading/code.html` | `92,023` | `93,849` | `b0fc02419527` | `6cb3fa1baf86` | Reference screen HTML *(permanently locked in Tide)* |
| `emergency_stop_recovery_vajra_autonomous_trading/code.html` | `93,360` | `95,238` | `16d1de5e7372` | `59aaefc5dba2` | Reference screen HTML |
| `advanced_mode_vajra_autonomous_trading/code.html` | `92,356` | `94,161` | `14accbcc761f` | `704f2b2be761` | Reference screen HTML |
| `vajra_autonomous_trading_design_system.md` | `10,520` | `10,801` | `dba6e5b08dbf` | `37392371c35b` | Design system specification |
| `v2_state_matrix_desktop_performance_architecture.md` | `6,337` | `6,397` | `ce45919a0d84` | `68d66acd0a5e` | State matrix & desktop perf spec |

---

## 3. Disclosed Missing / Unbundled References

The two Markdown specs (`vajra_autonomous_trading_design_system.md` and `v2_state_matrix_desktop_performance_architecture.md`) reference external `assets/js/` scripts and `components/*.html` partials, as well as standalone screenshot images. **None of those files are present inside `stitch_autonomous_trading_ui_system (4).zip`.** Only the `9` self-contained `code.html` files and `2` Markdown specs exist in the archive (verified via ZipFile entry listing = `21`). Existing companion contract: `reference/ui-design/DESIGN_CONTRACT.md`.
