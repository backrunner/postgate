use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

#[derive(Debug, Clone)]
pub struct IPPacket {
    pub version: u8,
    pub header_length: u8,
    pub total_length: usize,
    pub protocol: u8,
    pub source_ip: IpAddr,
    pub dest_ip: IpAddr,
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct TCPPacket {
    pub source_port: u16,
    pub dest_port: u16,
    pub seq_number: u32,
    pub ack_number: u32,
    pub flags: TCPFlags,
    pub window_size: u16,
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct TCPFlags {
    pub fin: bool,
    pub syn: bool,
    pub rst: bool,
    pub psh: bool,
    pub ack: bool,
    pub urg: bool,
}

pub fn parse_ip_packet(data: &[u8]) -> Option<IPPacket> {
    if data.len() < 20 {
        return None;
    }

    let version = (data[0] & 0xF0) >> 4;
    let header_length = (data[0] & 0x0F) * 4;
    let total_length = u16::from_be_bytes([data[2], data[3]]) as usize;
    let protocol = data[9];

    match version {
        4 => {
            let source_ip = IpAddr::V4(Ipv4Addr::new(data[12], data[13], data[14], data[15]));
            let dest_ip = IpAddr::V4(Ipv4Addr::new(data[16], data[17], data[18], data[19]));

            let payload_start = header_length as usize;
            if payload_start < 20 {
                return None;
            }
            let payload = data.get(payload_start..total_length)?.to_vec();

            Some(IPPacket {
                version,
                header_length,
                total_length,
                protocol,
                source_ip,
                dest_ip,
                payload,
            })
        }
        6 => {
            if data.len() < 40 {
                return None;
            }

            let source_bytes: [u8; 16] = data[8..24].try_into().ok()?;
            let dest_bytes: [u8; 16] = data[24..40].try_into().ok()?;

            let source_ip = IpAddr::V6(Ipv6Addr::from(source_bytes));
            let dest_ip = IpAddr::V6(Ipv6Addr::from(dest_bytes));

            let total_length = 40 + u16::from_be_bytes([data[4], data[5]]) as usize;
            let protocol = data[6];
            let payload = data.get(40..total_length)?.to_vec();

            Some(IPPacket {
                version,
                header_length: 40,
                total_length,
                protocol,
                source_ip,
                dest_ip,
                payload,
            })
        }
        _ => None,
    }
}

pub fn parse_tcp_packet(data: &[u8]) -> Option<TCPPacket> {
    if data.len() < 20 {
        return None;
    }

    let source_port = u16::from_be_bytes([data[0], data[1]]);
    let dest_port = u16::from_be_bytes([data[2], data[3]]);
    let seq_number = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
    let ack_number = u32::from_be_bytes([data[8], data[9], data[10], data[11]]);

    let data_offset = ((data[12] & 0xF0) >> 4) * 4;
    let flags_byte = data[13];

    let flags = TCPFlags {
        fin: (flags_byte & 0x01) != 0,
        syn: (flags_byte & 0x02) != 0,
        rst: (flags_byte & 0x04) != 0,
        psh: (flags_byte & 0x08) != 0,
        ack: (flags_byte & 0x10) != 0,
        urg: (flags_byte & 0x20) != 0,
    };

    let window_size = u16::from_be_bytes([data[14], data[15]]);

    let payload_start = data_offset as usize;
    if payload_start < 20 {
        return None;
    }
    let payload = data.get(payload_start..)?.to_vec();

    Some(TCPPacket {
        source_port,
        dest_port,
        seq_number,
        ack_number,
        flags,
        window_size,
        payload,
    })
}

pub fn build_ip_packet(
    version: u8,
    protocol: u8,
    source_ip: IpAddr,
    dest_ip: IpAddr,
    payload: &[u8],
) -> Vec<u8> {
    match version {
        4 => build_ipv4_packet(protocol, source_ip, dest_ip, payload),
        6 => build_ipv6_packet(protocol, source_ip, dest_ip, payload),
        _ => vec![],
    }
}

fn build_ipv4_packet(protocol: u8, source_ip: IpAddr, dest_ip: IpAddr, payload: &[u8]) -> Vec<u8> {
    let Ok(total_length) = u16::try_from(20 + payload.len()) else {
        return vec![];
    };
    let mut packet = vec![0u8; 20 + payload.len()];

    // Version (4) and IHL (5 = 20 bytes)
    packet[0] = 0x45;

    // Total length
    packet[2..4].copy_from_slice(&total_length.to_be_bytes());

    // Protocol
    packet[8] = 64;
    packet[9] = protocol;

    // Source IP
    if let IpAddr::V4(ip) = source_ip {
        packet[12..16].copy_from_slice(&ip.octets());
    }

    // Destination IP
    if let IpAddr::V4(ip) = dest_ip {
        packet[16..20].copy_from_slice(&ip.octets());
    }

    // Calculate checksum
    let checksum = calculate_ip_checksum(&packet[..20]);
    packet[10..12].copy_from_slice(&checksum.to_be_bytes());

    // Payload
    packet[20..].copy_from_slice(payload);

    packet
}

fn build_ipv6_packet(protocol: u8, source_ip: IpAddr, dest_ip: IpAddr, payload: &[u8]) -> Vec<u8> {
    let Ok(payload_length) = u16::try_from(payload.len()) else {
        return vec![];
    };
    let mut packet = vec![0u8; 40 + payload.len()];

    // Version (6) and traffic class
    packet[0] = 0x60;

    // Payload length
    packet[4..6].copy_from_slice(&payload_length.to_be_bytes());

    // Next header (protocol)
    packet[6] = protocol;

    // Hop limit
    packet[7] = 64;

    // Source IP
    if let IpAddr::V6(ip) = source_ip {
        packet[8..24].copy_from_slice(&ip.octets());
    }

    // Destination IP
    if let IpAddr::V6(ip) = dest_ip {
        packet[24..40].copy_from_slice(&ip.octets());
    }

    // Payload
    packet[40..].copy_from_slice(payload);

    packet
}

pub fn build_tcp_packet(tcp: &TCPPacket) -> Vec<u8> {
    let header_length = 20;
    let mut packet = vec![0u8; header_length + tcp.payload.len()];

    // Source and destination ports
    packet[0..2].copy_from_slice(&tcp.source_port.to_be_bytes());
    packet[2..4].copy_from_slice(&tcp.dest_port.to_be_bytes());

    // Sequence and acknowledgment numbers
    packet[4..8].copy_from_slice(&tcp.seq_number.to_be_bytes());
    packet[8..12].copy_from_slice(&tcp.ack_number.to_be_bytes());

    // Data offset (5 = 20 bytes) and reserved
    packet[12] = 0x50;

    // Flags
    let mut flags = 0u8;
    if tcp.flags.fin {
        flags |= 0x01;
    }
    if tcp.flags.syn {
        flags |= 0x02;
    }
    if tcp.flags.rst {
        flags |= 0x04;
    }
    if tcp.flags.psh {
        flags |= 0x08;
    }
    if tcp.flags.ack {
        flags |= 0x10;
    }
    if tcp.flags.urg {
        flags |= 0x20;
    }
    packet[13] = flags;

    // Window size
    packet[14..16].copy_from_slice(&tcp.window_size.to_be_bytes());

    // Checksum (will be calculated later)
    packet[16..18].copy_from_slice(&[0, 0]);

    // Payload
    packet[header_length..].copy_from_slice(&tcp.payload);

    packet
}

fn calculate_ip_checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let mut i = 0;

    while i < data.len() - 1 {
        let word = u16::from_be_bytes([data[i], data[i + 1]]);
        sum += word as u32;
        i += 2;
    }

    if i < data.len() {
        sum += (data[i] as u32) << 8;
    }

    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }

