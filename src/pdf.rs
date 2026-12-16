//! Bounded PDF content-stream text extraction with zlib/DEFLATE support.
//!
//! The reader handles uncompressed and FlateDecode content streams, nested
//! literal strings, escaped/octal characters, and basic page-tree counting.
//! It does not yet rasterize embedded images, arbitrary vector paths, font
//! subsets, transparency groups, or encrypted documents.
pub const MAX_INPUT: usize = 1024 * 1024;
const MAX_INFLATED_STREAM: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PdfError {
    InvalidHeader,
    InputTooLarge,
    OutputTooSmall,
    NoTextObjects,
    UnterminatedString,
    InvalidStream,
    UnsupportedFilter,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PdfInfo {
    pub version_major: u8,
    pub version_minor: u8,
    pub page_count: usize,
    pub extracted_bytes: usize,
    pub flate_streams: usize,
}

pub fn inspect(input: &[u8], output: &mut [u8]) -> Result<PdfInfo, PdfError> {
    if input.len() > MAX_INPUT {
        return Err(PdfError::InputTooLarge);
    }
    if input.len() < 8 || !input.starts_with(b"%PDF-") {
        return Err(PdfError::InvalidHeader);
    }
    let major = input[5]
        .checked_sub(b'0')
        .filter(|value| *value <= 9)
        .ok_or(PdfError::InvalidHeader)?;
    if input[6] != b'.' {
        return Err(PdfError::InvalidHeader);
    }
    let minor = input[7]
        .checked_sub(b'0')
        .filter(|value| *value <= 9)
        .ok_or(PdfError::InvalidHeader)?;

    let mut pages = 0usize;
    let mut index = 0usize;
    while index + 10 <= input.len() {
        if input[index..].starts_with(b"/Type") {
            let mut cursor = index + 5;
            skip_whitespace(input, &mut cursor);
            if input.get(cursor..cursor + 5) == Some(b"/Page") {
                let after = cursor + 5;
                if input.get(after).is_none_or(|byte| !is_name_char(*byte)) {
                    pages = pages.saturating_add(1);
                }
            }
        }
        index += 1;
    }

    let (mut written, mut found_text) = extract_literal_text(input, output, 0)?;
    let mut flate_streams = 0usize;
    let mut scan = 0usize;
    while let Some(relative) = find_bytes(&input[scan..], b"stream") {
        let stream_position = scan + relative;
        if !token_boundary(input, stream_position, 6) {
            scan = stream_position + 6;
            continue;
        }
        let dictionary_start = find_last_bytes(&input[..stream_position], b"<<")
            .unwrap_or(stream_position.saturating_sub(1024));
        let dictionary = &input[dictionary_start..stream_position];
        if !contains_bytes(dictionary, b"/FlateDecode") {
            scan = stream_position + 6;
            continue;
        }

        let mut data_start = stream_position + 6;
        if input.get(data_start..data_start + 2) == Some(b"\r\n") {
            data_start += 2;
        } else if input.get(data_start) == Some(&b'\n') || input.get(data_start) == Some(&b'\r') {
            data_start += 1;
        } else {
            return Err(PdfError::InvalidStream);
        }

        let stream_length = parse_direct_length(dictionary);
        let data_end = if let Some(length) = stream_length {
            data_start
                .checked_add(length)
                .filter(|end| *end <= input.len())
                .ok_or(PdfError::InvalidStream)?
        } else {
            let relative_end =
                find_bytes(&input[data_start..], b"endstream").ok_or(PdfError::InvalidStream)?;
            let mut end = data_start + relative_end;
            while end > data_start && matches!(input[end - 1], b'\r' | b'\n') {
                end -= 1;
            }
            end
        };
        if data_end <= data_start {
            return Err(PdfError::InvalidStream);
        }

        let mut inflated = [0u8; MAX_INFLATED_STREAM];
        match crate::deflate::inflate_zlib(&input[data_start..data_end], &mut inflated) {
            Ok(inflated_length) => {
                let (next_written, stream_has_text) =
                    extract_literal_text(&inflated[..inflated_length], output, written)?;
                written = next_written;
                found_text |= stream_has_text;
                flate_streams += 1;
            }
            Err(_) => {
                if !found_text {
                    return Err(PdfError::UnsupportedFilter);
                }
            }
        }
        scan = data_end;
    }

    if !found_text {
        return Err(PdfError::NoTextObjects);
    }
    Ok(PdfInfo {
        version_major: major,
        version_minor: minor,
        page_count: pages,
        extracted_bytes: written,
        flate_streams,
    })
}

fn extract_literal_text(
    input: &[u8],
    output: &mut [u8],
    mut written: usize,
) -> Result<(usize, bool), PdfError> {
    let mut in_text = false;
    let mut found_text = false;
    let mut index = 0usize;
    while index < input.len() {
        if input[index..].starts_with(b"BT") && token_boundary(input, index, 2) {
            in_text = true;
            index += 2;
            continue;
        }
        if input[index..].starts_with(b"ET") && token_boundary(input, index, 2) {
            in_text = false;
            index += 2;
            continue;
        }
        if in_text && input[index] == b'(' {
            index += 1;
            let mut depth = 1usize;
            let mut line_has_text = false;
            while index < input.len() && depth != 0 {
                let byte = input[index];
                index += 1;
                match byte {
                    b'\\' => {
                        let escaped = *input.get(index).ok_or(PdfError::UnterminatedString)?;
                        index += 1;
                        let decoded = match escaped {
                            b'n' => b'\n',
                            b'r' => b'\r',
                            b't' => b'\t',
                            b'b' => 8,
                            b'f' => 12,
                            b'(' | b')' | b'\\' => escaped,
                            b'\n' => continue,
                            b'\r' => {
                                if input.get(index) == Some(&b'\n') {
                                    index += 1;
                                }
                                continue;
                            }
                            b'0'..=b'7' => {
                                let mut value = escaped - b'0';
                                for _ in 0..2 {
                                    if let Some(next @ b'0'..=b'7') = input.get(index).copied() {
                                        value = value.wrapping_mul(8).wrapping_add(next - b'0');
                                        index += 1;
                                    } else {
                                        break;
                                    }
                                }
                                value
                            }
                            _ => escaped,
                        };
                        write_byte(output, &mut written, decoded)?;
                        line_has_text |= decoded.is_ascii_graphic() || decoded == b' ';
                    }
                    b'(' => {
                        depth += 1;
                        write_byte(output, &mut written, byte)?;
                        line_has_text = true;
                    }
                    b')' => {
                        depth -= 1;
                        if depth != 0 {
                            write_byte(output, &mut written, byte)?;
                            line_has_text = true;
                        }
                    }
                    _ => {
                        write_byte(output, &mut written, byte)?;
                        line_has_text |= byte.is_ascii_graphic() || byte == b' ';
                    }
                }
            }
            if depth != 0 {
                return Err(PdfError::UnterminatedString);
            }
            if line_has_text {
                found_text = true;
                if written < output.len() {
                    output[written] = b'\n';
                    written += 1;
                }
            }
            continue;
        }
        index += 1;
    }
    Ok((written, found_text))
}

fn write_byte(output: &mut [u8], written: &mut usize, byte: u8) -> Result<(), PdfError> {
    if *written >= output.len() {
        return Err(PdfError::OutputTooSmall);
    }
    output[*written] = byte;
    *written += 1;
    Ok(())
}

fn parse_direct_length(dictionary: &[u8]) -> Option<usize> {
    let position = find_bytes(dictionary, b"/Length")? + 7;
    let mut cursor = position;
    skip_whitespace(dictionary, &mut cursor);
    let start = cursor;
    while dictionary.get(cursor).is_some_and(u8::is_ascii_digit) {
        cursor += 1;
    }
    if cursor == start
        || dictionary
            .get(cursor)
            .is_some_and(|byte| !byte.is_ascii_whitespace() && *byte != b'>')
    {
        return None;
    }
    let mut value = 0usize;
    for byte in &dictionary[start..cursor] {
        value = value
            .checked_mul(10)?
            .checked_add(usize::from(*byte - b'0'))?;
    }
    Some(value)
}

fn skip_whitespace(input: &[u8], index: &mut usize) {
    while input
        .get(*index)
        .is_some_and(|byte| byte.is_ascii_whitespace())
    {
        *index += 1;
    }
}

fn is_name_char(byte: u8) -> bool {
    !byte.is_ascii_whitespace() && !matches!(byte, b'/' | b'<' | b'>' | b'[' | b']' | b'(' | b')')
}

fn token_boundary(input: &[u8], start: usize, length: usize) -> bool {
    let before = start
        .checked_sub(1)
        .and_then(|position| input.get(position));
    let after = input.get(start + length);
    before.is_none_or(|byte| byte.is_ascii_whitespace() || *byte == b'>')
        && after.is_none_or(|byte| byte.is_ascii_whitespace() || *byte == b'<')
}

fn find_bytes(input: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > input.len() {
        return None;
    }
    input
        .windows(needle.len())
        .position(|window| window == needle)
}

fn find_last_bytes(input: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > input.len() {
        return None;
    }
    input
        .windows(needle.len())
        .rposition(|window| window == needle)
}

fn contains_bytes(input: &[u8], needle: &[u8]) -> bool {
    find_bytes(input, needle).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_literal_text_and_counts_pages() {
        let input = b"%PDF-1.4\n/Type /Page\nBT (SawitOS) Tj ET\n";
        let mut output = [0u8; 64];
        let info = inspect(input, &mut output).unwrap();
        assert_eq!(info.page_count, 1);
        assert_eq!(&output[..info.extracted_bytes], b"SawitOS\n");
        assert_eq!(info.flate_streams, 0);
    }

    #[test]
    fn decodes_escaped_parentheses_and_octal() {
        let input = b"%PDF-1.7\nBT (A\\(B\\)\\040C) Tj ET";
        let mut output = [0u8; 64];
        let info = inspect(input, &mut output).unwrap();
        assert_eq!(&output[..info.extracted_bytes], b"A(B) C\n");
    }

    #[test]
    fn extracts_text_from_flate_decode_stream() {
        let compressed = [
            0x78, 0x9c, 0x73, 0x0a, 0x51, 0xd0, 0x08, 0x70, 0x71, 0x53, 0x28, 0x49, 0xad, 0x28,
            0xd1, 0x54, 0x08, 0xc9, 0x52, 0x70, 0x0d, 0x01, 0x00, 0x34, 0x26, 0x05, 0x5e,
        ];
        let prefix = b"%PDF-1.4\\n1 0 obj << /Length 27 /Filter /FlateDecode >>\\nstream\\n";
        let suffix = b"\\nendstream\\nendobj";
        let mut input = [0u8; 128];
        let mut length = prefix.len();
        input[..length].copy_from_slice(prefix);
        input[length..length + compressed.len()].copy_from_slice(&compressed);
        length += compressed.len();
        input[length..length + suffix.len()].copy_from_slice(suffix);
        length += suffix.len();
        let mut output = [0u8; 128];
        let info = inspect(&input[..length], &mut output).unwrap();
        assert_eq!(info.flate_streams, 1);
        assert_eq!(&output[..info.extracted_bytes], b"PDF text\\n");
    }

    #[test]
    fn rejects_non_pdf_and_unterminated_strings() {
        let mut output = [0u8; 32];
        assert_eq!(
            inspect(b"not a pdf", &mut output),
            Err(PdfError::InvalidHeader)
        );
        assert_eq!(
            inspect(b"%PDF-1.4 BT (broken", &mut output),
            Err(PdfError::UnterminatedString)
        );
    }
}
