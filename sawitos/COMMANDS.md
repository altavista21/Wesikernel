# SawitOS terminal command contract

This is the proposed beginner-friendly command set for the first text-shell release. A command becomes available only after its implementation and tests are merged.

| Command | Purpose | Initial safety |
|---|---|---|
| `help` | Show available commands and examples | Read-only |
| `clear` | Clear the terminal screen | Local console |
| `about` | Show SawitOS name, version, and kernel version | Read-only |
| `date` | Show system date/time when a clock source is available | Read-only |
| `info` | Show CPU, memory, and kernel summary | Read-only |
| `mem` | Show memory totals and current usage | Read-only |
| `disk` | List detected storage devices and capacity | Read-only |
| `ls` | List files and folders in the current directory | Read-only |
| `cd` | Change the current directory | Session-local |
| `pwd` | Show the current directory | Read-only |
| `cat` | Display a text file | Read-only |
| `stat` | Show file size and basic metadata | Read-only |
| `ps` | List processes when process enumeration is exposed | Read-only |
| `whoami` | Show the current user/session identity | Read-only |
| `echo` | Print text | Local console |
| `reboot` | Restart the machine after confirmation | Privileged |

## Usage principles

- `help` must include a one-line explanation and at least one example for each command.
- Unknown commands must say: `Perintah tidak dikenal. Ketik 'help' untuk bantuan.`
- Missing arguments must show a short usage line, not a panic or raw kernel error.
- Paths are quoted when they contain spaces, for example: `cat "catatan saya.txt"`.
- `rm`, `format`, `shutdown`, package installation, and administrator commands are intentionally excluded from the first release.
- Commands requiring unsupported kernel APIs must remain hidden from `help` until those APIs exist.
