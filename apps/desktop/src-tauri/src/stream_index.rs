//! Bounded in-memory index for WebSocket frames and SSE events so agents
//! (MCP / CLI) can list active/recent streams, inspect frames, and wait for
//! specific stream messages without relying on frontend WebView memory.

use crate::state::{StreamEndedEvent, StreamMessage, StreamMessageEvent};
use dashmap::DashMap;
use parking_lot::RwLock;
use serde::Serialize;
use std::collections::VecDeque;
use std::sync::Arc;

pub const DEFAULT_MAX_STREAMS: usize = 500;
pub const DEFAULT_MAX_MESSAGES_PER_STREAM: usize = 500;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamSessionSummary {
    pub connection_id: String,
    pub message_count: u64,
    pub buffered_messages: usize,
    pub total_bytes: u64,
    pub ended: bool,
    pub close_reason: Option<String>,
    pub duration_ms: Option<u64>,
    pub first_timestamp: Option<i64>,
    pub last_timestamp: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamMessagesPage {
    pub connection_id: String,
    pub total_buffered: usize,
    pub total_seen: u64,
    pub offset: usize,
    pub limit: usize,
    pub has_more: bool,
    pub ended: bool,
    pub close_reason: Option<String>,
    pub items: Vec<StreamMessage>,
}

struct StreamEntry {
    messages: VecDeque<StreamMessage>,
    message_count: u64,
    total_bytes: u64,
    ended: bool,
    close_reason: Option<String>,
    duration_ms: Option<u64>,
    first_timestamp: Option<i64>,
    last_timestamp: Option<i64>,
}

impl StreamEntry {
    fn new() -> Self {
        Self {
            messages: VecDeque::new(),
            message_count: 0,
            total_bytes: 0,
            ended: false,
            close_reason: None,
            duration_ms: None,
            first_timestamp: None,
            last_timestamp: None,
        }
    }

    fn summary(&self, connection_id: &str) -> StreamSessionSummary {
        StreamSessionSummary {
            connection_id: connection_id.to_string(),
            message_count: self.message_count,
            buffered_messages: self.messages.len(),
            total_bytes: self.total_bytes,
            ended: self.ended,
            close_reason: self.close_reason.clone(),
            duration_ms: self.duration_ms,
            first_timestamp: self.first_timestamp,
            last_timestamp: self.last_timestamp,
        }
    }
}

pub struct StreamIndex {
    order: RwLock<VecDeque<Arc<str>>>,
    entries: DashMap<String, StreamEntry>,
    max_streams: usize,
    max_messages_per_stream: usize,
}

impl Default for StreamIndex {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_STREAMS, DEFAULT_MAX_MESSAGES_PER_STREAM)
    }
}

impl StreamIndex {
    pub fn new(max_streams: usize, max_messages_per_stream: usize) -> Self {
        Self {
            order: RwLock::new(VecDeque::new()),
            entries: DashMap::new(),
            max_streams: max_streams.max(1),
            max_messages_per_stream: max_messages_per_stream.max(1),
        }
    }

    pub fn record_message(&self, event: &StreamMessageEvent) {
        if let Some(mut entry) = self.entries.get_mut(&event.connection_id) {
            Self::push_message(&mut entry, event.message.clone(), self.max_messages_per_stream);
            return;
        }

        let mut order = self.order.write();
        let mut entry = self
            .entries
            .entry(event.connection_id.clone())
            .or_insert_with(|| {
                order.push_front(Arc::<str>::from(event.connection_id.as_str()));
                StreamEntry::new()
            });
        Self::push_message(&mut entry, event.message.clone(), self.max_messages_per_stream);
        drop(entry);

        while order.len() > self.max_streams {
            if let Some(evicted_id) = order.pop_back() {
                self.entries.remove(evicted_id.as_ref());
            }
        }
    }

    fn push_message(entry: &mut StreamEntry, msg: StreamMessage, max_messages: usize) {
        if entry.first_timestamp.is_none() {
            entry.first_timestamp = Some(msg.timestamp);
        }
        entry.last_timestamp = Some(msg.timestamp);
        entry.message_count = entry.message_count.saturating_add(1);
        entry.total_bytes = entry.total_bytes.saturating_add(msg.size as u64);
        entry.messages.push_back(msg);
        while entry.messages.len() > max_messages {
            entry.messages.pop_front();
        }
    }

    pub fn record_ended(&self, event: &StreamEndedEvent) {
        if let Some(mut entry) = self.entries.get_mut(&event.connection_id) {
            entry.ended = true;
            entry.close_reason = event.close_reason.clone();
            entry.duration_ms = Some(event.duration_ms);
            entry.message_count = entry.message_count.max(event.message_count);
            entry.total_bytes = entry.total_bytes.max(event.total_bytes);
            return;
        }

        let mut order = self.order.write();
        let mut entry = self
            .entries
            .entry(event.connection_id.clone())
            .or_insert_with(|| {
                order.push_front(Arc::<str>::from(event.connection_id.as_str()));
                StreamEntry::new()
            });
        entry.ended = true;
        entry.close_reason = event.close_reason.clone();
        entry.duration_ms = Some(event.duration_ms);
        entry.message_count = entry.message_count.max(event.message_count);
        entry.total_bytes = entry.total_bytes.max(event.total_bytes);
        drop(entry);

        while order.len() > self.max_streams {
            if let Some(evicted_id) = order.pop_back() {
                self.entries.remove(evicted_id.as_ref());
            }
        }
    }

    pub fn list(&self, limit: usize) -> Vec<StreamSessionSummary> {
        let cap = limit.clamp(1, 500);
        let ids: Vec<Arc<str>> = {
            let order = self.order.read();
            order.iter().take(cap).cloned().collect()
        };
        ids.iter()
            .filter_map(|id| {
                self.entries
                    .get(id.as_ref())
                    .map(|e| e.summary(id.as_ref()))
            })
            .collect()
    }

    pub fn get_messages(
        &self,
        connection_id: &str,
        offset: usize,
        limit: usize,
    ) -> Option<StreamMessagesPage> {
        let entry = self.entries.get(connection_id)?;
        let total_buffered = entry.messages.len();
        let limit = limit.clamp(1, 500);
        let start = offset.min(total_buffered);
        let items: Vec<StreamMessage> = entry
            .messages
            .iter()
            .skip(start)
            .take(limit)
            .cloned()
            .collect();
        let has_more = start + items.len() < total_buffered;
        Some(StreamMessagesPage {
            connection_id: connection_id.to_string(),
            total_buffered,
            total_seen: entry.message_count,
            offset: start,
            limit,
            has_more,
            ended: entry.ended,
            close_reason: entry.close_reason.clone(),
            items,
        })
    }

    pub fn clear(&self) {
        let mut order = self.order.write();
        self.entries.clear();
        order.clear();
    }
}
