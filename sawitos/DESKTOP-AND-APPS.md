# SawitOS Desktop and Application Roadmap

Dokumen ini memisahkan target pengalaman desktop dari fitur yang benar-benar sudah berjalan. Status di bawah adalah status source branch `sawitos-bootstrap`, bukan janji bahwa aplikasi sudah tersedia.

## Target desktop: XFCE-inspired

SawitOS akan memakai bahasa visual desktop XFCE: panel bawah, menu aplikasi, area desktop, ikon, taskbar/jendela, status area, jam, serta dialog pengaturan yang ringkas. Ini adalah **desain dan perilaku yang terinspirasi XFCE**, bukan paket XFCE Linux yang dipasang ke Wesikernel.

XFCE asli bergantung pada ekosistem Linux/POSIX, X11/Wayland, GTK, D-Bus, dan layanan desktop. Wesikernel saat ini adalah kernel x86_64 freestanding `no_std`; karena itu komponen desktop SawitOS perlu dibangun sebagai native userland tersendiri. Jangan menampilkan label “XFCE” seolah-olah desktop environment upstream telah berjalan.

### Desktop work packages

- [ ] Ganti desktop awal menjadi shell desktop bergaya XFCE: wallpaper, panel bawah, tombol menu, area ikon, taskbar, jam, dan status.
- [ ] Buat menu aplikasi yang dapat dibuka dengan mouse dan keyboard, dengan kategori Aksesori, Internet, Dokumen, Multimedia, dan Pengaturan.
- [ ] Kembangkan window manager dari satu jendela aktif menjadi beberapa jendela, fokus, z-order, resize, minimize, maximize, close, dan task switching.
- [ ] Tambahkan workspace virtual dan shortcut keyboard.
- [ ] Buat tema terang yang konsisten, ikon aplikasi, font yang dapat dibaca, dan dukungan ukuran layar kecil.
- [ ] Tambahkan pengujian input mouse/keyboard, clipping, redraw, window focus, dan layout framebuffer di QEMU.

## Aplikasi yang diminta

| Aplikasi | Target implementasi | Ketergantungan utama | Status |
|---|---|---|---|
| Browser internet | Kidang native: HTTP GET, DNS, TCP, parser respons, chunked decoder, HTML-to-text, dan tampilan halaman pada jendela desktop | TLS/sertifikat, CSS, JavaScript, image decoder, redirect, tab, dan dukungan NIC yang lebih luas | HTTP dasar tersedia; fitur lanjutan belum tersedia |
| File Manager grafis | Jelajah direktori, breadcrumb, daftar file, buka/simpan, buat folder, salin, pindah, hapus dengan konfirmasi | API VFS Ring 3 untuk readdir/stat/mkdir/unlink/rename, clipboard, dialog file, window manager | Belum tersedia |
| Pengolah kata DOCX | Editor dokumen, format teks/paragraf, buka/simpan DOCX dan ekspor | Editor teks/GUI, ZIP, XML, parser dan writer OOXML, font/layout | Belum tersedia |
| Spreadsheet grafis | Grid sel, edit baris/kolom, formula dasar, sort/filter, impor/ekspor CSV; XLSX setelahnya | Widget grid, model sel, formula engine, file dialog, parser/writer ZIP/XML untuk XLSX | Belum tersedia |
| PDF Reader | Buka PDF, navigasi halaman, zoom, pencarian teks bila tersedia | Parser PDF, font, image decoder, rasterizer, memory management | Belum tersedia |
| Pemutar musik dan video | Playlist, kontrol playback, volume, posisi media, format terbatas lebih dulu | Driver audio, timer, decoder audio/video, sinkronisasi audio-video, akselerasi atau renderer framebuffer | Belum tersedia |
| Pengaturan sistem grafis | Panel pengaturan tampilan, input, waktu, storage, jaringan, audio, informasi sistem | API konfigurasi kernel/userland dan driver terkait | Belum tersedia |
| Installer SSD/HDD | Wizard instalasi, pemilihan disk, layout partisi, format, salin sistem, pasang bootloader BIOS/UEFI, verifikasi | GPT/MBR, filesystem format, EFI System Partition, block write, bootloader installer, recovery dan proteksi data | Belum tersedia |

