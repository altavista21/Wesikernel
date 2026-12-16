# SawitOS

**Sistem operasi x86_64 ringan untuk pekerjaan administrasi.**

SawitOS adalah lingkungan sistem operasi eksperimental yang dibangun di atas kernel Wesikernel. Fokus awalnya adalah pekerjaan administrasi sederhana: membuat surat, menulis notulen, dan membaca atau mengelola data CSV melalui desktop serta terminal.

> **Status proyek:** SawitOS masih berupa bootstrap/prototipe. Panduan ini menjelaskan cara membangun dan mencoba ISO yang tersedia di branch `sawitos-bootstrap`. Belum ada installer grafis untuk memasang SawitOS secara permanen ke SSD/HDD, dan kompatibilitas komputer fisik belum divalidasi secara menyeluruh.

### Status Kidang dan jaringan

Kidang saat ini mendukung HTTP melalui stack IPv4/TCP eksperimental. Parser URL HTTPS, TLS handshake, enkripsi TLS 1.3, verifikasi rantai sertifikat, validasi hostname, dan pemeriksaan masa berlaku sertifikat belum selesai. Modul pembaca TLS record yang sedang dikembangkan hanya menangani framing record dan bukan implementasi TLS. Karena itu, browser belum boleh menampilkan koneksi HTTPS sebagai aman. Dukungan jaringan juga masih terbatas pada driver NE2000 dan belum memiliki seluruh mekanisme TCP produksi seperti retransmisi, pengurutan ulang segmen, serta congestion control.


## Daftar isi

