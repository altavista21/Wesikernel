# Wesikernel Driver Isolation Design

Status: DRI-1 passed CI. DRI-2.1, DRI-2.2, and DRI-2.3 passed CI, including direct Ring 3 endpoint send/receive, invalid-capability rejection, and invalid-buffer rejection. The initial DRI-3 broker block-read path and READ-only write denial passed QEMU. DRI-4 remains fail-closed without IOMMU; DRI-5 migration is intentionally blocked until DMA isolation exists. DRI-6 has partial adversarial coverage, not a complete security audit.

## Goal

Move untrusted and third-party device-driver logic out of Ring 0. A user-mode driver must not gain unrestricted kernel memory, PCI configuration access, port I/O, arbitrary physical memory access, or unrestricted DMA merely because it owns a device.

The existing driver registry freeze is an initialization-order safeguard only. It is not driver isolation.

## Current baseline

- The kernel has Ring 3 entry, per-task address spaces, syscall validation, checked user copies, and bounded IPC.
- User-mode execution currently keeps interrupts disabled. User-origin interrupt frames and timer-driven user preemption are not implemented.
- PCI discovery and AHCI probing/controller operations currently execute in Ring 0.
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
Provide a controlled Ring 3 task creation path with a private address space, user entry point, user stack, and explicit kernel-managed resources. Revoke every task-owned capability and close its endpoints on normal exit or user exception before returning to the scheduler; retain task stacks and address-space frames until the finished-task reaper confirms the task is no longer referenced. DRI-2.2 adds generation-checked, paired IPC endpoints with one owning task per side, endpoint capabilities, and a kernel launch descriptor. User-origin interrupts remain disabled until a safe interrupt-return path exists. DRI-2.3 exposes nonblocking endpoint send/receive syscalls. Each call validates the current task, endpoint handle, capability object identity, rights, and user buffer. Receive keeps the message queued if copying to user memory fails. QEMU executes both syscalls from Ring 3 and verifies invalid capabilities and invalid receive buffers are rejected. Blocking endpoint receive and the untrusted device-request dispatcher remain later work.

### DRI-3: Kernel device broker
The broker registers bounded PCI identity records, binds initialized AHCI block devices, and grants task-scoped READ/WRITE capabilities. Its block dispatcher validates the versioned request, caller capability, device binding, LBA range, transfer size, and buffer length, then performs I/O through kernel-owned staging buffers. QEMU reads a sector through the broker and confirms a READ-only capability cannot write. PCI snapshots expose no BAR addresses; MMIO, interrupts, reset, and DMA remain kernel-only. Remaining work: expose the dispatcher to Ring 3 through a validated syscall/IPC request path and add multi-task isolation tests. Move device ownership and hardware-changing operations behind broker entry points. Validate every request against the caller's capabilities. Keep PCI configuration, MMIO, DMA, and reset operations in Ring 0 initially.

### DRI-4.4.14: QI enable-command isolation guard

- Added a pure GCMD command encoder that permits only the QIE command bit. It rejects a unit whose GSTS reports translation (TES), interrupt remapping (IRES), or QI already enabled, and rejects pending QI fault status.
- Added post-enable state validation requiring QIES to become set while TES and IRES remain clear, with no QI fault bits.
- Self-checks cover the allowed command and rejection of TES/IRES/QIES preconditions, QI fault bits, missing QIES completion, and accidental TES/IRES activation.
- This commit does not write GCMD, IQA, or IQT and does not claim hardware QI activation. It establishes a tested safety gate before register programming. DMA translation remains disabled and all device contexts remain non-present.

### DRI-4.4.13: Fail-closed QI submission preflight

- Added a pure preflight validator requiring QI capability, coherent DMA memory, QI disabled, no QI error status, zero hardware head/tail/IQA, valid queue/completion frames, and verified descriptor staging.
- Added positive and negative self-check cases for enabled hardware, QI fault bits, non-empty hardware head, missing staged descriptors, and non-coherent units.
- This is a precondition gate only. It performs no MMIO writes and does not enable QI, publish IQT, or activate DMA translation. Non-coherent units remain unsupported until explicit cache-maintenance support exists.

### DRI-4.4.3.4: IQT tail validation

The software now encodes 16-byte descriptor offsets for IQT and validates a one-entry sequential tail advance against the hardware head. It rejects unaligned/out-of-range offsets, skipped entries, and advances that would collide with the head (full ring). This is a software-only publication gate: it does not write IQT or enable queued invalidation.

DRI-4.4.3.3: descriptor staging

