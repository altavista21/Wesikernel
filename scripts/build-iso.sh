#!/usr/bin/env bash
set -euo pipefail

kernel_elf="${1:?Usage: build-iso.sh <kernel-elf> <limine-binary-directory> <output-iso>}"
limine_root="${2:?Usage: build-iso.sh <kernel-elf> <limine-binary-directory> <output-iso>}"
output_iso="${3:?Usage: build-iso.sh <kernel-elf> <limine-binary-directory> <output-iso>}"

for command in xorriso make find install python3 mkfs.fat mcopy; do
    command -v "$command" >/dev/null 2>&1 || {
        printf 'ERROR: required command not found: %s\n' "$command" >&2
        exit 1
    }
done

[[ -f "$kernel_elf" ]] || {
    printf 'ERROR: kernel ELF not found: %s\n' "$kernel_elf" >&2
    exit 1
}
[[ -d "$limine_root" ]] || {
    printf 'ERROR: Limine binary directory not found: %s\n' "$limine_root" >&2
    exit 1
}
[[ -f limine.conf ]] || {
    printf '%s\n' 'ERROR: limine.conf not found in repository root.' >&2
    exit 1
}

find_limine_file() {
    local name="$1"
    local result
    result="$(find "$limine_root" -type f -name "$name" -print -quit)"
    if [[ -z "$result" ]]; then
        printf 'ERROR: Limine release is missing %s\n' "$name" >&2
        exit 1
    fi
    printf '%s\n' "$result"
}

bios_sys="$(find_limine_file limine-bios.sys)"
limine_dir="$(dirname "$bios_sys")"
if [[ ! -x "$limine_dir/limine" ]]; then
    make -C "$limine_dir"
fi
limine_tool="$limine_dir/limine"
[[ -x "$limine_tool" ]] || {
    printf 'ERROR: Limine host utility was not built in %s\n' "$limine_dir" >&2
    exit 1
}

bios_cd="$(find_limine_file limine-bios-cd.bin)"
uefi_cd="$(find_limine_file limine-uefi-cd.bin)"
uefi_loader="$(find_limine_file BOOTX64.EFI)"

output_dir="$(dirname "$output_iso")"
mkdir -p "$output_dir"
work_dir="$(mktemp -d)"
trap 'rm -rf "$work_dir"' EXIT
iso_root="$work_dir/iso-root"
mkdir -p "$iso_root/boot" "$iso_root/EFI/BOOT"
python3 scripts/make-limine-bios-template.py "$limine_tool" "$bios_sys" limine.conf "$work_dir/limine-bios-stage1.bin" "$work_dir/limine-bios-stage2.bin"

install -m 0644 "$kernel_elf" "$iso_root/boot/wesikernel"
install -m 0644 "$bios_sys" "$iso_root/limine-bios.sys"
install -m 0644 "$work_dir/limine-bios-stage1.bin" "$iso_root/boot/limine-bios-stage1.bin"
install -m 0644 "$work_dir/limine-bios-stage2.bin" "$iso_root/boot/limine-bios-stage2.bin"
install -m 0644 "$bios_cd" "$iso_root/boot/limine-bios-cd.bin"
install -m 0644 "$uefi_cd" "$iso_root/boot/limine-uefi-cd.bin"
install -m 0644 "$uefi_loader" "$iso_root/EFI/BOOT/BOOTX64.EFI"
install -m 0644 limine.conf "$iso_root/limine.conf"

xorriso -as mkisofs \
    -R -r -J \
    -b boot/limine-bios-cd.bin \
    -no-emul-boot -boot-load-size 4 -boot-info-table -hfsplus \
    -apm-block-size 2048 \
    --efi-boot boot/limine-uefi-cd.bin \
    -efi-boot-part --efi-boot-image --protective-msdos-label \
    "$iso_root" -o "$output_iso"

"$limine_tool" bios-install "$output_iso"

[[ -s "$output_iso" ]] || {
    printf '%s\n' 'ERROR: ISO output is missing or empty.' >&2
    exit 1
}
printf 'Bootable Wesikernel ISO created: %s (%s bytes)\n' "$output_iso" "$(stat -c '%s' "$output_iso")"
