# Cloud Artifact Synchronization Guide — Tide V6

**Date:** 2026-12-22
**Program:** V6-04

Standard, repeatable system for synchronizing GitHub Actions artifacts onto the owner's Windows laptop without exposing tokens, exhausting disk space, or overwriting accepted releases.

---

## 1. Local Archive Layout (`E:\Tide-Workspace\Cloud-Artifacts\`)

```text
E:\Tide-Workspace\Cloud-Artifacts\
├── ci-runs\
│   └── run-<run_id>-<sha8>\<artifact_name>\    # Raw downloaded files per run
├── releases\
│   └── 0.1.0-rc1-1de6ee22-run51053876210\      # Preserved release candidate + unpacked\
├── installers\                                 # Copied Install-Tide.ps1 candidates
├── manifests\
│   └── artifact-archive-index.json             # Master index (artifact ID, SHA-256, expiry)
├── verification\                               # Test logs & machine-readable receipts
├── benchmarks\                                 # perf-bench.json outputs
├── security-audits\                            # RustSec / lock audit outputs
└── source-snapshots\                           # Commit metadata JSON snapshots
```

**Important:** Generated binaries, ZIP packages, and large logs stay in `E:\Tide-Workspace\Cloud-Artifacts\` — **never** committed into ordinary Git history.

---

## 2. Automation Scripts (`scripts/`)

| Script | Purpose | Safety Guards |
|---|---|---|
| [`Sync-TideWorkspace.ps1`](../../scripts/Sync-TideWorkspace.ps1) | Fast-forward-only Git sync of the clean clone (`E:\Tide-Workspace\tide-v1-pr6`) | Refuses `E:\Tide-Workspace\Tide` & `tide-v1-integration`; refuses dirty trees; never resets/rebases/force-pushes; `-DryRun` / `-FetchOnly`. |
| [`Get-TideCloudArtifacts.ps1`](../../scripts/Get-TideCloudArtifacts.ps1) | Idempotent downloader for non-expired GitHub Actions artifacts via `gh` CLI | Checks free disk `>= 2 GB`; skips already-verified files; records wrapper size vs inner file SHA-256; `-ListOnly` / `-RunIds` / `-Force`. |
| [`Verify-TideArtifact.ps1`](../../scripts/Verify-TideArtifact.ps1) | Offline integrity verifier for a downloaded release candidate | Checks outer ZIP SHA-256, all `SHA256SUMS.txt` lines, `payload-manifest.json` (`schema=1`, `SIMULATION_ONLY`, exact 5 files), `Install-Tide.ps1` bound manifest hash, and Authenticode status. |
| [`Get-TideMissionStatus.ps1`](../../scripts/Get-TideMissionStatus.ps1) | Compact status check | Verifies `EXECUTION_STATE.json` byte-equality, Git branch/HEAD/dirty count, local artifact index count, and optional `-CheckRemote`. |

---

## 3. Common Commands

```powershell
# List live artifacts without downloading
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\Get-TideCloudArtifacts.ps1 -ListOnly

# Download all new non-expired artifacts (skips already-verified entries)
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\Get-TideCloudArtifacts.ps1

# Verify archived 0.1.0-rc1 candidate (expected: CHECKSUMS_VERIFIED, 7/7, UNSIGNED_CANDIDATE)
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\Verify-TideArtifact.ps1 `
  -CandidateDir E:\Tide-Workspace\Cloud-Artifacts\releases\0.1.0-rc1-1de6ee22-run51053876210 `
  -ExpectedZipSha256 05f54c4eeb8379916ddcf198cdfe9b10b1e8706ebfdccbb7ddbe77ba6d67f218

# Check local mission & checkpoint sync status
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\Get-TideMissionStatus.ps1
```

---

## 4. Wrapper vs Inner Checksums & 1-Day Retention

- GitHub Actions wraps every uploaded artifact in an outer ZIP whose byte size (`wrapper_size_bytes`) differs from the inner file (e.g., `tide-unsigned-candidate-51053876210` wrapper = `16,349,926` B; inner `Tide-0.1.0-rc1-windows-x86_64-gnu.zip` = `16,362,289` B, SHA-256 `05f54c4eeb8379916ddcf198cdfe9b10b1e8706ebfdccbb7ddbe77ba6d67f218`).
- `tide-package.yml` artifacts use **1-day retention** on GitHub. **Download immediately after every packaging run.** All 17 live Wave 4–5 artifacts were preserved locally on `2026-12-22`.
- If a remote artifact has expired, reproduce it only by dispatching an authorized cloud workflow on the exact commit SHA.
