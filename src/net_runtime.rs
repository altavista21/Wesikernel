//! Bounded DHCPv4 client over the NE2000 PIO Ethernet driver.
use crate::{ne2000, net};

const FRAME_CAPACITY: usize = 1518;
const DHCP_XID_PREFIX: u32 = 0x5341_5700;

fn transaction_id(mac: [u8; 6]) -> u32 {
    DHCP_XID_PREFIX | u32::from(mac[5])
}

fn build_dhcp_request(
    xid: u32,
    mac: [u8; 6],
    address: [u8; 4],
    server: [u8; 4],
    output: &mut [u8],
) -> Option<usize> {
    const LENGTH: usize = 261;
    if output.len() < LENGTH {
        return None;
    }
    output[..LENGTH].fill(0);
    output[0] = 1;
    output[1] = 1;
    output[2] = 6;
    output[4..8].copy_from_slice(&xid.to_be_bytes());
    output[10..12].copy_from_slice(&0x8000_u16.to_be_bytes());
    output[28..34].copy_from_slice(&mac);
    output[236..240].copy_from_slice(&[99, 130, 83, 99]);
    let mut cursor = 240;
    output[cursor..cursor + 3].copy_from_slice(&[53, 1, 3]);
    cursor += 3;
    output[cursor..cursor + 6]
        .copy_from_slice(&[50, 4, address[0], address[1], address[2], address[3]]);
    cursor += 6;
    output[cursor..cursor + 6]
        .copy_from_slice(&[54, 4, server[0], server[1], server[2], server[3]]);
    cursor += 6;
    output[cursor..cursor + 5].copy_from_slice(&[55, 3, 1, 3, 6]);
    cursor += 5;
    output[cursor] = 255;
    cursor += 1;
    Some(cursor)
}

fn send_dhcp(mac: [u8; 6], xid: u32, request: Option<net::DhcpLease>) -> bool {
    let mut dhcp = [0_u8; 300];
    let dhcp_len = match request {
        Some(lease) => match build_dhcp_request(xid, mac, lease.address, lease.server, &mut dhcp) {
            Some(length) => length,
            None => return false,
        },
        None => match net::build_dhcp_discover(xid, mac, &mut dhcp) {
            Ok(length) => length,
            Err(_) => return false,
        },
    };
    let mut frame = [0_u8; FRAME_CAPACITY];
    frame[..6].fill(0xff);
    frame[6..12].copy_from_slice(&mac);
    frame[12..14].copy_from_slice(&0x0800_u16.to_be_bytes());
    let udp_len = match net::write_udp_datagram(
        [0; 4],
        [255; 4],
        68,
        67,
        &dhcp[..dhcp_len],
        &mut frame[34..],
    ) {
        Ok(length) => length,
        Err(_) => return false,
    };
    if net::write_ipv4_header(
        [0; 4],
        [255; 4],
        17,
        xid as u16,
        64,
        udp_len,
        &mut frame[14..34],
    )
    .is_err()
    {
        return false;
    }
    ne2000::transmit(&frame[..34 + udp_len]).is_ok()
}

