# SawitOS

SawitOS is a planned lightweight x86_64 operating system built on Wesikernel. It is maintained as a separate OS layer and is not part of ApinOS.

## Initial goal

Deliver a small, understandable system that boots reliably and offers a beginner-friendly command-line environment. The first release prioritizes useful system tools over a large application catalog or a graphical desktop.

## Important status

**Bootstrap only.** This directory currently contains the initial product scope and command contract. It is not yet a bootable SawitOS image, and none of the commands below should be described as implemented until their executable code and tests exist.

The current Wesikernel provides serial diagnostics, Ring 3 task support, IPC/syscall foundations, a block layer, VFS, and a FAT32 backend. Its current syscall ABI does not yet expose general console input/output to Ring 3. The VFS/FAT32 path is also a constrained initial implementation: file creation, truncation, append, and size-changing writes are not supported. These gaps must be addressed before a real interactive shell and normal file-management tools can work.

## Design rules

- Keep the kernel and SawitOS userland as distinct layers.
- Keep device access and privileged operations in the trusted kernel broker.
- Start with a text shell; do not claim a desktop, networking, USB, audio, or broad hardware support.
- Never show a command as available unless it is implemented and covered by a test.
- Use short command names, Indonesian-friendly help text, predictable output, and clear error messages.
- Destructive operations must ask for confirmation.
- Prefer safe read-only commands until filesystem write semantics are complete.

## Planned first boot experience

1. Boot through Limine.
2. Initialize the kernel and required services.
3. Start a Ring 3 SawitOS init process.
4. Start the shell after a console service is available.
5. Show a prompt and concise help hint.

## Planned terminal commands

See [COMMANDS.md](COMMANDS.md) for the proposed command contract. The names are a design target, not an implementation claim.

## Integration gates

1. Add a bounded console syscall/service for Ring 3 input and output, with ABI documentation and QEMU tests.
2. Add a small userland runtime and a verified ELF launch path for SawitOS init.
3. Implement a shell with line editing, command parsing, and a fixed command registry.
4. Connect only the VFS operations that the kernel actually supports.
5. Add QEMU boot tests that verify the shell prompt and each implemented command.
6. Produce a SawitOS-specific bootable ISO only after those tests pass.

## Build status

No SawitOS executable or ISO exists yet. Wesikernel's existing build artifacts are kernel artifacts, not SawitOS releases.
