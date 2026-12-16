//! Kidang HTTP-only transport and conservative HTML text renderer.
//! HTTPS is intentionally disabled until TLS certificate validation exists.
use core::sync::atomic::{AtomicU32, Ordering};

const RESPONSE_CAPACITY: usize = 8192;
const SEGMENT_CAPACITY: usize = 1460;
const POLL_BUDGET: usize = 120_000;
static NEXT_SEQUENCE: AtomicU32 = AtomicU32::new(0x4b49_4441);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BrowserError {
    UnsupportedScheme,
    InvalidUrl,
    DnsFailure,
    ConnectionFailure,
    RequestFailure,
    ResponseFailure,
    ResponseTooLarge,
    UnsupportedContent,
    OutputTooSmall,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HttpUrl<'a> {
    pub host: &'a [u8],
    pub authority: &'a [u8],
    pub port: u16,
    pub path: &'a [u8],
    pub query_only: bool,
}

pub fn parse_url(url: &[u8]) -> Result<HttpUrl<'_>, BrowserError> {
    let rest = url
        .strip_prefix(b"http://")
        .ok_or(BrowserError::UnsupportedScheme)?;
    let end = rest
        .iter()
        .position(|b| matches!(*b, b'/' | b'?' | b'#'))
        .unwrap_or(rest.len());
    let authority = &rest[..end];
    if authority.is_empty()
        || authority.len() > 253
        || authority
            .iter()
            .any(|b| !b.is_ascii_alphanumeric() && !matches!(*b, b'.' | b'-' | b':'))
    {
        return Err(BrowserError::InvalidUrl);
    }
    let (host, port) = match authority.iter().position(|b| *b == b':') {
        Some(i) => {
            let p = core::str::from_utf8(&authority[i + 1..])
                .ok()
                .and_then(|s| s.parse::<u16>().ok())
                .filter(|p| *p != 0)
                .ok_or(BrowserError::InvalidUrl)?;
            (&authority[..i], p)
        }
        None => (authority, 80),
    };
    if host.is_empty() {
        return Err(BrowserError::InvalidUrl);
    }
    let suffix = &rest[end..];
    let query_only = !suffix.is_empty() && suffix[0] == b'?';
    let path = if suffix.is_empty() || suffix[0] == b'#' {
        b"/".as_slice()
    } else if suffix[0] == b'/' || query_only {
        let fragment = suffix
            .iter()
            .position(|byte| *byte == b'#')
            .unwrap_or(suffix.len());
        &suffix[..fragment]
    } else {
        return Err(BrowserError::InvalidUrl);
    };
    if path.iter().any(|b| *b <= 0x20 || *b == 0x7f || *b == b'#') {
        return Err(BrowserError::InvalidUrl);
    }
    Ok(HttpUrl {
        host,
        authority,
        port,
        path,
        query_only,
    })
}

fn parse_ipv4(host: &[u8]) -> Option<[u8; 4]> {
    let mut out = [0_u8; 4];
    let mut part = 0;
    let mut value = 0_u16;
    let mut digits = 0;
    for b in host.iter().copied().chain(core::iter::once(b'.')) {
        if b == b'.' {
            if digits == 0 || value > 255 || part >= 4 {
                return None;
            }
            out[part] = value as u8;
            part += 1;
            value = 0;
            digits = 0;
        } else if b.is_ascii_digit() && digits < 3 {
            value = value.checked_mul(10)?.checked_add(u16::from(b - b'0'))?;
            digits += 1;
        } else {
            return None;
        }
    }
    if part == 4 { Some(out) } else { None }
}

