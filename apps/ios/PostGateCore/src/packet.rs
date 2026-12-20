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

    match version {
        4 => {
            let header_length = (data[0] & 0x0F) * 4;
            let total_length = u16::from_be_bytes([data[2], data[3]]) as usize;
            let flags_frag = u16::from_be_bytes([data[6], data[7]]);
            // Reject fragmented or non-initial IPv4 packets (MF flag 0x2000 or fragment offset 0x1FFF)
            if (flags_frag & 0x3FFF) != 0 {
                return None;
            }
            let protocol = data[9];
            let source_ip = IpAddr::V4(Ipv4Addr::new(data[12], data[13], data[14], data[15]));
            let dest_ip = IpAddr::V4(Ipv4Addr::new(data[16], data[17], data[18], data[19]));

            let payload_start = header_length as usize;
            if payload_start < 20 || total_length < payload_start {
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

            let payload_len = u16::from_be_bytes([data[4], data[5]]) as usize;
            let total_length = 40usize.checked_add(payload_len)?;
            let packet_bytes = data.get(..total_length)?;

            let mut protocol = packet_bytes[6];
            let mut offset = 40usize;
            let mut ext_count = 0usize;

            loop {
                match protocol {
                    // Hop-by-Hop (0), Routing (43), Destination Options (60)
                    0 | 43 | 60 => {
                        if ext_count >= 16 || offset + 8 > total_length {
                            return None;
                        }
                        let next_hdr = packet_bytes[offset];
                        let ext_len = (usize::from(packet_bytes[offset + 1]) + 1) * 8;
                        if offset.checked_add(ext_len)? > total_length {
                            return None;
                        }
                        protocol = next_hdr;
                        offset += ext_len;
                        ext_count += 1;
                    }
                    // Fragment (44): allow atomic fragment (offset == 0 && M == 0),
                    // reject non-initial or fragmented packets.
                    44 => {
                        if ext_count >= 16 || offset + 8 > total_length {
                            return None;
                        }
                        let next_hdr = packet_bytes[offset];
                        let frag_off_m = u16::from_be_bytes([
                            packet_bytes[offset + 2],
                            packet_bytes[offset + 3],
                        ]);
                        if (frag_off_m & 0xFFF9) != 0 {
                            return None;
                        }
                        protocol = next_hdr;
                        offset += 8;
                        ext_count += 1;
                    }
                    _ => break,
                }
            }

            let header_length = u8::try_from(offset).unwrap_or(u8::MAX);
            let payload = packet_bytes.get(offset..total_length)?.to_vec();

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
    let (IpAddr::V4(src), IpAddr::V4(dst)) = (source_ip, dest_ip) else {
        return vec![];
    };
    let Some(total_len_usize) = 20usize.checked_add(payload.len()) else {
        return vec![];
    };
    let Ok(total_length) = u16::try_from(total_len_usize) else {
        return vec![];
    };
    let mut packet = vec![0u8; total_len_usize];

    // Version (4) and IHL (5 = 20 bytes)
    packet[0] = 0x45;

    // Total length
    packet[2..4].copy_from_slice(&total_length.to_be_bytes());

    // TTL and Protocol
    packet[8] = 64;
    packet[9] = protocol;

    // Source & Destination IP
    packet[12..16].copy_from_slice(&src.octets());
    packet[16..20].copy_from_slice(&dst.octets());

    // Calculate IPv4 header checksum
    let checksum = calculate_ip_checksum(&packet[..20]);
    packet[10..12].copy_from_slice(&checksum.to_be_bytes());

    // Payload
    packet[20..].copy_from_slice(payload);

    // Populate TCP checksum if payload is a valid TCP segment with uninitialized checksum
    if protocol == 6 && payload.len() >= 20 && payload[16..18] == [0, 0] {
        let data_offset = ((payload[12] >> 4) as usize) * 4;
        if (20..=payload.len()).contains(&data_offset) {
            if let Some(tcp_csum) = calculate_tcp_checksum(source_ip, dest_ip, &packet[20..]) {
                packet[36..38].copy_from_slice(&tcp_csum.to_be_bytes());
            }
        }
    }

    packet
}

fn build_ipv6_packet(protocol: u8, source_ip: IpAddr, dest_ip: IpAddr, payload: &[u8]) -> Vec<u8> {
    let (IpAddr::V6(src), IpAddr::V6(dst)) = (source_ip, dest_ip) else {
        return vec![];
    };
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

    // Source & Destination IP
    packet[8..24].copy_from_slice(&src.octets());
    packet[24..40].copy_from_slice(&dst.octets());

    // Payload
    packet[40..].copy_from_slice(payload);

    // Populate TCP checksum if payload is a valid TCP segment with uninitialized checksum
    if protocol == 6 && payload.len() >= 20 && payload[16..18] == [0, 0] {
        let data_offset = ((payload[12] >> 4) as usize) * 4;
        if (20..=payload.len()).contains(&data_offset) {
            if let Some(tcp_csum) = calculate_tcp_checksum(source_ip, dest_ip, &packet[40..]) {
                packet[56..58].copy_from_slice(&tcp_csum.to_be_bytes());
            }
        }
    }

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

    // Checksum (initialized to 0; populated by build_tcp_packet_with_ips or build_ip_packet)
    packet[16..18].copy_from_slice(&[0, 0]);

    // Payload
    packet[header_length..].copy_from_slice(&tcp.payload);

    packet
}

pub fn build_tcp_packet_with_ips(tcp: &TCPPacket, source_ip: IpAddr, dest_ip: IpAddr) -> Vec<u8> {
    let mut packet = build_tcp_packet(tcp);
    let Some(checksum) = calculate_tcp_checksum(source_ip, dest_ip, &packet) else {
        return vec![];
    };
    packet[16..18].copy_from_slice(&checksum.to_be_bytes());
    packet
}

fn ones_complement_add(mut sum: u32, data: &[u8]) -> u32 {
    let (pairs, rem) = data.as_chunks::<2>();
    for &pair in pairs {
        sum += u32::from(u16::from_be_bytes(pair));
        if sum > 0xFFFF_0000 {
            sum = (sum & 0xFFFF) + (sum >> 16);
        }
    }
    if let [last] = rem {
        sum += u32::from(*last) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    sum
}

fn fold_ones_complement(mut sum: u32) -> u16 {
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !sum as u16
}

fn pseudo_header_sum(source_ip: IpAddr, dest_ip: IpAddr, tcp_len: usize) -> Option<u32> {
    match (source_ip, dest_ip) {
        (IpAddr::V4(src), IpAddr::V4(dst)) => {
            let len_u16 = u16::try_from(tcp_len).ok()?;
            let mut sum = 0u32;
            sum = ones_complement_add(sum, &src.octets());
            sum = ones_complement_add(sum, &dst.octets());
            sum = ones_complement_add(sum, &[0, 6]);
            sum = ones_complement_add(sum, &len_u16.to_be_bytes());
            Some(sum)
        }
        (IpAddr::V6(src), IpAddr::V6(dst)) => {
            let len_u32 = u32::try_from(tcp_len).ok()?;
            let mut sum = 0u32;
            sum = ones_complement_add(sum, &src.octets());
            sum = ones_complement_add(sum, &dst.octets());
            sum = ones_complement_add(sum, &len_u32.to_be_bytes());
            sum = ones_complement_add(sum, &[0, 0, 0, 6]);
            Some(sum)
        }
        _ => None,
    }
}

pub fn calculate_tcp_checksum(source_ip: IpAddr, dest_ip: IpAddr, tcp_segment: &[u8]) -> Option<u16> {
    if tcp_segment.len() < 20 {
        return None;
    }
    let mut sum = pseudo_header_sum(source_ip, dest_ip, tcp_segment.len())?;
    // Bytes 0..16 (even boundary) + skip checksum bytes 16..18 + bytes 18..
    sum = ones_complement_add(sum, &tcp_segment[..16]);
    sum = ones_complement_add(sum, &tcp_segment[18..]);
    Some(fold_ones_complement(sum))
}

pub fn verify_tcp_checksum(source_ip: IpAddr, dest_ip: IpAddr, tcp_segment: &[u8]) -> bool {
    if tcp_segment.len() < 20 || tcp_segment[16..18] == [0, 0] {
        return false;
    }
    let Some(mut sum) = pseudo_header_sum(source_ip, dest_ip, tcp_segment.len()) else {
        return false;
    };
    sum = ones_complement_add(sum, tcp_segment);
    fold_ones_complement(sum) == 0
}

fn calculate_ip_checksum(data: &[u8]) -> u16 {
    fold_ones_complement(ones_complement_add(0, data))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_tcp(payload: &[u8]) -> TCPPacket {
        TCPPacket {
            source_port: 54321,
            dest_port: 80,
            seq_number: 1001,
            ack_number: 2002,
            flags: TCPFlags {
                fin: false,
                syn: false,
                rst: false,
                psh: true,
                ack: true,
                urg: false,
            },
            window_size: 65535,
            payload: payload.to_vec(),
        }
    }

    #[test]
    fn test_parse_ipv4_packet() {
        let mut packet = vec![0u8; 20];
        packet[0] = 0x45; // Version 4, header length 5
        packet[2..4].copy_from_slice(&[0, 20]); // Total length 20
        packet[6] = 0x40; // DF flag set (allowed, unfragmented)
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
    fn test_ipv4_fragments_rejected() {
        let mut packet = vec![0u8; 28];
        packet[0] = 0x45;
        packet[2..4].copy_from_slice(&28u16.to_be_bytes());
        packet[9] = 6;

        // Initial fragment with MF=1 (0x2000) -> rejected
        packet[6..8].copy_from_slice(&0x2000u16.to_be_bytes());
        assert!(parse_ip_packet(&packet).is_none());

        // Non-initial fragment with offset=1 (0x0001) -> rejected
        packet[6..8].copy_from_slice(&0x0001u16.to_be_bytes());
        assert!(parse_ip_packet(&packet).is_none());

        // DF=1 (0x4000), MF=0, offset=0 -> accepted
        packet[6..8].copy_from_slice(&0x4000u16.to_be_bytes());
        assert!(parse_ip_packet(&packet).is_some());
    }

    #[test]
    fn test_ipv6_extension_headers_and_fragments() {
        let src = Ipv6Addr::LOCALHOST;
        let dst = Ipv6Addr::LOCALHOST;
        let inner = b"tcp-payload-here-20b";

        // Build IPv6 with Hop-by-Hop (0, 8 bytes) -> Routing (43, 16 bytes) -> Dest Options (60, 8 bytes) -> Atomic Fragment (44, 8 bytes) -> TCP (6)
        let ext_len = 8 + 16 + 8 + 8;
        let payload_len = (ext_len + inner.len()) as u16;
        let mut pkt = vec![0u8; 40 + usize::from(payload_len)];
        pkt[0] = 0x60;
        pkt[4..6].copy_from_slice(&payload_len.to_be_bytes());
        pkt[6] = 0; // Hop-by-Hop
        pkt[7] = 64;
        pkt[8..24].copy_from_slice(&src.octets());
        pkt[24..40].copy_from_slice(&dst.octets());

        // Hop-by-Hop at 40..48 -> Next Header = 43, Hdr Ext Len = 0 (8 bytes)
        pkt[40] = 43;
        pkt[41] = 0;
        // Routing at 48..64 -> Next Header = 60, Hdr Ext Len = 1 (16 bytes)
        pkt[48] = 60;
        pkt[49] = 1;
        // Dest Options at 64..72 -> Next Header = 44, Hdr Ext Len = 0 (8 bytes)
        pkt[64] = 44;
        pkt[65] = 0;
        // Atomic Fragment at 72..80 -> Next Header = 6, Frag Offset = 0, M = 0
        pkt[72] = 6;
        pkt[74..76].copy_from_slice(&0u16.to_be_bytes());
        // Inner payload at 80..
        pkt[80..].copy_from_slice(inner);

        let parsed = parse_ip_packet(&pkt).unwrap();
        assert_eq!(parsed.protocol, 6);
        assert_eq!(parsed.header_length, 80);
        assert_eq!(parsed.payload, inner);

        // Non-initial IPv6 fragment (offset = 1 -> 0x0008) must be rejected
        pkt[74..76].copy_from_slice(&0x0008u16.to_be_bytes());
        assert!(parse_ip_packet(&pkt).is_none());

        // Fragmented IPv6 packet with M=1 (0x0001) must be rejected
        pkt[74..76].copy_from_slice(&0x0001u16.to_be_bytes());
        assert!(parse_ip_packet(&pkt).is_none());
    }

    #[test]
    fn test_tcp_checksum_ipv4_and_ipv6_odd_and_even_lengths() {
        let v4_src = IpAddr::V4(Ipv4Addr::new(192, 168, 0, 10));
        let v4_dst = IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34));
        let v6_src = IpAddr::V6("2001:db8::1".parse().unwrap());
        let v6_dst = IpAddr::V6("2001:db8::2".parse().unwrap());

        for payload in [&b""[..], &b"abc"[..], &b"GET / HTTP/1.1\r\n\r\n"[..]] {
            let tcp = sample_tcp(payload);

            let raw_tcp_v4 = build_tcp_packet_with_ips(&tcp, v4_src, v4_dst);
            assert!(verify_tcp_checksum(v4_src, v4_dst, &raw_tcp_v4));
            assert!(!verify_tcp_checksum(
                IpAddr::V4(Ipv4Addr::new(192, 168, 0, 11)),
                v4_dst,
                &raw_tcp_v4
            ));
            let mut corrupted = raw_tcp_v4.clone();
            corrupted[0] ^= 0x01;
            assert!(!verify_tcp_checksum(v4_src, v4_dst, &corrupted));

            // Also verify build_ip_packet computes TCP checksum automatically when checksum is 0
            let unchecksummed = build_tcp_packet(&tcp);
            let ip4 = build_ip_packet(4, 6, v4_src, v4_dst, &unchecksummed);
            assert_eq!(&ip4[20..], &raw_tcp_v4[..]);
            assert_eq!(calculate_ip_checksum(&ip4[..20]), 0);

            let raw_tcp_v6 = build_tcp_packet_with_ips(&tcp, v6_src, v6_dst);
            assert!(verify_tcp_checksum(v6_src, v6_dst, &raw_tcp_v6));
            let ip6 = build_ip_packet(6, 6, v6_src, v6_dst, &unchecksummed);
            assert_eq!(&ip6[40..], &raw_tcp_v6[..]);
        }

        // Mismatched IP families must fail cleanly
        let tcp = sample_tcp(b"hello");
        assert!(build_tcp_packet_with_ips(&tcp, v4_src, v6_dst).is_empty());
        assert!(build_ip_packet(4, 6, v6_src, v4_dst, b"hello").is_empty());
        assert!(build_ip_packet(6, 6, v4_src, v6_dst, b"hello").is_empty());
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