- [Fitur saat ini](#fitur-saat-ini)
- [Spesifikasi komputer](#spesifikasi-komputer)
- [Cara mencoba tanpa instalasi permanen](#cara-mencoba-tanpa-instalasi-permanen)
- [Membuat ISO dari source code](#membuat-iso-dari-source-code)
- [Menjalankan di mesin virtual](#menjalankan-di-mesin-virtual)
- [Cara menggunakan SawitOS](#cara-menggunakan-sawitos)
- [Penyimpanan file](#penyimpanan-file)
- [Batasan saat ini](#batasan-saat-ini)
- [Dokumentasi kernel](#dokumentasi-kernel)

## Fitur saat ini

- Desktop framebuffer bergaya XFCE: panel atas, panel bawah, menu aplikasi, ikon desktop dua kolom, dan indikator aplikasi aktif.
- Menu aplikasi dapat dibuka dari tombol **Menu** di panel bawah; aplikasi juga dapat dibuka langsung dari ikon desktop.
- File manager grafis untuk menelusuri folder FAT32 dengan mouse, membedakan folder/file, dan membuka file teks di editor. Operasi buat/hapus/pindah/rename sudah tersedia melalui perintah shell, belum melalui tombol GUI.
- Input keyboard dan mouse PS/2 melalui polling.
- Pengelolaan satu jendela aktif dengan kontrol pindah, minimize, restore, dan close. Ini belum merupakan window manager multi-jendela penuh.
- Shell administrasi berjalan sebagai proses Ring 3.
- Filesystem FAT32 dengan pembuatan file, baca/tulis, append, dan perluasan cluster direktori.
- Nama file panjang berbasis ASCII, termasuk nama yang mengandung spasi.
- Editor teks berbasis baris dengan batas dokumen 4 KiB.
- Pembacaan CSV bertahap, termasuk file yang lebih besar dari 512 byte.

## Spesifikasi komputer

SawitOS menargetkan komputer **x86_64 (64-bit)**. Komputer 32-bit dan perangkat ARM tidak didukung oleh build ini.

### Acuan pengujian dan rekomendasi

| Komponen | Acuan / rekomendasi |
|---|---|
| Prosesor | x86_64 64-bit |
| RAM untuk konfigurasi uji QEMU | 512 MB, sesuai konfigurasi smoke test proyek |
| RAM yang disarankan untuk VM | 1 GB atau lebih |
| CPU virtual untuk pengujian lengkap | 4 vCPU, sesuai konfigurasi smoke test |
| Firmware boot | BIOS atau UEFI 64-bit |
| Tampilan | Perangkat grafis yang menyediakan framebuffer melalui bootloader |
| Keyboard | Keyboard PS/2 atau dukungan emulasi PS/2 dari firmware/VM |
| Mouse | Mouse PS/2; dukungan mouse USB belum divalidasi |
| Penyimpanan | FAT32; SATA/AHCI menjadi sasaran pengujian kernel |
| Media boot | ISO bootable atau USB yang ditulis dari ISO |

**Penting:** 512 MB RAM dan 4 vCPU adalah konfigurasi yang dipakai skrip pengujian QEMU, bukan hasil pengukuran batas minimum komputer fisik. Untuk percobaan di VirtualBox/QEMU, gunakan 4 vCPU dan RAM 1 GB agar tersedia ruang lebih lega. Kompatibilitas GPU, firmware, keyboard/mouse, dan pengendali SATA pada komputer fisik belum dijamin.

## Cara mencoba tanpa instalasi permanen

Cara paling aman untuk mencoba SawitOS saat ini adalah menjalankannya sebagai mesin virtual. Cara ini tidak mengubah partisi atau sistem operasi utama komputer.

Jika sudah memiliki file ISO SawitOS:

1. Buka VirtualBox atau QEMU.
2. Buat mesin virtual dengan arsitektur x86_64.
3. Atur 4 vCPU dan RAM 1 GB.
4. Pasang file ISO sebagai optical drive.
5. Pilih firmware BIOS atau UEFI 64-bit.
6. Jalankan mesin virtual dari ISO.

Untuk mencoba pada komputer fisik:

1. Siapkan USB kosong minimal 4 GB. Seluruh isi USB akan terhapus.
2. Tulis file ISO ke USB menggunakan balenaEtcher atau Rufus dalam mode penulisan image.
3. Restart komputer dan buka Boot Menu.
4. Pilih USB sebagai perangkat boot.
5. Jika firmware menolak image, periksa pengaturan UEFI/Secure Boot. Build pengembangan ini belum dipublikasikan sebagai image Secure Boot bertanda tangan.
6. Pilih jalur boot USB yang sesuai dengan firmware komputer.

**Ini adalah proses boot untuk mencoba, bukan instalasi permanen.** SawitOS belum menyediakan wizard instalasi, pembagian partisi, atau pemasangan bootloader ke SSD/HDD. Jangan memilih disk utama komputer sebagai target eksperimen.

## Membuat ISO dari source code

Bagian ini untuk pengembang yang ingin membangun ISO sendiri. Gunakan Linux 64-bit, misalnya Ubuntu atau Debian.

### 1. Pasang perangkat build

```bash
sudo apt update
sudo apt install -y build-essential binutils qemu-system-x86 xorriso git dosfstools mtools
```

Pasang Rust melalui rustup, lalu tambahkan target kernel:

```bash
rustup target add x86_64-unknown-none
```

### 2. Ambil branch SawitOS

```bash
git clone --branch sawitos-bootstrap https://github.com/altavista21/Wesikernel.git
cd Wesikernel
```

### 3. Siapkan Limine

Gunakan paket binary Limine **v12.11.3** yang dipatok pada konfigurasi build proyek. Ekstrak paket tersebut, lalu pastikan direktori hasil ekstraksi berisi file berikut:

- `limine-bios.sys`
- `limine-bios-cd.bin`
- `limine-uefi-cd.bin`
- `BOOTX64.EFI`

### 4. Periksa format dan build kernel

```bash
cargo fmt --all -- --check
cargo build --locked --release
```

### 5. Buat ISO BIOS/UEFI

Ganti `/path/ke/limine-binary` dengan lokasi direktori Limine yang sudah diekstrak.

```bash
bash scripts/build-iso.sh \
  target/x86_64-unknown-none/release/wesikernel \
  /path/ke/limine-binary \
  dist/sawitos.iso
```

Jika berhasil, file ISO berada di:

```text
dist/sawitos.iso
```

ISO ini memakai kernel Wesikernel dengan shell SawitOS yang tertanam. Nama file output boleh `sawitos.iso`, tetapi image tersebut belum merupakan installer SawitOS mandiri.

### 6. Jalankan pengujian QEMU

```bash
bash scripts/run-qemu-smoke.sh \
  target/x86_64-unknown-none/release/wesikernel \
  /path/ke/limine-binary
```

Skrip ini menjalankan pengujian boot dan subsistem menggunakan perangkat virtual. Lulus QEMU bukan bukti bahwa semua perangkat komputer fisik sudah kompatibel.

## Menjalankan di mesin virtual

Konfigurasi awal yang disarankan:

| Pengaturan | Nilai |
|---|---|
| Tipe sistem | Other / x86_64 |
| CPU | 4 core |
| RAM | 1 GB |
| Media boot | `dist/sawitos.iso` |
| Firmware | BIOS terlebih dahulu; UEFI dapat dicoba |
| Tampilan | Aktifkan adapter grafis virtual |
| Mouse | PS/2 / pointing device standar VM |

Jika layar tidak muncul, coba firmware BIOS/UEFI yang lain dan pastikan adapter grafis virtual menyediakan framebuffer. Jangan menganggap kegagalan boot VM sebagai bukti bahwa ISO rusak sebelum memeriksa konfigurasi firmware dan perangkat virtual.

## Cara menggunakan SawitOS

Desktop SawitOS memakai pola yang akrab bagi pengguna desktop Linux: panel atas, panel bawah, tombol Menu, daftar aplikasi, dan ikon pada area kerja. Klik tombol **Menu** di panel bawah untuk membuka daftar aplikasi, atau klik ikon aplikasi langsung. Gunakan mouse untuk memindahkan jendela dan tombol minimize/close pada bilah judul. Keyboard tetap digunakan untuk memasukkan perintah pada terminal.

### Ikon desktop

| Ikon | Fungsi |
|---|---|
| Terminal | Membuka tampilan terminal |
| Surat | Membuat template surat |
| Notulen | Membuat template notulen rapat |
| Data CSV | Membuka file data administrasi |

Jendela yang aktif dapat dipindahkan dengan mouse. Tombol pada bilah jendela digunakan untuk minimize, restore, dan close. Desktop saat ini hanya mengelola satu jendela aktif.

### Pengelola file

Klik ikon **Berkas** di desktop atau pilih **Pengelola Berkas** dari menu aplikasi. File manager grafis menampilkan isi folder FAT32. Klik folder untuk masuk, **UP** untuk kembali, **PREV/NEXT** untuk berpindah halaman daftar, dan klik file untuk membukanya di editor teks.

Perintah yang tersedia:

```text
files /fat32
files "/fat32/Nama Folder"
edit "/fat32/Nama Dokumen.txt"
```

Perintah `files` dapat digunakan kembali dengan path folder yang dituju untuk menelusuri subfolder. File teks dapat dibuka melalui `edit`.

### Perintah terminal

| Perintah | Fungsi |
|---|---|
| `help` | Menampilkan daftar perintah |
| `about` | Menampilkan informasi sistem |
| `clear` | Membersihkan tampilan terminal |
| `exit` | Keluar dari shell |
| `baca PATH` | Membaca isi awal file |
| `tulis PATH TEKS` | Membuat atau mengganti isi file |
| `edit PATH` | Membuka editor teks |
| `surat PATH` | Membuat template surat |
| `agenda PATH` | Membuat template notulen |
| `csv PATH` | Menampilkan isi CSV |
| `csv-buat PATH HEADER` | Membuat file CSV dengan header |
| `csv-tambah PATH BARIS` | Menambahkan satu baris CSV |
| `hitung A OP B` | Menghitung operasi +, -, *, atau / |

### Contoh penggunaan

Membuat surat:

```text
surat "/fat32/Surat Dinas.txt"
```

Membuat notulen rapat:

```text
agenda "/fat32/Notulen Rapat.txt"
```

Mengedit dokumen:

```text
edit "/fat32/Surat Dinas.txt"
```

Membuat tabel CSV:

```text
csv-buat "/fat32/Data Administrasi.csv" id,nama,alamat
csv-tambah "/fat32/Data Administrasi.csv" 1,Budi,Semarang
csv "/fat32/Data Administrasi.csv"
```

Membaca file:

```text
baca "/fat32/Data Administrasi.csv"
```

Gunakan tanda kutip pada path yang mengandung spasi. Nama file panjang yang dibuat oleh backend saat ini hanya mendukung karakter ASCII.

## Penyimpanan file

Filesystem SawitOS menggunakan FAT32. Contoh path yang dipakai shell adalah `/fat32/`.

- File dapat dibuat, dibaca, ditulis ulang, dan ditambahkan isinya.
- Penulisan file dapat melewati batas satu transfer 512 byte melalui beberapa operasi.
- Editor teks membatasi satu dokumen hingga 4.096 byte.
- CSV dibaca bertahap sehingga tampilan tidak berhenti pada 512 byte pertama.
- Direktori yang sudah ada dapat bertambah cluster saat ruang entri habis.

Untuk saat ini, jangan menyimpan satu-satunya salinan dokumen penting di SawitOS. Dukungan penyimpanan dan persistensi pada perangkat fisik belum divalidasi.

## Batasan saat ini

- Belum tersedia installer grafis untuk instalasi permanen ke SSD/HDD.
- Desktop bergaya XFCE ini masih satu jendela aktif, belum mendukung beberapa jendela aplikasi yang hidup bersamaan.
- File manager grafis mendukung penjelajahan folder dan pembukaan file teks. Buat folder, hapus, pindah, dan rename tersedia melalui terminal (`mkdir`, `rm`, `mv`/`ren`), belum melalui kontrol GUI. Pratinjau file nonteks belum tersedia.
- Editor teks memiliki batas 4 KiB per dokumen dan batas input 128 byte per baris.
- Nama file panjang baru mendukung ASCII, belum Unicode penuh.
- CSV merupakan tampilan tabel terminal, bukan aplikasi spreadsheet dengan formula.
- `mkdir`, `rm`, `mv`, dan `ren` tersedia melalui terminal; pengelolaan tersebut belum terhubung ke kontrol grafis file manager.
- Input mouse menggunakan PS/2; dukungan USB belum divalidasi.
- Driver AHCI masih menggunakan jalur broker kernel, belum menjadi driver Ring 3 mandiri.
- Pengujian QEMU tidak menggantikan pengujian pada komputer fisik.

## Dokumentasi kernel

SawitOS dibangun di atas Wesikernel. Dokumentasi teknis kernel dipisahkan dari panduan pengguna:

- [Wesikernel: arsitektur dan status teknis](WESIKERNEL.md)
- [Catatan teknis komponen SawitOS](sawitos/README.md)
- [Repositori GitHub](https://github.com/altavista21/Wesikernel)

---

**SawitOS**  
*Lingkungan administrasi ringan yang sedang dibangun, lapis demi lapis.*


### Pengelolaan file dan folder

SawitOS menyediakan perintah filesystem berikut pada terminal:

- `files /fat32` untuk melihat isi folder.
- `mkdir /fat32/Nama Folder` untuk membuat folder.
- `rm /fat32/FILE.TXT` untuk menghapus file atau folder kosong. Folder berisi data ditolak.
- `mv /fat32/lama.txt /fat32/folder/baru.txt` untuk mengganti nama atau memindahkan file maupun folder pada volume FAT32 yang sama.
- `ren` merupakan alias `mv`.

Nama tujuan tidak boleh sudah digunakan. Root volume tidak dapat dihapus. Operasi rename/move mempertahankan cluster data dan memperbarui parent entry untuk direktori.
