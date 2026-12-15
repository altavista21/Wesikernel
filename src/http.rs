//! Bounded HTTP/1.1 request and response parsing for the Kidang browser.
//! HTTPS is deliberately not enabled here; callers must use a validated TLS
//! stream before sending credentials or accepting secure page content.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HttpError {
    InvalidMethod,
    InvalidHost,
    InvalidPath,
    BufferTooSmall,
    InvalidResponse,
    HeaderTooLarge,
    UnsupportedTransferEncoding,
    BodyTooLarge,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HttpResponse<'a> {
    pub status: u16,
    pub content_length: Option<usize>,
    pub chunked: bool,
    pub content_type: Option<&'a [u8]>,
    pub body: &'a [u8],
    pub headers_length: usize,
}

/// Builds a minimal HTTP/1.1 GET request with a bounded Host header.
pub fn build_get_request(host: &[u8], path: &[u8], output: &mut [u8]) -> Result<usize, HttpError> {
    if host.is_empty()
        || host.len() > 253
        || host
            .iter()
            .any(|byte| !byte.is_ascii_alphanumeric() && !matches!(*byte, b'.' | b'-' | b':'))
    {
        return Err(HttpError::InvalidHost);
    }
    if path.is_empty() || path[0] != b'/' || path.iter().any(|byte| *byte <= 0x20 || *byte == 0x7f)
    {
        return Err(HttpError::InvalidPath);
    }
    let parts = [
        b"GET ".as_slice(),
        path,
        b" HTTP/1.1\r\nHost: ",
        host,
        b"\r\nUser-Agent: Kidang/0.1\r\nAccept: text/html,*/*\r\nConnection: close\r\n\r\n",
    ];
    let required = parts.iter().map(|part| part.len()).sum::<usize>();
    if output.len() < required {
        return Err(HttpError::BufferTooSmall);
    }
    let mut cursor = 0;
    for part in parts {
        output[cursor..cursor + part.len()].copy_from_slice(part);
        cursor += part.len();
    }
    Ok(cursor)
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn trim_ascii(mut value: &[u8]) -> &[u8] {
    while value.first().is_some_and(u8::is_ascii_whitespace) {
        value = &value[1..];
    }
    while value.last().is_some_and(u8::is_ascii_whitespace) {
        value = &value[..value.len() - 1];
    }
    value
}

fn eq_ascii_case(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(a, b)| a.eq_ignore_ascii_case(b))
}

/// Parses one complete HTTP response header block and returns its body slice.
/// The caller must accumulate TCP payload until CRLF-CRLF is present.
pub fn parse_response(bytes: &[u8]) -> Result<HttpResponse<'_>, HttpError> {
    let header_end = find_bytes(bytes, b"\r\n\r\n").ok_or(HttpError::HeaderTooLarge)?;
    if header_end > 8192 {
        return Err(HttpError::HeaderTooLarge);
    }
    let header = &bytes[..header_end];
    let first_end = find_bytes(header, b"\r\n").unwrap_or(header.len());
    let status_line = &header[..first_end];
    if !(status_line.starts_with(b"HTTP/1.0 ") || status_line.starts_with(b"HTTP/1.1 "))
        || status_line.len() < 12
    {
        return Err(HttpError::InvalidResponse);
    }
    let status = core::str::from_utf8(&status_line[9..12])
        .ok()
        .and_then(|text| text.parse::<u16>().ok())
        .filter(|value| (100..=599).contains(value))
        .ok_or(HttpError::InvalidResponse)?;

    let mut content_length = None;
    let mut content_type = None;
    let mut chunked = false;
    let mut cursor = if first_end < header.len() {
        first_end + 2
    } else {
        header.len()
    };
    while cursor < header.len() {
        let relative_end = find_bytes(&header[cursor..], b"\r\n").unwrap_or(header.len() - cursor);
        let line = &header[cursor..cursor + relative_end];
        cursor += relative_end + 2;
        if line.is_empty() {
            continue;
        }
        let colon = line
            .iter()
            .position(|byte| *byte == b':')
            .ok_or(HttpError::InvalidResponse)?;
        let name = &line[..colon];
        let value = trim_ascii(&line[colon + 1..]);
        if eq_ascii_case(name, b"content-length") {
            let parsed = core::str::from_utf8(value)
                .ok()
                .and_then(|text| text.parse::<usize>().ok())
                .ok_or(HttpError::InvalidResponse)?;
            if content_length.is_some_and(|existing| existing != parsed) {
                return Err(HttpError::InvalidResponse);
            }
            content_length = Some(parsed);
        } else if eq_ascii_case(name, b"content-type") {
            content_type = Some(value);
        } else if eq_ascii_case(name, b"transfer-encoding") {
            if eq_ascii_case(value, b"chunked") {
                chunked = true;
            } else if !eq_ascii_case(value, b"identity") {
                return Err(HttpError::UnsupportedTransferEncoding);
            }
        }
    }
    let body_start = header_end + 4;
    let body = &bytes[body_start..];
    if chunked && content_length.is_some() {
        return Err(HttpError::InvalidResponse);
    }
    if !chunked && content_length.is_some_and(|length| body.len() > length) {
        return Err(HttpError::InvalidResponse);
    }
    Ok(HttpResponse {
        status,
        content_length,
        chunked,
        content_type,
        body,
        headers_length: body_start,
    })
}

