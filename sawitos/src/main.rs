#![no_std]
#![no_main]

use core::arch::asm;
use core::fmt::{self, Write};

const SYS_EXIT: u64 = 6;
const SYS_CONSOLE_WRITE: u64 = 11;
const SYS_CONSOLE_READ: u64 = 12;
const SYS_FS_READ: u64 = 13;
const SYS_FS_WRITE: u64 = 14;
const SYS_FS_TRUNCATE: u64 = 15;
const SYS_FS_APPEND: u64 = 16;
const SYS_FS_READDIR: u64 = 17;
const SYS_FS_STAT: u64 = 18;
const SYS_FS_MKDIR: u64 = 19;
const SYS_FS_REMOVE: u64 = 20;
const SYS_FS_RENAME: u64 = 21;
const SYS_NET_HTTP_GET: u64 = 22;
const EAGAIN: u64 = (-11_i64) as u64;
const LINE_CAPACITY: usize = 512;
const MAX_DOCUMENT_BYTES: usize = 16 * 1024;

static DATA: [u8; 8] = [0; 8];

#[inline]
fn syscall5(number: u64, first: u64, second: u64, third: u64, fourth: u64, fifth: u64) -> u64 {
    let result: u64;
    // SAFETY: The kernel validates every user pointer and transfer bound.
    unsafe {
        asm!(
            "int 0x80",
            inlateout("rax") number => result,
            in("rdi") first,
            in("rsi") second,
            in("rdx") third,
            inlateout("rcx") fourth => _,
            inlateout("r8") fifth => _,
            lateout("r11") _,
            options(nostack)
        );
    }
    result
}

#[inline]
fn syscall(number: u64, first: u64, second: u64) -> u64 {
    syscall5(number, first, second, 0, 0, 0)
}

fn read_file(path: &str, offset: u64, output: &mut [u8]) -> Result<usize, u64> {
    if path.is_empty() || path.len() > 256 || output.is_empty() || output.len() > 512 {
        return Err((-22_i64) as u64);
    }
    let result = syscall5(
        SYS_FS_READ,
        path.as_ptr() as u64,
        path.len() as u64,
        offset,
        output.as_mut_ptr() as u64,
        output.len() as u64,
    );
    if result > output.len() as u64 {
        return Err((-5_i64) as u64);
    }
    if (result as i64) < 0 {
        Err(result)
    } else {
        Ok(result as usize)
    }
}

fn read_directory(path: &str, index: usize, name: &mut [u8]) -> Result<usize, u64> {
    if path.is_empty() || path.len() > 256 || name.is_empty() || name.len() > 255 {
        return Err((-22_i64) as u64);
    }
    let result = syscall5(
        SYS_FS_READDIR,
        path.as_ptr() as u64,
        path.len() as u64,
        index as u64,
        name.as_mut_ptr() as u64,
        name.len() as u64,
    );
    if (result as i64) < 0 {
        Err(result)
    } else if result > name.len() as u64 {
        Err((-5_i64) as u64)
    } else {
        Ok(result as usize)
    }
}

fn file_metadata(path: &str) -> Result<(bool, u64), u64> {
    if path.is_empty() || path.len() > 256 {
        return Err((-22_i64) as u64);
    }
    let result = syscall(SYS_FS_STAT, path.as_ptr() as u64, path.len() as u64);
    if (result as i64) < 0 {
        Err(result)
    } else {
        Ok((result & (1_u64 << 62) != 0, result & !(1_u64 << 62)))
    }
}

fn create_directory(path: &str) -> Result<(), u64> {
    if path.is_empty() || path.len() > 256 {
        return Err((-22_i64) as u64);
    }
    let result = syscall(SYS_FS_MKDIR, path.as_ptr() as u64, path.len() as u64);
    if (result as i64) < 0 {
        Err(result)
    } else {
        Ok(())
    }
}

fn remove_path(path: &str) -> Result<(), u64> {
    if path.is_empty() || path.len() > 256 {
        return Err((-22_i64) as u64);
    }
    let result = syscall(SYS_FS_REMOVE, path.as_ptr() as u64, path.len() as u64);
    if (result as i64) < 0 {
        Err(result)
    } else {
        Ok(())
    }
}

fn move_path(source: &str, destination: &str) -> Result<(), u64> {
    if source.is_empty() || destination.is_empty() || source.len() > 256 || destination.len() > 256
    {
        return Err((-22_i64) as u64);
    }
    let result = syscall5(
        SYS_FS_RENAME,
        source.as_ptr() as u64,
        source.len() as u64,
        0,
        destination.as_ptr() as u64,
        destination.len() as u64,
    );
    if (result as i64) < 0 {
        Err(result)
    } else {
        Ok(())
    }
}

