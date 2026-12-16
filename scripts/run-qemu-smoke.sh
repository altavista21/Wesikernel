#!/usr/bin/env bash
set -euo pipefail

kernel_elf="${1:?Usage: run-qemu-smoke.sh <kernel-elf> <limine-binary-directory>}"
limine_root="${2:?Usage: run-qemu-smoke.sh <kernel-elf> <limine-binary-directory>}"

for command in qemu-system-x86_64 xorriso timeout python3 mkfs.fat mcopy; do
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
python3 scripts/make-limine-bios-template.py "$limine_tool" "$bios_sys" limine.conf "$work_dir/limine-bios-stage1.bin" "$work_dir/limine-bios-stage2.bin"

install -m 0644 "$kernel_elf" "$iso_root/boot/wesikernel"
install -m 0644 "$bios_sys" "$iso_root/limine-bios.sys"
install -m 0644 "$work_dir/limine-bios-stage1.bin" "$iso_root/boot/limine-bios-stage1.bin"
install -m 0644 "$work_dir/limine-bios-stage2.bin" "$iso_root/boot/limine-bios-stage2.bin"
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
installer_disk="$work_dir/wesikernel-installer.raw"
truncate -s 128M "$disk_image"
truncate -s 16M "$disk_image_2"
truncate -s 256M "$installer_disk"

mkfs.fat -F 32 -s 1 -n WESIKERNEL "$disk_image"
printf '%s\n' "Wesikernel FAT32 short-name test" > "$work_dir/hello.txt"
printf '%s\n' "Wesikernel FAT32 long-name test" > "$work_dir/long-name.txt"
printf '%s\n' "Wesikernel FAT32 nested-directory test" > "$work_dir/inside.txt"
dd if=/dev/zero of="$work_dir/multi-cluster.bin" bs=4096 count=4 status=none
mcopy -i "$disk_image" "$work_dir/hello.txt" ::/HELLO.TXT
mcopy -i "$disk_image" "$work_dir/long-name.txt" "::/Long Filename.txt"
mmd -i "$disk_image" ::/docs
mcopy -i "$disk_image" "$work_dir/inside.txt" ::/docs/inside.txt
mcopy -i "$disk_image" "$work_dir/multi-cluster.bin" ::/MULTI.BIN
python3 - "$work_dir/AC97.WAV" <<'PY'
import math
import struct
import sys
import wave

with wave.open(sys.argv[1], "wb") as audio:
    audio.setnchannels(2)
    audio.setsampwidth(2)
    audio.setframerate(48000)
    for frame in range(256):
        sample = int(12000 * math.sin(2 * math.pi * 440 * frame / 48000))
        audio.writeframesraw(struct.pack("<hh", sample, sample))
PY
mcopy -i "$disk_image" "$work_dir/AC97.WAV" ::/AC97.WAV
python3 - "$work_dir/COMPRESS.PDF" <<'PY'
import sys
import zlib

content = b"BT /F1 12 Tf 72 720 Td (SawitOS compressed PDF) Tj ET"
compressed = zlib.compress(content)
pdf = (
    b"%PDF-1.4\n"
    b"1 0 obj\n<< /Type /Page /MediaBox [0 0 612 792] /Contents 2 0 R >>\nendobj\n"
    b"2 0 obj\n<< /Length " + str(len(compressed)).encode() + b" /Filter /FlateDecode >>\nstream\n"
    + compressed + b"\nendstream\nendobj\n%%EOF\n"
)
with open(sys.argv[1], "wb") as output:
    output.write(pdf)
PY
mcopy -i "$disk_image" "$work_dir/COMPRESS.PDF" ::/COMPRESS.PDF

serial_log="$work_dir/serial.log"
set +e
timeout --signal=TERM --kill-after=5s 180s qemu-system-x86_64 \
    -machine q35 \
    -device intel-iommu \
    -cpu max \
    -netdev user,id=net0 \
    -device ne2k_pci,netdev=net0 \
    -audiodev driver=none,id=audio0 \
    -device AC97,audiodev=audio0 \
    -smp 4 \
    -m 512M \
    -cdrom "$iso" \
    -drive "file=$disk_image,format=raw,if=none,id=wesikernel-disk" \
    -device ide-hd,drive=wesikernel-disk,bus=ide.0,unit=0,serial=WESIKERNEL-TEST-DISK \
    -drive "file=$disk_image_2,format=raw,if=none,id=wesikernel-disk-2" \
    -device ide-hd,drive=wesikernel-disk-2,bus=ide.1,serial=WESIKERNEL-TEST-DK02 \
    -drive "file=$installer_disk,format=raw,if=none,id=wesikernel-installer" \
    -device ide-hd,drive=wesikernel-installer,bus=ide.5,unit=0,serial="WESIKERNEL-INSTALL  " \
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