/// Performs one bounded HTTP GET through DHCP/DNS, ARP and the TCP runtime.
pub fn fetch_http(url: &[u8], output: &mut [u8]) -> Result<usize, BrowserError> {
    let parsed = parse_url(url)?;
    if output.is_empty() {
        return Err(BrowserError::OutputTooSmall);
    }
    let remote_ip = match parse_ipv4(parsed.host) {
        Some(ip) => ip,
        None => crate::net_runtime::resolve_dns(parsed.host, POLL_BUDGET)
            .map(|answer| answer.address)
            .ok_or(BrowserError::DnsFailure)?,
    };
    let seq = NEXT_SEQUENCE.fetch_add(0x101, Ordering::Relaxed);
    let mut connection =
        crate::net_runtime::tcp_connect(remote_ip, parsed.port, 49152, seq, POLL_BUDGET)
            .ok_or(BrowserError::ConnectionFailure)?;
    let mut request = [0_u8; 1024];
    let mut request_path = [0_u8; 1024];
    let request_path_len = if parsed.query_only {
        let length = parsed
            .path
            .len()
            .checked_add(1)
            .filter(|length| *length <= request_path.len())
            .ok_or(BrowserError::InvalidUrl)?;
        request_path[0] = b'/';
        request_path[1..length].copy_from_slice(parsed.path);
        length
    } else {
        if parsed.path.len() > request_path.len() {
            return Err(BrowserError::InvalidUrl);
        }
        request_path[..parsed.path.len()].copy_from_slice(parsed.path);
        parsed.path.len()
    };
    let request_len = crate::http::build_get_request(
        parsed.authority,
        &request_path[..request_path_len],
        &mut request,
    )
    .map_err(|_| BrowserError::RequestFailure)?;
    if !crate::net_runtime::tcp_send(&mut connection, &request[..request_len]) {
        let _ = crate::net_runtime::tcp_close(&mut connection);
        return Err(BrowserError::RequestFailure);
    }

    let mut response = [0_u8; RESPONSE_CAPACITY];
    let mut segment = [0_u8; SEGMENT_CAPACITY];
    let mut used = 0_usize;
    let mut peer_closed = false;
    for _ in 0..64 {
        let count =
            match crate::net_runtime::tcp_receive(&mut connection, &mut segment, POLL_BUDGET) {
                Some(n) => n,
                None => break,
            };
        if count == 0 {
            peer_closed = true;
            break;
        }
        let end = used
            .checked_add(count)
            .filter(|n| *n <= response.len())
            .ok_or(BrowserError::ResponseTooLarge)?;
        response[used..end].copy_from_slice(&segment[..count]);
        used = end;
        if let Ok(parsed_response) = crate::http::parse_response(&response[..used]) {
            let fixed_complete = parsed_response
                .content_length
                .is_some_and(|n| parsed_response.body.len() >= n);
            let chunked_complete = parsed_response.chunked
                && crate::http::decode_chunked(
                    parsed_response.body,
                    &mut [0_u8; RESPONSE_CAPACITY],
                )
                .is_ok();
            if fixed_complete || chunked_complete {
                break;
            }
        } else if used == response.len() {
            let _ = crate::net_runtime::tcp_close(&mut connection);
            return Err(BrowserError::ResponseTooLarge);
        }
    }
    let _ = crate::net_runtime::tcp_close(&mut connection);
    let parsed_response = crate::http::parse_response(&response[..used])
        .map_err(|_| BrowserError::ResponseFailure)?;
    if parsed_response
        .content_length
        .is_some_and(|expected| parsed_response.body.len() < expected)
    {
        return Err(BrowserError::ResponseFailure);
    }
    // Responses without explicit framing are complete only after the peer sends FIN.
    if parsed_response.content_length.is_none() && !parsed_response.chunked && !peer_closed {
        return Err(BrowserError::ResponseFailure);
    }
    if !(200..300).contains(&parsed_response.status) {
        return Err(BrowserError::ResponseFailure);
    }
    if let Some(kind) = parsed_response.content_type {
        let html = kind
            .windows(9)
            .any(|w| w.eq_ignore_ascii_case(b"text/html"));
        let plain = kind
            .windows(10)
            .any(|w| w.eq_ignore_ascii_case(b"text/plain"));
        if !html && !plain {
            return Err(BrowserError::UnsupportedContent);
        }
    }
    if parsed_response.chunked {
        return crate::http::decode_chunked(parsed_response.body, output)
            .map_err(|_| BrowserError::ResponseFailure);
    }
    let length = parsed_response
        .content_length
        .unwrap_or(parsed_response.body.len())
        .min(parsed_response.body.len());
    if length > output.len() {
        return Err(BrowserError::OutputTooSmall);
    }
    output[..length].copy_from_slice(&parsed_response.body[..length]);
    Ok(length)
}

