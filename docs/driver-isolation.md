# Wesikernel Driver Isolation Design

Status: DRI-1 through DRI-3 have passed the current QEMU smoke checks, including Ring 3 timer preemption and the capability-checked block-request syscall. The Ring 3 block service path remains kernel-brokered; physical AHCI command execution remains Ring 0. DRI-4 now activates VT-d before AHCI bus mastering, then maps each pinned AHCI command-list, received-FIS, command-table, and data page into the active requester domain with least-privilege permissions and a completed IOTLB fence before enabling BME. User-driver DMA remains denied. The current QEMU firmware reports zero RMRR pages, so non-empty firmware RMRR behavior still requires hardware validation. Complete physical-firmware requester coverage, injected multi-unit failure recovery, and physical hardware validation remain incomplete. Full DRI-5 AHCI migration is still blocked. DRI-6 has partial adversarial coverage, not a complete security audit.

## Goal

Move untrusted and third-party device-driver logic out of Ring 0. A user-mode driver must not gain unrestricted kernel memory, PCI configuration access, port I/O, arbitrary physical memory access, or unrestricted DMA merely because it owns a device.

The existing driver registry freeze is an initialization-order safeguard only. It is not driver isolation.

## Current baseline

- The kernel has Ring 3 entry, per-task address spaces, syscall validation, checked user copies, bounded IPC, and timer-driven preemption of validated user interrupt frames.
- Ring 3 tasks can issue a bounded block request through syscall 10; the kernel validates and copies request buffers before dispatching through the capability-checked device broker.
- PCI discovery and AHCI probing/controller operations still execute in Ring 0.
- The AHCI controller uses MMIO and DMA. Bus mastering and DMA descriptors are privileged resources.
- The driver registry accepts static kernel descriptors and is frozen before PCI discovery.

## Target architecture

1. **Kernel device broker (Ring 0):** owns PCI configuration, BAR discovery, interrupt routing, DMA allocation, IOMMU configuration, device reset, and hardware teardown. It exposes narrow, validated operations rather than raw kernel pointers or unrestricted register access.
2. **Driver process (Ring 3):** receives a private address space, private stack, IPC endpoint, and explicit capabilities. It cannot execute privileged instructions or access kernel mappings.
3. **Capability table:** each grant is an unforgeable kernel-issued handle containing a slot and generation. The kernel validates the handle, operation rights, object type, and generation on every use. Handles are scoped to a task and can be revoked.
4. **IPC boundary:** requests use bounded, versioned messages. The kernel validates lengths, operation IDs, resource handles, and user buffers before dispatch. No kernel pointers cross the boundary.
5. **DMA policy:** user drivers never receive arbitrary physical addresses. DMA is unavailable to a user driver unless a correctly configured IOMMU confines the device to explicitly granted pages. Until then, DMA remains kernel-mediated with pinned buffers and bounded copies.
6. **Failure containment:** a driver fault revokes its capabilities, closes its endpoint, stops new requests, and asks the broker to quiesce/reset the device using a kernel-owned recovery path.

## Security invariants

- No user driver can call PCI configuration or port-I/O routines directly.
- No user driver can map kernel pages or arbitrary physical memory.
- No raw MMIO BAR is mapped into Ring 3 in the initial implementation.
- No device bus mastering is enabled on behalf of a user driver without verified DMA isolation.
- Every IPC request is validated before device state changes.
- Driver death or malformed requests cannot leave a DMA buffer freed while hardware may still access it.
- Capability revocation invalidates all copies of the old handle through generation checking.
- The existing built-in AHCI driver remains a trusted Ring 0 driver until its user-mode replacement passes the migration gates below.

## Implementation stages

### DRI-1: Capability and protocol foundation
Define fixed-capacity, allocation-free capability objects, generation-checked handles, per-task ownership, rights, and revocation. Define a versioned driver IPC request ABI. Implemented self-checks cover owner scoping, rights denial, revocation/stale handles, and malformed request fields. Forged-handle fuzzing remains in DRI-6.

