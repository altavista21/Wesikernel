#!/usr/bin/env python3
"""Build a Limine BIOS/GPT boot template and export its MBR/stage-two payload."""
import os
import struct
import subprocess
import sys
import tempfile
import zlib

SECTOR = 512
TOTAL_SECTORS = 131072
BIOS_START = 2048
BIOS_SECTORS = 8192
EFI_START = BIOS_START + BIOS_SECTORS
LAST = TOTAL_SECTORS - 1
LAST_USABLE = LAST - 33
BIOS_GUID = bytes.fromhex("4861682149646f6e6f74744e65656445")
EFI_GUID = bytes.fromhex("28732ac11ff8d211ba4b00a0c93ec93b")


def entry(kind, unique, first, last, name):
    data = bytearray(128)
    data[:16] = kind
    data[16:32] = unique
    struct.pack_into("<QQQ", data, 32, first, last, 0)
    encoded = name.encode("utf-16le")[:72]
    data[56:56 + len(encoded)] = encoded
    return data


def build_gpt(path):
    entries = bytearray(128 * 128)
    entries[:128] = entry(BIOS_GUID, bytes.fromhex("00112233445566778899aabbccddeeff"),
                          BIOS_START, BIOS_START + BIOS_SECTORS - 1, "SAWIT BIOS")
    entries[128:256] = entry(EFI_GUID, bytes.fromhex("102132435465768798a9bacbdcedfe0f"),
                             EFI_START, LAST_USABLE, "SAWIT EFI")
    entries_crc = zlib.crc32(entries) & 0xffffffff
    disk_guid = bytes.fromhex("0123456789abcdef0123456789abcdef")

    mbr = bytearray(SECTOR)
    mbr[446:462] = bytes([0, 0, 2, 0, 0xee, 0xff, 0xff, 0xff]) + struct.pack("<II", 1, TOTAL_SECTORS - 1)
    mbr[510:512] = b"\x55\xaa"

    def header(current, backup, entries_lba):
        data = bytearray(SECTOR)
        data[:8] = b"EFI PART"
        struct.pack_into("<IIIIQQQQ", data, 8, 0x00010000, 92, 0, 0,
                         current, backup, 34, LAST_USABLE)
        data[56:72] = disk_guid
        struct.pack_into("<QIII", data, 72, entries_lba, 128, 128, entries_crc)
        struct.pack_into("<I", data, 16, zlib.crc32(data[:92]) & 0xffffffff)
        return data

    with open(path, "wb") as image:
        image.truncate(TOTAL_SECTORS * SECTOR)
        image.seek(0)
        image.write(mbr)
        image.seek(SECTOR)
        image.write(header(1, LAST, 2))
        image.seek(2 * SECTOR)
        image.write(entries)
        image.seek((LAST - 32) * SECTOR)
        image.write(entries)
        image.seek(LAST * SECTOR)
        image.write(header(LAST, 1, LAST - 32))


def main():
    if len(sys.argv) != 5:
        raise SystemExit("usage: make-limine-bios-template.py LIMINE_TOOL LIMINE_BIOS_SYS CONFIG STAGE1_OUT STAGE2_OUT")
    tool, bios_sys, config, stage1_out, stage2_out = sys.argv[1:]
    with tempfile.TemporaryDirectory(prefix="sawitos-bios-") as directory:
        image_path = os.path.join(directory, "bios-template.img")
        fat_path = os.path.join(directory, "efi.fat")
        build_gpt(image_path)
        subprocess.run(["mkfs.fat", "-F", "32", "-C", fat_path, "56000"], check=True)
        subprocess.run(["mcopy", "-i", fat_path, bios_sys, "::/limine-bios.sys"], check=True)
        subprocess.run(["mcopy", "-i", fat_path, config, "::/limine.conf"], check=True)
        with open(image_path, "r+b") as image, open(fat_path, "rb") as fat:
            image.seek(EFI_START * SECTOR)
            image.write(fat.read())
        subprocess.run([tool, "bios-install", image_path, "1"], check=True)
        with open(image_path, "rb") as image:
            image.seek(0)
            stage1 = image.read(440)
            image.seek(BIOS_START * SECTOR)
            stage2 = image.read(BIOS_SECTORS * SECTOR)
        if len(stage1) != 440 or not any(stage1) or not any(stage2):
            raise SystemExit("Limine BIOS template did not produce boot code and stage two")
        with open(stage1_out, "wb") as output:
            output.write(stage1)
        with open(stage2_out, "wb") as output:
            output.write(stage2)


if __name__ == "__main__":
    main()
