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

pub const ARP_PACKET_LEN: usize = 28;
pub const DHCP_PACKET_MIN_LEN: usize = 240;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ArpPacket {
    pub operation: u16,
    pub sender_mac: [u8; 6],
    pub sender_ipv4: [u8; 4],
    pub target_mac: [u8; 6],
    pub target_ipv4: [u8; 4],
}

impl ArpPacket {
    pub fn parse(bytes: &[u8]) -> Result<Self, NetError> {
        if bytes.len() < ARP_PACKET_LEN
            || u16::from_be_bytes([bytes[0], bytes[1]]) != 1
            || u16::from_be_bytes([bytes[2], bytes[3]]) != 0x0800
            || bytes[4] != 6
            || bytes[5] != 4
        {
            return Err(NetError::InvalidEtherType);
        }
        let operation = u16::from_be_bytes([bytes[6], bytes[7]]);
        if operation != 1 && operation != 2 {
            return Err(NetError::InvalidEtherType);
        }
        let mut sender_mac = [0; 6];
        let mut sender_ipv4 = [0; 4];
        let mut target_mac = [0; 6];
        let mut target_ipv4 = [0; 4];
        sender_mac.copy_from_slice(&bytes[8..14]);
        sender_ipv4.copy_from_slice(&bytes[14..18]);
        target_mac.copy_from_slice(&bytes[18..24]);
        target_ipv4.copy_from_slice(&bytes[24..28]);
        Ok(Self {
            operation,
            sender_mac,
            sender_ipv4,
            target_mac,
            target_ipv4,
        })
    }

