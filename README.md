# Wesikernel

**A Custom Rust-Based Operating System Kernel**

Wesikernel adalah proyek pengembangan kernel sistem operasi mandiri berbasis Rust untuk arsitektur x86_64. Proyek ini dibangun dari fondasi kernel sendiri dengan fokus pada pengelolaan sumber daya, performa, keamanan memori, multiprocessing, dan kontrol perangkat keras.

Wesikernel menggunakan pendekatan freestanding Rust (`no_std`) dan Limine sebagai bootloader. Proyek ini merupakan fondasi teknis bagi pengembangan sistem operasi yang lebih lengkap di masa mendatang, termasuk rencana Sawit OS.

> **Status:** aktif dikembangkan dan belum ditujukan untuk penggunaan produksi. Keberhasilan build atau boot tidak berarti seluruh fitur kernel sudah lengkap atau siap digunakan sehari-hari.

## Daftar Isi

- [Tujuan Proyek](#tujuan-proyek)
- [Kelebihan dan Fitur](#kelebihan-dan-fitur)
- [Arsitektur](#arsitektur)
- [Persyaratan](#persyaratan)
- [Cara Menggunakan](#cara-menggunakan)
- [Menjalankan di VirtualBox](#menjalankan-di-virtualbox)
- [Struktur Repository](#struktur-repository)
- [Status dan Batasan](#status-dan-batasan)
- [Kontribusi](#kontribusi)

## Tujuan Proyek

Wesikernel dikembangkan untuk:

1. Membangun kernel mandiri dengan kontrol langsung terhadap sumber daya perangkat keras.
2. Menyediakan fondasi pengelolaan memori dan proses yang terstruktur.
3. Mendukung sistem multicore dan penjadwalan tugas.
4. Mengembangkan komunikasi antartugas dan kontrol akses berbasis capability.
5. Membatasi dampak kegagalan komponen melalui isolasi driver.
6. Menjadi fondasi bagi sistem operasi native yang dapat dikembangkan secara bertahap.

## Kelebihan dan Fitur

### 1. Rust freestanding

- Ditulis menggunakan Rust dengan `#![no_std]` dan `#![no_main]`.
- Tidak bergantung pada runtime sistem operasi host.
- Menggunakan profil release dengan optimasi ukuran dan LTO.
- Memanfaatkan pemeriksaan tipe dan keamanan memori Rust, dengan tetap membutuhkan audit untuk kode `unsafe` dan interaksi perangkat keras.

### 2. Manajemen memori

- Physical Memory Manager (PMM).
- Virtual Memory Manager (VMM).
- Paging x86_64.
- Dukungan proteksi halaman dan NX.

### 3. Pemrosesan multicore

- Dukungan Symmetric Multiprocessing (SMP).
- Inisialisasi CPU tambahan.
- Per-CPU run queues.
- Scheduler, cooperative yield, dan context switching.

### 4. Komunikasi dan kontrol akses

- Inter-Process Communication (IPC).
- Capability table dengan pemeriksaan owner dan rights.
- Generation-checked handles.
- Capability revocation.
- Validasi syscall dan akses buffer user mode.

### 5. Fondasi isolasi driver

Wesikernel mengembangkan pemisahan antara kernel (Ring 0) dan proses user mode (Ring 3), termasuk endpoint IPC dan device broker. Target desainnya adalah agar driver yang tidak tepercaya tidak memperoleh akses langsung dan tanpa batas ke memori kernel atau perangkat keras.

### 6. Dukungan perangkat keras

- Penemuan perangkat PCI.
- ACPI dan interrupt controller.
- Driver penyimpanan AHCI/SATA.
- Block device layer.
- Fondasi Intel VT-d / IOMMU dan kebijakan DMA fail-closed.

Fitur-fitur tersebut berada pada tingkat kematangan yang berbeda. Lihat [Status dan Batasan](#status-dan-batasan).

## Arsitektur

| Area | Implementasi / teknologi |
|---|---|
| Arsitektur CPU | x86_64 |
| Bahasa | Rust |
| Model runtime | Freestanding, `no_std` |
| Bootloader | Limine |
| Memori | PMM, VMM, paging |
| Multiprocessing | SMP |
| Penjadwalan | Kernel scheduler |
| Komunikasi | IPC |
| Kontrol akses | Capability system |
| Penyimpanan | AHCI/SATA dan block layer |
| Proteksi DMA | Fondasi Intel VT-d |
| Pengujian boot | QEMU |
| Build | Cargo |

## Persyaratan

Petunjuk berikut ditujukan untuk lingkungan pengembangan Linux 64-bit.

Perangkat dan tool yang diperlukan:

- Rust toolchain dan Cargo.
- Target Rust `x86_64-unknown-none`.
- Git.
- QEMU untuk pengujian boot.
- Xorriso dan utilitas build untuk membuat ISO.
- Limine binary release yang sesuai dengan konfigurasi proyek.

### Instalasi tool pada Ubuntu/Debian

```bash
sudo apt update
sudo apt install -y build-essential binutils qemu-system-x86 xorriso git
```

Pasang target Rust:

```bash
rustup target add x86_64-unknown-none
```

## Cara Menggunakan

### 1. Clone repository

```bash
git clone https://github.com/altavista21/Wesikernel.git
cd Wesikernel
```

### 2. Periksa format kode

```bash
cargo fmt --all -- --check
```

### 3. Build kernel

```bash
cargo build --locked --release
```

File kernel hasil build:

```text
target/x86_64-unknown-none/release/wesikernel
```

### 4. Siapkan Limine

Unduh Limine binary release yang versinya dipatok pada workflow build repository. Ekstrak arsipnya ke sebuah direktori. Direktori tersebut harus berisi file boot Limine yang dibutuhkan oleh skrip build, termasuk:

- `limine-bios.sys`
- `limine-bios-cd.bin`
- `limine-uefi-cd.bin`
- `BOOTX64.EFI`

Workflow CI repository saat ini menggunakan Limine binary release **v12.11.3** dan memverifikasi checksum arsip sebelum digunakan.

### 5. Buat ISO bootable

Jalankan dari root repository:

```bash
bash scripts/build-iso.sh \
  target/x86_64-unknown-none/release/wesikernel \
  /path/to/limine-binary \
  dist/wesikernel.iso
```

Ganti `/path/to/limine-binary` dengan lokasi direktori Limine hasil ekstraksi.

Jika berhasil, file ISO tersedia di:

```text
dist/wesikernel.iso
```

Skrip menyiapkan media boot BIOS dan UEFI x86_64. Keberhasilan pembuatan ISO belum membuktikan kompatibilitas dengan seluruh komputer fisik.

### 6. Jalankan pengujian boot QEMU

```bash
bash scripts/run-qemu-smoke.sh \
  target/x86_64-unknown-none/release/wesikernel \
  /path/to/limine-binary
```

Skrip ini membangun media uji sementara, menjalankan QEMU, memeriksa keluaran serial terhadap sejumlah marker boot dan self-check, lalu gagal jika marker wajib tidak ditemukan atau kernel melaporkan error/panic.

Pengujian QEMU merupakan pemeriksaan otomatis pada konfigurasi virtual yang ditentukan skrip. Hasilnya bukan pengganti pengujian perangkat keras fisik atau audit keamanan menyeluruh.

## Menjalankan di VirtualBox

1. Build ISO mengikuti petunjuk di atas.
2. Buka Oracle VM VirtualBox dan buat virtual machine baru.
3. Pilih konfigurasi sistem operasi 64-bit yang sesuai.
4. Alokasikan RAM dan buat virtual disk virtual untuk mesin uji.
5. Buka **Settings → Storage**, lalu pasang `dist/wesikernel.iso` sebagai optical disk.
6. Aktifkan EFI di pengaturan System jika ingin mencoba jalur UEFI.
7. Jalankan virtual machine dari ISO.

Mulailah dengan konfigurasi sederhana. Hasil boot dapat berbeda menurut konfigurasi firmware virtual, perangkat virtual, dan dukungan fitur CPU. Jangan gunakan disk atau data penting untuk eksperimen kernel.

## Struktur Repository

Struktur utama repository:

```text
Wesikernel/
├── .cargo/
├── .github/
│   └── workflows/
├── docs/
│   └── driver-isolation.md
├── scripts/
│   ├── build-iso.sh
│   ├── check-kernel-elf.sh
│   └── run-qemu-smoke.sh
├── src/
│   ├── acpi.rs
│   ├── ahci.rs
│   ├── apic.rs
│   ├── block.rs
│   ├── capability.rs
│   ├── device_broker.rs
│   ├── dma_policy.rs
│   ├── driver.rs
│   ├── driver_protocol.rs
│   ├── ipc.rs
│   ├── memory.rs
│   ├── pmm.rs
│   ├── scheduler.rs
│   ├── smp.rs
│   ├── syscall.rs
│   ├── vmm.rs
│   └── vtd.rs
├── Cargo.toml
├── limine.conf
└── linker.ld
```

Daftar di atas menampilkan komponen utama, bukan seluruh file dalam repository.

## Status dan Batasan

Wesikernel masih merupakan proyek kernel yang sedang dibangun. Berdasarkan implementasi dan dokumentasi teknis saat ini:

| Komponen | Kondisi |
|---|---|
| Boot melalui Limine | Implementasi tersedia |
| PMM dan VMM | Implementasi tersedia |
| SMP dan scheduler | Implementasi serta self-check tersedia |
| IPC dan capability | Implementasi serta pengujian QEMU tersedia |
| Ring 3 lifecycle dan endpoint IPC | Implementasi bertahap serta pengujian tersedia |
| Device broker dan block read | Jalur awal serta pengujian tersedia |
| AHCI/SATA | Implementasi dan pengujian pada QEMU tersedia |
| Intel VT-d | QI runtime, context-cache/IOTLB invalidation, publication context, dan aktivasi TES setelah seluruh PCI bus mastering terverifikasi nonaktif |
| DMA mapping granular | Mapping 4 KiB per-domain, izin baca/tulis, PMM pinning, invalidasi IOTLB runtime, dan uji unmap tersedia |
| Domain requester AHCI | QEMU: PCI 00:1f.2 dipetakan ke unit 0, DID 5; context dipublikasikan saat aktivasi global |
| Quiesce AHCI | QEMU memverifikasi port idle, command/FIS engine berhenti, dan PCI bus mastering dinonaktifkan |
| DMA perangkat melalui VT-d | TES aktif setelah quiescence pada konfigurasi QEMU; bus mastering tetap nonaktif sehingga tidak ada DMA perangkat yang diaktifkan kembali |
| Filesystem interface (VFS + FAT32) | QEMU: mount, path validation, directory listing, read, bounded in-place write, dan permission/error checks tersedia; create/truncate/append belum didukung |
| Failure isolation (software baseline) | QEMU: Ring 3 fault isolation, capability revocation, DMA quarantine, dan fail-closed retirement checks tersedia; fault DMA fisik dan audit perangkat nyata masih pending |
| Driver user mode penuh | Belum selesai; layanan block Ring 3 masih memakai broker dan driver AHCI Ring 0 |
| Validasi perangkat keras | Belum selesai; RMRR firmware, in-flight DMA failure, timeout/reset controller, dan cakupan VT-d perlu diuji pada perangkat fisik |

Driver AHCI saat ini masih merupakan driver tepercaya di Ring 0. Aktivasi TES setelah seluruh PCI bus mastering dinonaktifkan membuktikan jalur aktivasi translation pada konfigurasi uji, bukan kesiapan untuk mengizinkan DMA perangkat. RMRR enforcement, cakupan requester pada firmware fisik, pemulihan kegagalan, dan validasi IOMMU pada perangkat nyata masih menjadi gerbang sebelum bus mastering boleh diaktifkan kembali. User DMA tetap ditolak.

Wesikernel belum menyediakan lingkungan desktop, aplikasi pengguna, atau kompatibilitas umum dengan aplikasi Linux/Windows. Proyek ini berfokus pada pengembangan kernel dan belum direkomendasikan untuk penggunaan produksi.

## Kontribusi

Kontribusi dan diskusi teknis dapat berfokus pada:

- Rust systems programming.
- Arsitektur kernel dan operating system.
- Memory management.
- SMP dan scheduling.
- IPC dan capability security.
- Driver perangkat keras.
- IOMMU dan DMA isolation.
- Pengujian boot dan ketahanan kernel.

Setiap perubahan sebaiknya disertai pemeriksaan format, build, dan pengujian yang relevan. Perubahan pada jalur memori, interrupt, DMA, atau driver perlu ditinjau secara khusus karena dapat memengaruhi stabilitas dan keamanan kernel.

## Dokumentasi

- [Driver Isolation Design](docs/driver-isolation.md)
- [Kernel Readiness v1.0](docs/kernel-readiness.md)
- [Repository GitHub](https://github.com/altavista21/Wesikernel)

## Lisensi

Lihat file `LICENSE` pada repository untuk mengetahui ketentuan lisensi proyek.

---

**Wesikernel**  
*Building an independent kernel, one layer at a time.*