/// Runs a bounded DHCP DORA exchange. Returns only after a matching ACK.
pub fn acquire_dhcp(poll_budget: usize) -> Option<net::DhcpLease> {
    let mac = ne2000::mac_address()?;
    let xid = transaction_id(mac);
    if !send_dhcp(mac, xid, None) {
        return None;
    }
    let mut offered: Option<net::DhcpLease> = None;
    let mut frame = [0_u8; FRAME_CAPACITY];
    for _ in 0..poll_budget {
        let length = match ne2000::receive(&mut frame) {
            Ok(Some(length)) => length,
            Ok(None) => continue,
            Err(_) => continue,
        };
        let ethernet = match net::EthernetFrame::parse(&frame[..length]) {
            Ok(packet) if packet.ether_type == 0x0800 => packet,
            _ => continue,
        };
        let ipv4 = match net::Ipv4Packet::parse(ethernet.payload) {
            Ok(packet) if packet.protocol == 17 => packet,
            _ => continue,
        };
        let udp = match net::UdpDatagram::parse(ipv4.payload) {
            Ok(packet) if packet.source_port == 67 && packet.destination_port == 68 => packet,
            _ => continue,
        };
        if udp.payload.len() < net::DHCP_PACKET_MIN_LEN || udp.payload[28..34] != mac {
            continue;
        }
        let lease = match net::parse_dhcp_lease(udp.payload, xid) {
            Ok(lease) => lease,
            Err(_) => continue,
        };
        match lease.message_type {
            2 if offered.is_none() => {
                if !send_dhcp(mac, xid, Some(lease)) {
                    return None;
                }
                offered = Some(lease);
            }
            5 if offered.is_some() => return Some(lease),
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dhcp_request_contains_requested_address_and_server() {
        let mut packet = [0_u8; 300];
        let length = build_dhcp_request(
            0x1234_5678,
            [2, 3, 4, 5, 6, 7],
            [192, 168, 1, 20],
            [192, 168, 1, 1],
            &mut packet,
        )
        .unwrap();
        assert_eq!(length, 261);
        assert_eq!(&packet[240..243], &[53, 1, 3]);
        assert_eq!(&packet[243..249], &[50, 4, 192, 168, 1, 20]);
        assert_eq!(&packet[249..255], &[54, 4, 192, 168, 1, 1]);
        assert_eq!(&packet[260..261], &[255]);
    }
}

use core::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, Ordering};

static CONFIGURED: AtomicBool = AtomicBool::new(false);
static LOCAL_IP: AtomicU32 = AtomicU32::new(0);
static SUBNET_MASK: AtomicU32 = AtomicU32::new(0);
static DEFAULT_ROUTER: AtomicU32 = AtomicU32::new(0);
static DNS_SERVER: AtomicU32 = AtomicU32::new(0);
static DNS_TRANSACTION: AtomicU16 = AtomicU16::new(0x4a31);

fn pack_ipv4(address: [u8; 4]) -> u32 {
    u32::from_be_bytes(address)
}

fn unpack_ipv4(address: u32) -> [u8; 4] {
    address.to_be_bytes()
}

/// Publishes a DHCP ACK as the active IPv4 configuration.
pub fn install_lease(lease: net::DhcpLease) -> bool {
    if lease.message_type != 5 || lease.address == [0; 4] || lease.subnet_mask == [0; 4] {
        return false;
    }
    LOCAL_IP.store(pack_ipv4(lease.address), Ordering::Relaxed);
    SUBNET_MASK.store(pack_ipv4(lease.subnet_mask), Ordering::Relaxed);
    DEFAULT_ROUTER.store(pack_ipv4(lease.router), Ordering::Relaxed);
    DNS_SERVER.store(pack_ipv4(lease.dns), Ordering::Relaxed);
    CONFIGURED.store(true, Ordering::Release);
    true
}

/// Returns the active local IPv4 address, if DHCP configuration is installed.
pub fn configured_ipv4() -> Option<[u8; 4]> {
    if !CONFIGURED.load(Ordering::Acquire) {
        return None;
    }
    Some(unpack_ipv4(LOCAL_IP.load(Ordering::Relaxed)))
}

fn local_network_config() -> Option<([u8; 4], [u8; 4], [u8; 4], [u8; 4])> {
    if !CONFIGURED.load(Ordering::Acquire) {
        return None;
    }
    Some((
        unpack_ipv4(LOCAL_IP.load(Ordering::Relaxed)),
        unpack_ipv4(SUBNET_MASK.load(Ordering::Relaxed)),
        unpack_ipv4(DEFAULT_ROUTER.load(Ordering::Relaxed)),
        unpack_ipv4(DNS_SERVER.load(Ordering::Relaxed)),
    ))
}

/// Resolves one IPv4 neighbor using an ARP request and a bounded receive poll.
pub fn resolve_arp(target_ip: [u8; 4], poll_budget: usize) -> Option<[u8; 6]> {
    let (local_ip, _, _, _) = local_network_config()?;
    let local_mac = ne2000::mac_address()?;
    if target_ip == [0; 4] || target_ip == local_ip {
        return None;
    }
    let request = net::ArpPacket {
        operation: 1,
        sender_mac: local_mac,
        sender_ipv4: local_ip,
        target_mac: [0; 6],
        target_ipv4: target_ip,
    };
    let mut frame = [0_u8; 60];
    frame[..6].fill(0xff);
    frame[6..12].copy_from_slice(&local_mac);
    frame[12..14].copy_from_slice(&0x0806_u16.to_be_bytes());
    request.write(&mut frame[14..42]).ok()?;
    ne2000::transmit(&frame).ok()?;

    let mut received = [0_u8; FRAME_CAPACITY];
    for _ in 0..poll_budget {
        let length = match ne2000::receive(&mut received) {
            Ok(Some(length)) => length,
            Ok(None) => continue,
            Err(_) => continue,
        };
        let ethernet = match net::EthernetFrame::parse(&received[..length]) {
            Ok(packet) if packet.ether_type == 0x0806 && packet.destination == local_mac => packet,
            _ => continue,
        };
        let arp = match net::ArpPacket::parse(ethernet.payload) {
            Ok(packet) => packet,
            Err(_) => continue,
        };
        if arp.operation == 2
            && arp.sender_ipv4 == target_ip
            && arp.target_ipv4 == local_ip
            && arp.target_mac == local_mac
            && arp.sender_mac == ethernet.source
            && arp.sender_mac != [0; 6]
        {
            return Some(arp.sender_mac);
        }
    }
    None
}

/// Performs a bounded DNS A lookup using the DHCP-provided resolver.
pub fn resolve_dns(name: &[u8], poll_budget: usize) -> Option<net::DnsAnswer> {
    let (local_ip, mask, router, dns) = local_network_config()?;
    let local_mac = ne2000::mac_address()?;
    if dns == [0; 4] {
        return None;
    }
    let next_hop = if pack_ipv4(dns) & pack_ipv4(mask) == pack_ipv4(local_ip) & pack_ipv4(mask) {
        dns
    } else {
        router
    };
    if next_hop == [0; 4] {
        return None;
    }
    let destination_mac = resolve_arp(next_hop, poll_budget / 2)?;
    let transaction_id = DNS_TRANSACTION.fetch_add(1, Ordering::Relaxed);
    let mut query = [0_u8; 300];
    let query_len = net::build_dns_a_query(name, transaction_id, &mut query).ok()?;

    let mut frame = [0_u8; FRAME_CAPACITY];
    frame[..6].copy_from_slice(&destination_mac);
    frame[6..12].copy_from_slice(&local_mac);
    frame[12..14].copy_from_slice(&0x0800_u16.to_be_bytes());
    let udp_len = net::write_udp_datagram(
        local_ip,
        dns,
        53000,
        53,
        &query[..query_len],
        &mut frame[34..],
    )
    .ok()?;
    net::write_ipv4_header(
        local_ip,
        dns,
        17,
        transaction_id,
        64,
        udp_len,
        &mut frame[14..34],
    )
    .ok()?;
    ne2000::transmit(&frame[..34 + udp_len]).ok()?;

    let mut received = [0_u8; FRAME_CAPACITY];
    for _ in 0..poll_budget {
        let length = match ne2000::receive(&mut received) {
            Ok(Some(length)) => length,
            Ok(None) => continue,
            Err(_) => continue,
        };
        let ethernet = match net::EthernetFrame::parse(&received[..length]) {
            Ok(packet) if packet.ether_type == 0x0800 && packet.destination == local_mac => packet,
            _ => continue,
        };
        let ipv4 = match net::Ipv4Packet::parse(ethernet.payload) {
            Ok(packet)
                if packet.protocol == 17
                    && packet.source == dns
                    && packet.destination == local_ip =>
            {
                packet
            }
            _ => continue,
        };
        let udp = match net::UdpDatagram::parse(ipv4.payload) {
            Ok(packet) if packet.source_port == 53 && packet.destination_port == 53000 => packet,
            _ => continue,
        };
        if let Ok(answer) = net::parse_dns_a_response(udp.payload, transaction_id) {
            return Some(answer);
        }
    }
    None
}

/// One bounded TCP connection owned by the kernel network runtime.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TcpConnection {
    pub local_ip: [u8; 4],
    pub remote_ip: [u8; 4],
    pub remote_mac: [u8; 6],
    pub control: net::TcpControlBlock,
}

