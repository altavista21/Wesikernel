//! Bounded, allocation-free Ethernet and IPv4 protocol primitives for SawitOS.
//! This module deliberately separates packet validation from hardware drivers.

use core::convert::TryInto;

pub const ETHERNET_HEADER_LEN: usize = 14;
pub const IPV4_MIN_HEADER_LEN: usize = 20;
pub const UDP_HEADER_LEN: usize = 8;
pub const DNS_HEADER_LEN: usize = 12;
pub const MAX_DNS_NAME: usize = 253;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NetError {
    Truncated,
    InvalidEtherType,
    InvalidIpv4,
    InvalidChecksum,
    Fragmented,
    InvalidUdp,
    InvalidDns,
    BufferTooSmall,
    InvalidName,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EthernetFrame<'a> {
    pub destination: [u8; 6],
    pub source: [u8; 6],
    pub ether_type: u16,
    pub payload: &'a [u8],
}

impl<'a> EthernetFrame<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Self, NetError> {
        if bytes.len() < ETHERNET_HEADER_LEN {
            return Err(NetError::Truncated);
        }
        let mut destination = [0; 6];
        let mut source = [0; 6];
        destination.copy_from_slice(&bytes[..6]);
        source.copy_from_slice(&bytes[6..12]);
        Ok(Self {
            destination,
            source,
            ether_type: u16::from_be_bytes([bytes[12], bytes[13]]),
            payload: &bytes[ETHERNET_HEADER_LEN..],
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Ipv4Packet<'a> {
    pub source: [u8; 4],
    pub destination: [u8; 4],
    pub protocol: u8,
    pub identification: u16,
    pub ttl: u8,
    pub payload: &'a [u8],
}

impl<'a> Ipv4Packet<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Self, NetError> {
        if bytes.len() < IPV4_MIN_HEADER_LEN {
            return Err(NetError::Truncated);
        }
        if bytes[0] >> 4 != 4 {
            return Err(NetError::InvalidIpv4);
        }
        let header_len = usize::from(bytes[0] & 0x0f) * 4;
        if header_len < IPV4_MIN_HEADER_LEN || header_len > bytes.len() {
            return Err(NetError::InvalidIpv4);
        }
        let total_len = usize::from(u16::from_be_bytes([bytes[2], bytes[3]]));
        if total_len < header_len || total_len > bytes.len() {
            return Err(NetError::InvalidIpv4);
        }
        if checksum(&bytes[..header_len]) != 0 {
            return Err(NetError::InvalidChecksum);
        }
        let fragment = u16::from_be_bytes([bytes[6], bytes[7]]);
        if fragment & 0x3fff != 0 {
            return Err(NetError::Fragmented);
        }
        let mut source = [0; 4];
        let mut destination = [0; 4];
        source.copy_from_slice(&bytes[12..16]);
        destination.copy_from_slice(&bytes[16..20]);
        Ok(Self {
            source,
            destination,
            protocol: bytes[9],
            identification: u16::from_be_bytes([bytes[4], bytes[5]]),
            ttl: bytes[8],
            payload: &bytes[header_len..total_len],
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UdpDatagram<'a> {
    pub source_port: u16,
    pub destination_port: u16,
    pub payload: &'a [u8],
}

impl<'a> UdpDatagram<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Self, NetError> {
        if bytes.len() < UDP_HEADER_LEN {
            return Err(NetError::Truncated);
        }
        let length = usize::from(u16::from_be_bytes([bytes[4], bytes[5]]));
        if length < UDP_HEADER_LEN || length > bytes.len() {
            return Err(NetError::InvalidUdp);
        }
        Ok(Self {
            source_port: u16::from_be_bytes([bytes[0], bytes[1]]),
            destination_port: u16::from_be_bytes([bytes[2], bytes[3]]),
            payload: &bytes[UDP_HEADER_LEN..length],
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DnsAnswer {
    pub address: [u8; 4],
    pub ttl: u32,
}

/// Writes a bounded DNS A/IN query. The caller supplies the transaction ID.
pub fn build_dns_a_query(
    name: &[u8],
    transaction_id: u16,
    output: &mut [u8],
) -> Result<usize, NetError> {
    if name.is_empty() || name.len() > MAX_DNS_NAME || output.len() < DNS_HEADER_LEN + 5 {
        return Err(NetError::InvalidName);
    }
    let mut encoded = [0_u8; MAX_DNS_NAME + 2];
    let mut encoded_len = 0;
    let mut label_start = 0;
    for index in 0..=name.len() {
        if index == name.len() || name[index] == b'.' {
            let label_len = index - label_start;
            if label_len == 0 || label_len > 63 {
                return Err(NetError::InvalidName);
            }
            if encoded_len + label_len + 1 >= encoded.len() {
                return Err(NetError::InvalidName);
            }
            encoded[encoded_len] = label_len as u8;
            encoded_len += 1;
            for byte in &name[label_start..index] {
                if !byte.is_ascii_alphanumeric() && *byte != b'-' {
                    return Err(NetError::InvalidName);
                }
                encoded[encoded_len] = byte.to_ascii_lowercase();
                encoded_len += 1;
            }
            label_start = index + 1;
        }
    }
    encoded[encoded_len] = 0;
    encoded_len += 1;
    let needed = DNS_HEADER_LEN + encoded_len + 4;
    if output.len() < needed {
        return Err(NetError::BufferTooSmall);
    }
    output[..needed].fill(0);
    output[0..2].copy_from_slice(&transaction_id.to_be_bytes());
    output[2..4].copy_from_slice(&0x0100_u16.to_be_bytes());
    output[4..6].copy_from_slice(&1_u16.to_be_bytes());
    output[DNS_HEADER_LEN..DNS_HEADER_LEN + encoded_len].copy_from_slice(&encoded[..encoded_len]);
    output[DNS_HEADER_LEN + encoded_len..needed].copy_from_slice(&[0, 1, 0, 1]);
    Ok(needed)
}

/// Parses the first IPv4 A answer in a DNS response, including compressed names.
pub fn parse_dns_a_response(packet: &[u8], expected_id: u16) -> Result<DnsAnswer, NetError> {
    if packet.len() < DNS_HEADER_LEN {
        return Err(NetError::Truncated);
    }
    if u16::from_be_bytes([packet[0], packet[1]]) != expected_id
        || u16::from_be_bytes([packet[2], packet[3]]) & 0x8000 == 0
        || u16::from_be_bytes([packet[2], packet[3]]) & 0x000f != 0
    {
        return Err(NetError::InvalidDns);
    }
    let questions = usize::from(u16::from_be_bytes([packet[4], packet[5]]));
    let answers = usize::from(u16::from_be_bytes([packet[6], packet[7]]));
    if answers == 0 || questions > 16 || answers > 64 {
        return Err(NetError::InvalidDns);
    }
    let mut cursor = DNS_HEADER_LEN;
    for _ in 0..questions {
        cursor = skip_dns_name(packet, cursor)?;
        if cursor.checked_add(4).is_none_or(|end| end > packet.len()) {
            return Err(NetError::Truncated);
        }
        cursor += 4;
    }
    for _ in 0..answers {
        cursor = skip_dns_name(packet, cursor)?;
        if cursor.checked_add(10).is_none_or(|end| end > packet.len()) {
            return Err(NetError::Truncated);
        }
        let kind = u16::from_be_bytes([packet[cursor], packet[cursor + 1]]);
        let class = u16::from_be_bytes([packet[cursor + 2], packet[cursor + 3]]);
        let ttl = u32::from_be_bytes(
            packet[cursor + 4..cursor + 8]
                .try_into()
                .map_err(|_| NetError::Truncated)?,
        );
        let data_len = usize::from(u16::from_be_bytes([packet[cursor + 8], packet[cursor + 9]]));
        cursor += 10;
        if cursor
            .checked_add(data_len)
            .is_none_or(|end| end > packet.len())
        {
            return Err(NetError::Truncated);
        }
        if kind == 1 && class == 1 && data_len == 4 {
            let mut address = [0; 4];
            address.copy_from_slice(&packet[cursor..cursor + 4]);
            return Ok(DnsAnswer { address, ttl });
        }
        cursor += data_len;
    }
    Err(NetError::InvalidDns)
}

fn skip_dns_name(packet: &[u8], start: usize) -> Result<usize, NetError> {
    let mut cursor = start;
    let mut jumps = 0;
    loop {
        let length = *packet.get(cursor).ok_or(NetError::Truncated)?;
        if length & 0xc0 == 0xc0 {
            if cursor + 1 >= packet.len() {
                return Err(NetError::Truncated);
            }
            let pointer = (usize::from(length & 0x3f) << 8) | usize::from(packet[cursor + 1]);
            if pointer >= packet.len() || jumps >= 16 {
                return Err(NetError::InvalidDns);
            }
            return Ok(cursor + 2);
        }
        if length & 0xc0 != 0 || length > 63 {
            return Err(NetError::InvalidDns);
        }
        cursor += 1;
        if length == 0 {
            return Ok(cursor);
        }
        cursor = cursor
            .checked_add(usize::from(length))
            .ok_or(NetError::InvalidDns)?;
        if cursor > packet.len() {
            return Err(NetError::Truncated);
        }
        jumps += 1;
        if jumps > 127 {
            return Err(NetError::InvalidDns);
        }
    }
}

/// Internet checksum used by IPv4 and TCP/UDP pseudo-header checksums.
pub fn checksum(bytes: &[u8]) -> u16 {
    let mut sum = 0_u32;
    let mut chunks = bytes.chunks_exact(2);
    for pair in &mut chunks {
        sum = sum.wrapping_add(u32::from(u16::from_be_bytes([pair[0], pair[1]])));
    }
    if let Some(byte) = chunks.remainder().first() {
        sum = sum.wrapping_add(u32::from(*byte) << 8);
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// Calculates a TCP checksum over an IPv4 pseudo-header and TCP segment.
pub fn tcp_checksum(source: [u8; 4], destination: [u8; 4], segment: &[u8]) -> u16 {
    let mut sum = 0_u32;
    let mut add = |bytes: &[u8]| {
        let mut chunks = bytes.chunks_exact(2);
        for pair in &mut chunks {
            sum = sum.wrapping_add(u32::from(u16::from_be_bytes([pair[0], pair[1]])));
        }
        if let Some(byte) = chunks.remainder().first() {
            sum = sum.wrapping_add(u32::from(*byte) << 8);
        }
    };
    add(&source);
    add(&destination);
    add(&[0, 6]);
    add(&(segment.len() as u16).to_be_bytes());
    add(segment);
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// Returns a validated TCP segment's header length and payload slice.
pub fn parse_tcp_segment(segment: &[u8]) -> Result<(u16, u16, u32, u32, u8, &[u8]), NetError> {
    if segment.len() < 20 {
        return Err(NetError::Truncated);
    }
    let header_len = usize::from(segment[12] >> 4) * 4;
    if header_len < 20 || header_len > segment.len() {
        return Err(NetError::InvalidIpv4);
    }
    Ok((
        u16::from_be_bytes([segment[0], segment[1]]),
        u16::from_be_bytes([segment[2], segment[3]]),
        u32::from_be_bytes(segment[4..8].try_into().map_err(|_| NetError::Truncated)?),
        u32::from_be_bytes(segment[8..12].try_into().map_err(|_| NetError::Truncated)?),
        segment[13],
        &segment[header_len..],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dns_query_encodes_labels_and_id() {
        let mut output = [0; 64];
        let length = build_dns_a_query(b"example.com", 0x1234, &mut output).unwrap();
        assert_eq!(&output[..2], &[0x12, 0x34]);
        assert_eq!(length, 29);
        assert_eq!(
            &output[12..25],
            &[
                7, b'e', b'x', b'a', b'm', b'p', b'l', b'e', 3, b'c', b'o', b'm', 0
            ]
        );
        assert_eq!(&output[25..29], &[0, 1, 0, 1]);
    }

    #[test]
    fn dns_rejects_empty_and_oversized_labels() {
        let mut output = [0; 64];
        assert_eq!(
            build_dns_a_query(b"a..b", 1, &mut output),
            Err(NetError::InvalidName)
        );
        let long = [b'a'; 64];
        assert_eq!(
            build_dns_a_query(&long, 1, &mut output),
            Err(NetError::InvalidName)
        );
    }

    #[test]
    fn ethernet_header_is_bounded() {
        assert_eq!(EthernetFrame::parse(&[0; 13]), Err(NetError::Truncated));
        let frame = EthernetFrame::parse(&[0; 14]).unwrap();
        assert_eq!(frame.ether_type, 0);
        assert!(frame.payload.is_empty());
    }
}
