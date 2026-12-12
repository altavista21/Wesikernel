#!/usr/bin/env bash
set -euo pipefail

kernel_elf="${1:?Usage: run-qemu-smoke.sh <kernel-elf> <limine-binary-directory>}"
limine_root="${2:?Usage: run-qemu-smoke.sh <kernel-elf> <limine-binary-directory>}"

for command in qemu-system-x86_64 xorriso timeout; do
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

work_dir="$(mktemp -d)"
trap 'rm -rf "$work_dir"' EXIT
iso_root="$work_dir/iso-root"
mkdir -p "$iso_root/boot" "$iso_root/EFI/BOOT"

install -m 0644 "$kernel_elf" "$iso_root/boot/wesikernel"
install -m 0644 "$bios_sys" "$iso_root/limine-bios.sys"
install -m 0644 "$bios_cd" "$iso_root/boot/limine-bios-cd.bin"
install -m 0644 "$uefi_cd" "$iso_root/boot/limine-uefi-cd.bin"
install -m 0644 "$uefi_loader" "$iso_root/EFI/BOOT/BOOTX64.EFI"
install -m 0644 limine.conf "$iso_root/limine.conf"

iso="$work_dir/wesikernel-qemu.iso"
"$limine_tool" bios-install "$iso" 2>/dev/null && {
    printf '%s\n' "ERROR: Limine BIOS install unexpectedly succeeded before ISO creation." >&2
    exit 1
} || true

xorriso -as mkisofs \
    -R -r -J \
    -b boot/limine-bios-cd.bin \
    -no-emul-boot -boot-load-size 4 -boot-info-table -hfsplus \
    -apm-block-size 2048 \
    --efi-boot boot/limine-uefi-cd.bin \
    -efi-boot-part --efi-boot-image --protective-msdos-label \
    "$iso_root" -o "$iso"

"$limine_tool" bios-install "$iso"

disk_image="$work_dir/wesikernel-sata-1.raw"
disk_image_2="$work_dir/wesikernel-sata-2.raw"
truncate -s 16M "$disk_image"
truncate -s 16M "$disk_image_2"

serial_log="$work_dir/serial.log"
set +e
timeout --signal=TERM 40s qemu-system-x86_64 \
    -machine q35 \
    -device intel-iommu \
    -cpu max \
    -smp 4 \
    -m 512M \
    -cdrom "$iso" \
    -drive "file=$disk_image,format=raw,if=none,id=wesikernel-disk" \
    -device ide-hd,drive=wesikernel-disk,bus=ide.0,serial=WESIKERNEL-TEST-DISK \
    -drive "file=$disk_image_2,format=raw,if=none,id=wesikernel-disk-2" \
    -device ide-hd,drive=wesikernel-disk-2,bus=ide.1,serial=WESIKERNEL-TEST-DK02 \
    -boot d \
    -display none \
    -serial "file:$serial_log" \
    -monitor none \
    -no-reboot \
    -no-shutdown
qemu_status=$?
set -e

if [[ "$qemu_status" -ne 124 ]]; then
    printf 'ERROR: QEMU exited unexpectedly with status %s\n' "$qemu_status" >&2
    [[ -f "$serial_log" ]] && cat "$serial_log" >&2
    exit 1
fi

if [[ ! -s "$serial_log" ]]; then
    printf '%s\n' "ERROR: QEMU produced no serial output." >&2
    exit 1
fi

