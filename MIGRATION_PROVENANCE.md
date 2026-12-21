# Migration Provenance — Tide V5 → `Rohit-0824/tide-v1`

- **Migration date:** 2026-12-21
- **Destination repository:** `https://github.com/Rohit-0824/tide-v1` (**PRIVATE**, owner `Rohit-0824`, default branch `main`)
- **Remote `main` base commit (post-PR #1):** `390f7aa04448669b9a0776722faad4bc89a45c76` (tree `7b0bc5efbf883b40e056960cf820cf7baad5b3d3`)
- **Integration branch:** `integrate/tide-v5-migration` (no force-push; `main` untouched; PR #2 untouched)
- **Local Tide V5 source root:** `E:\Tide-Workspace\Tide`
- **Local Tide V5 baseline commit:** `1c5c2087f387e4aeddfcc7c78eead83aef73f379` (`master`) plus audited uncommitted Gate B/C/D/J/K/L implementation files
- **Upload method:** GitHub Git Data API via authenticated `gh` CLI (`C:\Program Files\GitHub CLI\gh.exe`, account `Rohit-0824`, scopes `repo`, `workflow`), used because the local `C:\Program Files\Git` installation lacks `git-remote-https.exe`.

## Verified key checksums
- **`desktop/Cargo.lock` SHA-256:** `03109acacdff569111fda805fbf79fedc15c8c0e7f72a76823f7886235471319`
- **`reports/master/evidence/rustsec-osv-98943a5e675c.zip` SHA-256:** `e794591a53abce8da52228cae0ca136ddb8e194a1c2f2e126a25266ea91064b6` (official RustSec OSV archive pinned to commit `98943a5e675cbcdedc51e90fd69cbb66abbaef2f`, authorized for inclusion after checksum verification)

## Archived superseded PR #1 scaffold (non-destructive)
Moved into `archive/v1-foundation-scaffold/`:
- `apps/`
- `crates/`
- `Cargo.toml`
- `Cargo.lock`

`rust-toolchain.toml` remains at the repository root.

## Excluded local files and artifacts (NOT uploaded)
- Generated build/cache/index dirs: `desktop/target/`, `lab/target/`, `.tmp/`, `.serena/`, `.agent-memory/`, `**/__pycache__/`, `.venv/`
- Temporary crash-test runtime files: `desktop/verify/crash-test-db/*.sqlite` (9 files) and `*.sqlite.ownership.lock` (21 files)
- Ad-hoc local build/test logs: `desktop/build_*.txt` (9 files), `desktop/test_*.txt` (3 files), `test_output.txt`, `test_result.txt`
- Local workspace DB/config outside `Tide/`: `E:\Tide-Workspace\data\journal.sqlite*`, `.opencode/`
- Excluded archives/docs: `reference/ui-design/stitch_autonomous_trading_ui_system (4).zip`, `Tide.docx`
- Zero `.env*`, `.key`, `.pem`, `.pfx`, `.p12`, `.exe`, `.dll`, `.pdb`, or credential files were included.

## Historical evidence notice
Sanitized historical receipts under `reports/master/evidence/` are preserved strictly for provenance. They do **not** certify uncompiled uncommitted changes or replace fresh Windows GNU cloud CI runs or native desktop / `Win+L` owner acceptance.