fn list_directory(path: &str) {
    if path.is_empty() {
        print("Format: files /fat32 atau files /fat32/folder\r\n");
        return;
    }
    match file_metadata(path) {
        Ok((true, _)) => {}
        Ok((false, _)) => {
            print("Lokasi tersebut bukan folder.\r\n");
            return;
        }
        Err(_) => {
            print("Folder tidak ditemukan atau tidak dapat dibaca.\r\n");
            return;
        }
    }
    print("\r\nPENGELOLA FILE SAWITOS\r\nLokasi: ");
    print(path);
    print("\r\n----------------------------------------\r\n");
    print("JENIS       UKURAN       NAMA\r\n");
    let mut index = 0_usize;
    let mut shown = 0_usize;
    let mut name = [0_u8; 255];
    loop {
        let count = match read_directory(path, index, &mut name) {
            Ok(value) => value,
            Err(_) => {
                print("Gagal membaca isi folder.\r\n");
                return;
            }
        };
        if count == 0 {
            break;
        }
        index += 1;
        if count > name.len() {
            print("Nama entri tidak valid.\r\n");
            return;
        }
        let entry_name = match core::str::from_utf8(&name[..count]) {
            Ok(value) => value,
            Err(_) => {
                print("Nama file tidak didukung (bukan ASCII/UTF-8).\r\n");
                continue;
            }
        };
        let mut full_path = [0_u8; 256];
        let separator = if path.ends_with('/') { 0 } else { 1 };
        let needed = path.len() + separator + count;
        if needed > full_path.len() {
            print("Path terlalu panjang, entri dilewati.\r\n");
            continue;
        }
        full_path[..path.len()].copy_from_slice(path.as_bytes());
        let mut cursor = path.len();
        if separator != 0 {
            full_path[cursor] = b'/';
            cursor += 1;
        }
        full_path[cursor..cursor + count].copy_from_slice(&name[..count]);
        let child_path = match core::str::from_utf8(&full_path[..needed]) {
            Ok(value) => value,
            Err(_) => continue,
        };
        match file_metadata(child_path) {
            Ok((true, _)) => {
                let _ = writeln!(Console, "FOLDER      -            {entry_name}/");
            }
            Ok((false, size)) => {
                let _ = writeln!(Console, "FILE        {size:>8} B    {entry_name}");
            }
            Err(_) => {
                let _ = writeln!(Console, "UNKNOWN     -            {entry_name}");
            }
        }
        shown += 1;
    }
    if shown == 0 {
        print("(Folder kosong)\r\n");
    } else {
        let _ = writeln!(
            Console,
            "----------------------------------------\r\n{shown} item"
        );
    }
    print("Gunakan: files PATH untuk membuka folder; edit PATH untuk mengubah file.\r\n");
}

fn write_file(path: &str, offset: u64, input: &[u8]) -> Result<usize, u64> {
    if path.is_empty() || path.len() > 256 || input.is_empty() || input.len() > 512 {
        return Err((-22_i64) as u64);
    }
    let result = syscall5(
        SYS_FS_WRITE,
        path.as_ptr() as u64,
        path.len() as u64,
        offset,
        input.as_ptr() as u64,
        input.len() as u64,
    );
    if (result as i64) < 0 {
        Err(result)
    } else if result > input.len() as u64 {
        Err((-5_i64) as u64)
    } else {
        Ok(result as usize)
    }
}

fn truncate_file(path: &str) -> Result<(), u64> {
    if path.is_empty() || path.len() > 256 {
        return Err((-22_i64) as u64);
    }
    let result = syscall(SYS_FS_TRUNCATE, path.as_ptr() as u64, path.len() as u64);
    if (result as i64) < 0 {
        Err(result)
    } else {
        Ok(())
    }
}

fn append_file(path: &str, input: &[u8]) -> Result<usize, u64> {
    if path.is_empty() || path.len() > 256 || input.is_empty() || input.len() > 512 {
        return Err((-22_i64) as u64);
    }
    let result = syscall5(
        SYS_FS_APPEND,
        path.as_ptr() as u64,
        path.len() as u64,
        0,
        input.as_ptr() as u64,
        input.len() as u64,
    );
    if (result as i64) < 0 {
        Err(result)
    } else if result > input.len() as u64 {
        Err((-5_i64) as u64)
    } else {
        Ok(result as usize)
    }
}

