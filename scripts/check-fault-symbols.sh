#!/usr/bin/env bash
set -euo pipefail

elf="${1:?Usage: check-fault-symbols.sh <kernel-elf> [fault-rip]}"
rip="${2:-}"

for command in nm addr2line readelf; do
    command -v "$command" >/dev/null 2>&1 || {
        printf 'ERROR: required command not found: %s\n' "$command" >&2
        exit 1
    }
done

[[ -f "$elf" ]] || {
    printf 'ERROR: kernel ELF not found: %s\n' "$elf" >&2
    exit 1
}

if [[ -z "$rip" ]]; then
    symbol_address="$(nm -n --defined-only "$elf" | awk '$3 == "wesikernel_exception_handler" { print $1; exit }')"
    [[ -n "$symbol_address" ]] || {
        printf '%s\n' 'ERROR: wesikernel_exception_handler symbol is missing.' >&2
        exit 1
    }
    rip="0x$symbol_address"
fi

resolved="$(addr2line -f -C -e "$elf" "$rip")"
symbol="$(sed -n '1p' <<<"$resolved")"
source_location="$(sed -n '2p' <<<"$resolved")"

if [[ "$symbol" == "??" || "$source_location" == "??:0" || "$source_location" == "??:?" ]]; then
    printf 'ERROR: RIP %s could not be resolved to a symbol and source line.\n' "$rip" >&2
    printf '%s\n' "$resolved" >&2
    exit 1
fi

if [[ -z "${2:-}" && "$symbol" != "wesikernel_exception_handler" ]]; then
    printf 'ERROR: exception handler address resolved to unexpected symbol: %s\n' "$symbol" >&2
    exit 1
fi

printf '[OK] Fault RIP resolution: rip=%s symbol=%s source=%s\n' "$rip" "$symbol" "$source_location"
