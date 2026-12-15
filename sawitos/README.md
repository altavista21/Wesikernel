# SawitOS

SawitOS is the lightweight administrative operating-system layer being built on Wesikernel. The current branch includes a Ring 3 terminal, PS/2 keyboard input, a simple framebuffer desktop surface, FAT32-backed file operations, a small text editor, document templates, and basic CSV commands.

## Current capabilities

- Ring 3 shell with `help`, `about`, `echo`, `clear`, `hitung`, and `exit`.
- Read, create, overwrite, truncate, and append files through authorized filesystem syscalls.
- FAT32 short-name file creation, cluster allocation, extending writes, and cluster release on truncate.
- Text editor that accepts multiple lines and saves up to 512 bytes.
- Surat and notulen templates that can be saved and edited.
- CSV creation, row append, and a simple terminal table view.
- QEMU integration checks for FAT32 lookup, in-place writes, writes past EOF, file creation, readback, truncation, and Ring 3 create/append syscalls.

## Shell commands

| Command | Purpose |
|---|---|
| `help` | Show available commands |
| `about` | Show SawitOS information |
| `baca PATH` | Read a text file |
| `tulis PATH TEKS` | Create or replace a file with one line of text |
| `edit PATH` | Open the line-based text editor |
| `surat PATH` | Save a formal-letter template |
| `agenda PATH` | Save a meeting-minutes template |
| `csv PATH` | Display CSV rows with columns separated in the terminal |
| `csv-buat PATH HEADER` | Create a CSV file with a header row |
| `csv-tambah PATH BARIS` | Append a CSV row |
| `hitung A OP B` | Calculate using `+`, `-`, `*`, or `/` |

Example:

```text
surat /fat32/SURAT.TXT
edit /fat32/SURAT.TXT
csv-buat /fat32/DATA.CSV id,nama,alamat
csv-tambah /fat32/DATA.CSV 1,Budi,Semarang
csv /fat32/DATA.CSV
```

## Current limits

- The initial file-creation path supports FAT32 8.3 names. Existing long filenames can be read when present, but new long-filename entries are not created yet.
- File creation uses an existing directory slot. Directory-cluster growth and directory creation are not implemented yet.
- The text editor and terminal read view are limited to 512 bytes per document/read operation. The Ring 3 filesystem ABI transfers at most 512 bytes per syscall; applications can use multiple offset-based writes for larger files.
- The FAT32 backend currently caps an individual file at 64 MiB.
- The CSV view is a lightweight terminal rendering, not a spreadsheet GUI. CSV quoting is preserved for display; no formula engine or spreadsheet editing is provided.
- The framebuffer currently provides a basic desktop surface and terminal text mirror. Window management, mouse interaction, and clickable app launching are not complete.
- QEMU tests do not replace physical hardware validation.

## Build and test

From the repository root:

```bash
cargo fmt --all -- --check
rustfmt --edition 2024 --check sawitos/src/main.rs
cargo build --locked --release
bash scripts/run-qemu-smoke.sh target/x86_64-unknown-none/release/wesikernel /path/to/limine-binary
```

SawitOS is developed on the `sawitos-bootstrap` branch. It is not merged into `main`.