fn replace_file(path: &str, content: &[u8]) -> Result<usize, u64> {
    truncate_file(path)?;
    let mut offset = 0_usize;
    while offset < content.len() {
        let end = (offset + 512).min(content.len());
        let written = write_file(path, offset as u64, &content[offset..end])?;
        if written != end - offset {
            return Err((-5_i64) as u64);
        }
        offset = end;
    }
    Ok(offset)
}

fn edit_document(path: &str) {
    if path.is_empty() {
        print("Format: edit /fat32/NAMA.TXT\r\n");
        return;
    }
    print(
        "Editor teks 16 KiB. Maksimum 512 byte per baris. Akhiri dengan titik (.) pada baris sendiri.\r\n",
    );
    let mut content = [0_u8; MAX_DOCUMENT_BYTES];
    let mut content_length = 0_usize;
    let mut line = [0_u8; LINE_CAPACITY];
    loop {
        print("> ");
        let mut line_length = 0_usize;
        loop {
            match read_byte() {
                b'\r' | b'\n' => {
                    print("\r\n");
                    break;
                }
                8 | 127 if line_length > 0 => {
                    line_length -= 1;
                    print("\x08 \x08");
                }
                byte @ 0x20..=0x7e if line_length < line.len() => {
                    line[line_length] = byte;
                    line_length += 1;
                    let one = [byte];
                    let _ = Console.write_str(core::str::from_utf8(&one).unwrap_or(""));
                }
                _ => {}
            }
        }
        if &line[..line_length] == b"." {
            break;
        }
        if content_length + line_length + 1 > content.len() {
            print("Batas dokumen 16384 byte tercapai. Menyimpan isi yang sudah masuk.\r\n");
            break;
        }
        content[content_length..content_length + line_length].copy_from_slice(&line[..line_length]);
        content_length += line_length;
        content[content_length] = b'\n';
        content_length += 1;
    }
    match replace_file(path, &content[..content_length]) {
        Ok(_) => print("Dokumen berhasil disimpan.\r\n"),
        Err(_) => print("Gagal menyimpan dokumen ke filesystem.\r\n"),
    }
}

fn flush_csv_output(buffer: &mut [u8; 512], length: &mut usize, final_flush: bool) -> bool {
    match core::str::from_utf8(&buffer[..*length]) {
        Ok(text) => {
            print(text);
            *length = 0;
            true
        }
        Err(error) => {
            let valid = error.valid_up_to();
            if valid != 0 {
                if let Ok(text) = core::str::from_utf8(&buffer[..valid]) {
                    print(text);
                }
                buffer.copy_within(valid..*length, 0);
                *length -= valid;
            }
            if error.error_len().is_some() || final_flush {
                false
            } else {
                true
            }
        }
    }
}

fn print_csv(path: &str) {
    if path.is_empty() {
        print("Format: csv /fat32/DATA.CSV\r\n");
        return;
    }
    print("Tabel CSV (kolom dipisahkan |):\r\n");
    let mut input = [0_u8; 512];
    let mut output = [0_u8; 512];
    let mut output_length = 0_usize;
    let mut offset = 0_u64;
    let mut quoted = false;
    let mut saw_data = false;
    loop {
        let count = match read_file(path, offset, &mut input) {
            Ok(value) => value,
            Err(_) => {
                print("Gagal membaca CSV.\r\n");
                return;
            }
        };
        if count == 0 {
            break;
        }
        saw_data = true;
        offset = match offset.checked_add(count as u64) {
            Some(value) => value,
            None => {
                print("\r\nUkuran CSV melewati batas alamat.\r\n");
                return;
            }
        };
        for byte in input[..count].iter().copied() {
            if byte == b'\r' {
                continue;
            }
            let needed = if byte == b',' && !quoted { 3 } else { 1 };
            if output_length + needed > output.len()
                && !flush_csv_output(&mut output, &mut output_length, false)
            {
                print("\r\nCSV bukan teks UTF-8 yang valid.\r\n");
                return;
            }
            if byte == b',' && !quoted {
                output[output_length..output_length + 3].copy_from_slice(b" | ");
                output_length += 3;
            } else {
                output[output_length] = byte;
                output_length += 1;
                if byte == b'"' {
                    quoted = !quoted;
                }
            }
        }
    }
    if !saw_data {
        print("CSV kosong.\r\n");
    } else if flush_csv_output(&mut output, &mut output_length, true) {
        print("\r\n");
    } else {
        print("\r\nCSV bukan teks UTF-8 yang valid.\r\n");
    }
}

struct Console;