### DRI-2: User driver process lifecycle
Provide a controlled Ring 3 task creation path with a private address space, user entry point, user stack, and explicit kernel-managed resources. Revoke every task-owned capability and close its endpoints on normal exit or user exception before returning to the scheduler; retain task stacks and address-space frames until the finished-task reaper confirms the task is no longer referenced. DRI-2.2 adds generation-checked, paired IPC endpoints with one owning task per side, endpoint capabilities, and a kernel launch descriptor. User-origin timer interrupts now use a validated interrupt-return path: the scheduler saves the Ring 3 frame, requeues the task, and resumes it after a context switch. QEMU verifies two isolated user tasks are preempted and both complete. DRI-2.3 exposes endpoint send/receive syscalls, including blocking receive with sender identity and wakeup validation. Each call validates the current task, endpoint handle, capability object identity, rights, and user buffer. Receive keeps the message queued if copying to user memory fails. QEMU verifies invalid capabilities, invalid buffers, blocking wakeup, and separate address spaces.

### DRI-3: Kernel device broker
The broker registers bounded PCI identity records, binds initialized AHCI block devices, and grants task-scoped READ/WRITE capabilities. Syscall 10 accepts a fixed-size request from Ring 3, validates and copies user buffers through a bounded kernel staging buffer, then dispatches through the broker. The broker validates the versioned request, caller capability, device binding, LBA range, transfer size, and buffer length. QEMU verifies a Ring 3 block read and confirms a READ-only capability cannot write. PCI snapshots expose no BAR addresses; MMIO, interrupts, reset, and physical DMA remain kernel-only. Implemented: syscall 10 exposes a bounded block request to Ring 3; the kernel copies user data through a staging buffer and the broker checks the caller's device capability. QEMU verifies a Ring 3 READ request and capability revocation after task exit. QEMU now runs two independent Ring 3 block clients concurrently on the BSP and an AP; both issue capability-checked reads through the per-controller serialized broker, and task-exit capability revocation plus AP task reaping are verified. Remaining work: in-flight driver-failure handling and device-reset recovery. PCI configuration, MMIO, DMA, and reset operations remain Ring 0.

### DRI-4: Isolated DMA