Software can now stage validated 128-bit context-cache, IOTLB, and wait descriptors into its exclusively owned 4-KiB queue page. Slot offsets are bounded and calculated in bytes (16 bytes per descriptor); writes are followed by a release fence and read-back verification. This stage does not update IQT, enable QI, or expose the descriptor to hardware.

### DRI-4.4.3.2: QI activation preflight

The read-only activation gate rejects a VT-d unit if QI is already enabled (GSTS.QIES), if IQE or ITE is pending in FSTS, or if IQH, IQT, or IQA is nonzero. This prevents the kernel from taking over a queue that may belong to firmware or contain outstanding work. No QI register is written and QI remains disabled. Hardware queue activation and descriptor submission are still pending.

### DRI-4: Isolated DMA
- **DRI-4.1 implemented:** ACPI DMAR discovery now validates the table checksum through the common ACPI path, host physical-address width, reserved header fields, DRHD remapping-unit records, RMRR reserved-memory ranges, and bounded device-scope structures. The ACPI summary exposes sanitized remapping-unit and reserved-region metadata.
- The boot path reports whether DMAR exists and independently verifies that user DMA remains denied. Absence of DMAR is not fatal and never enables DMA.
- **DRI-4.2 implemented and CI-verified:** the VT-d module maps firmware-described register pages as supervisor-only uncached MMIO and reads VER, CAP, ECAP, GSTS, and FSTS. It decodes domain capacity, SAGAW, MGAW, coherency, queued invalidation, and interrupt-remapping support. It performs no register writes and rolls back mappings if discovery fails.
- QEMU smoke attaches an emulated Intel IOMMU and requires a real VT-d hardware-discovery marker, in addition to parser self-checks.
- **DRI-4.3.1 implemented:** allocates one zeroed root table and 256 zeroed context-table pages per remapping unit. All 256 root entries point to their corresponding context table. Every device context entry remains non-present, so this table skeleton cannot authorize DMA. Construction is verified by reading back every root entry and all context-entry slots. Root-table physical addresses are retained for later activation.
- **DRI-4.3.2 implemented and QEMU-verified:** DMAR DRHD device scopes now retain bounded scope type, segment, enumeration ID, starting bus, and up to eight PCI path elements. The parser rejects malformed or oversized paths and its self-check verifies the captured requester path. RMRR scopes continue to be validated without being treated as device authorization.
- **DRI-4.3.3 implemented and QEMU-verified:** PCI endpoint and sub-hierarchy paths can be resolved to a final requester BDF by walking PCI-to-PCI bridge secondary-bus numbers. The resolver rejects unsupported segments, missing functions, non-bridge path elements, and inconsistent bus-number registers. A synthetic multi-hop topology self-check verifies both successful resolution and malformed bridge rejection. Both endpoint (scope type 1) and sub-hierarchy (scope type 2) scopes are now admitted to the per-device domain reservation path; other DMAR scope types remain excluded from endpoint DMA domains.
- **DRI-4.3.4 implemented and QEMU-verified:** resolvable endpoint scopes receive a bounded, per-remapping-unit domain ID reservation. Duplicate requester paths reuse their existing ID; capacity exhaustion and invalid requester IDs fail closed. Domain IDs are unique across requester functions, not merely devices.
- **DRI-4.3.5 implemented and QEMU-verified:** endpoint requester BDFs are written into their bus context tables with the assigned domain ID and a capability-selected second-level address-width encoding. The low context word, including `Present`, remains zero; each entry is read back and the full context table is checked against the domain registry. No second-level page-table pointer or hardware activation is provided in this stage.
- Hardware translation remains disabled: no VT-d command/status register is written, no context entry is made present, and no device domain is active. User DMA remains denied; AHCI stays kernel-owned.
- **DRI-4.3.6 inert second-level roots implemented:** each reserved endpoint domain receives a zeroed, page-aligned second-level root page. The supported legacy AGAW depths (39/48/57-bit) are checked and each root is read back as entirely non-present. The implementation rejects reserved AGAW encodings and places DID/AGAW in their architectural context-entry bit positions. These roots are not attached to context entries and VT-d translation remains disabled.
- **DRI-4.4.1 implemented:** allocates one page-aligned, zeroed 256-entry QI queue for each VT-d unit that advertises queued invalidation. Queue addresses are checked against the host physical-address width, queue memory is read back, and rollback frees it on initialization failure. No QI register is written and QI remains disabled.
- **DRI-4.4.2 implemented:** adds 16-byte-aligned 128-bit descriptor encoding and reserved-bit validation for global/domain context-cache invalidation, global/domain IOTLB invalidation, and fenced status-write completion. Domain IDs and wait-status physical addresses are range-checked. Page-selective invalidation, descriptor submission, QI register programming, and hardware activation are deliberately excluded; QI remains disabled.
- **DRI-4.4.14 QI hardware queue initialization implemented with a coherency gate:** after software-side validation, coherent QI-capable units are preflighted before register writes. The kernel writes IQT=0, programs the validated one-page IQA base, verifies readback, and issues only GCMD.QIE. A bounded poll verifies GSTS.QIES and checks FSTS.IQE/ITE; final IQH/IQT/IQA values are read back. IQT remains zero, so staged descriptors are not submitted. Units that report non-coherent queue memory are explicitly skipped with a warning; QI remains disabled for those units until safe cache-maintenance support exists. TES and IRES are never enabled and context entries remain non-present. On failures after IQA may have become visible to hardware, initialization retains queue/completion/table memory to avoid use-after-free. This is queue setup only, not proof of real-device QI completion or DMA isolation.
- **DRI-4.4.12 IQA register encoding implemented:** validates the page-aligned queue base against the VT-d host address width and encodes the one-page, 256-entry, 128-bit descriptor format (QS=0, DW=0). Reserved/control bits and out-of-range addresses are rejected. This is an encoding/preflight helper only; IQA, IQT, and GCMD are still not written, so QI remains disabled.
- **DRI-4.4.3.3 software staging verified:** QEMU stages validated global context-cache and global IOTLB invalidation descriptors in consecutive slots of each allocated software-owned QI queue, then reads both descriptor words back. Enqueue reserves a software cursor slot and rolls the cursor back if descriptor staging fails. This exercises the actual HHDM queue write path, descriptor validators, and failed-stage rollback. IQT/IQA/GCMD are not written; descriptors are not published to hardware and QI remains disabled.
- **DRI-4.4.3.1 hardware register preflight implemented:** reads the QI head, tail, and address registers only when ECAP advertises QI; validates reserved bits and records the firmware-visible state. This is read-only discovery and does not program IQA/IQT, enable QI, or submit descriptors.
- **DRI-4.4.3 software queue accounting implemented:** adds a bounded 256-entry ring cursor with one reserved slot to distinguish full from empty, ordered completion accounting, empty/full rejection, and wraparound self-checks. QEMU verifies the software state machine. This does not submit descriptors to VT-d hardware, read hardware head/tail registers, or enable QI; hardware remains disabled.
- Remaining DRI-4.4 work: implement and validate QI queue programming, hardware submission/completion, and timeout recovery, then add page-granular mappings and teardown/in-flight DMA fencing. The next software-only gate is transactional enqueue: reserve a ring slot, stage and read back the descriptor, and commit the software tail only after staging succeeds. This remains distinct from publishing IQT to hardware. The software enqueue self-check also injects a staging failure and verifies that the cursor tail is restored. The second-level roots remain empty and unreferenced until those controls are ready. Do not enable user DMA until all of these are verified.

