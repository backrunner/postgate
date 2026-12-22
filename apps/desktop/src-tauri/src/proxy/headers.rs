//! Multi-value-preserving header helpers.
//!
//! The rest of the proxy pipeline happily flattens `HeaderMap` into
//! `HashMap<String, String>` because rule matching / template resolution /
//! UI display only care about a single string per name. That's fine for
//! inspection — but if we then rebuild the *forwarded* request (or the
//! response sent back to the client) from that flat map we silently collapse
//! every multi-value header into one entry.
//!
//! In practice this destroys:
//! * HTTP/2 `cookie` headers — browsers split cookies into one frame per
//!   crumble per RFC 7540 §8.1.2.5. A `HashMap` keeps only the last one, so
//!   the upstream sees ~1/N of the cookie jar and treats the user as logged
//!   out.
//! * `Set-Cookie` from the upstream — servers very commonly emit several
//!   `Set-Cookie` headers in one response; collapsing them drops all but
//!   one, which is why users reported cookies "vanishing" when browsing
//!   through the proxy.
//! * Any other legitimately-repeated header (`Via`, `Warning`, `Link`,
//!   `WWW-Authenticate`, custom CORS echoes, etc.).
//!
//! The fix here is narrow: keep the flat `HashMap` path for rule plumbing,
//! but rebuild the outgoing `HeaderMap` starting from the original upstream
//! `HeaderMap` and only overlaying what the rules actually touched. Any name
//! the rules did not mention passes through with its full multi-value
//! fidelity intact.

use crate::rules::ResponseModification;
use bytes::Bytes;
use hyper::header::{HeaderMap, HeaderName, HeaderValue};
use std::collections::{HashMap, HashSet};

/// Flatten a `HeaderMap` into the `HashMap<String, String>` the rest of the
/// pipeline expects. This is lossy by design — it's consumed by rule
/// matching, template resolution, UI payloads and persistence, where a
/// single representative value is enough.
///
/// Multi-value folding:
/// * `cookie` joins with `"; "` to produce a syntactically valid RFC 6265
///   cookie string (browsers over HTTP/2 send one crumble per header).
/// * `set-cookie` joins with a newline, the only separator that cannot occur
///   inside a cookie. [`append_flat_header`] splits it again.
/// * Everything else joins with `", "` (the general list-form per RFC 7230).
pub fn headermap_to_flat(headers: &HeaderMap) -> HashMap<String, String> {
    let mut out: HashMap<String, String> = HashMap::with_capacity(headers.len());
    for (name, value) in headers.iter() {
        // `http::HeaderName::as_str()` is guaranteed lowercase ASCII.
        let key = name.as_str();
        let val = String::from_utf8_lossy(value.as_bytes());
        if let Some(existing) = out.get_mut(key) {
            match key {
                "cookie" => {
                    existing.push_str("; ");
                }
                "set-cookie" => existing.push('\n'),
                _ => existing.push_str(", "),
            }
            existing.push_str(&val);
        } else {
            out.insert(key.to_owned(), val.into_owned());
        }
    }
    out
}

/// Replace the header `name` with a value from a flat header map. Non-ASCII text
/// is sent as UTF-8, and `set-cookie` is split into one header per cookie.
pub fn append_flat_header(headers: &mut HeaderMap, name: &str, value: &str) {
    let Ok(name) = HeaderName::from_bytes(name.to_ascii_lowercase().as_bytes()) else {
        return;
    };
    let values = if name == hyper::header::SET_COOKIE {
        value.split('\n').collect()
    } else {
        vec![value]
    };
    headers.remove(&name);
    for value in values {
        if let Ok(value) = HeaderValue::from_bytes(value.as_bytes()) {
            headers.append(name.clone(), value);
        }
    }
}

/// HTTP/2 and HTTP/3 clients may split `cookie` across several header fields
/// (RFC 9113 §8.2.3, RFC 9114 §4.2.1); HTTP/1.1 servers expect a single one.
pub fn merge_cookie_headers(headers: &mut HeaderMap) {
    let cookies: Vec<&[u8]> = headers
        .get_all("cookie")
        .iter()
        .map(HeaderValue::as_bytes)
        .filter(|cookie| !cookie.is_empty())
        .collect();
    if cookies.len() > 1 {
        if let Ok(merged) = HeaderValue::from_bytes(&cookies.join(&b"; "[..])) {
            headers.insert(hyper::header::COOKIE, merged);
        }
    }
}