required_markers=(
    "Wesikernel: boot sequence started"
    "[OK] BSP GDT and TSS"
    "[OK] HHDM"
    "[OK] ACPI DMAR parser: DRHD, RMRR, bounded PCI scope paths, and malformed input verified"
    "[OK] DMA policy: user DMA denied unless device isolation is verified"
    "[OK] VT-d capability and requester-domain self-check: endpoint/sub-hierarchy PCI paths, address widths, and bounded domain IDs verified"
    "[OK] VT-d hardware discovery:"
    "[OK] VT-d root/context tables:"
    "[OK] VT-d second-level roots: 6 zeroed per-domain root page(s), all entries non-present; translation disabled"
    "[OK] VT-d per-device domains:"
    "[OK] VT-d non-present context templates:"
    "[OK] VT-d QI activation preflight: QIES clear, IQH/IQT/IQA zero, no IQE/ITE faults; hardware untouched"
    "[OK] VT-d QI queue storage:"
    "[OK] VT-d QI descriptor staging: 1 software queue(s), context and IOTLB descriptors staged and read back; IQT and hardware remain untouched"
    "[OK] VT-d QI descriptor encoders: context, IOTLB, wait, and reserved-bit validation verified; queue remains disabled"
    "[OK] VT-d QI register layout: IQH/IQT offsets and IQA reserved-bit masks validated; hardware remains untouched"
    "[OK] VT-d QI tail validation: IQT byte offsets, sequential advance, ring wrap, and full-ring rejection verified; MMIO untouched"
    "[OK] VMM:"
    "[OK] security hardening:"
    "[OK] Trusted driver registry frozen;"
    "[OK] PCI bus discovery:"
    "[OK] Local APIC initialized:"
    "[OK] IOAPIC:"
    "[OK] SMP topology:"
    "[OK] Limine SMP: secondary CPUs bootstrapped and parked with protocol-managed stacks"
    "[OK] IRQ0 delivery self-check:"
    "[OK] LAPIC periodic timer self-check:"
    "[OK] SMP AP startup self-check: 4/4 CPUs online"
    "[OK] DRI-6 capability adversarial checks: 32 forged-generation variants, owner/object spoofing, and 32 stale-generation reuse cycles rejected"
    "[OK] DRI-6 endpoint adversarial checks: generation exhaustion, forged IDs, owner spoofing, stale IDs, and 32 endpoint reuse cycles verified"
    "[OK] per-CPU run queues: 4 queues, FIFO and capacity verified"
    "[OK] scheduler cooperative context-switch: 2 tasks, 6 yields, 2 completed"
    "[OK] driver capability table: owner, rights, generation, revocation verified"
    "[OK] device broker: PCI identity, capability rights, block read dispatch, and write denial verified"
    "[OK] device broker: AHCI block device bound behind kernel broker"
    "[OK] Ring 3 lifecycle: normal exit revoked capabilities before task reaping; syscall ABI and IPC verified"
    "[OK] Driver process descriptors: endpoint ownership, capability grant, cross-owner rejection, and teardown verified"
    "[OK] Ring 3 driver endpoint syscalls: authorized send/receive, invalid capability, and invalid buffer rejection verified"
    "[OK] Ring 3 IPC process test: separate address spaces, payload, sender identity verified"
    "USER TASK FAULT: vector=6"
    "[OK] Ring 3 exception isolation: UD2 task terminated, capabilities revoked, survivor completed, memory reclaimed"
    "[OK] Ring 3 blocking IPC: receiver blocked, sender woke it, payload and identity verified"
    "[OK] AHCI command engine:"
    "[OK] AHCI IDENTIFY DEVICE:"
    "[OK] AHCI block device registered:"
    "[OK] AHCI multi-disk:"
    "[OK] AHCI block read: LBA 0"
    "[OK] AHCI multi-sector block I/O: LBA"
    "[OK] AHCI command-engine restart: idle stop/start and subsequent block read verified"
)

for marker in "${required_markers[@]}"; do
    if ! grep -Fq "$marker" "$serial_log"; then
        printf 'ERROR: missing QEMU boot marker: %s\n' "$marker" >&2
        cat "$serial_log" >&2
        exit 1
    fi
done

registered_disk_count="$(grep -Fc '[OK] AHCI block device registered:' "$serial_log")"
if [[ "$registered_disk_count" -lt 2 ]]; then
    printf 'ERROR: expected at least 2 AHCI block devices, found %s\n' "$registered_disk_count" >&2
    cat "$serial_log" >&2
    exit 1
fi

if grep -Eq '(^|[[:space:]])(ERROR:|KERNEL PANIC:)' "$serial_log"; then
    printf '%s\n' "ERROR: kernel reported a boot error or panic." >&2
    cat "$serial_log" >&2
    exit 1
fi

cat "$serial_log"
printf '%s\n' "QEMU smoke test passed: BSP boot, APs online, interrupt routing, LAPIC timer, DMAR parser, VT-d capability and requester domains, and fail-closed DMA policy verified."
