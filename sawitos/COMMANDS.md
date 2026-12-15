# SawitOS terminal commands

Implemented in the initial Ring 3 shell:
- `help`: show built-in commands.
- `about`: show OS identity.
- `echo teks`: print text.
- `clear`: clear an ANSI-compatible serial terminal.
- `hitung 125 + 75`: checked signed-integer calculator using `+`, `-`, `*`, and `/`.
- `surat`: print a basic official-letter template.
- `agenda`: print a meeting-minutes template.
- `exit`: end the shell process.

Not yet implemented: file creation/editing, persistent notes, spreadsheet editing, printing, graphical desktop, keyboard/display drivers, networking, and a general filesystem syscall API. Templates print to the terminal and do not save documents.
