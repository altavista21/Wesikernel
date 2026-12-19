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
install -m 0644 "$kernel_elf" "$iso_root/boot/installer-kernel"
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
truncate -s 128M "$disk_image"
truncate -s 128M "$disk_image_2"

sgdisk --clear --new=1:2048:0 --typecode=1:0700 --change-name=1:WESIKERNEL "$disk_image"
sgdisk --verify "$disk_image"
partition_offset_bytes=$((2048 * 512))
mkfs.fat -F 32 -s 1 --offset=2048 -n WESIKERNEL "$disk_image"
printf '%s\n' "Wesikernel FAT32 short-name test" > "$work_dir/hello.txt"
printf '%s\n' "Wesikernel FAT32 long-name test" > "$work_dir/long-name.txt"
printf '%s\n' "Wesikernel FAT32 nested-directory test" > "$work_dir/inside.txt"
dd if=/dev/zero of="$work_dir/multi-cluster.bin" bs=4096 count=4 status=none
mcopy -i "$disk_image@@$partition_offset_bytes" "$work_dir/hello.txt" ::/HELLO.TXT
mcopy -i "$disk_image@@$partition_offset_bytes" "$work_dir/long-name.txt" "::/Long Filename.txt"
mmd -i "$disk_image@@$partition_offset_bytes" ::/docs
mcopy -i "$disk_image@@$partition_offset_bytes" "$work_dir/inside.txt" ::/docs/inside.txt
mcopy -i "$disk_image@@$partition_offset_bytes" "$work_dir/multi-cluster.bin" ::/MULTI.BIN

run_qemu_with_timeout_test() {
    local label="$1"
    local serial_log="$2"
    shift 2
    local monitor_socket="$work_dir/qemu-$label-monitor.sock"
    local qemu_log="$work_dir/qemu-$label.log"
    local qemu_pid
    local qemu_status

    timeout --signal=TERM --kill-after=5s 90s qemu-system-x86_64 \
        -machine q35 \
        -device intel-iommu \
        -cpu max \
        -smp 4 \
        -m 512M \
        "$@" \
        -drive "file=$disk_image,format=raw,if=none,id=wesikernel-disk" \
        -device ide-hd,drive=wesikernel-disk,bus=ide.0,serial=WESIKERNEL-TEST-DISK \
        -drive "file=blkdebug::$disk_image_2,format=raw,if=none,id=wesikernel-disk-2" \
        -device ide-hd,drive=wesikernel-disk-2,bus=ide.1,serial=WESIKERNEL-TEST-DK02 \
        -boot d \
        -display none \
        -serial "file:$serial_log" \
        -monitor "unix:$monitor_socket,server=on,wait=off" \
        -no-reboot \
        -no-shutdown \
        -S >"$qemu_log" 2>&1 &
    qemu_pid=$!

    if ! python3 - "$monitor_socket" "$serial_log" "$qemu_log" <<'PY'
import os
import socket
import sys
import time

monitor_path, serial_path, qemu_log_path = sys.argv[1:4]
deadline = time.monotonic() + 30.0
sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
sock.settimeout(35.0)

while True:
    try:
        sock.connect(monitor_path)
        break
    except OSError:
        if time.monotonic() >= deadline:
            raise SystemExit("ERROR: QEMU monitor socket did not become ready")
        time.sleep(0.05)

def read_prompt():
    data = bytearray()
    while b"(qemu)" not in data:
        chunk = sock.recv(4096)
        if not chunk:
            raise RuntimeError("QEMU monitor closed unexpectedly")
        data.extend(chunk)
    return data.decode("utf-8", errors="replace")

def command(value, allow_missing_resume=False):
    sock.sendall((value + "\n").encode("utf-8"))
    output = read_prompt()
    missing_resume = (
        allow_missing_resume
        and "Could not resume request" in output
        and "No such file or directory" in output
    )
    if ("Could not" in output or "Error:" in output) and not missing_resume:
        raise RuntimeError("QEMU monitor command failed: " + output.strip())
    return output

def wait_for_file_marker(path, marker, description):
    marker_deadline = time.monotonic() + 25.0
    while time.monotonic() < marker_deadline:
        try:
            with open(path, "r", encoding="utf-8", errors="replace") as log:
                if marker in log.read():
                    return
        except FileNotFoundError:
            pass
        time.sleep(0.02)
    raise RuntimeError("Timed out waiting for " + description + " marker: " + marker)

def wait_for_marker(marker):
    wait_for_file_marker(serial_path, marker, "guest serial")

def wait_for_qemu_log_marker(marker):
    wait_for_file_marker(qemu_log_path, marker, "QEMU log")

try:
    read_prompt()
    command("cont")
    wait_for_marker("[TEST] AHCI timeout breakpoint ready; waiting for QEMU monitor")
    command('qemu-io wesikernel-disk-2 "break read_aio AHCI_TIMEOUT"')
    wait_for_marker("[TEST] AHCI timeout request issued; awaiting QEMU blkdebug suspension")
    wait_for_qemu_log_marker("blkdebug: Suspended request 'AHCI_TIMEOUT'")
    wait_for_marker("[TEST] AHCI timeout COMRESET asserted")
    # Release the backend as soon as COMRESET is asserted. Waiting for the
    # guest's post-COMRESET marker here can deadlock the guest behind QEMU's
    # suspended block request.
    wait_for_marker("[TEST] AHCI timeout COMRESET released; QEMU may resume the held backend request")
    with open(serial_path, "r", encoding="utf-8", errors="replace") as log:
        recovery_log = log.read()
    command_engine_was_stopped = (
        "[TEST] AHCI timeout PxCMD.CR clear after COMRESET" in recovery_log
    )
    resume_output = command(
        'qemu-io wesikernel-disk-2 "resume AHCI_TIMEOUT"',
        allow_missing_resume=True,
    )
    resume_was_missing = (
        "Could not resume request" in resume_output
        and "No such file or directory" in resume_output
    )
    if command_engine_was_stopped and not resume_was_missing:
        raise RuntimeError(
            "AHCI command engine stopped while the blkdebug request was still suspended"
        )
    command('qemu-io wesikernel-disk-2 "remove_break AHCI_TIMEOUT"')
    wait_for_marker("[TEST] AHCI timeout command engine and PxCI drain completed")
    wait_for_marker("[OK] AHCI timeout recovery: blkdebug held backend read, PxCI stayed set through timeout, COMRESET was issued, the request was drained before DMA reuse, DMA remained pinned, and post-reset read succeeded")
except Exception as error:
    print(str(error), file=sys.stderr)
    sock.close()
    raise SystemExit(1)

sock.close()
print("QEMU blkdebug held the second-disk request through timeout and resumed it after COMRESET.")
PY
    then
        kill "$qemu_pid" 2>/dev/null || true
        wait "$qemu_pid" 2>/dev/null || true
        printf 'ERROR: QEMU %s timeout-injection control failed.\n' "$label" >&2
        [[ -f "$serial_log" ]] && cat "$serial_log" >&2
        [[ -f "$qemu_log" ]] && cat "$qemu_log" >&2
        return 1
    fi

    set +e
    wait "$qemu_pid"
    qemu_status=$?
    set -e

    if [[ "$qemu_status" -ne 124 ]]; then
        printf 'ERROR: QEMU %s exited unexpectedly with status %s\n' "$label" "$qemu_status" >&2
        [[ -f "$serial_log" ]] && cat "$serial_log" >&2
        return 1
    fi
}

