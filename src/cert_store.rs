//! Bounded, allocation-free reader for the Mozilla PEM trust bundle.
//!
//! This module only decodes X.509 certificates from PEM to DER. It does not
//! perform certificate-chain, hostname, signature, or validity verification.
//! HTTPS must remain disabled until a TLS verifier consumes these roots.
pub static ROOT_CA_BUNDLE: &[u8] = include_bytes!("../assets/cacert.pem");

const BEGIN_CERTIFICATE: &[u8] = b"-----BEGIN CERTIFICATE-----";
const END_CERTIFICATE: &[u8] = b"-----END CERTIFICATE-----";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PemError {
    MissingBegin,
    MissingEnd,
    InvalidBase64,
    OutputTooSmall,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PemCertificate<'a> {
    encoded: &'a [u8],
}

impl PemCertificate<'_> {
    /// Decodes this PEM certificate into caller-owned DER storage.
    pub fn decode_der(&self, output: &mut [u8]) -> Result<usize, PemError> {
        decode_base64(self.encoded, output)
    }

    /// Returns the encoded Base64 payload, including its original line breaks.
    pub fn encoded(&self) -> &[u8] {
        self.encoded
    }
}

pub struct PemCertificateIter<'a> {
    input: &'a [u8],
    cursor: usize,
    failed: bool,
}

impl<'a> PemCertificateIter<'a> {
    pub const fn new(input: &'a [u8]) -> Self {
        Self {
            input,
            cursor: 0,
            failed: false,
        }
    }
}

impl<'a> Iterator for PemCertificateIter<'a> {
    type Item = Result<PemCertificate<'a>, PemError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.failed || self.cursor >= self.input.len() {
            return None;
        }

        let relative_begin = find_bytes(&self.input[self.cursor..], BEGIN_CERTIFICATE);
        let begin = match relative_begin {
            Some(offset) => self.cursor + offset,
            None => {
                self.cursor = self.input.len();
                return None;
            }
        };
        let body_start = begin + BEGIN_CERTIFICATE.len();
        let relative_end = match find_bytes(&self.input[body_start..], END_CERTIFICATE) {
            Some(offset) => offset,
            None => {
                self.failed = true;
                self.cursor = self.input.len();
                return Some(Err(PemError::MissingEnd));
            }
        };
        let body_end = body_start + relative_end;
        self.cursor = body_end + END_CERTIFICATE.len();

        Some(Ok(PemCertificate {
            encoded: &self.input[body_start..body_end],
        }))
    }
}

/// Returns an iterator over every certificate block in the embedded CA bundle.
pub fn root_certificates() -> PemCertificateIter<'static> {
    PemCertificateIter::new(ROOT_CA_BUNDLE)
}

/// Decodes a Base64 payload without allocation.
fn decode_base64(input: &[u8], output: &mut [u8]) -> Result<usize, PemError> {
    let mut quartet = [0_u8; 4];
    let mut quartet_len = 0_usize;
    let mut written = 0_usize;
    let mut finished = false;

    for byte in input.iter().copied() {
        if byte.is_ascii_whitespace() {
            continue;
        }
        if finished {
            return Err(PemError::InvalidBase64);
        }

        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => 64,
            _ => return Err(PemError::InvalidBase64),
        };
        quartet[quartet_len] = value;
        quartet_len += 1;
        if quartet_len != 4 {
            continue;
        }

        if quartet[0] >= 64 || quartet[1] >= 64 {
            return Err(PemError::InvalidBase64);
        }
        let first = (quartet[0] << 2) | (quartet[1] >> 4);
        if written >= output.len() {
            return Err(PemError::OutputTooSmall);
        }
        output[written] = first;
        written += 1;

        if quartet[2] == 64 {
            if quartet[3] != 64 || quartet[1] & 0x0f != 0 {
                return Err(PemError::InvalidBase64);
            }
            finished = true;
        } else {
            let second = (quartet[1] << 4) | (quartet[2] >> 2);
            if written >= output.len() {
                return Err(PemError::OutputTooSmall);
            }
            output[written] = second;
            written += 1;

            if quartet[3] == 64 {
                if quartet[2] & 0x03 != 0 {
                    return Err(PemError::InvalidBase64);
                }
                finished = true;
            } else {
                let third = (quartet[2] << 6) | quartet[3];
                if written >= output.len() {
                    return Err(PemError::OutputTooSmall);
                }
                output[written] = third;
                written += 1;
            }
        }
        quartet_len = 0;
    }

    if quartet_len != 0 {
        return Err(PemError::InvalidBase64);
    }
    Ok(written)
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}
