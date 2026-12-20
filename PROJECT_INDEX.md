# Project index

## Authoritative project state

- `START_HERE.md` — contributor entry point and workspace map.
- `AGENTS.md` — durable engineering constraints.
- `ARCHITECTURE.md` — component boundaries and safety invariants.
- `ROADMAP.md` — mission sequence and status.
- `EXECUTION_STATE.json` — latest verified checkpoint and next task.
- `ACCEPTANCE_MATRIX.md` — requirements mapped to evidence/status.
- `EVIDENCE_INDEX.md` — actual local and CI verification records.

## Source

- `crates/tide-core/src/lib.rs` — platform-independent paper-only execution
  policy.
- `crates/tide-core/Cargo.toml` — core crate manifest.
- `apps/tide-app/src/main.rs` — runnable application shell.
- `apps/tide-app/Cargo.toml` — executable manifest.
- `Cargo.toml` — workspace and shared package metadata.
- `rust-toolchain.toml` — pinned compiler toolchain.
- `.github/workflows/verify.yml` — manually triggered Windows verification.

## Scope note

Trading, market data, persistence, authentication, UI, reports, backtesting,
and recovery are not implemented. Consult the mission status documents rather
than inferring capabilities from planned architecture.