fn transmit_tcp(connection: &TcpConnection, flags: u8, payload: &[u8]) -> bool {
    let Some(local_mac) = ne2000::mac_address() else {
        return false;
    };
    let mut frame = [0_u8; FRAME_CAPACITY];
    frame[..6].copy_from_slice(&connection.remote_mac);
    frame[6..12].copy_from_slice(&local_mac);
    frame[12..14].copy_from_slice(&0x0800_u16.to_be_bytes());
    let tcp_len = match net::write_tcp_segment(
        connection.local_ip,
        connection.remote_ip,
        connection.control.local_port,
        connection.control.remote_port,
        connection.control.send_next,
        connection.control.receive_next,
        flags,
        4096,
        payload,
        &mut frame[34..],
    ) {
        Ok(length) => length,
        Err(_) => return false,
    };
    if net::write_ipv4_header(
        connection.local_ip,
        connection.remote_ip,
        6,
        connection.control.send_next as u16,
        64,
        tcp_len,
        &mut frame[14..34],
    )
    .is_err()
    {
        return false;
    }
    ne2000::transmit(&frame[..34 + tcp_len]).is_ok()
}

/// Opens one IPv4 TCP connection using a bounded SYN/SYN-ACK exchange.
/// Retransmission and congestion control are intentionally not implied by this
/// first single-connection implementation.
pub fn tcp_connect(
    remote_ip: [u8; 4],
    remote_port: u16,
    local_port: u16,
    initial_sequence: u32,
    poll_budget: usize,
) -> Option<TcpConnection> {
    let local_ip = configured_ipv4()?;
    let local_mac = ne2000::mac_address()?;
    if remote_ip == [0; 4] || remote_port == 0 || local_port == 0 {
        return None;
    }
    let (_, mask, router, _) = local_network_config()?;
    let next_hop =
        if pack_ipv4(remote_ip) & pack_ipv4(mask) == pack_ipv4(local_ip) & pack_ipv4(mask) {
            remote_ip
        } else {
            router
        };
    let remote_mac = resolve_arp(next_hop, poll_budget / 3)?;
    let mut connection = TcpConnection {
        local_ip,
        remote_ip,
        remote_mac,
        control: net::TcpControlBlock::new(),
    };
    connection
        .control
        .begin(local_port, remote_port, initial_sequence)
        .ok()?;
    if !transmit_tcp(&connection, 0x02, &[]) {
        return None;
    }
    connection.control.mark_sent(0, true, false);

    let mut received = [0_u8; FRAME_CAPACITY];
    for _ in 0..poll_budget {
        let length = match ne2000::receive(&mut received) {
            Ok(Some(length)) => length,
            Ok(None) | Err(_) => continue,
        };
        let ethernet = match net::EthernetFrame::parse(&received[..length]) {
            Ok(packet) if packet.ether_type == 0x0800 && packet.destination == local_mac => packet,
            _ => continue,
        };
        let ipv4 = match net::Ipv4Packet::parse(ethernet.payload) {
            Ok(packet)
                if packet.protocol == 6
                    && packet.source == remote_ip
                    && packet.destination == local_ip =>
            {
                packet
            }
            _ => continue,
        };
        if net::tcp_checksum(ipv4.source, ipv4.destination, ipv4.payload) != 0 {
            continue;
        }
        let (source_port, destination_port, sequence, acknowledgement, flags, payload) =
            match net::parse_tcp_segment(ipv4.payload) {
                Ok(segment) => segment,
                Err(_) => continue,
            };
        if source_port != remote_port || destination_port != local_port {
            continue;
        }
        let window = u16::from_be_bytes([ipv4.payload[14], ipv4.payload[15]]);
        if connection
            .control
            .accept(
                source_port,
                destination_port,
                sequence,
                acknowledgement,
                flags,
                window,
                payload.len(),
            )
            .is_ok()
            && connection.control.state == net::TcpState::Established
        {
            if !transmit_tcp(&connection, 0x10, &[]) {
                return None;
            }
            return Some(connection);
        }
    }
    None
}