# Resolve fatal kernel instruction pointers against the exact ELF used by QEMU.
if grep -Fq 'FATAL CPU EXCEPTION:' "$serial_log"; then
    fault_rip="$(sed -n 's/.* rip=\(0x[0-9a-fA-F]*\).*/\1/p' "$serial_log" | tail -n 1)"
    if [[ -n "$fault_rip" ]]; then
        printf 'ERROR: resolving fatal kernel RIP %s against %s\n' "$fault_rip" "$kernel_elf" >&2
        addr2line -f -C -e "$kernel_elf" "$fault_rip" >&2 || true
        readelf -Ws "$kernel_elf" | awk -v rip="$fault_rip" 'BEGIN { value=strtonum(rip) } $4 == "FUNC" { start=strtonum("0x" $2); size=$3+0; if (value >= start && value < start+size) print $8, $2, $3 }' >&2 || true
    fi
fi

required_markers=(
    "Wesikernel: boot sequence started"
    "[OK] BSP GDT and TSS"
    "[OK] HHDM"
    "[OK] ACPI DMAR parser: DRHD, RMRR, bounded PCI scope paths, and malformed input verified"
    "[OK] DMA policy: user DMA denied unless device isolation is verified"
    "[OK] VT-d multi-unit rollback fault injection: delayed, immediate, and stuck TES-clear acknowledgements verified; all units attempted"
    "[OK] VT-d capability and requester-domain self-check: endpoint/sub-hierarchy PCI paths, address widths, and bounded domain IDs verified"
    "[OK] VT-d DMA permission encodings: AHCI command, FIS, and data page access directions verified"
    "[OK] VT-d RMRR non-empty model: three-page identity mapping, overlap idempotence, conflict rejection, and preflight atomicity verified"
    "[OK] VT-d TES activation completed before AHCI bus mastering; requester DMA is IOMMU-confined"
    "[OK] VT-d requester inventory complete: all enumerated PCI functions have unique prepared domains"
    "[OK] AHCI DMA isolation: four pinned pages mapped into active VT-d domain before BME"
    "[OK] VT-d hardware discovery:"
    "[OK] VT-d root/context tables:"
    "[OK] VT-d second-level roots: 7 zeroed per-domain root page(s), all entries non-present; translation disabled"
    "[OK] VT-d per-device domains:"
    "[OK] VT-d non-present context templates:"
    "[OK] VT-d QI activation:"
    "[OK] VT-d QI queue storage:"
    "[OK] VT-d QI descriptor staging:"
    "[OK] VT-d runtime DMA mappings: read-only/write-only/read-write pages, domain IOTLB invalidation, unmap fence, and PMM release verified"
    "[OK] VT-d QI descriptor encoders:"
    "[OK] VT-d QI register layout:"
    "[OK] VT-d QI tail validation:"
    "[OK] VMM:"
    "[OK] security hardening:"
    "[OK] Trusted driver registry frozen;"
    "[PCI] 00:00.0 vendor="
    "[OK] NE2000 Ethernet PIO driver active"
    "[OK] AC97 audio:"
    "[OK] AC97 PCM playback test:"
    "[OK] SawitOS installer QEMU test:"
    "[OK] Local APIC initialized:"
    "[OK] IOAPIC:"
    "[OK] SMP topology:"
    "[OK] Limine SMP: secondary CPUs bootstrapped and parked with protocol-managed stacks"
    "[OK] IRQ0 delivery self-check:"
    "[OK] LAPIC periodic timer self-check:"
    "[OK] SMP AP startup self-check: 4/4 CPUs online"
    "[OK] SMP TLB shootdown: IPI 0x41 acknowledged by 3/3 remote CPUs"
    "[OK] DRI-6 capability adversarial checks: 32 forged-generation variants, owner/object spoofing, and 32 stale-generation reuse cycles rejected"
    "[OK] DRI-6 endpoint adversarial checks: generation exhaustion, forged IDs, owner spoofing, stale IDs, and 32 endpoint reuse cycles verified"
    "[OK] per-CPU run queues: 4 queues, FIFO and capacity verified"
    "[OK] scheduler cooperative context-switch: 2 tasks, 6 yields, 2 completed"
    "[OK] driver capability table: owner, rights, generation, revocation verified"
    "[OK] AHCI Ring 3 ELF: rejected a write with READ-only capability, completed a capability-checked 512-byte block read, exited, and released private frames"
    "[OK] device broker: PCI identity, capability rights, block read dispatch, and write denial verified"
    "[OK] device broker: AHCI block device bound behind kernel broker"
    "[OK] Ring 3 lifecycle: normal exit revoked capabilities before task reaping; syscall ABI and IPC verified"
    "[OK] Driver process descriptors: endpoint ownership, capability grant, cross-owner rejection, and teardown verified"
    "[OK] Ring 3 driver endpoint syscalls: authorized send/receive, invalid capability, and invalid buffer rejection verified"
    "[OK] Ring 3 IPC process test: separate address spaces, payload, sender identity verified"
    "USER TASK FAULT: vector=6"
    "[OK] Ring 3 exception isolation: UD2 task terminated, block capability revoked, survivor completed, memory reclaimed"
    "[OK] Ring 3 blocking IPC: receiver blocked, sender woke it, payload and identity verified"
    "[OK] Ring 3 timer preemption: two isolated user tasks were time-sliced, resumed, and completed"
    "[OK] Ring 3 block driver service: simultaneous BSP/AP clients completed capability-checked reads through the serialized kernel AHCI broker"
    "[OK] SMP scheduler shutdown: all AP workers stopped after user services completed"
    "[OK] SawitOS shell: Ring 3 process launched; COM1 console ready"
    "[OK] SawitOS shell self-check: calculator bounds verified"
    "[OK] SawitOS VFS Ring 3 create/read/write/append self-check"
    "[OK] SawitOS FAT32 listing/stat syscalls, LFN, directory growth, 2048-byte document, and multi-chunk CSV verified"
    "[OK] FAT32 QEMU integration: lookup, directory enumeration, nested reads, in-place writes, file create, 700-byte cluster-extending write/readback, truncate and metadata verified"
    "[OK] AHCI command engine:"
    "[OK] AHCI IDENTIFY DEVICE:"
    "[OK] AHCI block device registered:"
    "[OK] AHCI multi-disk:"
    "[OK] AHCI block read: LBA 0"
    "[OK] AHCI multi-sector block I/O: LBA"
    "[OK] AHCI recovery fault injection: all 14 recovery boundaries fail closed and stop subsequent stages"
    "[OK] AHCI DMA retirement gate: all 15 unsafe fence combinations reject frame release"
    "[OK] AHCI DMA failure containment: READY/PREPARING slots quarantined and EMPTY slots preserved"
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
# Reboot the newly installed disk using the legacy BIOS path.
bios_log="$work_dir/installed-bios.log"
set +e
timeout --signal=TERM --kill-after=5s 30s qemu-system-x86_64 -machine q35 -device intel-iommu -cpu max -smp 2 -m 512M -drive "file=$installer_disk,format=raw,if=none,id=installed-disk" -device ide-hd,drive=installed-disk,bus=ide.0,unit=0,serial="WESIKERNEL-INSTALL  " -boot c -display none -serial "file:$bios_log" -monitor none -no-reboot -no-shutdown
bios_status=$?
set -e
if [[ "$bios_status" -ne 124 ]]; then
    printf 'ERROR: BIOS-installed disk boot exited with status %s\n' "$bios_status" >&2
    [[ -f "$bios_log" ]] && cat "$bios_log" >&2
    exit 1
fi
for marker in "Wesikernel: boot sequence started" "[OK] SawitOS installer disk already partitioned" "[OK] SawitOS system volume mounted at /fat32"; do
    if ! grep -Fq "$marker" "$bios_log"; then
        printf 'ERROR: BIOS boot verification missing marker: %s\n' "$marker" >&2
        cat "$bios_log" >&2
        exit 1
    fi
done

# Reboot the same installed disk with OVMF to verify the removable UEFI path.
ovmf_code="/usr/share/OVMF/OVMF_CODE.fd"
ovmf_vars_template="/usr/share/OVMF/OVMF_VARS.fd"
if [[ ! -f "$ovmf_code" || ! -f "$ovmf_vars_template" ]]; then
    ovmf_code="/usr/share/OVMF/OVMF_CODE_4M.fd"
    ovmf_vars_template="/usr/share/OVMF/OVMF_VARS_4M.fd"
fi
if [[ ! -f "$ovmf_code" || ! -f "$ovmf_vars_template" ]]; then
    printf '%s\n' 'ERROR: OVMF firmware files are missing; UEFI boot cannot be validated.' >&2
    exit 1
fi
ovmf_vars="$work_dir/OVMF_VARS.fd"
cp "$ovmf_vars_template" "$ovmf_vars"
uefi_log="$work_dir/installed-uefi.log"
set +e
timeout --signal=TERM --kill-after=5s 30s qemu-system-x86_64 -machine q35 -device intel-iommu -cpu max -smp 2 -m 512M -drive "if=pflash,format=raw,readonly=on,file=$ovmf_code" -drive "if=pflash,format=raw,file=$ovmf_vars" -drive "file=$installer_disk,format=raw,if=none,id=installed-uefi-disk" -device ide-hd,drive=installed-uefi-disk,bus=ide.0,unit=0,serial="WESIKERNEL-INSTALL  " -boot c -display none -serial "file:$uefi_log" -monitor none -no-reboot -no-shutdown
uefi_status=$?
set -e
if [[ "$uefi_status" -ne 124 ]]; then
    printf 'ERROR: UEFI-installed disk boot exited with status %s\n' "$uefi_status" >&2
    [[ -f "$uefi_log" ]] && cat "$uefi_log" >&2
    exit 1
fi
for marker in "Wesikernel: boot sequence started" "[OK] SawitOS installer disk already partitioned"; do
    if ! grep -Fq "$marker" "$uefi_log"; then
        printf 'ERROR: UEFI boot verification missing marker: %s\n' "$marker" >&2
        cat "$uefi_log" >&2
        exit 1
    fi
done

printf '%s\n' "SawitOS installer verified: GPT/FAT32 written, BIOS booted, UEFI booted."

printf '%s\n' "QEMU smoke test passed: kernel, installer, BIOS and UEFI disk boots verified."
