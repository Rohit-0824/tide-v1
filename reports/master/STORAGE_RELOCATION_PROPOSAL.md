# Storage architecture proposal (19 Dec 2026)

Status: **PROPOSED — needs owner authorization for the recommended Cargo cleanup.**
No artifact, source or user data was removed.

## Measured profile
| Location | Value |
|---|---|
| E: free | 1.438 GB |
| C: free | 16.06 GB |
| `desktop/target/debug` total | 5.183 GB (5,623 files) |
| `debug/build` | 4.627 GB |
| `debug/incremental` | 0.133 GB (12 dirs) |
| `build/desktop-ui` alone | 2.184 GB |

## Root cause
Cargo keeps every historical desktop executable under
`target/debug/build/desktop-ui/<fingerprint>/out/`. Six copies were measured at
368.4, 361.2, 358.0, 357.0, 355.9 and 326.9 MB (~2.13 GB). Only the newest fingerprint
(`2a6687c862c5588f`, 14:47) is current; the others are superseded generated copies.
`target/debug/deps` no longer exists in this Cargo layout, so this directory, not the
incremental cache, is the recurring space consumer.

## Policy constraint (verified in `scripts/Invoke-TideLabBuild.ps1`)
Admission checks **C:, E: and the TEMP drive**, each requiring >= 2 GB
(`MinDiskFreeGB = 2.0`, lines 112-131 and 275-276). Setting `CARGO_TARGET_DIR` to C:
would therefore **not** admit a build while E: is below 2 GB. The policy was not changed.

## Options
| Option | Effect | Cost / risk | Approval |
|---|---|---|---|
| **A. `cargo clean -p desktop-ui` (recommended)** | Removes all desktop-ui artifacts for the profile (six copies + link outputs); next build recreates one copy | E: ~3.6 GB after cleanup; ~1 min rebuild because dependencies remain. Removes the current executable, so its hash receipt is superseded by the rebuilt one | **Needs owner authorization** (removes compiled artifacts) |
| B. Scoped removal of the five superseded hash dirs only | Keeps the current executable; reclaims ~1.76 GB | Manual generated-path deletion; less standard than Cargo's own command | Needs owner authorization |
| C. `CARGO_INCREMENTAL=0` for future builds | Stops incremental growth (0.133 GB today) | Slower rebuilds; small benefit | Owner policy choice |
| D. Relocate target to C: | Uses C: capacity | Requires changing the verified disk policy; full rebuild ~5 GB / 10-20 min; cross-drive fingerprint validity is **not** assumed | Policy change + authorization |
| E. External disk capacity | No code/policy change | Hardware action | Owner |

## Recommendation
Option A (or B if the current executable must be retained), keeping the existing
admission policy and the target directory on E:. This removes superseded duplicates
instead of accumulating and periodically deleting caches. Option D is not recommended
while the policy checks E:.

## Exact next action after approval
1. Acquire `.tmp/.tide-heavy.lock`; confirm no active compiler.
2. Run `cargo clean -p desktop-ui` from `desktop/` (option A).
3. Record E: before/after and the removed paths from `cargo clean -v` output.
4. Re-run admission, then the patched-SQLite runtime test and the desktop test suite.