impl Write for Console {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        for chunk in text.as_bytes().chunks(256) {
            let written = syscall(SYS_CONSOLE_WRITE, chunk.as_ptr() as u64, chunk.len() as u64);
            if written != chunk.len() as u64 {
                return Err(fmt::Error);
            }
        }
        Ok(())
    }
}

fn print(text: &str) {
    let _ = Console.write_str(text);
}

fn read_byte() -> u8 {
    let mut byte = 0_u8;
    loop {
        let result = syscall(SYS_CONSOLE_READ, &mut byte as *mut u8 as u64, 1);
        if result == 1 {
            return byte;
        }
        if result != EAGAIN {
            return b'\n';
        }
        core::hint::spin_loop();
    }
}

fn parse_integer(value: &str) -> Option<i64> {
    let bytes = value.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let (negative, digits) = if bytes[0] == b'-' {
        (true, &bytes[1..])
    } else if bytes[0] == b'+' {
        (false, &bytes[1..])
    } else {
        (false, bytes)
    };
    if digits.is_empty() || digits.iter().any(|byte| !byte.is_ascii_digit()) {
        return None;
    }
    let mut number = 0_i64;
    for digit in digits {
        number = number
            .checked_mul(10)?
            .checked_add(i64::from(*digit - b'0'))?;
    }
    if negative {
        number.checked_neg()
    } else {
        Some(number)
    }
}

fn calculate(left: &str, operator: &str, right: &str) -> Option<i64> {
    let a = parse_integer(left)?;
    let b = parse_integer(right)?;
    match operator {
        "+" => a.checked_add(b),
        "-" => a.checked_sub(b),
        "*" => a.checked_mul(b),
        "/" if b != 0 && !(a == i64::MIN && b == -1) => Some(a / b),
        _ => None,
    }
}

fn two_paths<'a>(input: &'a str, command: &str) -> Option<(&'a str, &'a str)> {
    let (source, rest) = path_and_rest(input, command);
    if source.is_empty() || rest.is_empty() {
        return None;
    }
    if let Some(quoted) = rest.strip_prefix('"') {
        let end = quoted.find('"')?;
        if !quoted[end + 1..].trim().is_empty() {
            return None;
        }
        return Some((source, &quoted[..end]));
    }
    let mut parts = rest.split_ascii_whitespace();
    let destination = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    Some((source, destination))
}

fn path_and_rest<'a>(input: &'a str, command: &str) -> (&'a str, &'a str) {
    let rest = input.strip_prefix(command).unwrap_or("").trim_start();
    if let Some(quoted) = rest.strip_prefix('"') {
        if let Some(end) = quoted.find('"') {
            return (&quoted[..end], quoted[end + 1..].trim_start());
        }
        return ("", "");
    }
    let end = rest
        .find(|character: char| character.is_ascii_whitespace())
        .unwrap_or(rest.len());
    (&rest[..end], rest[end..].trim_start())
}