- **DMAR discovery:** ACPI DMAR parsing validates checksums, host physical-address width, reserved fields, DRHD units, RMRR ranges, and bounded PCI device scopes. Endpoint and sub-hierarchy paths are resolved through validated PCI bridge topology. Every RMRR scope is resolved to its unique requester domain; its inclusive, page-aligned range is staged as identity-mapped RW leaves while contexts remain non-present and TES remains disabled. A bounded binding ledger records each requester-domain/range pair. Immediately before context publication, every recorded page-table leaf is traversed and compared against the exact expected identity entry; any missing, altered, or conflicting leaf blocks activation. QEMU currently reports zero RMRR pages, so a non-empty RMRR supplied by real firmware has not yet been exercised.
- **Requester domains:** Each resolvable endpoint receives a bounded per-unit domain ID. Root/context tables and second-level roots are allocated and verified. The pinned root-table physical address is now programmed into each VT-d unit and SRTP/RTPS completion is checked before QI activation. Device context entries are initially left non-present while mappings and runtime invalidation are exercised. After all PCI functions are verified with bus mastering disabled, the final activation path publishes requester contexts with Present set, invalidates context-cache/IOTLB state, and enables TES with bounded status checks.
- **Second-level page tables:** The kernel builds bounded 4-KiB page-table paths and encodes independent read/write permissions with execute disabled. AHCI command-list pages are device-readable/writable because the HBA updates PRDBC, received-FIS pages are device-write-only, command-table pages are device-read-only, and data pages are read/write for ATA read/write commands. A 256-entry mapping registry rejects physical-frame aliases and records each mapping's unit, domain, and IOVA.
- **PMM ownership:** Allocated frames can be pinned. Pinned frames cannot be freed or reserved. VT-d root/context pages, second-level table pages, QI queue/completion pages, and AHCI command/data pages are pinned while hardware may reference them. A staged map requires a caller-owned pinned frame. After a successful unmap and IOTLB completion fence, the frame remains pinned; its owner releases the pin only after every other reference has ended.
- **Queued invalidation activation:** QI is enabled after checking firmware state, capabilities, queue alignment, fault status, and descriptor memory. Coherent units use normal memory ordering; non-coherent units require CPU CLFLUSH support and explicit queue writeback/completion-line invalidation. QI is enabled first through GCMD.QIE. The global activation path sets TES before AHCI initialization, after verifying all PCI bus mastering is disabled, publishing requester contexts, and completing context-cache/IOTLB invalidations. AHCI then adds only its pinned command/FIS/table/data pages to the active requester domain and enables BME only after every page mapping has completed its IOTLB fence. IRES is not enabled. Queue and completion pages are pinned before QI activation and retained for the active engine lifetime. Units without a supported cache-maintenance path remain disabled.
- **AHCI requester lookup:** The PCI requester BDF is resolved against the DMAR domain registry and rejected if it has no unique match. QEMU resolves AHCI 00:1f.2 to remapping unit 0, DID 5. Its context is published during the final global activation after PCI bus mastering is disabled.
- **PCI bus-master inventory:** During PCI enumeration, every function with PCI Command.Bus Master Enable set is logged and checked against the prepared DMAR requester-domain registry. The summary reports the total enabled requesters and how many have a unique prepared domain. This is an audit snapshot only: it does not by itself prove that a requester is safe to DMA. The final TES activation performs a fresh global BME=0 check; it does not re-enable any requester or authorize user DMA. Devices without a unique domain are explicitly reported as unresolved.
- **AHCI quiescence and recovery:** A controller quiesce routine checks all implemented ports for empty CI/SACT, stops command and FIS receive engines, verifies CR/FR clear, then disables and verifies PCI bus mastering. On ATA command failure/timeout, the port is marked unavailable and its DMA slot is quarantined before recovery. Recovery stops command/FIS engines, issues COMRESET, waits for link detection/active state and both CI/SACT masks to clear, checks task-file readiness, clears W1C status, and restarts the engines. Only a fully successful recovery returns the slot to READY. If any step fails, every port on the currently mapped controller is marked unavailable/quarantined, PCI BME disable is attempted, and all DMA frames remain pinned. QEMU exercises idle command-engine stop/start and a deterministic READY/PREPARING-to-QUARANTINED policy check. An attempted QEMU COMRESET self-test returned task-file status 0x7f (DRQ/ERR state), so that test was removed rather than weakening readiness checks. The COMRESET recovery implementation is used after real command errors/timeouts. A shared recovery coordinator now has deterministic injected-failure coverage at all 14 ordered boundaries; this proves fail-fast sequencing only, not HBA register responses. In-flight timeout, stuck CI/SACT, COMRESET failure, and reset-failure behavior are still not validated against a faithful AHCI device model or physical hardware.
- **Runtime QI submission:** A serialized bounded submission path reads IQH/IQT, stages a domain-scoped context-cache invalidation followed by a domain-scoped IOTLB invalidation and a status-write/fence descriptor, publishes IQT, and waits for a unique completion value. The completion fence therefore covers both invalidation operations. It checks QI fault bits and final head/tail positions. Timeout or mismatch disables QI best-effort and leaves mapping frames pinned.
- **Runtime mapping validation:** QEMU exercises read-only, write-only, and read/write 4-KiB mappings, domain IOTLB invalidation, unmapping, completion fencing, and PMM release. The QEMU smoke script requires this marker when a coherent QI endpoint domain is available.
- **Important safety boundary:** Runtime mapping tests operate before requester-context publication and validate software page permissions plus the live QI submission/completion path. At boot, the kernel publishes requester contexts, completes context-cache/IOTLB invalidations, and enables TES only after all PCI BME bits are verified clear. AHCI DMA pages are then mapped into the active requester domain with least-privilege read/write permissions and an IOTLB completion fence before AHCI bus mastering is enabled. User drivers still receive no DMA authority.
- **DRI-4 master checklist (single source of truth):**
  - [x] Runtime QI submission, completion fencing, timeout handling, and best-effort recovery.
  - [x] Staged per-page DMA mappings, permission checks, physical-alias rejection, PMM pinning, and inactive-context unmap validation.
  - [x] Root/context and second-level table allocation, ownership verification, root-table installation (RTPS acknowledgement), and QI activation.
  - [x] Per-requester RMRR identity mapping staging, bounded binding ledger, and exact leaf readback verification before context publication.
  - [ ] Non-empty RMRR mapping validated on physical firmware; current QEMU reports zero RMRR pages.
  - [ ] Complete requester inventory/domain assignment, including unresolved PCI functions and all applicable DRHD include-all coverage.
  - [x] Present-context activation with context-cache invalidation and safe publication ordering after global PCI quiescence.
  - [x] Global VT-d translation enablement (TES) with bounded completion checks after global PCI quiescence, plus best-effort rollback across all units after a partial TE acknowledgement failure. A unit that cannot confirm TES clear remains marked active/unknown; DMA and translation-table frames stay pinned and PCI bus mastering must remain disabled.
  - [x] Quiesce-token-gated AHCI DMA teardown: revalidate BME/CI/SACT/CR/FR, revoke the active requester context, clear each registered DMA leaf, complete domain IOTLB invalidation, then unpin/free the corresponding pages. Any failed proof, invalidation, or PMM operation leaves the affected port quarantined and its remaining frames allocated. QEMU exercises the integrated path; non-QEMU controller teardown and physical hardware failure cases remain unvalidated.
  - [ ] Injected in-flight command timeout, stuck CI/SACT, reset failure, and multi-unit VT-d rollback fault-injection tests on hardware or a faithful device model; current QEMU validates idle engine stop/start, software quarantine transitions, and normal VT-d activation only.

  The checked items above describe software implementation and QEMU coverage only; they do not prove hardware DMA isolation. PCI bus mastering remains disabled globally during TES activation. AHCI enables BME only after its four pinned DMA pages have been mapped into the active requester domain and the IOTLB fence completes. User-driver DMA must remain denied until the Ring 3 driver authority and failure-containment gates are implemented and validated.

