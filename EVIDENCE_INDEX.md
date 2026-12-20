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
| M00/M01 | Windows GitHub Actions `workflow_dispatch` | NOT_RUN | Workflow is present; no remote run has been triggered or observed |

