//! Server-Sent Events (SSE) streaming proxy support
//!
//! This module handles SSE streams, forwarding events in real-time while
//! capturing each event for the capture panel.

use std::io::Write;

/// Maximum retained bytes per SSE line buffer or event payload (2 MiB) so an
/// unbounded non-newline stream cannot exhaust process memory.
const MAX_SSE_EVENT_BYTES: usize = 2 * 1024 * 1024;

/// Check if a response is an SSE stream based on Content-Type header
pub fn is_sse_response(content_type: Option<&str>) -> bool {
    content_type
        .and_then(|ct| ct.split(';').next())
        .map(|ct| ct.trim().eq_ignore_ascii_case("text/event-stream"))
        .unwrap_or(false)
}

/// SSE event parsed from the stream
#[derive(Debug, Default)]
pub struct SseEvent {
    pub event_type: Option<String>,
    pub data: String,
    pub id: Option<String>,
    pub retry: Option<u64>,
}

/// Undoes the `Content-Encoding` of a stream piece by piece.
enum StreamDecoder {
    Gzip(flate2::write::GzDecoder<Vec<u8>>),
    Deflate(flate2::write::ZlibDecoder<Vec<u8>>),
    Brotli(Box<brotli::DecompressorWriter<Vec<u8>>>),
    Zstd(Box<zstd::stream::write::Decoder<'static, Vec<u8>>>),
}

impl StreamDecoder {
    fn new(encoding: &str) -> Option<Self> {
        match encoding.trim().to_ascii_lowercase().as_str() {
            "gzip" | "x-gzip" => Some(Self::Gzip(flate2::write::GzDecoder::new(Vec::new()))),
            "deflate" => Some(Self::Deflate(flate2::write::ZlibDecoder::new(Vec::new()))),
            "br" => Some(Self::Brotli(Box::new(brotli::DecompressorWriter::new(
                Vec::new(),
                4096,
            )))),
            "zstd" => zstd::stream::write::Decoder::new(Vec::new())
                .ok()
                .map(|decoder| Self::Zstd(Box::new(decoder))),
            _ => None,
        }
    }

    fn decode(&mut self, data: &[u8]) -> std::io::Result<Vec<u8>> {
        fn run<W: Write>(writer: &mut W, data: &[u8]) -> std::io::Result<()> {
            writer.write_all(data)?;
            writer.flush()
        }
        let decoded = match self {
            Self::Gzip(d) => run(d, data).map(|_| d.get_mut()),
            Self::Deflate(d) => run(d, data).map(|_| d.get_mut()),
            Self::Brotli(d) => run(d.as_mut(), data).map(|_| d.get_mut()),
            Self::Zstd(d) => run(d.as_mut(), data).map(|_| d.get_mut()),
        };
        decoded.map(std::mem::take)
    }
}

/// SSE parser for parsing incoming SSE data
pub struct SseParser {
    decoder: Option<StreamDecoder>,
    buffer: String,
    current_event: SseEvent,
    /// Trailing incomplete UTF-8 sequence (1..=3 bytes) split across network chunks.
    utf8_tail: [u8; 4],
    utf8_tail_len: usize,
}

impl SseParser {
    pub fn new() -> Self {
        Self::with_encoding(None)
    }

    /// Parser for a stream compressed with the given `Content-Encoding`.
    pub fn with_encoding(encoding: Option<&str>) -> Self {
        Self {
            decoder: encoding.and_then(StreamDecoder::new),
            buffer: String::new(),
            current_event: SseEvent::default(),
            utf8_tail: [0; 4],
            utf8_tail_len: 0,
        }
    }

