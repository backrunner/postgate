use std::collections::HashMap;

use crate::packet::{parse_ip_packet, parse_tcp_packet};

#[derive(Default)]
pub struct TCPStreamReassembler {
    streams: HashMap<StreamKey, TCPStream>,
}

#[derive(Debug, Clone, Hash, Eq, PartialEq)]
struct StreamKey {
    source_ip: String,
    source_port: u16,
    dest_ip: String,
    dest_port: u16,
}

struct TCPStream {
    fragments: Vec<(u32, Vec<u8>)>, // (seq_number, data)
    next_expected_seq: u32,
    buffer: Vec<u8>,
    last_activity: std::time::Instant,
}

impl TCPStreamReassembler {
    pub fn new() -> Self {
        Self {
            streams: HashMap::new(),
        }
    }

    pub fn process_packet(&mut self, data: &[u8]) -> Option<Vec<u8>> {
        // Parse IP packet
        let ip_packet = parse_ip_packet(data)?;

        // Only handle TCP for now
        if ip_packet.protocol != 6 {
            return None;
        }

        // Parse TCP packet
        let tcp_packet = parse_tcp_packet(&ip_packet.payload)?;

        // Create stream key
        let key = StreamKey {
            source_ip: ip_packet.source_ip.to_string(),
            source_port: tcp_packet.source_port,
            dest_ip: ip_packet.dest_ip.to_string(),
            dest_port: tcp_packet.dest_port,
        };

        if tcp_packet.flags.rst || tcp_packet.flags.syn {
            self.streams.remove(&key);
        }
        if tcp_packet.flags.rst
            || !(matches!(key.dest_port, 80 | 8080) || matches!(key.source_port, 80 | 8080))
        {
            return None;
        }
        if self.streams.len() >= 128 && !self.streams.contains_key(&key) {
            self.cleanup_stale_streams(60);
            if self.streams.len() >= 128 {
                return None;
            }
        }
        let seq = tcp_packet
            .seq_number
            .wrapping_add(u32::from(tcp_packet.flags.syn));
        let stream = self
            .streams
            .entry(key.clone())
            .or_insert_with(|| TCPStream {
                fragments: Vec::new(),
                next_expected_seq: seq,
                buffer: Vec::new(),
                last_activity: std::time::Instant::now(),
            });
        stream.last_activity = std::time::Instant::now();
        if stream.fragments.len() >= 128
            || stream.buffer.len()
                + stream.fragments.iter().map(|x| x.1.len()).sum::<usize>()
                + tcp_packet.payload.len()
                > 1024 * 1024
        {
            self.streams.remove(&key);
            return None;
        }
        // Add payload to stream
        if !tcp_packet.payload.is_empty() {
            stream.fragments.push((seq, tcp_packet.payload));
            stream
                .fragments
                .sort_by_key(|(seq, _)| seq.wrapping_sub(stream.next_expected_seq) as i32);
            stream.fragments.retain(|(seq, bytes)| {
                let offset = stream.next_expected_seq.wrapping_sub(*seq) as i32;
                if offset < 0 {
                    return true;
                }
                if let Some(rest) = bytes.get(offset as usize..) {
                    stream.buffer.extend_from_slice(rest);
                    stream.next_expected_seq =
                        stream.next_expected_seq.wrapping_add(rest.len() as u32);
                }
                false
            });
        }
        let result = Self::has_complete_http_message(&stream.buffer)
            .then(|| std::mem::take(&mut stream.buffer));
        if tcp_packet.flags.fin {
            self.streams.remove(&key);
        }
        result
    }

    fn has_complete_http_message(buffer: &[u8]) -> bool {
        // Check if buffer contains complete HTTP request/response
        if buffer.len() < 4 {
            return false;
        }

        // Look for \r\n\r\n (end of headers)
        if let Some(pos) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
            let headers_end = pos + 4;

            // Parse headers to find Content-Length
            if let Ok(headers_str) = std::str::from_utf8(&buffer[..headers_end]) {
                for line in headers_str.lines() {
                    if line.to_lowercase().starts_with("content-length:") {
                        if let Some(length_str) = line.split(':').nth(1) {
                            if let Ok(content_length) = length_str.trim().parse::<usize>() {
                                return buffer.len() - headers_end >= content_length;
                            }
                        }
                    }
                }

                // No Content-Length, assume complete
                return true;
            }
        }

        false
    }

    pub fn cleanup_stale_streams(&mut self, max_age_seconds: u64) {
        self.streams
            .retain(|_, stream| stream.last_activity.elapsed().as_secs() < max_age_seconds);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packet::build_ip_packet;
    use std::net::{IpAddr, Ipv4Addr};

    fn packet(seq: u32, flags: u8, bytes: &[u8]) -> Vec<u8> {
        let addr = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let mut tcp = vec![0; 20];
        tcp[3] = 80;
        tcp[4..8].copy_from_slice(&seq.to_be_bytes());
        tcp[12] = 0x50;
        tcp[13] = flags;
        tcp.extend_from_slice(bytes);
        build_ip_packet(4, 6, addr, addr, &tcp)
    }

    #[test]
    fn test_stream_reassembly() {
        let mut stream = TCPStreamReassembler::new();
        let msg = b"POST / HTTP/1.1\r\nContent-Length: 3\r\n\r\nabc";
        assert!(stream.process_packet(&packet(0, 2, &[])).is_none());
        assert!(stream.process_packet(&packet(13, 16, &msg[12..])).is_none());
        assert_eq!(
            stream.process_packet(&packet(1, 16, &msg[..14])).unwrap(),
            msg
        );
        stream.cleanup_stale_streams(0);
        assert!(stream.streams.is_empty());
    }
}
