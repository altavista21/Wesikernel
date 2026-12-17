#!/usr/bin/env bash
set -euo pipefail

iso="${1:?Usage: run-qemu-boot-smoke.sh <bootable-iso>}"
[[ -f "$iso" ]] || {
    printf 'ERROR: bootable ISO not found: %s\n' "$iso" >&2
    exit 1
}

for command in qemu-system-x86_64 timeout; do
    command -v "$command" >/dev/null 2>&1 || {
        printf 'ERROR: required command not found: %s\n' "$command" >&2
        exit 1
    }
done

bios_firmware=""
for candidate in /usr/share/seabios/bios-256k.bin /usr/share/seabios/bios.bin; do
    if [[ -f "$candidate" ]]; then
        bios_firmware="$candidate"
        break
    fi
done
[[ -n "$bios_firmware" ]] || {
    printf '%s\n' 'ERROR: SeaBIOS firmware not found in /usr/share/seabios.' >&2
    exit 1
}

ovmf_code=""
ovmf_vars_template=""
for suffix in _4M ""; do
    code_candidate="/usr/share/OVMF/OVMF_CODE${suffix}.fd"
    vars_candidate="/usr/share/OVMF/OVMF_VARS${suffix}.fd"
    if [[ -f "$code_candidate" && -f "$vars_candidate" ]]; then
        ovmf_code="$code_candidate"
        ovmf_vars_template="$vars_candidate"
        break
    fi
done
[[ -n "$ovmf_code" && -n "$ovmf_vars_template" ]] || {
    printf '%s\n' 'ERROR: matching OVMF_CODE and OVMF_VARS firmware pair not found in /usr/share/OVMF.' >&2
    find /usr/share/OVMF -maxdepth 1 -type f -printf '%f\n' 2>/dev/null | sort >&2 || true
    exit 1
}

work_dir="$(mktemp -d)"
trap 'rm -rf "$work_dir"' EXIT

run_boot_check() {
    local mode="$1"
    local log="$2"
    shift 2
    local status

    set +e
    timeout --signal=TERM --kill-after=5s 25s qemu-system-x86_64 \
        -machine q35 \
        -cpu max \
        -m 512M \
        "$@" \
        -cdrom "$iso" \
        -boot d \
        -display none \
        -serial "file:$log" \
        -monitor none \
        -no-reboot \
        -no-shutdown
    status=$?
    set -e

    if [[ "$status" -ne 124 ]]; then
        printf 'ERROR: QEMU %s boot exited unexpectedly with status %s\n' "$mode" "$status" >&2
        [[ -f "$log" ]] && cat "$log" >&2
        exit 1
    fi

    if ! grep -Fq 'Wesikernel: boot sequence started' "$log"; then
        printf 'ERROR: QEMU %s boot did not reach the kernel boot marker.\n' "$mode" >&2
        cat "$log" >&2
        exit 1
    fi

    printf '[PASS] QEMU %s reached: Wesikernel: boot sequence started\n' "$mode"
}

printf 'BIOS firmware: %s\n' "$bios_firmware"
run_boot_check BIOS "$work_dir/bios.log" -bios "$bios_firmware"

printf 'UEFI firmware: %s\n' "$ovmf_code"
printf 'UEFI variables template: %s\n' "$ovmf_vars_template"
ovmf_vars="$work_dir/OVMF_VARS.fd"
cp "$ovmf_vars_template" "$ovmf_vars"
run_boot_check UEFI "$work_dir/uefi.log" \
    -drive "if=pflash,format=raw,readonly=on,file=$ovmf_code" \
    -drive "if=pflash,format=raw,file=$ovmf_vars"

printf '%s\n' 'QEMU BIOS and UEFI ISO boot smoke tests passed.'
