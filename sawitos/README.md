# SawitOS

SawitOS is a lightweight x86_64 administrative operating-system layer built on Wesikernel. It is separate from ApinOS.

## Current bootstrap

The current branch includes:

- A Limine framebuffer desktop with Terminal, Surat, Notulen, and Data CSV icons.
- A Ring 3 administrative shell with Indonesian command help.
- PS/2 keyboard input and polled three-byte PS/2 mouse input.
- Mouse-driven icon launch, single-window dragging, minimize, restore, and close controls.
- A task-scoped Ring 3 filesystem API. Each filesystem syscall transfers at most 512 bytes; the shell combines multiple calls for larger documents.
- FAT32 file creation with ASCII long filenames, generated 8.3 aliases, automatic directory-cluster allocation, truncation, append, and extending writes.
- Quoted file paths, for example: `edit "/fat32/Quarterly Administration Report.txt"`.
- A line-based text editor with a 4,096-byte document limit.
- CSV creation, row append, and streaming display beyond the first 512 bytes. The framebuffer terminal scrolls as output grows.

## Commands

| Command | Purpose |
|---|---|
| `help` | Show command list |
| `about` | Show system information |
| `baca PATH` | Read the first 512 bytes |
| `tulis PATH TEKS` | Create or replace a text file |
| `edit PATH` | Enter the line-based editor |
| `surat PATH` | Create a formal-letter template |
| `agenda PATH` | Create meeting-minutes template |
| `csv PATH` | Display CSV rows |
| `csv-buat PATH HEADER` | Create a CSV with a header |
| `csv-tambah PATH BARIS` | Append one CSV row |
| `hitung A OP B` | Calculate using +, -, *, / |
| `clear` | Clear the active terminal view |
| `exit` | Exit the shell task |

Quote a path when it contains spaces. Example:

```text
surat "/fat32/Surat Dinas.txt"
edit "/fat32/Surat Dinas.txt"
csv "/fat32/Data Administrasi.csv"
```

The desktop Surat and Notulen icons create their templates in FAT32. The Data CSV icon opens `/fat32/Data.csv`; a small default file is created at shell startup if it does not already exist.

## Build and test

From the repository root:

```bash
cargo fmt --all -- --check
rustfmt --edition 2024 --check sawitos/src/main.rs
cargo build --locked --release
bash scripts/run-qemu-smoke.sh target/x86_64-unknown-none/release/wesikernel /path/to/limine-binary
```

The QEMU smoke test checks Ring 3 filesystem operations, including an ASCII long filename, directory growth, a 2,048-byte document transfer, and a CSV file read in multiple 512-byte chunks.

## Current limits

- Long filenames are ASCII-only. Unicode UTF-16 LFN names are not created by the current backend.
- New files are created inside existing directories. Directory chains grow automatically, but a `mkdir` command is not provided.
- The text editor holds up to 4,096 bytes per document; its input line is limited to 128 bytes.
- A filesystem syscall still transfers at most 512 bytes. Larger files are handled by repeated offset-based calls.
- CSV is a simple terminal table view. It does not provide spreadsheet formulas, cell selection, or a graphical grid editor.
- The desktop currently manages one active window, not multiple independent application windows.
- Mouse input uses the legacy PS/2 controller and is polled while the shell reads input.
- QEMU validation does not replace physical hardware testing. A fresh CI/QEMU run is still required for the newest changes.

The existing ISO workflow builds the Wesikernel boot ISO with the SawitOS Ring 3 shell embedded. It is not yet a separately branded SawitOS release ISO.
