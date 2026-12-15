# SawitOS terminal commands

Implemented in the initial Ring 3 shell:

- `help`: show built-in commands.
- `about`: show OS identity.
- `echo teks`: print text.
- `clear`: clear an ANSI-compatible serial terminal.
- `hitung 125 + 75`: checked signed-integer calculator using `+`, `-`, `*`, and `/`.
- `baca /fat32/FILE.TXT`: read up to 512 bytes from an existing file through the task-scoped VFS syscall.
- `tulis /fat32/FILE.TXT teks`: overwrite bytes from offset zero in an existing writable file, up to 512 bytes. This does not create files, truncate files, extend files, or guarantee that trailing old bytes are removed.
- `surat`: print a basic official-letter template.
- `agenda`: print a meeting-minutes template.
- `exit`: end the shell process.

## Filesystem syscall contract

The first user filesystem ABI is deliberately narrow:

- Syscall 13 reads a bounded range from a path.
- Syscall 14 writes a bounded range to an existing path.
- Both calls are restricted to the registered SawitOS shell task.
- Paths are validated by VFS and user buffers are copied through the kernel user-copy boundary.
- Transfer size is capped at 512 bytes per call.
- The current FAT32 backend supports bounded in-place writes only.

## Not yet implemented

Persistent file creation, truncation, append, size-changing writes, safe replace/rename, per-user filesystem permissions, full document editing, CSV record management, keyboard input, framebuffer/display output, graphical desktop, printing, and networking are not implemented yet. COM1 remains the only active console in this milestone.
