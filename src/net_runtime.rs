//! Bounded DHCPv4 client over the NE2000 PIO Ethernet driver.
use crate::{ne2000, net};

const FRAME_CAPACITY: usize = 600;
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
