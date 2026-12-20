use anyhow::Result;
use bytes::Bytes;
use http::{Method, StatusCode, Uri, Version};
use std::collections::HashMap;

use crate::{ProxyError, ProxyRequest, RuleAction};

#[derive(Debug, Clone)]
pub struct ParsedRequest {
    pub method: Method,
    pub uri: Uri,
    pub version: Version,
    pub headers: HashMap<String, String>,
    pub body: Option<Bytes>,
}

#[derive(Debug, Clone)]
pub struct ParsedResponse {
    pub version: Version,
    pub status: StatusCode,
    pub headers: HashMap<String, String>,
    pub body: Option<Bytes>,
}

fn remove_header_case_insensitive(headers: &mut HashMap<String, String>, name: &str) {
    headers.retain(|k, _| !k.eq_ignore_ascii_case(name));
}

fn set_header_case_insensitive(headers: &mut HashMap<String, String>, name: &str, value: String) {
    remove_header_case_insensitive(headers, name);
    headers.insert(name.to_string(), value);
}

pub fn parse_request_impl(data: &[u8]) -> Result<ProxyRequest, ProxyError> {
    let split = data
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or(ProxyError::InvalidRequest)?;
    let head = std::str::from_utf8(&data[..split]).map_err(|_| ProxyError::InvalidRequest)?;
    let mut lines = head.split("\r\n");
    let mut parts = lines
        .next()
        .ok_or(ProxyError::InvalidRequest)?
        .split_ascii_whitespace();
    let method = parts.next().ok_or(ProxyError::InvalidRequest)?;
    let url = parts.next().ok_or(ProxyError::InvalidRequest)?;
    let protocol_version = parts.next().ok_or(ProxyError::InvalidRequest)?;
    if parts.next().is_some()
        || head.contains('\0')
        || Method::from_bytes(method.as_bytes()).is_err()
        || !matches!(protocol_version, "HTTP/1.0" | "HTTP/1.1")
    {
        return Err(ProxyError::InvalidRequest);
    }
    let mut headers = HashMap::new();
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(ProxyError::InvalidRequest)?;
        set_header_case_insensitive(&mut headers, name.trim(), value.trim().to_owned());
    }
    let payload = &data[split + 4..];
    Ok(ProxyRequest {
        method: method.to_owned(),
        url: url.to_owned(),
        protocol_version: protocol_version.to_owned(),
        headers,
        body: (!payload.is_empty()).then(|| payload.to_vec()),
    })
}

pub fn apply_rule_action_impl(
    mut request: ProxyRequest,
    action: RuleAction,
) -> Result<Vec<u8>, ProxyError> {
    match action {
        RuleAction::Host { value } => {
            set_header_case_insensitive(&mut request.headers, "Host", value);
        }
        RuleAction::Redirect { value } => {
            request.url = value;
        }
        RuleAction::StatusCode { .. } => {
            // Status code is applied on response, not request
        }
        RuleAction::Headers { headers } => {
            for (k, v) in headers {
                set_header_case_insensitive(&mut request.headers, &k, v);
            }
        }
        RuleAction::Body { content } => {
            let bytes = content.into_bytes();
            let len = bytes.len();
            request.body = Some(bytes);
            remove_header_case_insensitive(&mut request.headers, "Transfer-Encoding");
            set_header_case_insensitive(&mut request.headers, "Content-Length", len.to_string());
        }
        RuleAction::File { .. } => {
            // File serving is handled at a higher level
        }
        RuleAction::Delay { .. } => {
            // Delay is applied during forwarding
        }
        RuleAction::Speed { .. } => {
            // Speed throttling is applied during data transfer
        }
        RuleAction::Cors => {
            // CORS headers are added to response
        }
        RuleAction::Intercept => {
            // Intercept is handled at VPN level
        }
    }

    // Reconstruct HTTP request
    serialize_request(request)
}

pub fn serialize_request(request: ProxyRequest) -> Result<Vec<u8>, ProxyError> {
    let mut result = format!(
        "{} {} {}\r\n",
        request.method, request.url, request.protocol_version
    );

    // Add headers
    for (key, value) in &request.headers {
        result.push_str(&format!("{}: {}\r\n", key, value));
    }

    result.push_str("\r\n");

    let mut bytes = result.into_bytes();
    if let Some(body) = request.body {
        bytes.extend_from_slice(&body);
    }

    Ok(bytes)
}

pub fn create_response(
    status: u16,
    headers: HashMap<String, String>,
    body: Option<Vec<u8>>,
) -> Vec<u8> {
    let status_text = match status {
        200 => "OK",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Unknown",
    };

    let mut response = format!("HTTP/1.1 {} {}\r\n", status, status_text);

    // Update Content-Length case-insensitively and clear stale Transfer-Encoding
    let mut headers = headers;
    remove_header_case_insensitive(&mut headers, "Transfer-Encoding");
    let body_len = body.as_ref().map_or(0, Vec::len);
    set_header_case_insensitive(&mut headers, "Content-Length", body_len.to_string());

    for (key, value) in headers {
        response.push_str(&format!("{}: {}\r\n", key, value));
    }

    response.push_str("\r\n");

    let mut bytes = response.into_bytes();
    if let Some(body) = body {
        bytes.extend_from_slice(&body);
    }

    bytes
}