### DRI-5: AHCI migration
Partial interface only: a Ring 3 task can request bounded block I/O through the kernel broker, but it is not an AHCI hardware driver. Full migration remains blocked until DRI-4 is complete. The physical AHCI controller, MMIO, command memory, DMA, reset, timeout recovery, and teardown remain in Ring 0. Retain the kernel AHCI path as the trusted implementation.

### DRI-6: Adversarial validation
Current QEMU coverage verifies cross-owner endpoint rejection, task capability revocation, invalid Ring 3 endpoint capabilities, invalid user receive buffers, malformed protocol versions/operations/sizes/ranges, and READ-only broker write denial. The first DRI-6 adversarial slice adds 32 deterministic capability-generation mutations, owner and object-kind spoofing checks, 32 capability revoke/regrant stale-generation cycles, endpoint generation-overflow rejection, forged endpoint-generation checks, cross-owner endpoint rejection, and 32 endpoint close/reuse cycles. The QEMU smoke script requires both DRI-6 markers plus AHCI idle-engine restart and software quarantine-policy markers. This is not a complete DRI-6 audit: a true in-flight command timeout, stuck CI/SACT, controller reset failure, concurrent multi-task I/O during driver death, and physical DMA failure injection remain unverified. Require hardware/device-model failure injection before declaring the driver isolated.

## Explicit non-goals for the first implementation

- Do not map the complete AHCI BAR into Ring 3.
- Do not grant raw PCI configuration access or unrestricted I/O ports.
- Do not enable bus mastering for a user driver without IOMMU confinement.
- Do not remove the working kernel AHCI implementation before the user-mode path is validated.
- Do not describe registry freezing as driver isolation.

## Completion criteria

Driver isolation is complete only when a driver executes in Ring 3, has no ambient device authority, uses generation-checked capabilities and validated IPC, cannot DMA outside granted memory, and can crash or be terminated without corrupting kernel state or another driver's resources.
