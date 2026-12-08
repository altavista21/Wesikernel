# Wesikernel Driver Isolation Design

Status: architecture baseline, implementation not yet complete.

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
Define fixed-capacity, allocation-free capability objects, generation-checked handles, per-task ownership, rights, and revocation. Define a versioned driver IPC request ABI. Add negative self-checks for stale, forged, wrong-owner, and insufficient-rights handles.

### DRI-2: User driver process lifecycle
Add a supported way to create a driver task with its own address space and entry point. Install only the user mappings, IPC endpoint, and capability handles explicitly granted to it. This stage depends on safe user-mode interrupt/exception return and task teardown.

### DRI-3: Kernel device broker
Move device ownership and hardware-changing operations behind broker entry points. Validate every request against the caller's capabilities. Keep PCI configuration, MMIO, DMA, and reset operations in Ring 0 initially.

### DRI-4: Isolated DMA
Detect and initialize an IOMMU before allowing device-controlled DMA from user-owned buffers. If IOMMU isolation is unavailable or unverified, deny direct user-driver DMA and use kernel-owned bounce buffers.

### DRI-5: AHCI migration
Expose a narrow block-device protocol to a user-mode AHCI service only after DRI-1 through DRI-4 are complete. Keep controller reset, command-memory ownership, DMA pinning, timeout recovery, and teardown protected by the broker. Retain the current kernel AHCI path as a fallback during bring-up.

### DRI-6: Adversarial validation
Test invalid handles, stale generations, cross-task handle use, oversized and malformed IPC, invalid user pointers, driver crashes, request timeouts, device reset, and DMA teardown. Require QEMU regression coverage and hardware testing before declaring the driver isolated.

## Explicit non-goals for the first implementation

- Do not map the complete AHCI BAR into Ring 3.
- Do not grant raw PCI configuration access or unrestricted I/O ports.
- Do not enable bus mastering for a user driver without IOMMU confinement.
- Do not remove the working kernel AHCI implementation before the user-mode path is validated.
- Do not describe registry freezing as driver isolation.

## Completion criteria

Driver isolation is complete only when a driver executes in Ring 3, has no ambient device authority, uses generation-checked capabilities and validated IPC, cannot DMA outside granted memory, and can crash or be terminated without corrupting kernel state or another driver's resources.
