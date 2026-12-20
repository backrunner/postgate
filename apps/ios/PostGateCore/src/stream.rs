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
    fin_seq: Option<u32>,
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
        let payload_len = tcp_packet.payload.len();
        let stream = self
            .streams
            .entry(key.clone())
            .or_insert_with(|| TCPStream {
                fragments: Vec::new(),
                next_expected_seq: seq,
                fin_seq: None,
                buffer: Vec::new(),
                last_activity: std::time::Instant::now(),
            });
        stream.last_activity = std::time::Instant::now();
        if stream.fragments.len() >= 128
            || stream.buffer.len()
                + stream.fragments.iter().map(|x| x.1.len()).sum::<usize>()
                + payload_len
                > 1024 * 1024
        {
            self.streams.remove(&key);
            return None;
        }
        if tcp_packet.flags.fin {
            stream.fin_seq = Some(seq.wrapping_add(payload_len as u32));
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
        let result = Self::complete_http_message_len(&stream.buffer)
            .map(|msg_end| stream.buffer.drain(..msg_end).collect());
        let reached_fin = stream.fin_seq.is_some_and(|fin_seq| {
            (stream.next_expected_seq.wrapping_sub(fin_seq) as i32) >= 0
        });
        if reached_fin && Self::complete_http_message_len(&stream.buffer).is_none() {
            self.streams.remove(&key);
        }
        result
    }

    pub fn has_complete_http_message(buffer: &[u8]) -> bool {
        Self::complete_http_message_len(buffer).is_some()
    }

    fn complete_http_message_len(buffer: &[u8]) -> Option<usize> {
        if buffer.len() < 4 {
            return None;
        }

        let pos = buffer.windows(4).position(|w| w == b"\r\n\r\n")?;
        let headers_end = pos + 4;
        let headers_str = std::str::from_utf8(&buffer[..pos]).ok()?;

        let mut lines = headers_str.split("\r\n");
        let start_line = lines.next()?;

        // RFC 9112: 1xx, 204, and 304 responses never carry a message body.
        if start_line.starts_with("HTTP/") {
            if let Some(code) = start_line
                .split_ascii_whitespace()
                .nth(1)
                .and_then(|s| s.parse::<u16>().ok())
            {
                if (100..200).contains(&code) || code == 204 || code == 304 {
                    return Some(headers_end);
                }
            }
        }

        let mut is_chunked = false;
        let mut content_length: Option<usize> = None;

        for line in lines {
            if let Some((name, value)) = line.split_once(':') {
                let name = name.trim();
                let value = value.trim();
                if name.eq_ignore_ascii_case("transfer-encoding") {
                    if value
                        .split(',')
                        .any(|coding| coding.trim().eq_ignore_ascii_case("chunked"))
                    {
                        is_chunked = true;
                    }
                } else if name.eq_ignore_ascii_case("content-length") {
                    let len = value.parse::<usize>().ok()?;
                    content_length = Some(len);
                }
            }
        }

        if is_chunked {
            let chunked_len = Self::parse_chunked_body_end(&buffer[headers_end..])?;
            return headers_end.checked_add(chunked_len);
        }

        if let Some(len) = content_length {
            let msg_end = headers_end.checked_add(len)?;
            return (buffer.len() >= msg_end).then_some(msg_end);
        }

        // No Transfer-Encoding: chunked and no Content-Length: message ends after headers
        Some(headers_end)
    }

    fn parse_chunked_body_end(body: &[u8]) -> Option<usize> {
        let mut pos = 0usize;
        loop {
            let line_rel_end = body.get(pos..)?.windows(2).position(|w| w == b"\r\n")?;
            let line = std::str::from_utf8(&body[pos..pos + line_rel_end]).ok()?;
            let size_hex = line.split(';').next()?.trim();
            if size_hex.is_empty() {
                return None;
            }
            let chunk_size = usize::from_str_radix(size_hex, 16).ok()?;
            pos = pos.checked_add(line_rel_end + 2)?;

            if chunk_size == 0 {
                // Empty trailer list ends immediately with \r\n; non-empty trailers end with \r\n\r\n
                if body.get(pos..pos + 2) == Some(b"\r\n") {
                    return Some(pos + 2);
                }
                let trailer_end = body.get(pos..)?.windows(4).position(|w| w == b"\r\n\r\n")?;
                return pos.checked_add(trailer_end + 4);
            }

            let chunk_end = pos.checked_add(chunk_size)?;
            if body.get(chunk_end..chunk_end + 2) != Some(b"\r\n") {
                return None;
            }
            pos = chunk_end + 2;
        }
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

    #[test]
    fn test_chunked_transfer_encoding_and_trailers() {
        let mut stream = TCPStreamReassembler::new();
        let head = b"POST /upload HTTP/1.1\r\nHost: example.com\r\nTransfer-Encoding: chunked\r\n\r\n";
        let chunk1 = b"7\r\n\r\n0\r\n\r\n\r\n"; // contains embedded \r\n0\r\n\r\n inside chunk payload!
        let chunk2 = b"5;ext=1\r\nhello\r\n0\r\nX-Trailer: done\r\n\r\n";

        assert!(stream.process_packet(&packet(0, 0x02, &[])).is_none());
        let mut seq = 1u32;
        // Headers alone must NOT return early when Transfer-Encoding: chunked is present
        assert!(stream.process_packet(&packet(seq, 0x10, head)).is_none());
        seq += head.len() as u32;

        // First chunk (even containing embedded \r\n0\r\n\r\n) must NOT prematurely terminate
        assert!(stream.process_packet(&packet(seq, 0x10, chunk1)).is_none());
        seq += chunk1.len() as u32;

        // Final chunk + trailer completes the message
        let mut full = Vec::new();
        full.extend_from_slice(head);
        full.extend_from_slice(chunk1);
        full.extend_from_slice(chunk2);

        let reassembled = stream.process_packet(&packet(seq, 0x10, chunk2)).unwrap();
        assert_eq!(reassembled, full);
    }

    #[test]
    fn test_pipelined_messages_preserve_remainder() {
        let mut stream = TCPStreamReassembler::new();
        let msg1 = b"GET /first HTTP/1.1\r\nHost: example.com\r\n\r\n";
        let msg2 = b"POST /second HTTP/1.1\r\nHost: example.com\r\nContent-Length: 4\r\n\r\ndata";

        let mut coalesced = Vec::new();
        coalesced.extend_from_slice(msg1);
        coalesced.extend_from_slice(&msg2[..20]); // partial second request coalesced in first TCP segment

        assert!(stream.process_packet(&packet(0, 0x02, &[])).is_none());
        let out1 = stream.process_packet(&packet(1, 0x10, &coalesced)).unwrap();
        assert_eq!(out1, msg1);

        let out2 = stream
            .process_packet(&packet(1 + coalesced.len() as u32, 0x10, &msg2[20..]))
            .unwrap();
        assert_eq!(out2, msg2);
    }

    #[test]
    fn test_out_of_order_fin_waits_for_missing_segments() {
        let mut stream = TCPStreamReassembler::new();
        let msg = b"POST /fin HTTP/1.1\r\nContent-Length: 5\r\n\r\nhello";

        // SYN (ISN = 0 -> next_expected_seq = 1)
        assert!(stream.process_packet(&packet(0, 0x02, &[])).is_none());

        // Second half arrives FIRST with FIN + ACK (0x11)
        assert!(stream
            .process_packet(&packet(21, 0x11, &msg[20..]))
            .is_none());
        // Stream must still exist waiting for bytes 1..21!
        assert_eq!(stream.streams.len(), 1);

        // Missing first half arrives (ACK 0x10, no FIN)
        let out = stream.process_packet(&packet(1, 0x10, &msg[..20])).unwrap();
        assert_eq!(out, msg);
        // Now next_expected_seq has reached fin_seq, so the stream is cleaned up!
        assert!(stream.streams.is_empty());
    }
}