/// Sends one bounded TCP segment. The caller may split larger HTTP messages.
pub fn tcp_send(connection: &mut TcpConnection, payload: &[u8]) -> bool {
    if connection.control.state != net::TcpState::Established
        || payload.len() > 1400
        || payload.len() > usize::from(connection.control.remote_window)
    {
        return false;
    }
    if !transmit_tcp(connection, 0x18, payload) {
        return false;
    }
    connection.control.mark_sent(payload.len(), false, false);
    true
}

/// Receives one in-order TCP payload and acknowledges it.
/// Returns None on timeout or invalid connection state.
pub fn tcp_receive(
    connection: &mut TcpConnection,
    output: &mut [u8],
    poll_budget: usize,
) -> Option<usize> {
    if connection.control.state != net::TcpState::Established
        && connection.control.state != net::TcpState::CloseWait
    {
        return None;
    }
    let local_mac = ne2000::mac_address()?;
    let mut received = [0_u8; FRAME_CAPACITY];
    for _ in 0..poll_budget {
        let length = match ne2000::receive(&mut received) {
            Ok(Some(length)) => length,
            Ok(None) | Err(_) => continue,
        };
        let ethernet = match net::EthernetFrame::parse(&received[..length]) {
            Ok(packet) if packet.ether_type == 0x0800 && packet.destination == local_mac => packet,
            _ => continue,
        };
        let ipv4 = match net::Ipv4Packet::parse(ethernet.payload) {
            Ok(packet)
                if packet.protocol == 6
                    && packet.source == connection.remote_ip
                    && packet.destination == connection.local_ip =>
            {
                packet
            }
            _ => continue,
        };
        if net::tcp_checksum(ipv4.source, ipv4.destination, ipv4.payload) != 0 {
            continue;
        }
        let (source_port, destination_port, sequence, acknowledgement, flags, payload) =
            match net::parse_tcp_segment(ipv4.payload) {
                Ok(segment) => segment,
                Err(_) => continue,
            };
        let window = u16::from_be_bytes([ipv4.payload[14], ipv4.payload[15]]);
        let accepted = connection.control.accept(
            source_port,
            destination_port,
            sequence,
            acknowledgement,
            flags,
            window,
            payload.len(),
        );
        if accepted.is_err() {
            continue;
        }
        if payload.len() > output.len() {
            let _ = transmit_tcp(connection, 0x10, &[]);
            return None;
        }
        if !payload.is_empty() {
            output[..payload.len()].copy_from_slice(payload);
            if !transmit_tcp(connection, 0x10, &[]) {
                return None;
            }
            return Some(payload.len());
        }
        if flags & 0x01 != 0 {
            let _ = transmit_tcp(connection, 0x10, &[]);
            return Some(0);
        }
    }
    None
}

