# Wesikernel

**A Custom Rust-Based Operating System Kernel**

Wesikernel is an independently developed operating system kernel written in Rust for the x86_64 architecture. It is built on a custom kernel foundation, with a focus on resource management, performance, memory safety, multiprocessing, and hardware control.

Wesikernel uses freestanding Rust (`no_std`) and Limine as its bootloader. It is the technical foundation for a more complete operating system in the future, including the planned SawitOS project.

> **Status:** Under active development and not intended for production use. A successful build or boot does not mean that every kernel feature is complete or ready for everyday use.

## Table of Contents

- [Project Goals](#project-goals)
- [Key Features](#key-features)
- [Architecture](#architecture)
- [Requirements](#requirements)
- [Getting Started](#getting-started)
- [Running in VirtualBox](#running-in-virtualbox)
- [Repository Structure](#repository-structure)
- [Status and Limitations](#status-and-limitations)
- [Contributing](#contributing)

## Project Goals

Wesikernel aims to:

1. Build an independent kernel with direct control over hardware resources.
2. Provide a structured foundation for memory and process management.
3. Support multicore systems and task scheduling.
4. Develop inter-task communication and capability-based access control.
5. Limit the impact of component failures through driver isolation.
6. Serve as the foundation for a native operating system that can grow incrementally.

## Key Features

### 1. Freestanding Rust

- Written in Rust using `#![no_std]` and `#![no_main]`.
- Does not depend on a host operating system runtime.
- Uses a release profile with size optimizations and link-time optimization (LTO).
- Benefits from Rust's type checking and memory-safety guarantees, while still requiring careful auditing of `unsafe` code and hardware interactions.

### 2. Memory Management

- Physical Memory Manager (PMM).
- Virtual Memory Manager (VMM).
- x86_64 paging.
- Page protection and NX support.

### 3. Multiprocessing

- Symmetric Multiprocessing (SMP) support.
- Secondary CPU initialization.
- Per-CPU run queues.
- Scheduler, cooperative yielding, and context switching.

### 4. Communication and Access Control

- Inter-Process Communication (IPC).
- Capability table with owner and permission checks.
- Generation-checked handles.
- Capability revocation.
- System call validation and user-mode buffer access checks.

### 5. Driver Isolation Foundation

Wesikernel is developing separation between the kernel (Ring 0) and user-mode processes (Ring 3), including IPC endpoints and a device broker. The design goal is to prevent untrusted drivers from receiving unrestricted direct access to kernel memory or hardware.

### 6. Hardware Support

- PCI device discovery.
- ACPI and interrupt controllers.
- AHCI/SATA storage driver.
- Block device layer.
- Intel VT-d / IOMMU foundations and fail-closed DMA policies.

These features are at different levels of maturity. See [Status and Limitations](#status-and-limitations).

## Architecture

| Area | Implementation / Technology |
|---|---|
| CPU architecture | x86_64 |
| Language | Rust |
| Runtime model | Freestanding, `no_std` |
| Bootloader | Limine |
| Memory | PMM, VMM, paging |
| Multiprocessing | SMP |
| Scheduling | Kernel scheduler |
| Communication | IPC |
| Access control | Capability system |
| Storage | AHCI/SATA and block layer |
| DMA protection | Intel VT-d foundation |
| Boot testing | QEMU |
| Build system | Cargo |

## Requirements

The following instructions are intended for a 64-bit Linux development environment.

Required tools:

- Rust toolchain and Cargo.
- Rust target `x86_64-unknown-none`.
- Git.
- QEMU for boot testing.
- Xorriso and build utilities for creating the ISO image.
- The Limine binary release required by the project configuration.

### Install tools on Ubuntu/Debian

```bash
sudo apt update
sudo apt install -y build-essential binutils qemu-system-x86 xorriso git
```

Install the Rust target:

```bash
rustup target add x86_64-unknown-none
```

## Getting Started

### 1. Clone the repository

```bash
git clone https://github.com/altavista21/Wesikernel.git
cd Wesikernel
```

### 2. Check code formatting

```bash
cargo fmt --all -- --check
```

### 3. Build the kernel

```bash
cargo build --locked --release
```

The resulting kernel binary is located at:

```text
target/x86_64-unknown-none/release/wesikernel
```

### 4. Prepare Limine

Download the Limine binary release pinned by the repository's build workflow and extract the archive into a directory. The directory must contain the Limine boot files required by the build script, including:

- `limine-bios.sys`
- `limine-bios-cd.bin`
- `limine-uefi-cd.bin`
- `BOOTX64.EFI`

The repository's current CI workflow uses Limine binary release **v12.11.3** and verifies the archive checksum before use.

### 5. Create a bootable ISO

Run this command from the repository root:

```bash
bash scripts/build-iso.sh \
  target/x86_64-unknown-none/release/wesikernel \
  /path/to/limine-binary \
  dist/wesikernel.iso
```

Replace `/path/to/limine-binary` with the path to the extracted Limine directory.

If the command succeeds, the ISO image will be available at:

```text
dist/wesikernel.iso
```

The script prepares BIOS and UEFI boot media for x86_64. Successfully creating the ISO does not guarantee compatibility with every physical computer.

### 6. Run the QEMU boot test

```bash
bash scripts/run-qemu-smoke.sh \
  target/x86_64-unknown-none/release/wesikernel \
  /path/to/limine-binary
```

This script creates temporary test media, launches QEMU, checks serial output for required boot and self-check markers, and fails if required markers are missing or the kernel reports an error or panic.

QEMU testing covers the virtual hardware configuration defined by the test script. It does not replace physical hardware testing or a comprehensive security audit.

## Running in VirtualBox

1. Build the ISO using the instructions above.
2. Open Oracle VM VirtualBox and create a new virtual machine.
3. Select an appropriate 64-bit operating system profile.
4. Allocate memory and create a virtual disk for the test machine.
5. Open **Settings → Storage** and attach `dist/wesikernel.iso` as an optical disk.
6. Enable EFI in the System settings if you want to test the UEFI boot path.
7. Start the virtual machine from the ISO.

Start with a simple configuration. Boot results may vary depending on the virtual firmware, virtual devices, and exposed CPU features. Do not use important disks or data for kernel experiments.

## Repository Structure

The main repository layout:

```text
Wesikernel/
├── .cargo/
├── .github/
│   └── workflows/
├── docs/
│   └── driver-isolation.md
├── scripts/
│   ├── build-iso.sh
│   ├── check-kernel-elf.sh
│   └── run-qemu-smoke.sh
├── src/
│   ├── acpi.rs
│   ├── ahci.rs
│   ├── apic.rs
│   ├── block.rs
│   ├── capability.rs
│   ├── device_broker.rs
│   ├── dma_policy.rs
│   ├── driver.rs
│   ├── driver_protocol.rs
│   ├── ipc.rs
│   ├── memory.rs
│   ├── pmm.rs
│   ├── scheduler.rs
│   ├── smp.rs
│   ├── syscall.rs
│   ├── vmm.rs
│   └── vtd.rs
├── Cargo.toml
├── limine.conf
└── linker.ld
```

This is a list of major components, not an exhaustive list of every file in the repository.

## Status and Limitations

Wesikernel is still under development. Based on the current implementation and technical documentation:

| Component | Status |
|---|---|
| Limine boot | Implemented |
| PMM and VMM | Implemented |
| SMP and scheduler | Implementation and self-checks available |
| IPC and capabilities | Implementation and QEMU tests available |
| Ring 3 lifecycle and IPC endpoints | Incremental implementation and tests available |
| Device broker and block reads | Initial path and tests available |
| AHCI/SATA | Implementation and QEMU tests available |
| Intel VT-d | Runtime QI, context-cache/IOTLB invalidation, context publication, and TES activation after all PCI bus mastering has been verified disabled |
| Granular DMA mapping | Per-domain 4 KiB mappings, read/write permissions, PMM pinning, runtime IOTLB invalidation, and unmap tests available |
| AHCI requester domain | QEMU: PCI 00:1f.2 is mapped to unit 0, DID 5; context is published during global activation |
| AHCI quiescence | QEMU verifies idle ports, stopped command/FIS engines, and disabled PCI bus mastering |
| Device DMA through VT-d | TES is enabled after quiescence in the QEMU configuration; bus mastering remains disabled, so device DMA is not re-enabled |
| Filesystem interface (VFS + FAT32) | FAT32 short names and ASCII long filenames, generated 8.3 aliases, automatic directory-cluster growth, create/truncate/append, and cluster-extending writes; QEMU self-checks added for long names and directory growth |
| SawitOS Ring 3 shell | Shell, PS/2 keyboard and mouse polling, framebuffer launcher, single-window move/minimize/close controls, quoted long paths, 4 KiB text editor, and chunked CSV viewing |
| Failure isolation (software baseline) | QEMU: Ring 3 fault isolation, capability revocation, DMA quarantine, and fail-closed retirement checks are available; physical DMA faults and real-device audits are still pending |
| Full user-mode driver | Not complete; the Ring 3 block service still relies on the broker and the AHCI driver remains in Ring 0 |
| Physical hardware validation | Not complete; firmware RMRR, in-flight DMA failures, controller timeouts/resets, and VT-d coverage must be tested on physical hardware |

The AHCI driver is still a trusted Ring 0 driver. Enabling TES after all PCI bus mastering has been disabled demonstrates the translation-activation path in the test configuration; it does not establish readiness to allow device DMA. RMRR enforcement, requester coverage on physical firmware, failure recovery, and real-device IOMMU validation remain prerequisites before bus mastering can be re-enabled. User DMA remains denied.

The SawitOS bootstrap now includes a framebuffer desktop launcher with Terminal, Surat, Notulen, and Data CSV icons. A polled PS/2 mouse can open an app from its icon, move the active window, minimize it, or close it. The window manager is intentionally single-window for now. The Ring 3 shell supports quoted ASCII long filenames, FAT32 directory-chain growth, a 4 KiB line-based text editor, and CSV output streamed in 512-byte filesystem operations with framebuffer scrolling. It is not a multi-window desktop, graphical spreadsheet, or general Linux/Windows application environment. The recent feature changes still require a fresh CI/QEMU run before they can be treated as validated.

## Contributing

Contributions and technical discussions can focus on:

- Rust systems programming.
- Kernel and operating system architecture.
- Memory management.
- SMP and scheduling.
- IPC and capability security.
- Hardware drivers.
- IOMMU and DMA isolation.
- Boot testing and kernel reliability.

Every change should include formatting checks, a build, and relevant tests. Changes to memory, interrupt, DMA, or driver code require particular care because they can affect kernel stability and security.

## Documentation

- [Driver Isolation Design](docs/driver-isolation.md)
- [Kernel Readiness v1.0](docs/kernel-readiness.md)
- [GitHub Repository](https://github.com/altavista21/Wesikernel)

## License

See the `LICENSE` file in the repository for the project's license terms.

---

**Wesikernel**  
*Building an independent kernel, one layer at a time.*
