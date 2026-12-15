# SawitOS: Catatan Teknis

Dokumen ini berisi catatan implementasi untuk pengembang. Panduan instalasi, spesifikasi komputer, cara boot, dan penggunaan sehari-hari dipusatkan di [README utama SawitOS](../README.md).

## Implementasi bootstrap

- Desktop framebuffer bergaya XFCE dengan panel atas/bawah, menu aplikasi, dan ikon desktop dua kolom.
- Menu aplikasi dengan pintasan Terminal, Surat, Notulen, Data CSV, dan Pengelola Berkas.
- File manager framebuffer dapat menelusuri FAT32, masuk folder, naik ke folder induk, berpindah halaman daftar, dan membuka file teks melalui editor. Operasi mutasi filesystem tersedia melalui shell, belum melalui kontrol GUI.
- Shell Ring 3 menyediakan `files PATH` dengan syscall FS_READDIR (17) dan FS_STAT (18).
- Input keyboard PS/2 dan polling paket mouse PS/2 tiga byte.
- Peluncuran aplikasi dari menu atau ikon desktop.
- Pengelolaan satu jendela aktif: drag, minimize, restore, dan close.
- Shell administrasi Ring 3.
- Filesystem syscall yang dibatasi per transfer 512 byte.
- FAT32 dengan nama panjang ASCII, alias 8.3, dan pertumbuhan cluster direktori.
- Editor teks berbasis baris dengan batas 4.096 byte.
- Pembacaan CSV streaming melewati batas 512 byte. 
- Kidang browser: HTTP GET melalui DHCP/DNS/TCP dan tampilan HTML dasar sebagai teks di jendela desktop; halaman lokal FAT32 juga didukung.

## Perintah shell

| Perintah | Fungsi |
|---|---|
| `help` | Daftar perintah |
| `about` | Informasi sistem |
| `baca PATH` | Baca file |
| `tulis PATH TEKS` | Buat atau ganti isi file |
| `edit PATH` | Editor teks |
| `surat PATH` | Template surat |
| `agenda PATH` | Template notulen |
| `csv PATH` | Tampilkan CSV |
| `csv-buat PATH HEADER` | Buat CSV |
| `csv-tambah PATH BARIS` | Tambah baris CSV | 
| `browser URL` | Buka halaman HTTP melalui Kidang; `browser PATH` membaca HTML lokal |
| `files PATH` | Daftar file dan subfolder pada direktori FAT32 |
| `hitung A OP B` | Kalkulator |
| `clear` | Bersihkan terminal |
| `exit` | Keluar dari shell |

Path yang mengandung spasi harus diberi tanda kutip, misalnya:

```text
edit "/fat32/Surat Dinas.txt"
csv "/fat32/Data Administrasi.csv"
```

## Pengujian

Dari root repositori:

```bash
cargo fmt --all -- --check
rustfmt --edition 2024 --check sawitos/src/main.rs
cargo build --locked --release
bash scripts/run-qemu-smoke.sh target/x86_64-unknown-none/release/wesikernel /path/ke/limine-binary
```

Skrip smoke test mencakup operasi filesystem Ring 3, nama panjang ASCII, pertumbuhan direktori, dokumen 2.048 byte, dan pembacaan CSV melalui beberapa transfer 512 byte.

## Batasan implementasi

- Nama panjang baru mendukung ASCII, belum UTF-16 Unicode penuh.
- Perintah shell `mkdir`, `rm`, `mv`, dan `ren` tersedia untuk membuat direktori, menghapus file/folder kosong, serta memindah atau mengganti nama entri. Folder berisi belum dapat dihapus. Kontrol grafis untuk operasi ini belum tersedia.
- File manager grafis mendukung navigasi direktori dan membuka file teks; operasi buat/hapus/rename/move belum terhubung ke GUI, dan preview nonteks belum tersedia.
- Editor membatasi dokumen hingga 4.096 byte dan input baris hingga 128 byte.
- Satu syscall filesystem mentransfer maksimal 512 byte; file lebih besar memakai operasi offset berulang.
- Kidang mendukung HTTP dasar, DNS, TCP, Content-Length, chunked transfer, dan HTML-to-text. HTTPS/TLS, CSS, JavaScript, gambar, tautan interaktif, redirect otomatis, dan tab belum tersedia. Koneksi HTTP bergantung pada NIC NE2000/RTL8029 yang didukung kernel. 
- CSV masih berupa tampilan terminal sederhana, tanpa formula atau grid editor.
- Desktop bergaya XFCE ini masih mengelola satu jendela aktif, belum multi-window.
- Mouse memakai pengendali PS/2 dan dipoll saat shell menunggu input.
- QEMU belum menggantikan validasi pada hardware fisik.
- ISO saat ini adalah ISO boot Wesikernel dengan shell SawitOS tertanam, bukan installer mandiri SawitOS.


### Pengelolaan file dan folder

SawitOS menyediakan perintah filesystem berikut pada terminal:

- `files /fat32` untuk melihat isi folder.
- `mkdir /fat32/Nama Folder` untuk membuat folder.
- `rm /fat32/FILE.TXT` untuk menghapus file atau folder kosong. Folder berisi data ditolak.
- `mv /fat32/lama.txt /fat32/folder/baru.txt` untuk mengganti nama atau memindahkan file maupun folder pada volume FAT32 yang sama.
- `ren` merupakan alias `mv`.

Nama tujuan tidak boleh sudah digunakan. Root volume tidak dapat dihapus. Operasi rename/move mempertahankan cluster data dan memperbarui parent entry untuk direktori.