fn browse_local_html(path: &str) {
    if path.is_empty() {
        print("Format: browser /fat32/halaman.html\r\n");
        print(
            "Kidang: gunakan browser http://example.com untuk internet HTTP, atau browser /fat32/halaman.html untuk file lokal. HTTPS menunggu TLS tervalidasi.\r\n",
        );
        return;
    }
    if path.starts_with("http://") || path.starts_with("https://") {
        if !path.starts_with("http://") {
            print(
                "Kidang saat ini hanya menerima HTTP. HTTPS menunggu TLS dan validasi sertifikat.\r\n",
            );
            return;
        }
        let mut page = [0_u8; 4096];
        let length = syscall5(
            SYS_NET_HTTP_GET,
            path.as_ptr() as u64,
            path.len() as u64,
            page.as_mut_ptr() as u64,
            page.len() as u64,
            0,
        );
        if (length as i64) < 0 || length > page.len() as u64 {
            print("Kidang gagal memuat halaman. Periksa jaringan, DNS, atau dukungan server.\r\n");
            return;
        }
        print("\r\nKIDANG | ");
        print(path);
        print("\r\n----------------------------------------\r\n");
        if let Ok(text) = core::str::from_utf8(&page[..length as usize]) {
            print(text);
        } else {
            print("Halaman berisi teks yang tidak valid.\r\n");
        }
        print("\r\n\r\n[akhir halaman Kidang]\r\n");
        return;
    }
    let mut offset = 0_u64;
    let mut input = [0_u8; 512];
    let mut output = [0_u8; 512];
    let mut output_length = 0_usize;
    let mut in_tag = false;
    let mut tag = [0_u8; 16];
    let mut tag_length = 0_usize;
    let mut pending_space = false;
    let mut saw_content = false;
    print("\r\nSawitOS Mini Browser | HTML lokal\r\n");
    print("Alamat: ");
    print(path);
    print("\r\n----------------------------------------\r\n");
    loop {
        let count = match read_file(path, offset, &mut input) {
            Ok(value) => value,
            Err(_) => {
                print("Gagal membuka halaman. Periksa path dan filesystem.\r\n");
                return;
            }
        };
        if count == 0 {
            break;
        }
        offset = match offset.checked_add(count as u64) {
            Some(value) => value,
            None => {
                print("\r\nUkuran halaman melewati batas alamat.\r\n");
                return;
            }
        };
        for byte in input[..count].iter().copied() {
            if in_tag {
                if byte == b'>' {
                    in_tag = false;
                    let name = &tag[..tag_length];
                    let is_break = name == b"br"
                        || name == b"br/"
                        || name == b"/p"
                        || name == b"p"
                        || name == b"/div"
                        || name == b"div"
                        || name == b"/h1"
                        || name == b"/h2"
                        || name == b"/li"
                        || name == b"li"
                        || name == b"/tr";
                    if is_break {
                        if output_length + 2 > output.len() {
                            if let Ok(text) = core::str::from_utf8(&output[..output_length]) {
                                print(text);
                            }
                            output_length = 0;
                        }
                        output[output_length] = b'\r';
                        output[output_length + 1] = b'\n';
                        output_length += 2;
                        pending_space = false;
                    }
                    tag_length = 0;
                } else if tag_length < tag.len() && byte.is_ascii_alphanumeric() || byte == b'/' {
                    if tag_length < tag.len() {
                        tag[tag_length] = byte.to_ascii_lowercase();
                        tag_length += 1;
                    }
                }
                continue;
            }
            if byte == b'<' {
                in_tag = true;
                tag_length = 0;
                continue;
            }
            if byte == b'&' {
                pending_space = true;
                continue;
            }
            if byte == b';' && pending_space {
                pending_space = false;
                continue;
            }
            if byte.is_ascii_whitespace() {
                pending_space = true;
                continue;
            }
            if pending_space && output_length != 0 && output[output_length - 1] != b'\n' {
                if output_length == output.len() {
                    if let Ok(text) = core::str::from_utf8(&output[..output_length]) {
                        print(text);
                    }
                    output_length = 0;
                }
                output[output_length] = b' ';
                output_length += 1;
            }
            pending_space = false;
            if output_length == output.len() {
                if let Ok(text) = core::str::from_utf8(&output[..output_length]) {
                    print(text);
                } else {
                    print("[Karakter UTF-8 tidak valid]");
                }
                output_length = 0;
            }
            output[output_length] = if byte.is_ascii() { byte } else { b'?' };
            output_length += 1;
            saw_content = true;
        }
    }
    if output_length != 0 {
        if let Ok(text) = core::str::from_utf8(&output[..output_length]) {
            print(text);
        } else {
            print("[Karakter UTF-8 tidak valid]");
        }
    }
    if !saw_content {
        print("(Halaman kosong atau hanya berisi markup.)");
    }
    print("\r\n\r\n[akhir halaman]\r\n");
}