/// Decodes a complete HTTP chunked body into a caller-owned bounded buffer.
pub fn decode_chunked(input: &[u8], output: &mut [u8]) -> Result<usize, HttpError> {
    let mut cursor = 0_usize;
    let mut written = 0_usize;
    loop {
        let line_end =
            find_bytes(&input[cursor..], b"\r\n").ok_or(HttpError::InvalidResponse)? + cursor;
        let line = &input[cursor..line_end];
        let size_end = line
            .iter()
            .position(|byte| *byte == b';')
            .unwrap_or(line.len());
        let size_text = trim_ascii(&line[..size_end]);
        if size_text.is_empty() || size_text.len() > 16 {
            return Err(HttpError::InvalidResponse);
        }
        let size = core::str::from_utf8(size_text)
            .ok()
            .and_then(|text| usize::from_str_radix(text, 16).ok())
            .ok_or(HttpError::InvalidResponse)?;
        cursor = line_end + 2;
        if size == 0 {
            if input
                .get(cursor..cursor + 2)
                .is_some_and(|bytes| bytes == b"\r\n")
            {
                return Ok(written);
            }
            let trailer_end = find_bytes(&input[cursor..], b"\r\n\r\n")
                .ok_or(HttpError::InvalidResponse)?
                + cursor;
            return if trailer_end <= input.len() {
                Ok(written)
            } else {
                Err(HttpError::InvalidResponse)
            };
        }
        let end = cursor.checked_add(size).ok_or(HttpError::BodyTooLarge)?;
        let framed_end = end.checked_add(2).ok_or(HttpError::BodyTooLarge)?;
        if !input
            .get(end..framed_end)
            .is_some_and(|framing| framing == b"\r\n")
        {
            return Err(HttpError::InvalidResponse);
        }
        let output_end = written
            .checked_add(size)
            .filter(|value| *value <= output.len())
            .ok_or(HttpError::BodyTooLarge)?;
        output[written..output_end].copy_from_slice(&input[cursor..end]);
        written = output_end;
        cursor = framed_end;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_get_request_with_host_and_path() {
        let mut output = [0_u8; 512];
        let length = build_get_request(b"example.com", b"/index.html", &mut output).unwrap();
        assert!(output[..length].starts_with(b"GET /index.html HTTP/1.1\r\nHost: example.com\r\n"));
        assert!(output[..length].ends_with(b"Connection: close\r\n\r\n"));
    }

    #[test]
    fn parses_status_headers_and_body() {
        let response =
            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Type: text/html\r\n\r\nhello";
        let parsed = parse_response(response).unwrap();
        assert_eq!(parsed.status, 200);
        assert_eq!(parsed.content_length, Some(5));
        assert_eq!(parsed.content_type, Some(&b"text/html"[..]));
        assert_eq!(parsed.body, b"hello");
    }

    #[test]
    fn decodes_chunked_body() {
        let response =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n";
        let parsed = parse_response(response).unwrap();
        assert!(parsed.chunked);
        let mut output = [0_u8; 16];
        let length = decode_chunked(parsed.body, &mut output).unwrap();
        assert_eq!(&output[..length], b"hello");
    }

    #[test]
    fn rejects_conflicting_content_lengths() {
        let response = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Length: 7\r\n\r\nhello";
        assert_eq!(parse_response(response), Err(HttpError::InvalidResponse));
    }
}