serial_log="$work_dir/serial-bios.log"
run_qemu_with_timeout_test bios "$serial_log" -cdrom "$iso"

ovmf_code=""
ovmf_vars=""
for firmware_suffix in _4M ""; do
    if [[ -z "$ovmf_code" && -f "/usr/share/OVMF/OVMF_CODE${firmware_suffix}.fd" && -f "/usr/share/OVMF/OVMF_VARS${firmware_suffix}.fd" ]]; then
        ovmf_code="/usr/share/OVMF/OVMF_CODE${firmware_suffix}.fd"
        ovmf_vars="/usr/share/OVMF/OVMF_VARS${firmware_suffix}.fd"
    fi
done
if [[ -z "$ovmf_code" || -z "$ovmf_vars" ]]; then
    printf '%s\\n' "ERROR: matching OVMF_CODE and OVMF_VARS firmware pair not found." >&2
    find /usr/share -maxdepth 3 -iname '*ovmf*' -print >&2
    exit 1
fi

uefi_vars="$work_dir/OVMF_VARS.fd"
cp "$ovmf_vars" "$uefi_vars"
uefi_serial_log="$work_dir/serial-uefi.log"
run_qemu_with_timeout_test uefi "$uefi_serial_log" \
    -drive "if=pflash,format=raw,unit=0,readonly=on,file=$ovmf_code" \
    -drive "if=pflash,format=raw,unit=1,file=$uefi_vars" \
    -cdrom "$iso"

if [[ ! -s "$serial_log" ]]; then
    printf '%s\n' "ERROR: QEMU BIOS produced no serial output." >&2
    exit 1
fi
if [[ ! -s "$uefi_serial_log" ]]; then
    printf '%s\n' "ERROR: QEMU UEFI produced no serial output." >&2
    exit 1
fi

required_markers=(
    "Wesikernel: boot sequence started"
    "[OK] Limine installer payload: kernel ELF module loaded"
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
    "[OK] VT-d second-level roots: 6 zeroed per-domain root page(s), all entries non-present; translation disabled"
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
    "[OK] PCI bus discovery:"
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
    "[OK] FAT32 QEMU integration: mount, short/LFN lookup, directory enumeration, nested read, in-place write/readback, EOF bounds, and create rejection verified"
    "[OK] GPT EFI/data QEMU integration: two partition types and GUIDs discovered, both FAT32 volumes formatted, EFI BPB backups verified"
    "[OK] GPT EFI/data QEMU integration: two partition types and GUIDs discovered, both FAT32 volumes formatted, EFI BPB backups verified"
    "[OK] AHCI command engine:"
    "[OK] AHCI IDENTIFY DEVICE:"
    "[OK] AHCI block device registered:"
    "[OK] AHCI multi-disk:"
    "[OK] AHCI block read: LBA 0"
    "[OK] AHCI multi-sector block I/O: LBA"
    "[OK] AHCI recovery fault injection: all 14 recovery boundaries fail closed and stop subsequent stages"
    "[OK] AHCI DMA retirement gate: all 15 unsafe fence combinations reject frame release"
    "[OK] AHCI DMA failure containment: READY/PREPARING slots quarantined and EMPTY slots preserved"
    "[OK] AHCI COMRESET integration: COMRESET, link re-detection, engine restart, and post-reset block read verified"
    "[OK] AHCI timeout recovery: blkdebug held backend read, PxCI stayed set through timeout, COMRESET was issued, the request was drained before DMA reuse, DMA remained pinned, and post-reset read succeeded"
    "[OK] AHCI quiescence token verified; requester DMA mappings fenced and 8 pinned pages retired"
)

for serial_log in "$work_dir/serial-bios.log" "$uefi_serial_log"; do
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
done
printf '%s\n' "QEMU BIOS and UEFI smoke tests passed: BSP/AP boot, interrupts, scheduler, DMAR, VT-d DMA fencing, AHCI COMRESET, and real in-flight timeout recovery verified."