/// Initiates an orderly TCP close with FIN/ACK.
pub fn tcp_close(connection: &mut TcpConnection) -> bool {
    if connection.control.state != net::TcpState::Established
        && connection.control.state != net::TcpState::CloseWait
    {
        return false;
    }
    if !transmit_tcp(connection, 0x11, &[]) {
        return false;
    }
    connection.control.mark_sent(0, false, true);
    connection.control.state = net::TcpState::FinWait;
    true
}

/// Byte-stream adapter for protocols such as TLS that may read smaller chunks
/// than the TCP segments delivered by the network driver.
///
/// The adapter retains unread bytes from each received segment. It does not
/// claim TCP retransmission, out-of-order reassembly, or congestion control.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TcpStreamError {
    Timeout,
    UnexpectedEof,
}

pub struct TcpByteStream {
    connection: TcpConnection,
    pending: [u8; 1400],
    pending_start: usize,
    pending_end: usize,
}

impl TcpByteStream {
    /// Wraps an established TCP connection without changing its state.
    pub const fn new(connection: TcpConnection) -> Self {
        Self {
            connection,
            pending: [0; 1400],
            pending_start: 0,
            pending_end: 0,
        }
    }

    /// Reads up to output.len() bytes. Some(0) means peer EOF; None means
    /// bounded polling expired or the connection could not be read.
    pub fn read(&mut self, output: &mut [u8], poll_budget: usize) -> Option<usize> {
        if output.is_empty() {
            return Some(0);
        }

        if self.pending_start == self.pending_end {
            self.pending_start = 0;
            self.pending_end = tcp_receive(&mut self.connection, &mut self.pending, poll_budget)?;
            if self.pending_end == 0 {
                return Some(0);
            }
        }
        self.drain_pending(output)
    }