/// Hop-by-hop request headers we never forward upstream.
///
/// Note: `te` is handled separately via [`sanitize_request_te_in_place`] so
/// `TE: trailers` (permitted by RFC 9113 §8.2.2 and required by gRPC over
/// HTTP/2) survives while non-`trailers` hop-by-hop encodings are stripped.
#[inline]
fn is_hop_by_hop_request_header(name: &str) -> bool {
    matches!(
        name,
        "connection"
            | "keep-alive"
            | "proxy-connection"
            | "transfer-encoding"
            | "upgrade"
            | "host"
            | "trailer"
            | "proxy-authenticate"
            | "proxy-authorization"
    )
}

const HOP_BY_HOP_REQUEST_HEADERS: [&str; 9] = [
    "connection",
    "keep-alive",
    "proxy-connection",
    "transfer-encoding",
    "upgrade",
    "host",
    "trailer",
    "proxy-authenticate",
    "proxy-authorization",
];

/// Extract custom hop-by-hop header names nominated inside `Connection: a, b`
/// (RFC 9110 §7.6.1). Allocates nothing in the 99.9% case where `Connection`
/// is absent or only lists standard tokens (`keep-alive`, `close`, `upgrade`).
fn collect_connection_nominated_headers(headers: &HeaderMap) -> Option<HashSet<String>> {
    let mut set: Option<HashSet<String>> = None;
    for val in headers.get_all("connection") {
        let Ok(raw) = val.to_str() else {
            continue;
        };
        for token in raw.split(',') {
            let t = token.trim();
            if t.is_empty()
                || t.eq_ignore_ascii_case("keep-alive")
                || t.eq_ignore_ascii_case("close")
                || t.eq_ignore_ascii_case("upgrade")
            {
                continue;
            }
            set.get_or_insert_with(HashSet::new)
                .insert(t.to_ascii_lowercase());
        }
    }
    set
}

/// Normalize `TE` on outgoing requests: keep `te: trailers` (normalized to
/// lowercase ASCII so `h2`'s byte-exact check accepts it) if any `TE` token is
/// `"trailers"`, and drop all other `TE` values.
fn sanitize_request_te_in_place(headers: &mut HeaderMap) {
    if !headers.contains_key("te") {
        return;
    }
    let has_trailers = headers.get_all("te").iter().any(|val| {
        val.to_str()
            .map(|raw| {
                raw.split(',')
                    .any(|tok| tok.trim().eq_ignore_ascii_case("trailers"))
            })
            .unwrap_or(false)
    });
    headers.remove("te");
    if has_trailers {
        headers.insert(
            HeaderName::from_static("te"),
            HeaderValue::from_static("trailers"),
        );
    }
}

/// Fast zero-rule path: remove hop-by-hop headers (including custom headers
/// listed in `Connection`) in place and normalize `TE: trailers`.
pub fn strip_hop_by_hop_request_headers(headers: &mut HeaderMap) {
    if let Some(nominated) = collect_connection_nominated_headers(headers) {
        for name in nominated {
            if let Ok(hn) = HeaderName::from_bytes(name.as_bytes()) {
                headers.remove(hn);
            }
        }
    }
    for name in HOP_BY_HOP_REQUEST_HEADERS {
        headers.remove(name);
    }
    sanitize_request_te_in_place(headers);
}

