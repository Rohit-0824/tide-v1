# Start here

TIDE is an offline-first Windows workstation for NSE cash-equity paper trading
and quantitative research. Real-money trading is out of scope and disabled.
This repository is at the M00/M01 foundation; none of the trading, accounting,
authentication, or recovery capabilities should be assumed implemented yet.

## First steps

1. Read `AGENTS.md` for non-negotiable project constraints.
2. Read `EXECUTION_STATE.json` for the verified checkpoint and next task.
3. Use `ROADMAP.md` to identify mission boundaries and
   `ACCEPTANCE_MATRIX.md` to check implementation status.
4. Run `cargo test --workspace --all-targets` to exercise the foundation.

## Workspace map

- `crates/tide-core`: small, platform-independent application policy.
- `apps/tide-app`: runnable native-target executable; desktop UI is a later
  mission.
- `.github/workflows/verify.yml`: manually triggered Windows build, tests,
  dependency audit, and downloadable receipt.
- `ARCHITECTURE.md`: intended boundaries and safety invariants.
- `PROJECT_INDEX.md`: indexed map of source and authoritative status files.
- `EVIDENCE_INDEX.md`: actual local and CI verification records.

The pinned toolchain is in `rust-toolchain.toml`. The initial workspace has no
third-party Rust dependencies.

