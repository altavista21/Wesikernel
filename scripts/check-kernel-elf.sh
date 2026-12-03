#!/usr/bin/env bash
set -euo pipefail

elf="$1"
if [[ -z "$elf" ]]; then
    printf '%s\n' "ERROR: Usage: check-kernel-elf.sh <kernel-elf>" >&2
    exit 1
fi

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


# Limine requires load segments with different permissions to occupy disjoint pages.
if ! awk '
function hex_value(value, result, i, digit) {
    sub(/^0x/, "", value)
    result = 0
    for (i = 1; i <= length(value); i++) {
        digit = index("0123456789abcdef", tolower(substr(value, i, 1))) - 1
        if (digit < 0) {
            print "ERROR: invalid hexadecimal ELF program-header field." > "/dev/stderr"
            exit 2
        }
        result = result * 16 + digit
    }
    return result
}
/^[[:space:]]*LOAD[[:space:]]/ {
    start = hex_value($3)
    size = hex_value($6)
    first_page = int(start / 4096)
    end_page = int((start + size + 4095) / 4096)

    if (size == 0 || end_page <= first_page) {
        print "ERROR: invalid or empty ELF LOAD segment." > "/dev/stderr"
        exit 1
    }
    if (load_count > 0 && first_page < previous_end_page) {
        print "ERROR: ELF LOAD segments with different permissions share a memory page." > "/dev/stderr"
        exit 1
    }

    previous_end_page = end_page
    load_count++
}
END {
    if (load_count == 0) {
        print "ERROR: no ELF LOAD segments found for page-boundary validation." > "/dev/stderr"
        exit 1
    }
}
' <<<"$program_headers"; then
    exit 1
fi

limine_section="$(readelf -SW "$elf" | awk 'index($0, ".limine_requests") { print; found = 1 } END { if (!found) exit 1 }')" || {
    printf '%s\n' "ERROR: Limine request section is missing." >&2
    exit 1
}

if ! awk '
{
    writable = 0
    allocatable = 0
    executable = 0

    for (i = 1; i <= NF; i++) {
        if ($i ~ /^[A-Z]+$/) {
            if ($i ~ /W/) writable = 1
            if ($i ~ /A/) allocatable = 1
            if ($i ~ /X/) executable = 1
        }
    }

    if (!writable || !allocatable || executable) {
        exit 1
    }
}
' <<<"$limine_section"; then
    printf '%s\n' "ERROR: Limine request section must be writable, allocatable, and non-executable." >&2
    printf '%s\n' "$limine_section" >&2
    exit 1
fi


trampoline_section="$(readelf -SW "$elf" | awk '$3 == ".rodata.ap_trampoline" { print; found = 1 } END { if (!found) exit 1 }')" || {
    printf '%s\\n' "ERROR: AP trampoline template section is missing." >&2
    exit 1
}
trampoline_size_hex="$(awk '{ print $7 }' <<<"$trampoline_section")"
if [[ ! "$trampoline_size_hex" =~ ^[0-9a-fA-F]+$ ]]; then
    printf '%s\\n' "ERROR: unable to parse AP trampoline template size." >&2
    exit 1
fi
trampoline_size=$((16#$trampoline_size_hex))
if (( trampoline_size == 0 || trampoline_size > 0x0f00 )); then
    printf '%s\\n' "ERROR: AP trampoline template must fit before offset 0x0f00." >&2
    exit 1
fi

trampoline_relocations="$(objdump -r -j .rodata.ap_trampoline "$elf")"
if grep -Eq 'R_X86_64_[A-Z0-9_]+' <<<"$trampoline_relocations"; then
    printf '%s\\n' "ERROR: AP trampoline contains link-time relocations." >&2
    printf '%s\\n' "$trampoline_relocations" >&2
    exit 1
fi

printf '%s\n' "ELF security checks passed: ELF64 x86-64, static executable, no W+X LOAD segments, disjoint LOAD pages, writable allocatable non-executable Limine requests."
