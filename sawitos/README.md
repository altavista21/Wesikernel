# SawitOS

SawitOS is a planned lightweight x86_64 operating system built on Wesikernel. It is maintained as a separate OS layer and is not part of ApinOS.

## Initial goal

Deliver a small, understandable system that boots reliably and offers a beginner-friendly command-line environment. The first release prioritizes useful system tools over a large application catalog or a graphical desktop.

## Important status

**Early shell and bounded filesystem milestone.** The kernel build compiles a separate SawitOS Ring 3 shell ELF, loads it through the ELF loader, and starts it after kernel self-checks. Bounded COM1 input/output syscalls are available. Task-scoped VFS read and in-place write syscalls now expose existing files to the SawitOS shell through checked user-copy buffers. The shell has `baca` and `tulis` commands in addition to its calculator and administrative text templates. The filesystem API is intentionally limited: it cannot create, truncate, append, or extend files. This is not yet a general-purpose office workstation: input/output is serial-only and there is no graphical display or keyboard driver.

The current Wesikernel provides serial diagnostics, Ring 3 task support, IPC/syscall foundations, a block layer, VFS, and a FAT32 backend. SawitOS console and filesystem syscalls are bounded and restricted to the registered shell task. FAT32 file creation, truncation, append, and size-changing writes remain unsupported. The shell still uses COM1 serial input/output; PS/2 keyboard support, a framebuffer console, and a graphical desktop remain future work.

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

1. [x] Add bounded Ring 3 console syscalls over COM1.
2. [x] Build a separate SawitOS shell ELF and load it through the verified ELF loader.
3. [x] Launch the shell as a Ring 3 task with basic line editing and a fixed command set.
4. [ ] Add a safe user-facing VFS API before exposing file commands.
5. [ ] Verify shell launch and calculator bounds in QEMU CI.
6. [ ] Produce a SawitOS-specific ISO after the full shell test suite passes.

## Build status

No SawitOS executable or ISO exists yet. Wesikernel's existing build artifacts are kernel artifacts, not SawitOS releases.


## Ring 3 filesystem verification

At startup, the shell performs a bounded filesystem self-check against the QEMU FAT32 fixture. It reads the known `HELLO.TXT` text, writes the existing first 32 bytes of `MULTI.BIN` back unchanged, then reads them again for comparison. This validates the user syscall path without modifying fixture contents. The check is skipped with a warning when no mounted test filesystem is available.

This does not add file creation, truncation, append, or file growth. Those remain backend work, and document/CSV persistence is not yet available.
