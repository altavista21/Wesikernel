//! Bounded TLS record framing for Kidang's future TLS 1.3 transport.
//!
//! This module only validates and reads TLS record framing. It does not perform
//! a TLS handshake, cryptography, certificate verification, or enable HTTPS.

use crate::net_runtime::{TcpByteStream, TcpStreamError};

pub const TLS_RECORD_HEADER_LEN: usize = 5;
pub const TLS_MAX_PLAINTEXT_LEN: usize = 16_384;
pub const TLS_MAX_CIPHERTEXT_LEN: usize = TLS_MAX_PLAINTEXT_LEN + 2_048;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum TlsContentType {
    ChangeCipherSpec = 20,
    Alert = 21,
    Handshake = 22,
    ApplicationData = 23,
}

impl TlsContentType {
    fn from_byte(value: u8) -> Result<Self, TlsRecordError> {
        match value {
            20 => Ok(Self::ChangeCipherSpec),
            21 => Ok(Self::Alert),
            22 => Ok(Self::Handshake),
            23 => Ok(Self::ApplicationData),
            _ => Err(TlsRecordError::InvalidContentType),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TlsRecordError {
    StreamTimeout,
    UnexpectedEof,
    InvalidContentType,
    InvalidLegacyVersion,
    RecordTooLarge,
    OutputTooSmall,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TlsRecordHeader {
    pub content_type: TlsContentType,
    pub legacy_version: u16,
    pub length: usize,
}

/// Parses a TLS record header without reading or allocating its payload.
pub fn parse_header(bytes: &[u8]) -> Result<TlsRecordHeader, TlsRecordError> {
    if bytes.len() < TLS_RECORD_HEADER_LEN {
        return Err(TlsRecordError::UnexpectedEof);
    }
    let content_type = TlsContentType::from_byte(bytes[0])?;
    let legacy_version = u16::from_be_bytes([bytes[1], bytes[2]]);
    if !(0x0301..=0x0303).contains(&legacy_version) {
        return Err(TlsRecordError::InvalidLegacyVersion);
    }
    let length = usize::from(u16::from_be_bytes([bytes[3], bytes[4]]));
    if length > TLS_MAX_CIPHERTEXT_LEN {
        return Err(TlsRecordError::RecordTooLarge);
    }
    Ok(TlsRecordHeader {
        content_type,
        legacy_version,
        length,
    })
}

/// Reads one complete TLS record into caller-owned storage.
pub fn read_record(
    stream: &mut TcpByteStream,
    payload: &mut [u8],
    poll_budget: usize,
) -> Result<TlsRecordHeader, TlsRecordError> {
    let mut raw_header = [0_u8; TLS_RECORD_HEADER_LEN];
    stream
        .read_exact(&mut raw_header, poll_budget)
        .map_err(map_stream_error)?;
    let header = parse_header(&raw_header)?;
    if payload.len() < header.length {
        return Err(TlsRecordError::OutputTooSmall);
    }
    stream
        .read_exact(&mut payload[..header.length], poll_budget)
        .map_err(map_stream_error)?;
    Ok(header)
}

fn map_stream_error(error: TcpStreamError) -> TlsRecordError {
    match error {
        TcpStreamError::Timeout => TlsRecordError::StreamTimeout,
        TcpStreamError::UnexpectedEof => TlsRecordError::UnexpectedEof,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tls13_compatible_handshake_header() {
        let header = parse_header(&[22, 3, 3, 0, 4]).unwrap();
        assert_eq!(
            header,
            TlsRecordHeader {
                content_type: TlsContentType::Handshake,
                legacy_version: 0x0303,
                length: 4,
            }
        );
    }

    #[test]
    fn rejects_unknown_content_type() {
        assert_eq!(
            parse_header(&[24, 3, 3, 0, 0]),
            Err(TlsRecordError::InvalidContentType)
        );
    }

    #[test]
    fn rejects_invalid_record_version() {
        assert_eq!(
            parse_header(&[22, 3, 4, 0, 0]),
            Err(TlsRecordError::InvalidLegacyVersion)
        );
    }

    #[test]
    fn rejects_oversized_record() {
        assert_eq!(
            parse_header(&[23, 3, 3, 0x48, 1]),
            Err(TlsRecordError::RecordTooLarge)
        );
    }

    #[test]
    fn rejects_truncated_header() {
        assert_eq!(
            parse_header(&[22, 3, 3, 0]),
            Err(TlsRecordError::UnexpectedEof)
        );
    }
}