/// Fast HTTP/2 response/trailer path: drop forbidden hop-by-hop headers and
/// normalize valid `TE: trailers` to lowercase ASCII (since `h2` performs a
/// case-sensitive `te != "trailers"` check that rejects `TE: Trailers`).
pub fn strip_h2_forbidden_headers_in_place(headers: &mut HeaderMap) {
    if let Some(nominated) = collect_connection_nominated_headers(headers) {
        for name in nominated {
            if let Ok(hn) = HeaderName::from_bytes(name.as_bytes()) {
                headers.remove(hn);
            }
        }
    }
    for name in [
        "connection",
        "keep-alive",
        "proxy-connection",
        "transfer-encoding",
        "upgrade",
        "host",
    ] {
        headers.remove(name);
    }
    if headers.contains_key("te") {
        let all_trailers = headers.get_all("te").iter().all(|te| {
            te.to_str()
                .map(|s| s.trim().eq_ignore_ascii_case("trailers"))
                .unwrap_or(false)
        });
        headers.remove("te");
        if all_trailers {
            headers.insert(
                HeaderName::from_static("te"),
                HeaderValue::from_static("trailers"),
            );
        }
    }
}

/// Fast `Bytes` equality check: O(1) pointer + length check before falling back
/// to byte-by-byte comparison. Avoids multi-MB `memcmp` when unmodified bodies
/// share the same underlying `Bytes` buffer.
#[inline]
pub fn bytes_equal_fast(a: &Bytes, b: &Bytes) -> bool {
    (a.len() == b.len() && a.as_ptr() == b.as_ptr()) || a == b
}

/// Build the outgoing request `HeaderMap` for the upstream call.
///
/// Starts from the *original* client `HeaderMap` so every multi-value header
/// (cookies over h2, repeated `Via`, etc.) is preserved byte-for-byte. We
/// then layer the rule modifications on top:
///
/// 1. Drop `headers_to_remove` entries.
/// 2. For every key in `modified_flat` whose value differs from
///    `original_flat` *or* whose key isn't present in `original_flat`,
///    replace all existing values with the modified single value. This
///    matches whistle's semantics where `reqHeaders://` / `reqCookies://` /
///    `auth://` overwrite the header.
/// 3. Strip hop-by-hop headers that would confuse pooled h1/h2 connections.
///
/// Keys the rules never touched pass through untouched. The client's `Host` is
/// dropped, so that the target URL decides, unless `host` says otherwise.
pub fn build_forward_request_headers(
    original: &HeaderMap,
    original_flat: &HashMap<String, String>,
    modified_flat: &HashMap<String, String>,
    headers_to_remove: &[String],
    host: Option<&str>,
) -> HeaderMap {
    let mut out = HeaderMap::with_capacity(original.len() + 1);

    // 1. Start from the original multi-value map, minus removed / hop-by-hop.
    let removed: Option<HashSet<String>> = if headers_to_remove.is_empty() {
        None
    } else {
        Some(
            headers_to_remove
                .iter()
                .map(|s| s.to_ascii_lowercase())
                .collect(),
        )
    };

    let nominated = collect_connection_nominated_headers(original);

    for (name, value) in original.iter() {
        // `HeaderName::as_str()` is guaranteed lowercase ASCII.
        let key = name.as_str();
        if removed.as_ref().is_some_and(|set| set.contains(key)) {
            continue;
        }
        if is_hop_by_hop_request_header(key)
            || nominated.as_ref().is_some_and(|set| set.contains(key))
        {
            continue;
        }
        // If the rules explicitly modified this header we'll overwrite it
        // below; skip here so the multi-value doesn't leak in as leftovers.
        if let Some(mod_val) = modified_flat.get(key) {
            let orig_val = original_flat.get(key).map(String::as_str).unwrap_or("");
            if mod_val.as_str() != orig_val {
                continue;
            }
        }
        out.append(name.clone(), value.clone());
    }

    // 2. Overlay rule-modified headers. A header is "modified" if:
    //    * its key isn't in original_flat (new header added by rule), OR
    //    * its value differs from original_flat's value (rule changed it).
    for (k, v) in modified_flat {
        let k_lower: std::borrow::Cow<'_, str> = if k.bytes().any(|b| b.is_ascii_uppercase()) {
            std::borrow::Cow::Owned(k.to_ascii_lowercase())
        } else {
            std::borrow::Cow::Borrowed(k.as_str())
        };
        let key = k_lower.as_ref();
        if removed.as_ref().is_some_and(|set| set.contains(key)) {
            continue;
        }
        if is_hop_by_hop_request_header(key)
            || nominated.as_ref().is_some_and(|set| set.contains(key))
        {
            continue;
        }
        if key.starts_with(':') {
            // Pseudo-headers like :method land here after h2 normalization;
            // never forward them as real HTTP headers.
            continue;
        }
        match original_flat.get(key) {
            Some(orig) if orig == v => continue,
            _ => {}
        }
        append_flat_header(&mut out, key, v);
    }

    if let Some(host) = host {
        append_flat_header(&mut out, "host", host);
    }

    sanitize_request_te_in_place(&mut out);
    out
}