fn execute(line: &str) -> bool {
    let input = line.trim();
    if input.is_empty() {
        return true;
    }
    let mut words = input.split_ascii_whitespace();
    match words.next().unwrap_or("") {
        "help" => print(
            "Perintah SawitOS:\r\n  help              Bantuan\r\n  about             Info sistem\r\n  echo TEKS         Tampilkan teks\r\n  clear             Bersihkan layar\r\n  hitung A OP B     Kalkulator (+ - * /)\r\n  baca PATH         Baca file (maks. 512 byte per operasi)\r\n  tulis PATH TEKS   Buat atau timpa file (PATH boleh dikutip)\r\n  edit PATH         Editor teks (maks. 16384 byte, 512 byte/baris)\r\n  surat PATH        Buat template surat resmi\r\n  agenda PATH       Buat template notulen\r\n  csv PATH          Baca data CSV\r\n  csv-buat PATH HEADER  Buat CSV dengan header\r\n  csv-tambah PATH BARIS  Tambah baris CSV\r\n  browser URL/PATH   Buka halaman HTTP atau HTML lokal\r\n  files PATH        Jelajahi folder dan file\r\n  mkdir PATH        Buat folder\r\n  rm PATH           Hapus file/folder kosong\r\n  mv SRC DEST       Pindahkan atau ubah nama\r\n  ren SRC DEST      Ubah nama atau pindahkan\r\n  exit              Keluar\r\n",
        ),
        "about" => {
            print("SawitOS 0.1 | Sistem operasi administrasi ringan | Kernel Wesikernel x86_64\r\n")
        }
        "echo" => {
            print(input.strip_prefix("echo").unwrap_or("").trim_start());
            print("\r\n");
        }
        "clear" => print("\x1b[2J\x1b[H"),
        "baca" => {
            let (path, _) = path_and_rest(input, "baca");
            let mut output = [0_u8; 512];
            match read_file(path, 0, &mut output) {
                Ok(0) => print("File kosong atau posisi baca sudah di akhir.\r\n"),
                Ok(count) => match core::str::from_utf8(&output[..count]) {
                    Ok(text) => {
                        print(text);
                        print("\r\n");
                    }
                    Err(_) => print("Isi file bukan teks UTF-8 yang valid.\r\n"),
                },
                Err(_) => {
                    print("Gagal membaca file. Periksa path dan pastikan filesystem terpasang.\r\n")
                }
            }
        }
        "tulis" => {
            let (path, content) = path_and_rest(input, "tulis");
            if content.is_empty() {
                print("Format: tulis /fat32/FILE.TXT teks baru\r\n");
            } else {
                match replace_file(path, content.as_bytes()) {
                    Ok(count) if count == content.len() => {
                        print("File berhasil dibuat atau diperbarui.\r\n")
                    }
                    Ok(_) => print("Penulisan parsial.\r\n"),
                    Err(_) => print("Gagal membuat atau memperbarui file.\r\n"),
                }
            }
        }

        "hitung" => {
            let left = words.next();
            let operator = words.next();
            let right = words.next();
            if words.next().is_some() {
                print("Format: hitung 125 + 75\r\n");
            } else if let (Some(a), Some(op), Some(b)) = (left, operator, right) {
                match calculate(a, op, b) {
                    Some(result) => {
                        let _ = writeln!(Console, "Hasil: {result}");
                    }
                    None => print("Perhitungan tidak valid atau hasil di luar batas angka.\r\n"),
                }
            } else {
                print("Format: hitung 125 + 75\r\n");
            }
        }
        "edit" => edit_document(path_and_rest(input, "edit").0),
        "surat" => {
            const TEMPLATE: &str = "TEMPLATE SURAT RESMI\r\nNomor: \r\nLampiran: \r\nPerihal: \r\n\r\nYth. \r\nDi tempat\r\n\r\nDengan hormat,\r\n\r\n\r\nHormat kami,\r\nNama dan jabatan\r\n";
            let (path, _) = path_and_rest(input, "surat");
            if !path.is_empty() {
                match replace_file(path, TEMPLATE.as_bytes()) {
                    Ok(_) => print("Template surat dibuat. Gunakan 'edit PATH' untuk mengisi.\r\n"),
                    Err(_) => print("Gagal menyimpan template surat.\r\n"),
                }
            } else {
                print(TEMPLATE);
            }
        }
        "agenda" => {
            const TEMPLATE: &str = "TEMPLATE NOTULEN RAPAT\r\nHari/Tanggal: \r\nWaktu: \r\nTempat: \r\nPimpinan: \r\nPeserta: \r\n\r\nAgenda:\r\n1. \r\n\r\nHasil pembahasan:\r\n1. \r\n\r\nTindak lanjut | Penanggung jawab | Tenggat\r\n";
            let (path, _) = path_and_rest(input, "agenda");
            if !path.is_empty() {
                match replace_file(path, TEMPLATE.as_bytes()) {
                    Ok(_) => {
                        print("Template notulen dibuat. Gunakan 'edit PATH' untuk mengisi.\r\n")
                    }
                    Err(_) => print("Gagal menyimpan template notulen.\r\n"),
                }
            } else {
                print(TEMPLATE);
            }
        }
        "csv" => print_csv(path_and_rest(input, "csv").0),
        "browser" => browse_local_html(path_and_rest(input, "browser").0),
        "files" => list_directory(path_and_rest(input, "files").0),
        "mkdir" => {
            let (path, _) = path_and_rest(input, "mkdir");
            match create_directory(path) {
                Ok(()) => print("Folder berhasil dibuat.\r\n"),
                Err(_) => {
                    print("Gagal membuat folder. Periksa path, nama, dan izin filesystem.\r\n")
                }
            }
        }
        "rm" => {
            let (path, _) = path_and_rest(input, "rm");
            match remove_path(path) {
                Ok(()) => print("File/folder berhasil dihapus.\r\n"),
                Err(_) => {
                    print("Gagal menghapus. Folder harus kosong dan root tidak dapat dihapus.\r\n")
                }
            }
        }
        "mv" | "ren" => {
            let command = input.split_ascii_whitespace().next().unwrap_or("");
            if let Some((source, destination)) = two_paths(input, command) {
                match move_path(source, destination) {
                    Ok(()) => print("File/folder berhasil dipindahkan atau diubah namanya.\r\n"),
                    Err(_) => {
                        print("Gagal memindahkan. Periksa sumber, tujuan, dan filesystem.\r\n")
                    }
                }
            } else {
                print(
                    "Format: mv \"/fat32/sumber lama.txt\" \"/fat32/folder/tujuan baru.txt\"\r\n",
                );
            }
        }
        "csv-buat" => {
            let (path, header) = path_and_rest(input, "csv-buat");
            if path.is_empty() || header.is_empty() || header.len() + 1 > 512 {
                print("Format: csv-buat /fat32/DATA.CSV id,nama,alamat\r\n");
            } else {
                let mut bytes = [0_u8; 512];
                bytes[..header.len()].copy_from_slice(header.as_bytes());
                bytes[header.len()] = b'\n';
                match replace_file(path, &bytes[..header.len() + 1]) {
                    Ok(_) => print("File CSV dibuat.\r\n"),
                    Err(_) => print("Gagal membuat file CSV.\r\n"),
                }
            }
        }
        "csv-tambah" => {
            let (path, row) = path_and_rest(input, "csv-tambah");
            if path.is_empty() || row.is_empty() || row.len() + 1 > 512 {
                print("Format: csv-tambah /fat32/DATA.CSV 1,Nama,Alamat\r\n");
            } else {
                let mut bytes = [0_u8; 512];
                bytes[..row.len()].copy_from_slice(row.as_bytes());
                bytes[row.len()] = b'\n';
                match append_file(path, &bytes[..row.len() + 1]) {
                    Ok(count) if count == row.len() + 1 => print("Baris CSV ditambahkan.\r\n"),
                    _ => print("Gagal menambahkan baris CSV.\r\n"),
                }
            }
        }
        "exit" => return false,
        _ => print("Perintah tidak dikenal. Ketik 'help' untuk bantuan.\r\n"),
    }
    true
}