    /// Fills the entire output buffer, preserving TCP stream semantics.
    ///
    /// The operation fails on a bounded polling timeout or an orderly peer EOF
    /// before all requested bytes arrive. A zero-length read succeeds.
    pub fn read_exact(
        &mut self,
        output: &mut [u8],
        poll_budget: usize,
    ) -> Result<(), TcpStreamError> {
        let mut offset = 0;
        while offset < output.len() {
            match self.read(&mut output[offset..], poll_budget) {
                Some(0) => return Err(TcpStreamError::UnexpectedEof),
                Some(count) => {
                    offset = offset
                        .checked_add(count)
                        .filter(|next| *next <= output.len())
                        .ok_or(TcpStreamError::UnexpectedEof)?;
                }
                None => return Err(TcpStreamError::Timeout),
            }
        }
        Ok(())
    }

    fn drain_pending(&mut self, output: &mut [u8]) -> Option<usize> {
        if output.is_empty() || self.pending_start >= self.pending_end {
            return None;
        }
        let available = self.pending_end - self.pending_start;
        let count = core::cmp::min(available, output.len());
        output[..count]
            .copy_from_slice(&self.pending[self.pending_start..self.pending_start + count]);
        self.pending_start += count;
        if self.pending_start == self.pending_end {
            self.pending_start = 0;
            self.pending_end = 0;
        }
        Some(count)
    }

    /// Writes one bounded TCP segment. Callers must split larger records and
    /// respect the peer's advertised window.
    pub fn write(&mut self, input: &[u8]) -> bool {
        tcp_send(&mut self.connection, input)
    }

    /// Initiates an orderly close of the wrapped connection.
    pub fn close(&mut self) -> bool {
        tcp_close(&mut self.connection)
    }

    /// Returns a read-only snapshot of the underlying TCP connection state.
    pub const fn connection(&self) -> &TcpConnection {
        &self.connection
    }
}

#[cfg(test)]
mod tcp_stream_tests {
    use super::*;

    #[test]
    fn stream_buffer_drains_in_small_reads_without_losing_bytes() {
        let mut stream = TcpByteStream {
            connection: TcpConnection {
                local_ip: [192, 0, 2, 1],
                remote_ip: [192, 0, 2, 2],
                remote_mac: [2, 0, 0, 0, 0, 2],
                control: net::TcpControlBlock::new(),
            },
            pending: [0; 1400],
            pending_start: 2,
            pending_end: 7,
        };
        stream.pending[..7].copy_from_slice(b"xxTLS!");
        let mut first = [0; 2];
        let mut second = [0; 3];

        assert_eq!(stream.drain_pending(&mut first), Some(2));
        assert_eq!(stream.drain_pending(&mut second), Some(3));

        assert_eq!(&first, b"TL");
        assert_eq!(&second, b"S!");
        assert_eq!(stream.pending_start, 0);
        assert_eq!(stream.pending_end, 0);
    }

    #[test]
    fn read_exact_reports_eof_and_accepts_empty_output() {
        let mut stream = TcpByteStream {
            connection: TcpConnection {
                local_ip: [192, 0, 2, 1],
                remote_ip: [192, 0, 2, 2],
                remote_mac: [2, 0, 0, 0, 0, 2],
                control: net::TcpControlBlock::new(),
            },
            pending: [0; 1400],
            pending_start: 0,
            pending_end: 2,
        };
        stream.pending[..2].copy_from_slice(b"OK");
        let mut exact = [0; 2];
        assert_eq!(stream.read_exact(&mut exact, 1), Ok(()));
        assert_eq!(&exact, b"OK");

        let mut empty = [];
        assert_eq!(stream.read_exact(&mut empty, 1), Ok(()));
        assert_eq!(
            stream.read_exact(&mut [0; 1], 1),
            Err(TcpStreamError::Timeout)
        );
    }

    #[test]
    fn empty_read_does_not_consume_pending_bytes() {
        let mut stream = TcpByteStream {
            connection: TcpConnection {
                local_ip: [192, 0, 2, 1],
                remote_ip: [192, 0, 2, 2],
                remote_mac: [2, 0, 0, 0, 0, 2],
                control: net::TcpControlBlock::new(),
            },
            pending: [0; 1400],
            pending_start: 0,
            pending_end: 3,
        };
        stream.pending[..3].copy_from_slice(b"TLS");
        let mut empty = [];
        assert_eq!(stream.drain_pending(&mut empty), None);
        assert_eq!(stream.pending_start, 0);
        assert_eq!(stream.pending_end, 3);
    }
}