/// Keep request entity headers consistent with the bytes we will actually
/// forward upstream. Body rewrite rules run before the forwarding `HeaderMap`
/// is built, so stale `Content-Length` / `Content-Encoding` from the client
/// must be fixed here.
pub fn sync_request_body_headers(
    headers: &mut HashMap<String, String>,
    original_body: &Bytes,
    final_body: &Bytes,
) {
    let body_changed = !bytes_equal_fast(original_body, final_body);
    if body_changed {
        headers.remove("content-encoding");
        headers.remove("transfer-encoding");
    }

    if body_changed || headers.contains_key("content-length") || !final_body.is_empty() {
        headers.insert("content-length".to_string(), final_body.len().to_string());
    }
}

/// Build the outgoing response `HeaderMap` sent back to the client.
///
/// Mirrors [`build_forward_request_headers`] but for the response path and
/// with two extra responsibilities:
///
/// * `resCookies://` — append each generated `Set-Cookie` as its **own**
///   header entry (multi-value), never concatenated.
/// * Body-was-replaced hygiene — when the buffering path rewrites the body
///   we strip stale `Content-Encoding` / `Transfer-Encoding` and set a fresh
///   `Content-Length`, otherwise browsers trip on length/encoding mismatch.
///
/// `new_body_len` is `Some(n)` in the buffering path and `None` when
/// streaming through the upstream body unmodified.
pub fn build_forward_response_headers(
    original: &HeaderMap,
    original_flat: &HashMap<String, String>,
    modification: &ResponseModification,
    new_body_len: Option<usize>,
) -> HeaderMap {
    let mut out = HeaderMap::with_capacity(original.len() + modification.cookies.len());

    let removed: Option<HashSet<String>> = if modification.headers_to_remove.is_empty() {
        None
    } else {
        Some(
            modification
                .headers_to_remove
                .iter()
                .map(|s| s.to_ascii_lowercase())
                .collect(),
        )
    };

    // 1. Passthrough untouched headers from the upstream response with full
    //    multi-value fidelity (critical for Set-Cookie).
    for (name, value) in original.iter() {
        // `HeaderName::as_str()` is guaranteed lowercase ASCII.
        let key = name.as_str();
        if removed.as_ref().is_some_and(|set| set.contains(key)) {
            continue;
        }
        // Skip keys we're about to overwrite below so the leftover
        // upstream values don't linger.
        let will_overwrite = match (original_flat.get(key), modification.headers.get(key)) {
            (Some(o), Some(m)) if o != m => true,
            (None, Some(_)) => true,
            _ => false,
        };
        if will_overwrite {
            continue;
        }
        out.append(name.clone(), value.clone());
    }

    // 2. Overlay rule-modified response headers (status-code / cookies are
    //    handled separately). These are the keys the applicator actually
    //    touched — set(), append(), or remove()d earlier.
    for (k, v) in &modification.headers {
        let k_lower: std::borrow::Cow<'_, str> = if k.bytes().any(|b| b.is_ascii_uppercase()) {
            std::borrow::Cow::Owned(k.to_ascii_lowercase())
        } else {
            std::borrow::Cow::Borrowed(k.as_str())
        };
        let key = k_lower.as_ref();
        if removed.as_ref().is_some_and(|set| set.contains(key)) {
            continue;
        }
        match original_flat.get(key) {
            Some(orig) if orig == v => continue,
            _ => {}
        }
        append_flat_header(&mut out, key, v);
    }

    // 3. Append `resCookies://` Set-Cookie entries as their own header lines
    //    so the client sees N distinct `Set-Cookie` headers, not one joined
    //    string.
    if !modification.cookies.is_empty() {
        let name = HeaderName::from_static("set-cookie");
        for cookie in &modification.cookies {
            if let Ok(value) = HeaderValue::from_bytes(cookie.as_bytes()) {
                out.append(name.clone(), value);
            }
        }
    }

    // 4. Body-was-replaced hygiene: whenever the body was rewritten or
    //    decompressed (`new_body_len` is `Some`), strip stale encoding/framing
    //    headers unconditionally — even if the replacement plaintext happens
    //    to match the compressed upstream `Content-Length` byte-for-byte.
    if let Some(len) = new_body_len {
        out.remove("content-encoding");
        out.remove("transfer-encoding");
        out.remove("content-length");
        if let Ok(val) = HeaderValue::from_str(&len.to_string()) {
            out.insert(HeaderName::from_static("content-length"), val);
        }
    }

    out
}

