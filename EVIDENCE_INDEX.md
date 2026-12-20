# Evidence index

Evidence records actual commands and outcomes. A workflow definition is not
evidence of a remote Windows run. Add GitHub run URLs and artifact names only
after an observed run completes.

| Mission | Check | Result | Evidence |
| --- | --- | --- | --- |
| M00/M01 | `RUSTUP_TOOLCHAIN=stable rustc --version` | PASS (rustc 1.100.1) | 2026-12-20 local serialized verification |
| M00/M01 | `RUSTUP_TOOLCHAIN=stable cargo fmt --all -- --check` | PASS (exit 0) | 2026-12-20 local serialized verification |
| M00/M01 | `RUSTUP_TOOLCHAIN=stable cargo test --workspace --all-targets` | PASS (2 tests, 0 failures, exit 0) | 2026-12-20 local serialized verification |
| M00/M01 | `RUSTUP_TOOLCHAIN=stable cargo build --workspace --all-targets --release` | PASS (exit 0) | 2026-12-20 local serialized verification |
| M00/M01 | Direct application execution | BLOCKED | Platform denied execution outside the build/test scope |
| M00/M01 | Pinned-toolchain component installation | BLOCKED | Platform denied user-level toolchain installation |
| M00/M01 | Pull request verification | PASS (PR 1 open) | `https://github.com/Rohit-0824/tide-v1/pull/1` |
| M00/M01 | Pull request merge | PASS (merged) | PR 1 merge commit `390f7aa04448669b9a0776722faad4bc89a45c76` at 2026-12-20T23:12:00Z |
| M00/M01 | Default-branch workflow discovery | PASS (1 workflow) | Workflow `Windows verification`, ID `461845122` |
| M00/M01 | Workflow run history | PASS (0 prior runs) | Read-only Actions discovery returned no runs for workflow `461845122` |
| M00/M01 | Windows workflow dispatch | BLOCKED | Platform denied dispatch until default-branch revision and free-run availability are confirmed; no run ID exists |

