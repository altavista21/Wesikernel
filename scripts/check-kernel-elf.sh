#!/usr/bin/env bash
set -euo pipefail

elf="${1:?Usage: check-kernel-elf.sh <kernel-elf>}"

command -v readelf >/dev/null 2>&1 || {
    printf '%s\n' "ERROR: readelf is required." >&2
    exit 1
}

header="$(readelf -h "$elf")"
grep -Eq 'Class:[[:space:]]+ELF64' <<<"$header"
grep -Eq 'Machine:[[:space:]]+Advanced Micro Devices X86-64' <<<"$header"
grep -Eq 'Type:[[:space:]]+EXEC' <<<"$header"

program_headers="$(readelf -lW "$elf")"

if grep -q 'INTERP' <<<"$program_headers"; then
    printf '%s\n' "ERROR: kernel must not require a dynamic interpreter." >&2
    exit 1
fi

awk '
/^[[:space:]]*LOAD[[:space:]]/ {
    flags = ""
    for (i = 7; i <= NF; i++) {
        if ($i ~ /^[RWE]+$/) {
            flags = flags $i
        }
    }
    if (flags == "") {
        print "ERROR: unable to parse ELF LOAD segment flags." > "/dev/stderr"
        exit 2
    }
    if (flags ~ /W/ && flags ~ /E/) {
        print "ERROR: writable and executable LOAD segment detected." > "/dev/stderr"
        exit 1
    }
    load_count++
}
END {
    if (load_count == 0) {
        print "ERROR: no ELF LOAD segments found." > "/dev/stderr"
        exit 1
    }
}
' <<<"$program_headers"

limine_section="$(readelf -SW "$elf" | awk '/[.]limine_requests[[:space:]]/ { print; found = 1 } END { if (!found) exit 1 }')"

if ! grep -Eq '[[:space:]]WA[[:space:]]' <<<"$limine_section"; then
    printf '%s\n' "ERROR: Limine request section must be writable and non-executable." >&2
    exit 1
fi

printf '%s\n' "ELF security checks passed: ELF64 x86-64, static executable, no W+X LOAD segments, writable non-executable Limine requests."