## Urutan implementasi yang aman

### Tahap A - Desktop foundation
- [ ] Definisikan GUI toolkit native SawitOS: event loop, widget, font, drawing primitives, focus, keyboard navigation.
- [ ] Bangun panel/menu/taskbar bergaya XFCE dan window manager multi-window.
- [ ] Tambahkan app registry dan launcher yang hanya mengaktifkan aplikasi yang benar-benar tersedia.
- [ ] Tambahkan screenshot/regression test desktop di QEMU.

### Tahap B - File operations dan pengaturan
- [ ] Lengkapi kontrak VFS Ring 3: directory enumeration, stat, mkdir, unlink, rename, read/write dengan batas dan validasi.
- [ ] Buat File Manager grafis dengan dialog konfirmasi operasi destruktif.
- [ ] Buat System Settings grafis untuk informasi sistem dan opsi yang API-nya sudah tersedia.
- [ ] Uji operasi filesystem pada image disk QEMU, termasuk path panjang, direktori penuh, dan kegagalan I/O.

### Tahap C - Produktivitas
- [ ] Buat editor dokumen native terlebih dahulu, lalu dukungan DOCX melalui subset OOXML yang terdokumentasi.
- [ ] Buat spreadsheet grid native dengan CSV sebagai format awal.
- [ ] Tambahkan formula dasar dan pengujian perhitungan sebelum dukungan XLSX.
- [ ] Bangun PDF reader setelah tersedia font dan image rendering yang memadai.

### Tahap D - Internet dan multimedia
- [ ] Implementasikan driver NIC dan API jaringan user-mode yang aman.
- [x] Implementasikan jalur awal DHCP/DNS/ARP/TCP/HTTP dan tampilan HTML-to-text Kidang.
- [ ] Implementasikan TLS dengan validasi sertifikat, redirect aman, CSS, JavaScript, dan gambar.
- [ ] Implementasikan driver audio dan jalur output audio sebelum pemutar musik.
- [ ] Tambahkan decoder dan renderer video setelah jalur audio dan framebuffer stabil.

### Tahap E - Installer permanen
- [ ] Rancang skema partisi BIOS dan UEFI serta layout filesystem.
- [ ] Buat installer mode simulasi/dry-run yang tidak menulis disk.
- [ ] Tambahkan validasi target disk, konfirmasi berlapis, dan proteksi agar disk boot aktif tidak tertimpa tanpa persetujuan eksplisit.
- [ ] Implementasikan partisi, format, salin file sistem, instal bootloader, dan verifikasi boot.
- [ ] Uji instalasi, kegagalan daya/operasi, serta pemulihan di beberapa image disk QEMU sebelum rilis.

## Batasan dan kebijakan rilis

- Ikon aplikasi tidak boleh mengaku sebagai aplikasi fungsional jika hanya membuka placeholder atau mencetak pesan.
- Fitur ditandai selesai hanya setelah implementasi, build, dan pengujian yang relevan berhasil.
- QEMU dapat menguji perilaku perangkat virtual, tetapi tidak menggantikan validasi hardware fisik.
- Installer tidak boleh dirilis sebagai aman untuk disk fisik sebelum skenario partisi, boot, dan pemulihan diuji.
- Kompatibilitas DOCX/PDF/XLSX harus menyebut subset format yang didukung; jangan menjanjikan kompatibilitas penuh Office tanpa pengujian.
- Kidang saat ini mendukung HTTP dasar melalui NIC NE2000/RTL8029 yang dikenali kernel. HTTPS belum tersedia sampai TLS dan validasi sertifikat selesai.