### DRI-5: AHCI migration
Expose a narrow block-device protocol to a user-mode AHCI service only after DRI-1 through DRI-4 are complete. Keep controller reset, command-memory ownership, DMA pinning, timeout recovery, and teardown protected by the broker. Retain the current kernel AHCI path as a fallback during bring-up.

### DRI-6: Adversarial validation
Current QEMU coverage verifies cross-owner endpoint rejection, task capability revocation, invalid Ring 3 endpoint capabilities, invalid user receive buffers, malformed protocol versions/operations/sizes/ranges, and READ-only broker write denial. Remaining adversarial work includes forged-handle fuzzing, stale-generation stress, concurrent multi-task requests, driver crashes during in-flight I/O, request timeouts, device reset, and DMA teardown. Require QEMU regression coverage and hardware testing before declaring the driver isolated.

## Explicit non-goals for the first implementation

- Do not map the complete AHCI BAR into Ring 3.
- Do not grant raw PCI configuration access or unrestricted I/O ports.
- Do not enable bus mastering for a user driver without IOMMU confinement.
- Do not remove the working kernel AHCI implementation before the user-mode path is validated.
- Do not describe registry freezing as driver isolation.

## Completion criteria

Driver isolation is complete only when a driver executes in Ring 3, has no ambient device authority, uses generation-checked capabilities and validated IPC, cannot DMA outside granted memory, and can crash or be terminated without corrupting kernel state or another driver's resources.