    pub fn write(&self, output: &mut [u8]) -> Result<usize, NetError> {
        if output.len() < ARP_PACKET_LEN {
            return Err(NetError::BufferTooSmall);
        }
        if self.operation != 1 && self.operation != 2 {
            return Err(NetError::InvalidEtherType);
        }
        output[..ARP_PACKET_LEN].fill(0);
        output[0..2].copy_from_slice(&1_u16.to_be_bytes());
        output[2..4].copy_from_slice(&0x0800_u16.to_be_bytes());
        output[4] = 6;
        output[5] = 4;
        output[6..8].copy_from_slice(&self.operation.to_be_bytes());
        output[8..14].copy_from_slice(&self.sender_mac);
        output[14..18].copy_from_slice(&self.sender_ipv4);
        output[18..24].copy_from_slice(&self.target_mac);
        output[24..28].copy_from_slice(&self.target_ipv4);
        Ok(ARP_PACKET_LEN)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DhcpLease {
    pub address: [u8; 4],
    pub server: [u8; 4],
    pub subnet_mask: [u8; 4],
    pub router: [u8; 4],
    pub dns: [u8; 4],
    pub lease_seconds: u32,
    pub message_type: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DhcpError {
    Truncated,
    InvalidCookie,
    InvalidTransaction,
    InvalidHardwareAddress,
    InvalidOptions,
    NotOfferOrAck,
    MissingServer,
    BufferTooSmall,
}

/// Creates a BOOTP/DHCP discover packet. The caller wraps it in UDP/IP/Ethernet.
pub fn build_dhcp_discover(
    transaction_id: u32,
    mac: [u8; 6],
    output: &mut [u8],
) -> Result<usize, DhcpError> {
    const LENGTH: usize = 249;
    if output.len() < LENGTH {
        return Err(DhcpError::BufferTooSmall);
    }
    output[..LENGTH].fill(0);
    output[0] = 1;
    output[1] = 1;
    output[2] = 6;
    output[4..8].copy_from_slice(&transaction_id.to_be_bytes());
    output[10..12].copy_from_slice(&0x8000_u16.to_be_bytes());
    output[28..34].copy_from_slice(&mac);
    output[236..240].copy_from_slice(&[99, 130, 83, 99]);
    output[240..249].copy_from_slice(&[53, 1, 1, 55, 3, 1, 3, 6, 255]);
    Ok(LENGTH)
}

/// Parses a DHCP OFFER or ACK and extracts the first usable IPv4 configuration.
pub fn parse_dhcp_lease(packet: &[u8], expected_xid: u32) -> Result<DhcpLease, DhcpError> {
    if packet.len() < DHCP_PACKET_MIN_LEN {
        return Err(DhcpError::Truncated);
    }
    if packet[0] != 2 || packet[1] != 1 || packet[2] != 6 {
        return Err(DhcpError::InvalidHardwareAddress);
    }
    if u32::from_be_bytes([packet[4], packet[5], packet[6], packet[7]]) != expected_xid {
        return Err(DhcpError::InvalidTransaction);
    }
    if packet[236..240] != [99, 130, 83, 99] {
        return Err(DhcpError::InvalidCookie);
    }
    let mut address = [0; 4];
    address.copy_from_slice(&packet[16..20]);
    let mut server = [0; 4];
    let mut subnet_mask = [0; 4];
    let mut router = [0; 4];
    let mut dns = [0; 4];
    let mut lease_seconds = 0;
    let mut message_type = 0;
    let mut cursor = DHCP_PACKET_MIN_LEN;
    while cursor < packet.len() {
        let code = packet[cursor];
        cursor += 1;
        if code == 255 {
            break;
        }
        if code == 0 {
            continue;
        }
        let length = *packet.get(cursor).ok_or(DhcpError::InvalidOptions)? as usize;
        cursor += 1;
        let end = cursor
            .checked_add(length)
            .ok_or(DhcpError::InvalidOptions)?;
        if end > packet.len() {
            return Err(DhcpError::InvalidOptions);
        }
        let value = &packet[cursor..end];
        match code {
            1 if length == 4 => subnet_mask.copy_from_slice(value),
            3 if length >= 4 => router.copy_from_slice(&value[..4]),
            6 if length >= 4 => dns.copy_from_slice(&value[..4]),
            51 if length == 4 => {
                lease_seconds =
                    u32::from_be_bytes(value.try_into().map_err(|_| DhcpError::InvalidOptions)?)
            }
            53 if length == 1 => message_type = value[0],
            54 if length == 4 => server.copy_from_slice(value),
            _ => {}
        }
        cursor = end;
    }
    if message_type != 2 && message_type != 5 {
        return Err(DhcpError::NotOfferOrAck);
    }
    if server == [0; 4] {
        return Err(DhcpError::MissingServer);
    }
    Ok(DhcpLease {
        address,
        server,
        subnet_mask,
        router,
        dns,
        lease_seconds,
        message_type,
    })
}

/// Writes a basic IPv4 header with no options and a computed header checksum.
pub fn write_ipv4_header(
    source: [u8; 4],
    destination: [u8; 4],
    protocol: u8,
    identification: u16,
    ttl: u8,
    payload_len: usize,
    output: &mut [u8],
) -> Result<usize, NetError> {
    const HEADER: usize = 20;
    let total = HEADER
        .checked_add(payload_len)
        .ok_or(NetError::BufferTooSmall)?;
    if output.len() < HEADER || total > u16::MAX as usize {
        return Err(NetError::BufferTooSmall);
    }
    output[..HEADER].fill(0);
    output[0] = 0x45;
    output[2..4].copy_from_slice(&(total as u16).to_be_bytes());
    output[4..6].copy_from_slice(&identification.to_be_bytes());
    output[6..8].copy_from_slice(&0x4000_u16.to_be_bytes());
    output[8] = ttl;
    output[9] = protocol;
    output[12..16].copy_from_slice(&source);
    output[16..20].copy_from_slice(&destination);
    let sum = checksum(&output[..HEADER]);
    output[10..12].copy_from_slice(&sum.to_be_bytes());
    Ok(HEADER)
}

/// Writes a UDP header and payload, including the IPv4 pseudo-header checksum.
pub fn write_udp_datagram(
    source: [u8; 4],
    destination: [u8; 4],
    source_port: u16,
    destination_port: u16,
    payload: &[u8],
    output: &mut [u8],
) -> Result<usize, NetError> {
    let length = UDP_HEADER_LEN
        .checked_add(payload.len())
        .ok_or(NetError::BufferTooSmall)?;
    if output.len() < length || length > u16::MAX as usize {
        return Err(NetError::BufferTooSmall);
    }
    output[..length].fill(0);
    output[0..2].copy_from_slice(&source_port.to_be_bytes());
    output[2..4].copy_from_slice(&destination_port.to_be_bytes());
    output[4..6].copy_from_slice(&(length as u16).to_be_bytes());
    output[UDP_HEADER_LEN..length].copy_from_slice(payload);
    let mut pseudo = [0_u8; 12];
    pseudo[..4].copy_from_slice(&source);
    pseudo[4..8].copy_from_slice(&destination);
    pseudo[9] = 17;
    pseudo[10..12].copy_from_slice(&(length as u16).to_be_bytes());
    let mut sum = u32::from(!checksum(&pseudo));
    let mut chunks = output[..length].chunks_exact(2);
    for pair in &mut chunks {
        sum = sum.wrapping_add(u32::from(u16::from_be_bytes([pair[0], pair[1]])));
    }
    if let Some(byte) = chunks.remainder().first() {
        sum = sum.wrapping_add(u32::from(*byte) << 8);
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    let result = !(sum as u16);
    output[6..8].copy_from_slice(&(if result == 0 { 0xffff } else { result }).to_be_bytes());
    Ok(length)
}

/// Writes a TCP segment with a fixed 20-byte header and pseudo-header checksum.
pub fn write_tcp_segment(
    source: [u8; 4],
    destination: [u8; 4],
    source_port: u16,
    destination_port: u16,
    sequence: u32,
    acknowledgement: u32,
    flags: u8,
    window: u16,
    payload: &[u8],
    output: &mut [u8],
) -> Result<usize, NetError> {
    let length = 20_usize
        .checked_add(payload.len())
        .ok_or(NetError::BufferTooSmall)?;
    if output.len() < length || length > u16::MAX as usize {
        return Err(NetError::BufferTooSmall);
    }
    output[..length].fill(0);
    output[0..2].copy_from_slice(&source_port.to_be_bytes());
    output[2..4].copy_from_slice(&destination_port.to_be_bytes());
    output[4..8].copy_from_slice(&sequence.to_be_bytes());
    output[8..12].copy_from_slice(&acknowledgement.to_be_bytes());
    output[12] = 5 << 4;
    output[13] = flags;
    output[14..16].copy_from_slice(&window.to_be_bytes());
    output[20..length].copy_from_slice(payload);
    let sum = tcp_checksum(source, destination, &output[..length]);
    output[16..18].copy_from_slice(&sum.to_be_bytes());
    Ok(length)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TcpState {
    Closed,
    SynSent,
    Established,
    FinWait,
    CloseWait,
}

/// Small single-connection TCP state tracker for a browser's first HTTP socket.
/// Retransmission timers and congestion control must be provided by the caller.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TcpControlBlock {
    pub state: TcpState,
    pub local_port: u16,
    pub remote_port: u16,
    pub send_next: u32,
    pub receive_next: u32,
    pub remote_window: u16,
}

impl TcpControlBlock {
    pub const fn new() -> Self {
        Self {
            state: TcpState::Closed,
            local_port: 0,
            remote_port: 0,
            send_next: 0,
            receive_next: 0,
            remote_window: 0,
        }
    }

    pub fn begin(
        &mut self,
        local_port: u16,
        remote_port: u16,
        initial_sequence: u32,
    ) -> Result<(), NetError> {
        if self.state != TcpState::Closed || local_port == 0 || remote_port == 0 {
            return Err(NetError::InvalidUdp);
        }
        self.local_port = local_port;
        self.remote_port = remote_port;
        self.send_next = initial_sequence;
        self.receive_next = 0;
        self.remote_window = 0;
        self.state = TcpState::SynSent;
        Ok(())
    }

    /// Accepts a validated incoming segment and reports newly received payload.
    pub fn accept(
        &mut self,
        source_port: u16,
        destination_port: u16,
        sequence: u32,
        acknowledgement: u32,
        flags: u8,
        window: u16,
        payload_len: usize,
    ) -> Result<bool, NetError> {
        const FIN: u8 = 0x01;
        const SYN: u8 = 0x02;
        const RST: u8 = 0x04;
        const ACK: u8 = 0x10;
        if source_port != self.remote_port || destination_port != self.local_port {
            return Err(NetError::InvalidUdp);
        }
        if flags & RST != 0 {
            self.state = TcpState::Closed;
            return Err(NetError::InvalidUdp);
        }
        match self.state {
            TcpState::SynSent => {
                if flags & (SYN | ACK) != (SYN | ACK)
                    || acknowledgement != self.send_next.wrapping_add(1)
                {
                    return Err(NetError::InvalidUdp);
                }
                self.send_next = acknowledgement;
                self.receive_next = sequence.wrapping_add(1);
                self.remote_window = window;
                self.state = TcpState::Established;
                Ok(false)
            }
            TcpState::Established => {
                if flags & ACK == 0 || acknowledgement != self.send_next {
                    return Err(NetError::InvalidUdp);
                }
                if sequence != self.receive_next {
                    return Err(NetError::InvalidUdp);
                }
                self.receive_next = self.receive_next.wrapping_add(payload_len as u32);
                if flags & FIN != 0 {
                    self.receive_next = self.receive_next.wrapping_add(1);
                    self.state = TcpState::CloseWait;
                }
                self.remote_window = window;
                Ok(payload_len != 0)
            }
            TcpState::FinWait if flags & ACK != 0 => {
                self.state = TcpState::Closed;
                Ok(false)
            }
            _ => Err(NetError::InvalidUdp),
        }
    }

    pub fn mark_sent(&mut self, payload_len: usize, syn: bool, fin: bool) {
        self.send_next = self
            .send_next
            .wrapping_add(payload_len as u32)
            .wrapping_add(u32::from(syn))
            .wrapping_add(u32::from(fin));
    }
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

    #[test]
    fn arp_round_trip_preserves_addresses() {
        let packet = ArpPacket {
            operation: 1,
            sender_mac: [2, 1, 2, 3, 4, 5],
            sender_ipv4: [192, 168, 1, 10],
            target_mac: [0; 6],
            target_ipv4: [192, 168, 1, 1],
        };
        let mut bytes = [0; ARP_PACKET_LEN];
        assert_eq!(packet.write(&mut bytes), Ok(ARP_PACKET_LEN));
        assert_eq!(ArpPacket::parse(&bytes), Ok(packet));
    }

    #[test]
    fn dhcp_discover_has_valid_option_terminator_and_broadcast_flag() {
        let mut packet = [0; 260];
        let length = build_dhcp_discover(0x12345678, [2, 3, 4, 5, 6, 7], &mut packet).unwrap();
        assert_eq!(length, 249);
        assert_eq!(&packet[4..8], &[0x12, 0x34, 0x56, 0x78]);
        assert_eq!(&packet[10..12], &[0x80, 0]);
        assert_eq!(&packet[28..34], &[2, 3, 4, 5, 6, 7]);
        assert_eq!(&packet[240..249], &[53, 1, 1, 55, 3, 1, 3, 6, 255]);
    }

    #[test]
    fn ipv4_header_checksum_verifies() {
        let mut header = [0; 20];
        assert_eq!(
            write_ipv4_header([10, 0, 0, 2], [1, 1, 1, 1], 17, 7, 64, 8, &mut header),
            Ok(20)
        );
        assert_eq!(checksum(&header), 0);
    }

    #[test]
    fn tcp_segment_checksum_covers_ipv4_pseudo_header() {
        let source = [192, 0, 2, 10];
        let destination = [198, 51, 100, 20];
        let mut segment = [0_u8; 64];
        let length = write_tcp_segment(
            source,
            destination,
            49152,
            443,
            10,
            20,
            0x02,
            4096,
            &[],
            &mut segment,
        )
        .unwrap();
        assert_eq!(tcp_checksum(source, destination, &segment[..length]), 0);
        segment[4] ^= 1;
        assert_ne!(tcp_checksum(source, destination, &segment[..length]), 0);
    }

    #[test]
    fn tcp_control_block_completes_syn_handshake() {
        let mut tcp = TcpControlBlock::new();
        assert_eq!(tcp.begin(49152, 443, 1000), Ok(()));
        tcp.mark_sent(0, true, false);
        assert_eq!(tcp.state, TcpState::SynSent);
        assert_eq!(tcp.accept(443, 49152, 9000, 1001, 0x12, 4096, 0), Ok(false));
        assert_eq!(tcp.state, TcpState::Established);
        assert_eq!(tcp.receive_next, 9001);
        assert_eq!(tcp.send_next, 1001);
    }
}
