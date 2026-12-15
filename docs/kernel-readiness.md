# Wesikernel Kernel Readiness v1.0

**Purpose:** define the minimum kernel capabilities required before SawitOS begins relying on Wesikernel as its operating-system kernel.

This is a readiness gate, not a claim that Wesikernel is production-ready. A feature is not considered complete merely because a module exists or a boot log prints a marker.

## Evidence rules

A gate may be marked:

- **PASS (QEMU):** implementation and the specified automated QEMU test pass in CI.
- **PARTIAL:** a real implementation exists, but required behavior or adversarial coverage is incomplete.
- **OPEN:** required implementation or evidence is missing.
- **HARDWARE PENDING:** QEMU evidence exists, but physical firmware/device behavior has not been validated.

Physical hardware validation is tracked separately from the minimum virtual-platform readiness gate. SawitOS may begin integration only against the capabilities explicitly marked PASS, and must feature-gate anything marked PARTIAL or OPEN.

## Eight readiness gates

| # | Area | Minimum acceptance criteria | Current assessment |
|---|---|---|---|
| 1 | Stable boot | Limine BIOS/UEFI image builds; kernel initializes CPU tables, exception/interrupt paths, memory and scheduler; QEMU smoke test reaches all mandatory markers without panic. | **PASS (QEMU)**. CI #1136 built the ELF and BIOS/UEFI ISO and passed the QEMU serial smoke test. Physical firmware coverage remains pending. |
| 2 | Memory management | PMM allocation/free and pin lifecycle; VMM page mapping/protection/unmapping; user/kernel address separation; invalid mapping rejection; exercised under QEMU. | **PASS (QEMU baseline)**. PMM and VMM initialize, NX is enabled, DMA pin-state and mapping/fence checks are exercised. Stress/exhaustion and physical memory-map coverage remain follow-up work. |
| 3 | Ring 3 processes | Load a user ELF into a private address space; enter user mode; schedule/preempt; normal exit and fault termination; reap resources only after task references are gone. | **PASS (QEMU baseline)**. Ring 3 ELF launch, timer preemption, concurrent BSP/AP block clients, normal exit/reaping and user exception isolation are in the smoke suite. A persistent AHCI user driver is not part of this gate. |
| 4 | Syscalls | Stable documented ABI; validate syscall number, handles, rights, pointers, lengths and user buffers; reject invalid requests without kernel corruption. | **PASS (QEMU baseline)**. IPC and block-request syscall paths include capability and invalid-buffer checks; AHCI READ-only capability rejects WRITE. ABI stability/documentation must be maintained. |
| 5 | IPC | Bounded messages; endpoint ownership and generation checks; send/receive; blocking wakeup; sender identity; safe behavior on invalid buffers and closed/stale endpoints. | **PASS (QEMU baseline)**. QEMU checks endpoint authorization, invalid capabilities/buffers, blocking receive/wakeup, sender identity and separate address spaces. |
| 6 | Filesystem interface | VFS mount/path resolution, open/read/write/stat/readdir/close contract; at least one filesystem backend; storage block layer integration; malformed paths and permission failures rejected. | **PARTIAL**. VFS and FAT32 backend exist with QEMU FAT32 read/stat/directory and permission/error checks. Do not assume a general writable filesystem, persistence guarantees, user-facing file syscalls, or full crash-safe semantics until separately tested and documented. |
| 7 | Basic drivers | Stable interfaces for timer/interrupt controller and block storage; device discovery; bounded block I/O; timeout/error path; no unsafe user access to MMIO/DMA. | **PARTIAL**. Timer/interrupt, PCI discovery and AHCI/SATA block I/O are exercised in QEMU, including multi-sector I/O and recovery fault injection. AHCI hardware control remains Ring 0 behind the broker; broad device coverage and physical hardware validation are pending. |
| 8 | Failure isolation | Ring 3 fault kills only the task; capabilities/endpoints revoked; resources reclaimed safely; device/DMA failure quarantines memory until hardware quiescence and IOMMU invalidation are proven. | **PARTIAL**. User exception isolation and AHCI recovery/quarantine/fence fault-injection checks pass in QEMU. Real in-flight DMA failure, physical controller reset behavior, firmware RMRR coverage and physical VT-d behavior remain unvalidated. |

## SawitOS integration policy

1. SawitOS may start as a separate userland/OS integration effort once gates 1–5 remain green in CI.
2. The filesystem, driver and failure-isolation APIs may be integrated behind narrow interfaces, but features marked PARTIAL must be treated as experimental and must not be required for boot.
3. Keep PCI configuration, MMIO, AHCI command execution, DMA allocation and device reset in the trusted kernel broker until a separately reviewed driver architecture proves safe.
4. Keep direct user-driver DMA disabled unless a complete IOMMU-confined capability and lifecycle design is implemented and validated. Do not enable it to make a readiness checklist look complete.
5. Every kernel change used by SawitOS must pass formatting, release build, ELF security inspection, ISO creation and the QEMU smoke suite.
6. Maintain a hardware-validation list for physical firmware RMRR, requester coverage, VT-d/QI faults, real SATA timeout/reset, and DMA still in flight during failure.

## Exit criteria for Kernel Readiness v1.0

The kernel is ready for **initial SawitOS integration** when:
- gates 1–5 are PASS in the current CI run;
- gate 6 exposes a documented, testable VFS contract and at least one known-good backend;
- gate 7 provides the timer/interrupt and block-device interfaces SawitOS actually consumes;
- gate 8 has a documented fail-closed policy, and all known QEMU fault-injection checks pass;
- no unresolved CI failure exists on the selected commit.

This status is **not** equivalent to production readiness, complete AHCI Ring 3 migration, unrestricted DMA, universal hardware compatibility, or a completed security audit.