/// Convert a flat `HashMap<String, String>` into a `HeaderMap`, used by the
/// short-circuit / plugin / error paths where the response was authored as a
/// flat map to begin with.
pub fn flat_to_headermap(flat: &HashMap<String, String>) -> HeaderMap {
    let mut out = HeaderMap::with_capacity(flat.len());
    for (k, v) in flat {
        append_flat_header(&mut out, k, v);
    }
    out
}

/// Move an owned `HeaderMap` onto a `hyper::http::response::Builder` with zero
/// per-header cloning when the builder's header map is still empty.
pub fn apply_owned_headers_to_response_builder(
    mut builder: hyper::http::response::Builder,
    headers: HeaderMap,
) -> hyper::http::response::Builder {
    if let Some(target) = builder.headers_mut() {
        if target.is_empty() {
            *target = headers;
        } else {
            for (name, value) in headers {
                if let Some(name) = name {
                    target.append(name, value);
                }
            }
        }
    }
    builder
}

/// Apply a `HeaderMap` to a `hyper::http::response::Builder`, short-circuit
/// callers use this via a builder extension. The builder has an internal
/// `HeaderMap` we can mutate directly.
pub fn apply_headers_to_response_builder(
    builder: hyper::http::response::Builder,
    headers: &HeaderMap,
) -> hyper::http::response::Builder {
    let mut builder = builder;
    if let Some(target) = builder.headers_mut() {
        for (name, value) in headers.iter() {
            target.append(name.clone(), value.clone());
        }
    }
    builder
}

/// HTTP/2-safe version of [`apply_headers_to_response_builder`]: drops
/// h2-forbidden hop-by-hop headers and sanitizes the `TE` header, since h2
/// will reset the stream if it sees any of these.
pub fn apply_headers_to_response_builder_h2(
    builder: hyper::http::response::Builder,
    headers: &HeaderMap,
) -> hyper::http::response::Builder {
    let mut builder = builder;
    if let Some(target) = builder.headers_mut() {
        for (name, value) in headers.iter() {
            // `HeaderName::as_str()` is guaranteed lowercase ASCII.
            let key = name.as_str();
            if matches!(
                key,
                "connection"
                    | "keep-alive"
                    | "proxy-connection"
                    | "transfer-encoding"
                    | "upgrade"
                    | "host"
            ) {
                continue;
            }
            if key == "te" {
                let ok = value
                    .to_str()
                    .map(|s| s.trim().eq_ignore_ascii_case("trailers"))
                    .unwrap_or(false);
                if ok {
                    target.insert(
                        HeaderName::from_static("te"),
                        HeaderValue::from_static("trailers"),
                    );
                }
                continue;
            }
            target.append(name.clone(), value.clone());
        }
    }
    builder
}

