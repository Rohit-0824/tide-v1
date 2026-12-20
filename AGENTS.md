# TIDE contributor instructions

## Project constraints

- TIDE is a standalone, offline-first Windows paper-trading and research
  application. Real-money trading must remain disabled.
- Keep account state under a single authoritative owner. Use checked integer
  paise for monetary values; never use floating point for cash accounting.
- Reject stale or inconsistent state rather than inventing balances, positions,
  or executions.
- Keep changes small, testable, and within the current mission in `ROADMAP.md`.
- Do not add credentials, private market data, or personal account databases.

## Working conventions

- Read `START_HERE.md` and the relevant sections of `ARCHITECTURE.md`,
  `ROADMAP.md`, and `ACCEPTANCE_MATRIX.md` before beginning a mission.
- Pin the Rust toolchain and direct dependencies. Avoid dependencies unless a
  module needs them.
- Run the smallest relevant test first; record commands, exit codes, and
  evidence locations in `EVIDENCE_INDEX.md` and update `EXECUTION_STATE.json`.
- Do not mark requirements verified based on inspection or compilation alone.
- Keep project status files concise and factual. Distinguish planned,
  implemented, and verified behavior.

