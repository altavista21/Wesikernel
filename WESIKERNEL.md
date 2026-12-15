# Wesikernel

Wesikernel adalah kernel sistem operasi independen berbasis Rust untuk arsitektur x86_64. Kernel ini menggunakan model freestanding `no_std` dan Limine sebagai bootloader. Branch `sawitos-bootstrap` menggunakan Wesikernel sebagai fondasi untuk menjalankan lingkungan SawitOS.

## Arsitektur utama

| Area | Implementasi |
|---|---|
| Arsitektur CPU | x86_64 |
| Bahasa | Rust |
| Runtime | Freestanding, `no_std` |
| Bootloader | Limine |
| Memori | PMM, VMM, paging |
| Multiprocessing | SMP dan scheduler |
| Komunikasi | IPC |
| Kontrol akses | Capability system |
| Penyimpanan | AHCI/SATA dan block layer |
| Proteksi DMA | Fondasi Intel VT-d / IOMMU |
| Pengujian | QEMU |

## Komponen

- Physical Memory Manager dan Virtual Memory Manager.
- Paging x86_64, proteksi halaman, dan dukungan NX.
- Inisialisasi CPU sekunder dan scheduler SMP.
- Inter-Process Communication (IPC).
- Capability table, pemeriksaan owner/permission, generation-checked handles, dan revocation.
- System call validation dan pemeriksaan buffer user mode.
- PCI discovery, ACPI, interrupt controller, AHCI/SATA, dan block device layer.
- Fondasi VT-d/IOMMU serta kebijakan DMA fail-closed.

## Status dan batasan

Wesikernel masih dalam pengembangan. Tingkat kematangan tiap subsistem berbeda, dan keberhasilan build atau boot tidak berarti semua fitur sudah siap untuk penggunaan produksi.

Beberapa batasan penting pada branch SawitOS:

- AHCI masih merupakan driver tepercaya di Ring 0. Layanan block Ring 3 masih melewati broker kernel.
- Aktivasi translasi VT-d dalam konfigurasi QEMU tidak berarti DMA perangkat sudah aman untuk diaktifkan pada perangkat fisik.
- Kebijakan DMA pengguna tetap ditolak sampai isolasi perangkat benar-benar diverifikasi.
- Validasi firmware, RMRR, requester coverage, kegagalan perangkat, dan IOMMU pada hardware fisik masih diperlukan.
- QEMU hanya menguji konfigurasi perangkat virtual yang didefinisikan oleh skrip pengujian.

Untuk cara membangun ISO, menjalankan SawitOS, spesifikasi komputer, dan perintah shell, gunakan [README SawitOS](README.md).

## Build dan pengujian

Dari direktori utama repositori:

```bash
cargo fmt --all -- --check
cargo build --locked --release
bash scripts/run-qemu-smoke.sh \
  target/x86_64-unknown-none/release/wesikernel \
  /path/ke/limine-binary
```

Skrip QEMU memeriksa marker boot dan self-check subsistem. Pengujian ini bukan pengganti audit keamanan menyeluruh atau validasi hardware fisik.

## Referensi

- [Repositori Wesikernel](https://github.com/altavista21/Wesikernel)
- [Limine Bootloader](https://github.com/limine-bootloader/limine)