pub fn parse_http_method(method: &str) -> Option<Method> {
    match method.to_uppercase().as_str() {
        "GET" => Some(Method::GET),
        "POST" => Some(Method::POST),
        "PUT" => Some(Method::PUT),
        "DELETE" => Some(Method::DELETE),
        "HEAD" => Some(Method::HEAD),
        "OPTIONS" => Some(Method::OPTIONS),
        "PATCH" => Some(Method::PATCH),
        "CONNECT" => Some(Method::CONNECT),
        "TRACE" => Some(Method::TRACE),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_simple_get_request() {
        let request = b"GET /api/users HTTP/1.1\r\nHost: example.com\r\n\r\n";
        let parsed = parse_request_impl(request).unwrap();

        assert_eq!(parsed.method, "GET");
        assert_eq!(parsed.url, "/api/users");
        assert_eq!(parsed.protocol_version, "HTTP/1.1");
        assert_eq!(parsed.headers.get("Host").unwrap(), "example.com");
        assert!(parsed.body.is_none());
    }

    #[test]
    fn test_parse_post_with_body() {
        let request = b"POST /api/users HTTP/1.1\r\nHost: example.com\r\nContent-Length: 15\r\n\r\n{\"name\":\"test\"}";
        let parsed = parse_request_impl(request).unwrap();

        assert_eq!(parsed.method, "POST");
        assert!(parsed.body.is_some());
        assert_eq!(parsed.body.unwrap(), b"{\"name\":\"test\"}");
    }

    #[test]
    fn test_serialize_request() {
        let request = ProxyRequest {
            method: "GET".to_string(),
            url: "/test".to_string(),
            protocol_version: "HTTP/1.1".to_string(),
            headers: {
                let mut h = HashMap::new();
                h.insert("Host".to_string(), "example.com".to_string());
                h
            },
            body: None,
        };

        let serialized = serialize_request(request).unwrap();
        let result = String::from_utf8_lossy(&serialized);

        assert!(result.contains("GET /test HTTP/1.1"));
        assert!(result.contains("Host: example.com"));
    }

    #[test]
    fn test_create_response() {
        let headers = {
            let mut h = HashMap::new();
            h.insert("Content-Type".to_string(), "text/plain".to_string());
            h
        };

        let body = Some(b"Hello, World!".to_vec());
        let response = create_response(200, headers, body);
        let result = String::from_utf8_lossy(&response);

        assert!(result.contains("HTTP/1.1 200 OK"));
        assert!(result.contains("Content-Type: text/plain"));
        assert!(result.contains("Content-Length: 13"));
        assert!(result.contains("Hello, World!"));
    }

    #[test]
    fn binary_and_truncated_requests() {
        assert!(parse_request_impl(b"POST / HTTP/1.1\r\n").is_err());
        let request = parse_request_impl(b"POST / HTTP/1.1\r\n\r\n\xff\0\r\n").unwrap();
        assert_eq!(request.body.unwrap(), b"\xff\0\r\n");
    }

    #[test]
    fn test_case_insensitive_header_updates_and_stale_transfer_encoding_removal() {
        let raw = b"POST /api HTTP/1.1\r\nhost: old.example.com\r\ncontent-length: 3\r\ntransfer-encoding: chunked\r\n\r\nabc";
        let req = parse_request_impl(raw).unwrap();

        let host_updated = apply_rule_action_impl(
            req.clone(),
            RuleAction::Host {
                value: "new.example.com".to_string(),
            },
        )
        .unwrap();
        let reparsed_host = parse_request_impl(&host_updated).unwrap();
        let host_keys: Vec<_> = reparsed_host
            .headers
            .keys()
            .filter(|k| k.eq_ignore_ascii_case("host"))
            .collect();
        assert_eq!(host_keys.len(), 1);
        assert_eq!(reparsed_host.headers.get("Host").unwrap(), "new.example.com");

        let body_updated = apply_rule_action_impl(
            req,
            RuleAction::Body {
                content: "hello world".to_string(),
            },
        )
        .unwrap();
        let reparsed_body = parse_request_impl(&body_updated).unwrap();
        let cl_keys: Vec<_> = reparsed_body
            .headers
            .keys()
            .filter(|k| k.eq_ignore_ascii_case("content-length"))
            .collect();
        assert_eq!(cl_keys.len(), 1);
        assert_eq!(reparsed_body.headers.get("Content-Length").unwrap(), "11");
        assert!(!reparsed_body
            .headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case("transfer-encoding")));
        assert_eq!(reparsed_body.body.unwrap(), b"hello world");
    }
}