/// Converts common structural tags and named entities into readable text.
pub fn html_to_text(input: &[u8], output: &mut [u8]) -> Result<usize, BrowserError> {
    let mut written = 0;
    let mut cursor = 0;
    let mut in_tag = false;
    let mut tag = [0_u8; 24];
    let mut tag_len = 0;
    let mut tag_done = false;
    let mut skipping = 0_u8;
    let mut pending_space = false;
    while cursor < input.len() {
        let byte = input[cursor];
        cursor += 1;
        if in_tag {
            if byte == b'>' {
                in_tag = false;
                let name = &tag[..tag_len];
                if name == b"script" {
                    skipping = 1;
                } else if name == b"style" {
                    skipping = 2;
                } else if (name == b"/script" && skipping == 1)
                    || (name == b"/style" && skipping == 2)
                {
                    skipping = 0;
                }
                if skipping == 0
                    && (name == b"br"
                        || name == b"br/"
                        || name == b"p"
                        || name == b"/p"
                        || name == b"div"
                        || name == b"/div"
                        || name == b"h1"
                        || name == b"/h1"
                        || name == b"h2"
                        || name == b"/h2"
                        || name == b"h3"
                        || name == b"/h3"
                        || name == b"li"
                        || name == b"/li"
                        || name == b"hr"
                        || name == b"hr/")
                {
                    if written != 0 && output[written - 1] != b'\n' {
                        if written == output.len() {
                            return Err(BrowserError::OutputTooSmall);
                        }
                        output[written] = b'\n';
                        written += 1;
                    }
                    pending_space = false;
                }
                tag_len = 0;
                tag_done = false;
            } else if byte.is_ascii_whitespace() {
                tag_done = true;
            } else if !tag_done
                && tag_len < tag.len()
                && (byte.is_ascii_alphanumeric() || (byte == b'/' && tag_len == 0))
            {
                tag[tag_len] = byte.to_ascii_lowercase();
                tag_len += 1;
            }
            continue;
        }
        if byte == b'<' {
            in_tag = true;
            tag_len = 0;
            tag_done = false;
            continue;
        }
        if skipping != 0 {
            continue;
        }
        if byte == b'&' {
            let start = cursor;
            while cursor < input.len() && cursor - start < 8 && input[cursor] != b';' {
                cursor += 1;
            }
            if cursor < input.len() && input[cursor] == b';' {
                let entity = &input[start..cursor];
                cursor += 1;
                let decoded = if entity == b"amp" {
                    b'&'
                } else if entity == b"lt" {
                    b'<'
                } else if entity == b"gt" {
                    b'>'
                } else if entity == b"quot" {
                    b'"'
                } else if entity == b"apos" {
                    b'\''
                } else {
                    b' '
                };
                if decoded.is_ascii_whitespace() {
                    pending_space = true;
                } else {
                    if pending_space && written != 0 && output[written - 1] != b'\n' {
                        if written == output.len() {
                            return Err(BrowserError::OutputTooSmall);
                        }
                        output[written] = b' ';
                        written += 1;
                    }
                    pending_space = false;
                    if written == output.len() {
                        return Err(BrowserError::OutputTooSmall);
                    }
                    output[written] = decoded;
                    written += 1;
                }
            } else {
                pending_space = true;
            }
            continue;
        }
        if byte.is_ascii_whitespace() {
            pending_space = true;
            continue;
        }
        if pending_space && written != 0 && output[written - 1] != b'\n' {
            if written == output.len() {
                return Err(BrowserError::OutputTooSmall);
            }
            output[written] = b' ';
            written += 1;
        }
        pending_space = false;
        if written == output.len() {
            return Err(BrowserError::OutputTooSmall);
        }
        output[written] = if byte.is_ascii() { byte } else { b'?' };
        written += 1;
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strips_fragment_from_http_request_target() {
        let parsed = parse_url(b"http://example.com/page?q=one#section").unwrap();
        assert_eq!(parsed.path, b"/page?q=one");
        let root = parse_url(b"http://example.com#top").unwrap();
        assert_eq!(root.path, b"/");
    }

    #[test]
    fn supports_query_only_http_urls() {
        let parsed = parse_url(b"http://example.com?search=kernel").unwrap();
        assert_eq!(parsed.path, b"?search=kernel");
        assert!(parsed.query_only);
    }

    #[test]
    fn parses_http_urls() {
        assert_eq!(
            parse_url(b"http://example.com").unwrap(),
            HttpUrl {
                host: b"example.com",
                authority: b"example.com",
                port: 80,
                path: b"/",
                query_only: false
            }
        );
        assert_eq!(
            parse_url(b"http://example.com:8080/a?q=1").unwrap().port,
            8080
        );
    }
    #[test]
    fn rejects_https_and_bad_urls() {
        assert_eq!(
            parse_url(b"https://example.com"),
            Err(BrowserError::UnsupportedScheme)
        );
        assert_eq!(parse_url(b"http://:80/"), Err(BrowserError::InvalidUrl));
        assert_eq!(parse_url(b"http://host:0/"), Err(BrowserError::InvalidUrl));
    }
    #[test]
    fn strips_markup_and_script() {
        let mut out = [0_u8; 64];
        let n = html_to_text(
            b"<h1>Kidang</h1><p>A &amp; B</p><script>bad()</script>",
            &mut out,
        )
        .unwrap();
        assert_eq!(&out[..n], b"Kidang\nA & B");
    }
    #[test]
    fn parses_ipv4_literals() {
        assert_eq!(parse_ipv4(b"192.168.1.7"), Some([192, 168, 1, 7]));
        assert_eq!(parse_ipv4(b"256.1.1.1"), None);
    }
}
