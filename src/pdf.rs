//! Bounded PDF text extraction for the SawitOS document viewer.
//!
//! This parser intentionally supports uncompressed page content streams and
//! PDF literal strings. It does not claim full PDF rendering or decompression.
pub const MAX_INPUT: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PdfError {
    InvalidHeader,
    InputTooLarge,
    OutputTooSmall,
    NoTextObjects,
    UnterminatedString,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PdfInfo {
    pub version_major: u8,
    pub version_minor: u8,
    pub page_count: usize,
    pub extracted_bytes: usize,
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

    let mut written = 0usize;
    let mut in_text = false;
    let mut found_text = false;
    index = 0;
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
                        if written == output.len() {
                            return Err(PdfError::OutputTooSmall);
                        }
                        output[written] = decoded;
                        written += 1;
                        line_has_text |= decoded.is_ascii_graphic() || decoded == b' ';
                    }
                    b'(' => {
                        depth += 1;
                        if written == output.len() {
                            return Err(PdfError::OutputTooSmall);
                        }
                        output[written] = byte;
                        written += 1;
                        line_has_text = true;
                    }
                    b')' => {
                        depth -= 1;
                        if depth != 0 {
                            if written == output.len() {
                                return Err(PdfError::OutputTooSmall);
                            }
                            output[written] = byte;
                            written += 1;
                            line_has_text = true;
                        }
                    }
                    _ => {
                        if written == output.len() {
                            return Err(PdfError::OutputTooSmall);
                        }
                        output[written] = byte;
                        written += 1;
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

    if !found_text {
        return Err(PdfError::NoTextObjects);
    }
    Ok(PdfInfo {
        version_major: major,
        version_minor: minor,
        page_count: pages,
        extracted_bytes: written,
    })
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
    }

    #[test]
    fn decodes_escaped_parentheses_and_octal() {
        let input = b"%PDF-1.7\nBT (A\\(B\\)\\040C) Tj ET";
        let mut output = [0u8; 64];
        let info = inspect(input, &mut output).unwrap();
        assert_eq!(&output[..info.extracted_bytes], b"A(B) C\n");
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