    fn push_utf8_chunk(&mut self, mut data: &[u8]) {
        if self.utf8_tail_len > 0 && !data.is_empty() {
            // Complete any multi-byte UTF-8 scalar split across the previous chunk boundary.
            let take = (4 - self.utf8_tail_len).min(data.len());
            let mut combined = [0u8; 4];
            combined[..self.utf8_tail_len].copy_from_slice(&self.utf8_tail[..self.utf8_tail_len]);
            combined[self.utf8_tail_len..self.utf8_tail_len + take]
                .copy_from_slice(&data[..take]);
            let total = self.utf8_tail_len + take;
            match std::str::from_utf8(&combined[..total]) {
                Ok(valid) => {
                    self.buffer.push_str(valid);
                    self.utf8_tail_len = 0;
                    data = &data[take..];
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0 {
                        let valid = std::str::from_utf8(&combined[..valid_up_to]).unwrap_or("");
                        self.buffer.push_str(valid);
                        let consumed_from_data = valid_up_to.saturating_sub(self.utf8_tail_len);
                        self.utf8_tail_len = 0;
                        data = &data[consumed_from_data..];
                    } else if let Some(err_len) = err.error_len() {
                        // Genuinely invalid byte sequence — emit U+FFFD and advance past it.
                        self.buffer.push('\u{FFFD}');
                        let consumed_from_data = err_len.saturating_sub(self.utf8_tail_len);
                        self.utf8_tail_len = 0;
                        data = &data[consumed_from_data.min(data.len())..];
                    } else {
                        // Still incomplete (< 4 bytes total because `data` was 1-2 bytes).
                        self.utf8_tail[..total].copy_from_slice(&combined[..total]);
                        self.utf8_tail_len = total;
                        return;
                    }
                }
            }
        }

        while !data.is_empty() {
            match std::str::from_utf8(data) {
                Ok(valid) => {
                    self.buffer.push_str(valid);
                    return;
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0 {
                        if let Ok(valid) = std::str::from_utf8(&data[..valid_up_to]) {
                            self.buffer.push_str(valid);
                        }
                        data = &data[valid_up_to..];
                    }
                    if let Some(err_len) = err.error_len() {
                        self.buffer.push('\u{FFFD}');
                        data = &data[err_len..];
                    } else {
                        // Incomplete multi-byte codepoint at the very end of `data` (1..=3 bytes).
                        self.utf8_tail[..data.len()].copy_from_slice(data);
                        self.utf8_tail_len = data.len();
                        return;
                    }
                }
            }
        }
    }

