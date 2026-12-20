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
| M00/M01 | Windows GitHub Actions workflow discovery | BLOCKED | Default-branch discovery returned 0 workflows; the workflow file currently exists only on PR branch `m00-m01-foundation` |

