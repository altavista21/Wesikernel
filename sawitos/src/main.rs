#![no_std]
#![no_main]

use core::arch::asm;
use core::fmt::{self, Write};

const SYS_EXIT: u64 = 6;
const SYS_CONSOLE_WRITE: u64 = 11;
const SYS_CONSOLE_READ: u64 = 12;
const SYS_FS_READ: u64 = 13;
const SYS_FS_WRITE: u64 = 14;
const EAGAIN: u64 = (-11_i64) as u64;
const LINE_CAPACITY: usize = 128;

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

fn execute(line: &str) -> bool {
    let input = line.trim();
    if input.is_empty() {
        return true;
    }
    let mut words = input.split_ascii_whitespace();
    match words.next().unwrap_or("") {
        "help" => print(
            "Perintah SawitOS:\r\n  help       Bantuan\r\n  about      Info sistem\r\n  echo teks  Tampilkan teks\r\n  clear      Bersihkan layar\r\n  hitung A OP B  Kalkulator (+ - * /)\r\n  baca PATH  Baca file (maks. 512 byte)\r\n  tulis PATH TEKS  Timpa isi file yang sudah ada\r\n  surat      Template surat resmi\r\n  agenda     Template notulen rapat\r\n  exit       Keluar\r\n",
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
            let path = words.next().unwrap_or("");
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
            let path = words.next().unwrap_or("");
            let content_start = input
                .find(path)
                .map(|index| index + path.len())
                .unwrap_or(input.len());
            let content = input[content_start..].trim_start();
            if content.is_empty() {
                print("Format: tulis /fat32/FILE.TXT teks baru\r\n");
            } else {
                match write_file(path, 0, content.as_bytes()) {
                    Ok(count) if count == content.len() => {
                        print("Isi file berhasil ditimpa pada posisi awal.\r\n")
                    }
                    Ok(_) => print("Penulisan parsial. File tidak diperbesar.\r\n"),
                    Err(_) => print(
                        "Gagal menulis. File harus sudah ada dan ruang tulis harus mencukupi.\r\n",
                    ),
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
        "surat" => print(
            "TEMPLATE SURAT RESMI\r\nNomor: ...\r\nLampiran: ...\r\nPerihal: ...\r\n\r\nYth. ...\r\nDi tempat\r\n\r\nDengan hormat,\r\n[Tulis isi surat di sini]\r\n\r\nHormat kami,\r\n[Nama dan jabatan]\r\n",
        ),
        "agenda" => print(
            "TEMPLATE NOTULEN RAPAT\r\nHari/Tanggal: ...\r\nWaktu: ...\r\nTempat: ...\r\nPimpinan: ...\r\nPeserta: ...\r\n\r\nAgenda:\r\n1. ...\r\n\r\nHasil pembahasan:\r\n1. ...\r\n\r\nTindak lanjut | Penanggung jawab | Tenggat\r\n...\r\n",
        ),
        "exit" => return false,
        _ => print("Perintah tidak dikenal. Ketik 'help' untuk bantuan.\r\n"),
    }
    true
}

fn filesystem_self_check() -> bool {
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
    if count != original.len()
        || write_file("/fat32/MULTI.BIN", 0, &original) != Ok(count)
    {
        return false;
    }
    let mut readback = [0_u8; 32];
    match read_file("/fat32/MULTI.BIN", 0, &mut readback) {
        Ok(read_count) => read_count == count && readback == original,
        Err(_) => false,
    }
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
        print("[OK] SawitOS VFS Ring 3 read/write self-check\r\n");
    } else {
        print("[WARN] SawitOS VFS self-check skipped or failed; filesystem unavailable\r\n");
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