    /// Feed data into the parser and return any complete events.
    ///
    /// Scans lines with a byte cursor and compacts `self.buffer` at most once
    /// per `feed()` call (O(N) instead of O(K²) per-line string copies), while
    /// preserving multi-byte UTF-8 characters split across network chunks.
    pub fn feed(&mut self, data: &[u8]) -> Vec<SseEvent> {
        match self.decoder.as_mut().map(|decoder| decoder.decode(data)) {
            None => self.push_utf8_chunk(data),
            Some(Ok(decoded)) => self.push_utf8_chunk(&decoded),
            Some(Err(e)) => {
                tracing::debug!("Cannot decompress event stream: {e}");
                return Vec::new();
            }
        }

        let mut events = Vec::new();
        let mut cursor = 0usize;

        // Process complete lines in one forward pass
        while let Some(rel_nl) = self.buffer[cursor..].find('\n') {
            let line_end = cursor + rel_nl;
            let line = self.buffer[cursor..line_end].trim_end_matches('\r');
            cursor = line_end + 1;

            if line.is_empty() {
                // Empty line marks end of event
                if !self.current_event.data.is_empty() {
                    // Remove trailing newline from data if present
                    if self.current_event.data.ends_with('\n') {
                        self.current_event.data.pop();
                    }
                    events.push(std::mem::take(&mut self.current_event));
                }
            } else if let Some(value) = line.strip_prefix("event:") {
                self.current_event.event_type = Some(value.trim().to_string());
            } else if let Some(value) = line.strip_prefix("data:") {
                if self.current_event.data.len() < MAX_SSE_EVENT_BYTES {
                    if !self.current_event.data.is_empty() {
                        self.current_event.data.push('\n');
                    }
                    let trimmed = value.trim_start();
                    let remaining =
                        MAX_SSE_EVENT_BYTES.saturating_sub(self.current_event.data.len());
                    if trimmed.len() <= remaining {
                        self.current_event.data.push_str(trimmed);
                    } else {
                        let mut end = remaining;
                        while end > 0 && !trimmed.is_char_boundary(end) {
                            end -= 1;
                        }
                        self.current_event.data.push_str(&trimmed[..end]);
                    }
                }
            } else if let Some(value) = line.strip_prefix("id:") {
                self.current_event.id = Some(value.trim().to_string());
            } else if let Some(value) = line.strip_prefix("retry:") {
                if let Ok(ms) = value.trim().parse::<u64>() {
                    self.current_event.retry = Some(ms);
                }
            }
            // Comment lines (starting with ':') are ignored
        }

        if cursor >= self.buffer.len() {
            self.buffer.clear();
        } else if cursor > 0 {
            self.buffer.drain(..cursor);
        }

        // Prevent unbounded line buffer growth if a broken stream omits newlines.
        if self.buffer.len() > MAX_SSE_EVENT_BYTES {
            self.buffer.clear();
        }

        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_sse_response() {
        assert!(is_sse_response(Some("text/event-stream")));
        assert!(is_sse_response(Some("text/event-stream; charset=utf-8")));
        assert!(!is_sse_response(Some("application/json")));
        assert!(!is_sse_response(None));
    }

    #[test]
    fn compressed_events_are_parsed_as_they_arrive() {
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let mut brotli = brotli::CompressorWriter::new(Vec::new(), 4096, 5, 22);
        let mut zstd = zstd::stream::write::Encoder::new(Vec::new(), 3).unwrap();
        let mut parsers = ["gzip", "br", "zstd"].map(|name| SseParser::with_encoding(Some(name)));
        for text in ["first", "second"] {
            let event = format!("data: {text}\n\n");
            for encoder in [&mut gzip as &mut dyn Write, &mut brotli, &mut zstd] {
                encoder.write_all(event.as_bytes()).unwrap();
                encoder.flush().unwrap();
            }
            let chunks = [
                std::mem::take(gzip.get_mut()),
                std::mem::take(brotli.get_mut()),
                std::mem::take(zstd.get_mut()),
            ];
            for (parser, chunk) in parsers.iter_mut().zip(chunks) {
                let events = parser.feed(&chunk);
                assert_eq!(events.len(), 1);
                assert_eq!(events[0].data, text);
            }
        }
    }

    #[test]
    fn test_sse_parser_simple() {
        let mut parser = SseParser::new();
        let events = parser.feed(b"data: hello\n\n");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "hello");
        assert!(events[0].event_type.is_none());
    }

    #[test]
    fn test_sse_parser_with_event_type() {
        let mut parser = SseParser::new();
        let events = parser.feed(b"event: message\ndata: hello world\n\n");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, Some("message".to_string()));
        assert_eq!(events[0].data, "hello world");
    }

    #[test]
    fn test_sse_parser_multiline_data() {
        let mut parser = SseParser::new();
        let events = parser.feed(b"data: line1\ndata: line2\ndata: line3\n\n");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "line1\nline2\nline3");
    }

    #[test]
    fn test_sse_parser_multiple_events() {
        let mut parser = SseParser::new();
        let events = parser.feed(b"data: first\n\ndata: second\n\n");
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].data, "first");
        assert_eq!(events[1].data, "second");
    }

    #[test]
    fn test_sse_parser_chunked_input() {
        let mut parser = SseParser::new();

        // First chunk - incomplete
        let events1 = parser.feed(b"data: hel");
        assert!(events1.is_empty());

        // Second chunk - still incomplete
        let events2 = parser.feed(b"lo wor");
        assert!(events2.is_empty());

        // Third chunk - completes the event
        let events3 = parser.feed(b"ld\n\n");
        assert_eq!(events3.len(), 1);
        assert_eq!(events3[0].data, "hello world");
    }

    #[test]
    fn test_sse_parser_preserves_multibyte_utf8_split_across_chunks() {
        let mut parser = SseParser::new();
        let raw = "data: 你好🚀世界\n\n".as_bytes();
        let mut collected = Vec::new();
        // Feed 1 byte at a time so every 3-byte CJK and 4-byte emoji is split across chunks.
        for byte in raw {
            collected.extend(parser.feed(std::slice::from_ref(byte)));
        }
        assert_eq!(collected.len(), 1);
        assert_eq!(collected[0].data, "你好🚀世界");
    }
}
