# Acceptance matrix

Status definitions: `VERIFIED` means the stated evidence was executed and
passed; `PARTIAL` means only a subset is implemented; `NOT_RUN` means no
implementation/evidence yet; `BLOCKED` means an identified external blocker.

| Requirement | Status | Current evidence / boundary |
| --- | --- | --- |
| Requirements, module plan, and mission sequence documented | VERIFIED | `ARCHITECTURE.md`, `ROADMAP.md`, and this ledger |
| Pinned Rust workspace and runnable native executable | PARTIAL | Workspace build and test pass; direct app run and pinned-component install denied locally |
| Default execution mode cannot enable real-money trading | VERIFIED | 2 core tests pass locally |
| Manually triggered Windows build/test/dependency workflow | BLOCKED | Workflow is active on default branch; dispatch denied pending free-run availability confirmation, and no run exists |
| Integer-paise types and checked arithmetic | NOT_RUN | Planned M02 |
| Market-data normalization and historical replay | NOT_RUN | Planned M03 |
| Risk, OMS, simulated execution, and emergency interlock | NOT_RUN | Planned M04/M05 |
| Transactional ledger and event journal | NOT_RUN | Planned M06 |
| Strategy research, backtest, chronological holdout evaluation | NOT_RUN | Planned M07 |
| Local authentication, desktop UI, backups and recovery | NOT_RUN | Planned M08/M09 and M15 module |
| Integrated application and end-to-end financial verification | NOT_RUN | Planned M10/M11 |
| Security/performance acceptance and installer | NOT_RUN | Planned M12/M13 |
| Independent final acceptance | NOT_RUN | Planned M14 |

Real-money trading remains prohibited for the complete product.