fn filesystem_self_check() -> bool {
    let mut first_entry = [0_u8; 255];
    let directory_ok =
        matches!(read_directory("/fat32", 0, &mut first_entry), Ok(count) if count > 0);
    let root_ok = matches!(file_metadata("/fat32"), Ok((true, _)));
    let hello_metadata_ok = match file_metadata("/fat32/HELLO.TXT") {
        Ok((false, size)) => size >= 32,
        _ => false,
    };
    if !directory_ok || !root_ok || !hello_metadata_ok {
        return false;
    }

    let mut hello = [0_u8; 512];
    let expected = b"Wesikernel FAT32 short-name test\n";
    let hello_count = match read_file("/fat32/HELLO.TXT", 0, &mut hello) {
        Ok(count) => count,
        Err(_) => return false,
    };
    if hello_count < expected.len() || &hello[..expected.len()] != expected {
        return false;
    }

    let mut original = [0_u8; 32];
    let count = match read_file("/fat32/MULTI.BIN", 0, &mut original) {
        Ok(count) => count,
        Err(_) => return false,
    };
    if count != original.len() || write_file("/fat32/MULTI.BIN", 0, &original) != Ok(count) {
        return false;
    }

    if truncate_file("/fat32/USER.TXT").is_err()
        || write_file("/fat32/USER.TXT", 0, b"ring3").is_err()
        || append_file("/fat32/USER.TXT", b"-append").is_err()
    {
        return false;
    }
    let mut user_file = [0_u8; 32];
    let user_count = match read_file("/fat32/USER.TXT", 0, &mut user_file) {
        Ok(value) => value,
        Err(_) => return false,
    };
    if &user_file[..user_count] != b"ring3-append" {
        return false;
    }

    let mut readback = [0_u8; 32];
    if !matches!(
        read_file("/fat32/MULTI.BIN", 0, &mut readback),
        Ok(read_count) if read_count == count && readback == original
    ) {
        return false;
    }

    let document_path = "/fat32/Quarterly Administration Report.txt";
    let mut document = [0_u8; 2048];
    for (index, byte) in document.iter_mut().enumerate() {
        *byte = b'A' + (index % 26) as u8;
    }
    if replace_file(document_path, &document) != Ok(document.len()) {
        return false;
    }
    let mut chunk = [0_u8; 512];
    let mut offset = 0_usize;
    while offset < document.len() {
        let count = match read_file(document_path, offset as u64, &mut chunk) {
            Ok(value) if value == chunk.len() => value,
            _ => return false,
        };
        if chunk[..] != document[offset..offset + count] {
            return false;
        }
        offset += count;
    }

    const DIRECTORY_FILL_PATHS: [&str; 8] = [
        "/fat32/Annual Report Number 01.txt",
        "/fat32/Annual Report Number 02.txt",
        "/fat32/Annual Report Number 03.txt",
        "/fat32/Annual Report Number 04.txt",
        "/fat32/Annual Report Number 05.txt",
        "/fat32/Annual Report Number 06.txt",
        "/fat32/Annual Report Number 07.txt",
        "/fat32/Annual Report Number 08.txt",
    ];
    for path in DIRECTORY_FILL_PATHS {
        if write_file(path, 0, b"x") != Ok(1) {
            return false;
        }
    }
    let mut last_file = [0_u8; 4];
    if read_file(DIRECTORY_FILL_PATHS[7], 0, &mut last_file) != Ok(1) || last_file[0] != b'x' {
        return false;
    }

    let mut csv = [0_u8; 1024];
    let row = b"1,Example,Semarang\n";
    let mut csv_length = 0_usize;
    while csv_length < csv.len() {
        let count = row.len().min(csv.len() - csv_length);
        csv[csv_length..csv_length + count].copy_from_slice(&row[..count]);
        csv_length += count;
    }
    let csv_path = "/fat32/Administrative Data.csv";
    if replace_file(csv_path, &csv[..csv_length]) != Ok(csv_length) {
        return false;
    }
    print_csv(csv_path);
    let mut csv_readback = [0_u8; 512];
    if read_file(csv_path, 512, &mut csv_readback) != Ok(512) || csv_readback[..] != csv[512..1024]
    {
        return false;
    }
    print(
        "[OK] SawitOS FAT32 listing/stat syscalls, LFN, directory growth, 2048-byte document, and multi-chunk CSV verified\r\n",
    );
    true
}