    !sum as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_ipv4_packet() {
        let mut packet = vec![0u8; 20];
        packet[0] = 0x45; // Version 4, header length 5
        packet[2..4].copy_from_slice(&[0, 20]); // Total length 20
        packet[9] = 6; // TCP protocol
        packet[12..16].copy_from_slice(&[192, 168, 1, 1]); // Source IP
        packet[16..20].copy_from_slice(&[192, 168, 1, 2]); // Dest IP

        let parsed = parse_ip_packet(&packet).unwrap();
        assert_eq!(parsed.version, 4);
        assert_eq!(parsed.protocol, 6);
        assert_eq!(parsed.source_ip, IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)));
        assert_eq!(parsed.dest_ip, IpAddr::V4(Ipv4Addr::new(192, 168, 1, 2)));
    }

    #[test]
    fn test_parse_tcp_packet() {
        let mut packet = vec![0u8; 20];
        packet[0..2].copy_from_slice(&80u16.to_be_bytes()); // Source port
        packet[2..4].copy_from_slice(&443u16.to_be_bytes()); // Dest port
        packet[12] = 0x50; // Data offset 5 (20 bytes)
        packet[13] = 0x12; // SYN + ACK flags

        let parsed = parse_tcp_packet(&packet).unwrap();
        assert_eq!(parsed.source_port, 80);
        assert_eq!(parsed.dest_port, 443);
        assert!(parsed.flags.syn);
        assert!(parsed.flags.ack);
        assert!(!parsed.flags.fin);
    }

    #[test]
    fn test_build_and_parse_roundtrip() {
        let source = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
        let dest = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2));
        let payload = b"test data";

        let built = build_ip_packet(4, 6, source, dest, payload);
        let parsed = parse_ip_packet(&built).unwrap();

        assert_eq!(parsed.version, 4);
        assert_eq!(parsed.protocol, 6);
        assert_eq!(parsed.source_ip, source);
        assert_eq!(parsed.dest_ip, dest);
        assert_eq!(&parsed.payload, payload);
    }

    #[test]
    fn ipv6_lengths_and_truncation() {
        let addr = IpAddr::V6(Ipv6Addr::LOCALHOST);
        let raw = build_ip_packet(6, 6, addr, addr, b"abc");
        let packet = parse_ip_packet(&raw).unwrap();
        assert_eq!((packet.protocol, packet.total_length), (6, 43));
        assert!(parse_ip_packet(&raw[..42]).is_none());
        assert!(parse_tcp_packet(&[0; 20]).is_none());
    }
}
