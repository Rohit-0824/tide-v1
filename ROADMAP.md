# Mission roadmap

Missions are sequential. A later mission starts only after its prerequisites
are implemented and verified. Each change should remain small and reviewable.

| Mission | Scope | Status |
| --- | --- | --- |
| M00 | Project initialization and requirements | VERIFIED |
| M01 | Architecture and build infrastructure | PARTIAL |
| M02 | Core financial types | NOT_RUN |
| M03 | Market data and replay | NOT_RUN |
| M04 | Risk engine | NOT_RUN |
| M05 | OMS and paper simulator | NOT_RUN |
| M06 | Ledger and event journal | NOT_RUN |
| M07 | Strategy and research engine | NOT_RUN |
| M08 | Authentication and recovery | NOT_RUN |
| M09 | Native desktop interface | NOT_RUN |
| M10 | Integrated paper-trading supervisor | NOT_RUN |
| M11 | End-to-end financial verification | NOT_RUN |
| M12 | Security and performance verification | NOT_RUN |
| M13 | Packaging and installation | NOT_RUN |
| M14 | Independent final acceptance | NOT_RUN |

## M00/M01 exit boundary

The initial foundation includes repository requirements and architecture
records, an indexed workspace, a pinned Rust toolchain, a runnable Rust
executable, paper-only policy tests, and manually triggered Windows
verification. These requirements remain unverified until local and remote
checks have actually executed.