fn shell() -> ! {
    print(
        "\r\nSawitOS 0.1\r\nTerminal administrasi sederhana\r\nKetik 'help' untuk melihat perintah.\r\n\r\n",
    );
    let mut line = [0_u8; LINE_CAPACITY];
    loop {
        print("sawit> ");
        let mut length = 0_usize;
        loop {
            match read_byte() {
                b'\r' | b'\n' => {
                    print("\r\n");
                    break;
                }
                8 | 127 if length > 0 => {
                    length -= 1;
                    print("\x08 \x08");
                }
                byte @ 0x20..=0x7e if length < LINE_CAPACITY => {
                    line[length] = byte;
                    length += 1;
                    let one = [byte];
                    let _ = Console.write_str(core::str::from_utf8(&one).unwrap_or(""));
                }
                _ => {}
            }
        }
        let input = core::str::from_utf8(&line[..length]).unwrap_or("");
        if !execute(input) {
            let _ = syscall(SYS_EXIT, 0, 0);
            loop {
                core::hint::spin_loop();
            }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn _start() -> ! {
    // Keep one small writable segment so the image exercises the ELF loader's
    // separate RX and RW mappings.
    let _ = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(DATA)) };
    if calculate("2", "+", "3") != Some(5)
        || calculate("9", "/", "0").is_some()
        || calculate("9223372036854775807", "+", "1").is_some()
    {
        print("SawitOS shell self-check gagal.\r\n");
        let _ = syscall(SYS_EXIT, 1, 0);
        loop {
            core::hint::spin_loop();
        }
    }
    print("[OK] SawitOS shell self-check: calculator bounds verified\r\n");
    if filesystem_self_check() {
        print("[OK] SawitOS VFS Ring 3 create/read/write/append self-check\r\n");
    } else {
        print("[WARN] SawitOS VFS self-check skipped or failed; filesystem unavailable\r\n");
    }
    let mut csv_probe = [0_u8; 1];
    if read_file("/fat32/Data.csv", 0, &mut csv_probe).is_err() {
        if replace_file("/fat32/Data.csv", b"id,nama,alamat\n").is_ok() {
            print("[OK] SawitOS default CSV file created\r\n");
        }
    }
    shell()
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    let _ = syscall(SYS_EXIT, 1, 0);
    loop {
        core::hint::spin_loop();
    }
}