/// A no-op helper referenced in tests; keeps `Bytes` import live so cargo
/// doesn't complain when the module grows conditional usage.
#[allow(dead_code)]
fn _touch_bytes() -> Bytes {
    Bytes::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyper::header::{HeaderMap, HeaderName, HeaderValue};

    fn h(name: &str, value: &str) -> (HeaderName, HeaderValue) {
        (
            HeaderName::from_bytes(name.as_bytes()).unwrap(),
            HeaderValue::from_str(value).unwrap(),
        )
    }

    #[test]
    fn flat_joins_cookies_with_semicolon() {
        // Browsers over h2 send one cookie header per crumble.
        let mut map = HeaderMap::new();
        let (n1, v1) = h("cookie", "session=abc");
        let (n2, v2) = h("cookie", "theme=dark");
        map.append(n1, v1);
        map.append(n2, v2);

        let flat = headermap_to_flat(&map);
        assert_eq!(
            flat.get("cookie"),
            Some(&"session=abc; theme=dark".to_string())
        );
    }

    #[test]
    fn set_cookies_survive_the_flat_form() {
        let mut map = HeaderMap::new();
        for cookie in ["a=1; Path=/", "b=2; Expires=Wed, 21 Oct 2026 07:28:00 GMT"] {
            let (name, value) = h("set-cookie", cookie);
            map.append(name, value);
        }

        let flat = headermap_to_flat(&map);
        assert_eq!(
            flat["set-cookie"],
            "a=1; Path=/\nb=2; Expires=Wed, 21 Oct 2026 07:28:00 GMT"
        );
        assert_eq!(flat_to_headermap(&flat), map);
    }

    #[test]
    fn split_cookies_are_merged_and_host_is_replaced() {
        let mut map = HeaderMap::new();
        for (name, value) in [("cookie", "a=1"), ("cookie", "b=2"), ("host", "old")] {
            let (name, value) = h(name, value);
            map.append(name, value);
        }
        merge_cookie_headers(&mut map);
        assert_eq!(map.get_all("cookie").iter().count(), 1);
        assert_eq!(map["cookie"], "a=1; b=2");

        let flat = headermap_to_flat(&map);
        let out = build_forward_request_headers(&map, &flat, &flat, &[], Some("example.com"));
        assert_eq!(out["host"], "example.com");
        let out = build_forward_request_headers(&map, &flat, &flat, &[], None);
        assert!(!out.contains_key("host"));
    }

    #[test]
    fn forward_request_preserves_multi_value_cookie_when_untouched() {
        // No rule modifies cookies → both original values must survive.
        let mut orig = HeaderMap::new();
        orig.append(
            HeaderName::from_static("cookie"),
            HeaderValue::from_static("session=abc"),
        );
        orig.append(
            HeaderName::from_static("cookie"),
            HeaderValue::from_static("theme=dark"),
        );
        orig.append(
            HeaderName::from_static("user-agent"),
            HeaderValue::from_static("UA/1"),
        );

        let orig_flat = headermap_to_flat(&orig);
        // Modification is identical — no rule touched anything.
        let modified = orig_flat.clone();

        let out = build_forward_request_headers(&orig, &orig_flat, &modified, &[], None);
        let cookie_vals: Vec<&str> = out
            .get_all("cookie")
            .iter()
            .map(|v| v.to_str().unwrap_or(""))
            .collect();
        assert_eq!(cookie_vals, vec!["session=abc", "theme=dark"]);
    }

    #[test]
    fn forward_request_overwrites_when_rule_changed_header() {
        let mut orig = HeaderMap::new();
        orig.append(
            HeaderName::from_static("cookie"),
            HeaderValue::from_static("session=abc"),
        );
        orig.append(
            HeaderName::from_static("cookie"),
            HeaderValue::from_static("theme=dark"),
        );
        orig.append(
            HeaderName::from_static("user-agent"),
            HeaderValue::from_static("UA/1"),
        );

        let orig_flat = headermap_to_flat(&orig);
        let mut modified = orig_flat.clone();
        // Rule replaced user-agent.
        modified.insert("user-agent".into(), "Postgate/test".into());

        let out = build_forward_request_headers(&orig, &orig_flat, &modified, &[], None);
        assert_eq!(
            out.get("user-agent").and_then(|v| v.to_str().ok()),
            Some("Postgate/test")
        );
        // Cookies still intact.
        let cookie_count = out.get_all("cookie").iter().count();
        assert_eq!(cookie_count, 2);
    }

    #[test]
    fn forward_request_removes_explicit_headers() {
        let mut orig = HeaderMap::new();
        orig.append(
            HeaderName::from_static("authorization"),
            HeaderValue::from_static("Bearer x"),
        );
        orig.append(
            HeaderName::from_static("cookie"),
            HeaderValue::from_static("session=abc"),
        );

        let orig_flat = headermap_to_flat(&orig);
        let modified = orig_flat.clone();
        let removed = vec!["authorization".to_string()];

        let out = build_forward_request_headers(&orig, &orig_flat, &modified, &removed, None);
        assert!(out.get("authorization").is_none());
        assert!(out.get("cookie").is_some());
    }

    #[test]
    fn forward_request_strips_hop_by_hop() {
        let mut orig = HeaderMap::new();
        orig.append(
            HeaderName::from_static("connection"),
            HeaderValue::from_static("keep-alive"),
        );
        orig.append(
            HeaderName::from_static("keep-alive"),
            HeaderValue::from_static("timeout=5"),
        );
        orig.append(
            HeaderName::from_static("host"),
            HeaderValue::from_static("example.com"),
        );
        orig.append(
            HeaderName::from_static("accept"),
            HeaderValue::from_static("*/*"),
        );

        let orig_flat = headermap_to_flat(&orig);
        let modified = orig_flat.clone();

        let out = build_forward_request_headers(&orig, &orig_flat, &modified, &[], None);
        assert!(out.get("connection").is_none());
        assert!(out.get("keep-alive").is_none());
        assert!(out.get("host").is_none());
        assert_eq!(out.get("accept").and_then(|v| v.to_str().ok()), Some("*/*"));
    }

    #[test]
    fn forward_response_preserves_multiple_set_cookie() {
        let mut orig = HeaderMap::new();
        orig.append(
            HeaderName::from_static("set-cookie"),
            HeaderValue::from_static("a=1; Path=/"),
        );
        orig.append(
            HeaderName::from_static("set-cookie"),
            HeaderValue::from_static("b=2; Path=/"),
        );
        orig.append(
            HeaderName::from_static("content-type"),
            HeaderValue::from_static("text/html"),
        );

        let orig_flat = headermap_to_flat(&orig);
        let modification = ResponseModification {
            headers: orig_flat.clone(),
            ..Default::default()
        };

        let out = build_forward_response_headers(&orig, &orig_flat, &modification, None);
        let set_cookies: Vec<&str> = out
            .get_all("set-cookie")
            .iter()
            .map(|v| v.to_str().unwrap_or(""))
            .collect();
        assert_eq!(set_cookies, vec!["a=1; Path=/", "b=2; Path=/"]);
    }

    #[test]
    fn forward_response_appends_rescookies_as_separate_headers() {
        let mut orig = HeaderMap::new();
        orig.append(
            HeaderName::from_static("set-cookie"),
            HeaderValue::from_static("a=1"),
        );

        let orig_flat = headermap_to_flat(&orig);
        let modification = ResponseModification {
            headers: orig_flat.clone(),
            cookies: vec!["b=2; Path=/".into(), "c=3; Secure".into()],
            ..Default::default()
        };

        let out = build_forward_response_headers(&orig, &orig_flat, &modification, None);
        let set_cookies: Vec<&str> = out
            .get_all("set-cookie")
            .iter()
            .map(|v| v.to_str().unwrap_or(""))
            .collect();
        // Original + two appended.
        assert_eq!(set_cookies.len(), 3);
        assert!(set_cookies.contains(&"a=1"));
        assert!(set_cookies.contains(&"b=2; Path=/"));
        assert!(set_cookies.contains(&"c=3; Secure"));
    }

    #[test]
    fn forward_response_strips_stale_length_when_body_replaced() {
        let mut orig = HeaderMap::new();
        orig.append(
            HeaderName::from_static("content-length"),
            HeaderValue::from_static("123"),
        );
        orig.append(
            HeaderName::from_static("content-encoding"),
            HeaderValue::from_static("gzip"),
        );
        orig.append(
            HeaderName::from_static("content-type"),
            HeaderValue::from_static("text/plain"),
        );

        let orig_flat = headermap_to_flat(&orig);
        let modification = ResponseModification {
            headers: orig_flat.clone(),
            ..Default::default()
        };

        let out = build_forward_response_headers(&orig, &orig_flat, &modification, Some(42));
        assert_eq!(
            out.get("content-length").and_then(|v| v.to_str().ok()),
            Some("42")
        );
        assert!(out.get("content-encoding").is_none());

        // Equal-length plaintext replacement must STILL strip Content-Encoding!
        let out_same_len =
            build_forward_response_headers(&orig, &orig_flat, &modification, Some(123));
        assert_eq!(
            out_same_len.get("content-length").and_then(|v| v.to_str().ok()),
            Some("123")
        );
        assert!(out_same_len.get("content-encoding").is_none());
    }

    #[test]
    fn forward_response_removes_explicit_headers() {
        let mut orig = HeaderMap::new();
        orig.append(
            HeaderName::from_static("x-powered-by"),
            HeaderValue::from_static("magic"),
        );
        orig.append(
            HeaderName::from_static("content-type"),
            HeaderValue::from_static("text/plain"),
        );

        let orig_flat = headermap_to_flat(&orig);
        let modification = ResponseModification {
            headers: orig_flat.clone(),
            headers_to_remove: vec!["x-powered-by".into()],
            ..Default::default()
        };

        let out = build_forward_response_headers(&orig, &orig_flat, &modification, None);
        assert!(out.get("x-powered-by").is_none());
        assert!(out.get("content-type").is_some());
    }

    #[test]
    fn strip_hop_by_hop_and_h2_forbidden_in_place() {
        let mut req = HeaderMap::new();
        req.insert(
            HeaderName::from_static("connection"),
            HeaderValue::from_static("keep-alive"),
        );
        req.insert(
            HeaderName::from_static("host"),
            HeaderValue::from_static("example.com"),
        );
        req.insert(
            HeaderName::from_static("accept"),
            HeaderValue::from_static("*/*"),
        );
        strip_hop_by_hop_request_headers(&mut req);
        assert!(req.get("connection").is_none());
        assert!(req.get("host").is_none());
        assert_eq!(req.get("accept").and_then(|v| v.to_str().ok()), Some("*/*"));

        let mut resp = HeaderMap::new();
        resp.insert(
            HeaderName::from_static("transfer-encoding"),
            HeaderValue::from_static("chunked"),
        );
        resp.insert(
            HeaderName::from_static("te"),
            HeaderValue::from_static("gzip"),
        );
        resp.insert(
            HeaderName::from_static("content-type"),
            HeaderValue::from_static("application/json"),
        );
        strip_h2_forbidden_headers_in_place(&mut resp);
        assert!(resp.get("transfer-encoding").is_none());
        assert!(resp.get("te").is_none());
        assert_eq!(
            resp.get("content-type").and_then(|v| v.to_str().ok()),
            Some("application/json")
        );
    }

    #[test]
    fn preserves_and_normalizes_te_trailers_and_connection_nominated_headers() {
        let mut req = HeaderMap::new();
        req.insert(
            HeaderName::from_static("connection"),
            HeaderValue::from_static("keep-alive, X-Custom-Hop"),
        );
        req.insert(
            HeaderName::from_static("x-custom-hop"),
            HeaderValue::from_static("secret-hop"),
        );
        req.insert(
            HeaderName::from_static("te"),
            HeaderValue::from_static("gzip, Trailers"),
        );
        strip_hop_by_hop_request_headers(&mut req);
        assert!(req.get("connection").is_none());
        assert!(req.get("x-custom-hop").is_none());
        assert_eq!(
            req.get("te").and_then(|v| v.to_str().ok()),
            Some("trailers"),
            "gRPC te: trailers must be preserved and lowercased"
        );

        let mut h2_resp = HeaderMap::new();
        h2_resp.insert(
            HeaderName::from_static("te"),
            HeaderValue::from_static("Trailers"),
        );
        strip_h2_forbidden_headers_in_place(&mut h2_resp);
        assert_eq!(
            h2_resp.get("te").and_then(|v| v.to_str().ok()),
            Some("trailers")
        );

        let mut h2_multi_te = HeaderMap::new();
        h2_multi_te.append(
            HeaderName::from_static("te"),
            HeaderValue::from_static("trailers"),
        );
        h2_multi_te.append(
            HeaderName::from_static("te"),
            HeaderValue::from_static("gzip"),
        );
        strip_h2_forbidden_headers_in_place(&mut h2_multi_te);
        assert!(h2_multi_te.get("te").is_none());
    }
}
