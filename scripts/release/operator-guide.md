# Tide V5 Operator Guide (Paper-Trading Only)

> **Classification:** `SIMULATION_ONLY` — Tide is a standalone Windows 10/11 local paper-trading and deterministic replay application. Live trading, real-money order routing, and broker order placement are disabled in every mode, binary, and configuration.

## 1. Installation & Integrity Verification

Tide installs per-user into `%LOCALAPPDATA%\Programs\Tide\versions\<version>` and stores local account/journal data under `%APPDATA%\Tide` (desktop configuration: `%APPDATA%\Tide\tide-desktop.json`).

1. **Verify Authenticode signature:** `Install-Tide.ps1` enforces `Get-AuthenticodeSignature` (`Status -eq 'Valid'`) before staging or installing. Unsigned or tampered installers refuse to run.
2. **Verify payload manifest:** `Install-Tide.ps1` checks the SHA-256 of `payload-manifest.json` and every bundled file (`desktop-ui.exe`, `hft-app.exe`, `Cargo.lock`, `operator-guide.md`, `test-log.txt`), and rejects paths containing reparse points.
3. **Clean first-time install:**
   ```powershell
   .\Install-Tide.ps1
   ```
   This stages and verifies the release under `%LOCALAPPDATA%\Programs\Tide\versions\<version>` and creates the Start Menu shortcut `Tide.lnk`.

## 2. Shared GUI & CLI Configuration

- **Desktop GUI (`desktop-ui.exe`):** Reads `%APPDATA%\Tide\tide-desktop.json` (or `TIDE_DESKTOP_CONFIG` when set) and resolves journal/data paths relative to the config directory.
- **CLI (`hft-app.exe`):**
  - Use `--desktop-config <path>` (e.g. `%APPDATA%\Tide\tide-desktop.json`) to operate on the exact same account and config-relative paths as the GUI.
  - Legacy `--config <path>` retains working-directory-relative path resolution. `--desktop-config` and `--config` are mutually exclusive.

## 3. Backup-Based Upgrade & Rollback

Never overwrite an existing version directory or migrate an operational database in place without a verified backup.

1. **Stage the new release without modifying shortcuts or data:**
   ```powershell
   .\Install-Tide.ps1 -StageOnly
   ```
2. **Back up the current journal before switching:** Use the authenticated Tide backup workflow (SQLite online backup API) to write a consistent snapshot to a new `.sqlite` file, then verify integrity, foreign keys, schema version, and authoritative cash/fee/lot totals on a restore copy.
3. **Activate & verify:** Launch the staged `desktop-ui.exe` against an isolated copy first if schema migration is involved, then switch the shortcut to the new version directory.
4. **Rollback:** If an upgrade fails verification, close Tide, restore the verified pre-upgrade `.sqlite` backup to a clean path, and point the shortcut back to the previous `%LOCALAPPDATA%\Programs\Tide\versions\<prev-version>\desktop-ui.exe`. Never point an older binary at a newer incompatible database schema.

## 4. Daily Operating & Safety Checklist

- **Before opening:** Verify the build/release checksum, sign in locally, check system clock, active tariff policy (`legacy-share-20-v1` or `nse-cash-intraday-estimate-2026-12-v1`), and calendar/instrument definitions. Confirm journal recovery and start in abstention mode.
- **During the run:** Monitor quote age, connection/replay status, available cash, and loss budget. Unknown, stale, or gapped market states fail closed. Locking Windows (`Win+L`) revokes local session authorization and pauses admission; explicit reauthentication and resume are required after unlock.
- **Emergency stop:** Triggering emergency stop cancels open paper orders and latches the journal and independent mirror fail-closed. Clearing an emergency latch requires explicit reauthentication and reconciliation.
- **At close:** Reconcile orders, fills, and open FIFO lots; export/save reports; create and verify a fresh SQLite backup; sign out and lock the workstation.

