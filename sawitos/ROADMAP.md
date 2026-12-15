# SawitOS implementation roadmap

## Stage 0: Scope and kernel contract
- [x] Establish separate SawitOS scope under its own bootstrap branch.
- [x] Define the initial command contract.
- [x] Record known kernel/userland integration gaps.
- [ ] Create a dedicated SawitOS GitHub repository when repository creation is available.

## Stage 1: Console foundation
- [ ] Add bounded Ring 3 console input/output API to Wesikernel.
- [ ] Define terminal behavior: UTF-8 policy, line length limit, backspace, newline, and EOF/error handling.
- [ ] Add QEMU tests for input, output, invalid buffers, and task termination.
- [ ] Keep serial output as diagnostics; do not confuse serial logging with a complete user console.

## Stage 2: SawitOS init and shell
- [ ] Build a minimal no_std Ring 3 init executable.
- [ ] Start init from the kernel's verified user ELF loader.
- [ ] Implement shell prompt, line editing, tokenizer, quoted arguments, and command registry.
- [ ] Implement help/about/echo/clear first.

## Stage 3: Read-only system tools
- [ ] Implement info and mem using documented kernel query APIs.
- [ ] Implement disk using the block-device information interface.
- [ ] Implement ls/cd/pwd/cat/stat using the VFS contract.
- [ ] Add ps only after safe process enumeration is exposed.

## Stage 4: Safe file operations and release image
- [ ] Extend filesystem semantics before exposing create/delete/append/truncate.
- [ ] Add confirmation and error handling for destructive operations.
- [ ] Build a SawitOS-specific Limine ISO.
- [ ] Verify boot and command behavior in QEMU.
- [ ] Publish only the features proven by CI.

## Out of scope for the first release
- Graphical desktop and window manager.
- Networking, Wi-Fi, Bluetooth, USB, audio, GPU acceleration.
- Linux/Windows application compatibility.
- Package manager and multi-user permissions.
- Unrestricted user-mode device DMA.
