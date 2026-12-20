use std::ffi::{CStr, CString};
use std::net::IpAddr;
use std::os::raw::c_char;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;

use crate::packet::{
    build_ip_packet, build_tcp_packet, build_tcp_packet_with_ips, parse_ip_packet,
    parse_tcp_packet, TCPFlags, TCPPacket,
};
use crate::{match_rule, parse_request, Rule};

#[cfg(feature = "certificate-lab")]
pub mod certificate {
    use super::*;
    use crate::{generate_certificate, ProxyError};

    #[repr(C)]
    pub struct CCACertificate {
        pub certificate_pem: *const c_char,
        pub private_key_pem: *const c_char,
        pub common_name: *const c_char,
        pub expires_at: i64,
    }

    #[repr(C)]
    pub struct CertificateResult {
        pub cert: CCACertificate,
        pub error: u32,
        pub success: bool,
    }

    fn failed_result(error: ProxyError) -> CertificateResult {
        CertificateResult {
            cert: CCACertificate {
                certificate_pem: ptr::null(),
                private_key_pem: ptr::null(),
                common_name: ptr::null(),
                expires_at: 0,
            },
            error: error as u32,
            success: false,
        }
    }

    /// # Safety
    /// Non-null arguments must point to valid NUL-terminated strings for the duration of the call.
    #[no_mangle]
    pub unsafe extern "C" fn postgate_generate_certificate(
        common_name: *const c_char,
    ) -> CertificateResult {
        catch_unwind(AssertUnwindSafe(|| {
            if common_name.is_null() {
                return failed_result(ProxyError::InvalidRequest);
            }

            let c_str = unsafe { CStr::from_ptr(common_name) };
            let Ok(name) = c_str.to_str().map(str::to_owned) else {
                return failed_result(ProxyError::InvalidRequest);
            };

            match generate_certificate(name) {
                Ok(cert) => {
                    let Ok(cert_pem) = CString::new(cert.certificate_pem) else {
                        return failed_result(ProxyError::CertificateGenerationFailed);
                    };
                    let Ok(key_pem) = CString::new(cert.private_key_pem) else {
                        return failed_result(ProxyError::CertificateGenerationFailed);
                    };
                    let Ok(cn) = CString::new(cert.common_name) else {
                        return failed_result(ProxyError::CertificateGenerationFailed);
                    };

                    CertificateResult {
                        cert: CCACertificate {
                            certificate_pem: cert_pem.into_raw(),
                            private_key_pem: key_pem.into_raw(),
                            common_name: cn.into_raw(),
                            expires_at: cert.expires_at,
                        },
                        error: 0,
                        success: true,
                    }
                }
                Err(e) => failed_result(e),
            }
        }))
        .unwrap_or_else(|_| failed_result(ProxyError::CertificateGenerationFailed))
    }

    /// # Safety
    /// The pointer must be null or a live result of `postgate_generate_certificate`.
    #[no_mangle]
    pub unsafe extern "C" fn postgate_free_certificate(cert: *mut CCACertificate) {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            if cert.is_null() {
                return;
            }

            unsafe {
                let cert = &mut *cert;
                let cert_pem = std::mem::replace(&mut cert.certificate_pem, ptr::null());
                if !cert_pem.is_null() {
                    let _ = CString::from_raw(cert_pem as *mut c_char);
                }
                let key_pem = std::mem::replace(&mut cert.private_key_pem, ptr::null());
                if !key_pem.is_null() {
                    let _ = CString::from_raw(key_pem as *mut c_char);
                }
                let cn = std::mem::replace(&mut cert.common_name, ptr::null());
                if !cn.is_null() {
                    let _ = CString::from_raw(cn as *mut c_char);
                }
            }
        }));
    }
}

#[repr(C)]
pub struct CByteBuffer {
    pub data: *mut u8,
    pub len: usize,
}

fn into_c_byte_buffer(bytes: Vec<u8>) -> *mut CByteBuffer {
    if bytes.is_empty() {
        return ptr::null_mut();
    }
    let len = bytes.len();
    let data = Box::into_raw(bytes.into_boxed_slice()).cast::<u8>();
    Box::into_raw(Box::new(CByteBuffer { data, len }))
}

/// # Safety
/// The pointer must be null or a live result of `postgate_build_ip_packet` / `postgate_build_tcp_packet`.
/// Free it at most once.
#[no_mangle]
pub unsafe extern "C" fn postgate_free_byte_buffer(buffer: *mut CByteBuffer) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if buffer.is_null() {
            return;
        }
        unsafe {
            let buffer = Box::from_raw(buffer);
            if !buffer.data.is_null() && buffer.len > 0 {
                let _ = Box::from_raw(ptr::slice_from_raw_parts_mut(buffer.data, buffer.len));
            }
        }
    }));
}

#[repr(C)]
pub struct CIPPacket {
    pub version: u8,
    pub protocol: u8,
    pub source_ip: *const c_char,
    pub dest_ip: *const c_char,
    pub payload: *const u8,
    pub payload_len: usize,
}

/// # Safety
/// Non-null data must be readable for len bytes for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn postgate_parse_ip_packet(data: *const u8, len: usize) -> *mut CIPPacket {
    catch_unwind(AssertUnwindSafe(|| {
        if data.is_null() || len == 0 {
            return ptr::null_mut();
        }

        let slice = unsafe { std::slice::from_raw_parts(data, len) };
        let Some(packet) = parse_ip_packet(slice) else {
            return ptr::null_mut();
        };

        let Ok(source_ip) = CString::new(packet.source_ip.to_string()) else {
            return ptr::null_mut();
        };
        let Ok(dest_ip) = CString::new(packet.dest_ip.to_string()) else {
            return ptr::null_mut();
        };

        let payload_len = packet.payload.len();
        let payload_ptr = if payload_len > 0 {
            Box::into_raw(packet.payload.into_boxed_slice()).cast::<u8>()
        } else {
            ptr::null()
        };

        Box::into_raw(Box::new(CIPPacket {
            version: packet.version,
            protocol: packet.protocol,
            source_ip: source_ip.into_raw(),
            dest_ip: dest_ip.into_raw(),
            payload: payload_ptr,
            payload_len,
        }))
    }))
    .unwrap_or(ptr::null_mut())
}

/// # Safety
/// The pointer must be null or a live result of the corresponding PostGate function. Free it exactly once.
#[no_mangle]
pub unsafe extern "C" fn postgate_free_ip_packet(packet: *mut CIPPacket) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if packet.is_null() {
            return;
        }

        unsafe {
            let packet = Box::from_raw(packet);
            if !packet.source_ip.is_null() {
                let _ = CString::from_raw(packet.source_ip as *mut c_char);
            }
            if !packet.dest_ip.is_null() {
                let _ = CString::from_raw(packet.dest_ip as *mut c_char);
            }
            if !packet.payload.is_null() && packet.payload_len > 0 {
                let _ = Box::from_raw(ptr::slice_from_raw_parts_mut(
                    packet.payload as *mut u8,
                    packet.payload_len,
                ));
            }
        }
    }));
}

/// # Safety
/// `source_ip` and `dest_ip` must be valid NUL-terminated strings. If `payload_len > 0`, `payload` must be readable for `payload_len` bytes.
#[no_mangle]
pub unsafe extern "C" fn postgate_build_ip_packet(
    version: u8,
    protocol: u8,
    source_ip: *const c_char,
    dest_ip: *const c_char,
    payload: *const u8,
    payload_len: usize,
) -> *mut CByteBuffer {
    catch_unwind(AssertUnwindSafe(|| {
        if source_ip.is_null() || dest_ip.is_null() || (payload_len > 0 && payload.is_null()) {
            return ptr::null_mut();
        }
        let Ok(src_str) = (unsafe { CStr::from_ptr(source_ip) }).to_str() else {
            return ptr::null_mut();
        };
        let Ok(dst_str) = (unsafe { CStr::from_ptr(dest_ip) }).to_str() else {
            return ptr::null_mut();
        };
        let Ok(src_addr) = src_str.parse::<IpAddr>() else {
            return ptr::null_mut();
        };
        let Ok(dst_addr) = dst_str.parse::<IpAddr>() else {
            return ptr::null_mut();
        };
        let payload_slice = if payload_len > 0 {
            unsafe { std::slice::from_raw_parts(payload, payload_len) }
        } else {
            &[]
        };

        let raw = build_ip_packet(version, protocol, src_addr, dst_addr, payload_slice);
        into_c_byte_buffer(raw)
    }))
    .unwrap_or(ptr::null_mut())
}

#[repr(C)]
pub struct CTCPPacket {
    pub source_port: u16,
    pub dest_port: u16,
    pub seq_number: u32,
    pub ack_number: u32,
    pub flag_syn: bool,
    pub flag_ack: bool,
    pub flag_fin: bool,
    pub flag_rst: bool,
    pub payload: *const u8,
    pub payload_len: usize,
}

/// # Safety
/// Non-null data must be readable for len bytes for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn postgate_parse_tcp_packet(data: *const u8, len: usize) -> *mut CTCPPacket {
    catch_unwind(AssertUnwindSafe(|| {
        if data.is_null() || len == 0 {
            return ptr::null_mut();
        }

        let slice = unsafe { std::slice::from_raw_parts(data, len) };
        let Some(packet) = parse_tcp_packet(slice) else {
            return ptr::null_mut();
        };

        let payload_len = packet.payload.len();
        let payload_ptr = if payload_len > 0 {
            Box::into_raw(packet.payload.into_boxed_slice()).cast::<u8>()
        } else {
            ptr::null()
        };

        Box::into_raw(Box::new(CTCPPacket {
            source_port: packet.source_port,
            dest_port: packet.dest_port,
            seq_number: packet.seq_number,
            ack_number: packet.ack_number,
            flag_syn: packet.flags.syn,
            flag_ack: packet.flags.ack,
            flag_fin: packet.flags.fin,
            flag_rst: packet.flags.rst,
            payload: payload_ptr,
            payload_len,
        }))
    }))
    .unwrap_or(ptr::null_mut())
}

/// # Safety
/// The pointer must be null or a live result of the corresponding PostGate function. Free it exactly once.
#[no_mangle]
pub unsafe extern "C" fn postgate_free_tcp_packet(packet: *mut CTCPPacket) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if packet.is_null() {
            return;
        }

        unsafe {
            let packet = Box::from_raw(packet);
            if !packet.payload.is_null() && packet.payload_len > 0 {
                let _ = Box::from_raw(ptr::slice_from_raw_parts_mut(
                    packet.payload as *mut u8,
                    packet.payload_len,
                ));
            }
        }
    }));
}

/// # Safety
/// Non-null `source_ip` / `dest_ip` must be valid NUL-terminated strings. If `payload_len > 0`, `payload` must be readable for `payload_len` bytes.
#[no_mangle]
pub unsafe extern "C" fn postgate_build_tcp_packet(
    source_ip: *const c_char,
    dest_ip: *const c_char,
    source_port: u16,
    dest_port: u16,
    seq_number: u32,
    ack_number: u32,
    flag_syn: bool,
    flag_ack: bool,
    flag_fin: bool,
    flag_rst: bool,
    flag_psh: bool,
    window_size: u16,
    payload: *const u8,
    payload_len: usize,
) -> *mut CByteBuffer {
    catch_unwind(AssertUnwindSafe(|| {
        if payload_len > 0 && payload.is_null() {
            return ptr::null_mut();
        }
        let payload_vec = if payload_len > 0 {
            unsafe { std::slice::from_raw_parts(payload, payload_len) }.to_vec()
        } else {
            Vec::new()
        };

        let tcp = TCPPacket {
            source_port,
            dest_port,
            seq_number,
            ack_number,
            flags: TCPFlags {
                fin: flag_fin,
                syn: flag_syn,
                rst: flag_rst,
                psh: flag_psh,
                ack: flag_ack,
                urg: false,
            },
            window_size,
            payload: payload_vec,
        };

        let raw = if !source_ip.is_null() && !dest_ip.is_null() {
            let Ok(src_str) = (unsafe { CStr::from_ptr(source_ip) }).to_str() else {
                return ptr::null_mut();
            };
            let Ok(dst_str) = (unsafe { CStr::from_ptr(dest_ip) }).to_str() else {
                return ptr::null_mut();
            };
            let Ok(src_addr) = src_str.parse::<IpAddr>() else {
                return ptr::null_mut();
            };
            let Ok(dst_addr) = dst_str.parse::<IpAddr>() else {
                return ptr::null_mut();
            };
            build_tcp_packet_with_ips(&tcp, src_addr, dst_addr)
        } else {
            build_tcp_packet(&tcp)
        };

        into_c_byte_buffer(raw)
    }))
    .unwrap_or(ptr::null_mut())
}

#[repr(C)]
pub struct CHTTPRequest {
    pub method: *const c_char,
    pub url: *const c_char,
    pub protocol_version: *const c_char,
    pub headers_json: *const c_char,
    pub body: *const u8,
    pub body_len: usize,
}

/// # Safety
/// Non-null data must be readable for len bytes for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn postgate_parse_http_request(
    data: *const u8,
    len: usize,
) -> *mut CHTTPRequest {
    catch_unwind(AssertUnwindSafe(|| {
        if data.is_null() || len == 0 {
            return ptr::null_mut();
        }

        let slice = unsafe { std::slice::from_raw_parts(data, len) };
        let Ok(request) = parse_request(slice) else {
            return ptr::null_mut();
        };

        let Ok(method) = CString::new(request.method) else {
            return ptr::null_mut();
        };
        let Ok(url) = CString::new(request.url) else {
            return ptr::null_mut();
        };
        let Ok(protocol) = CString::new(request.protocol_version) else {
            return ptr::null_mut();
        };
        let Ok(headers_str) = serde_json::to_string(&request.headers) else {
            return ptr::null_mut();
        };
        let Ok(headers_json) = CString::new(headers_str) else {
            return ptr::null_mut();
        };

        let (body_ptr, body_len) = if let Some(body) = request.body.filter(|b| !b.is_empty()) {
            let len = body.len();
            let ptr = Box::into_raw(body.into_boxed_slice()).cast::<u8>();
            (ptr, len)
        } else {
            (ptr::null_mut(), 0)
        };

        Box::into_raw(Box::new(CHTTPRequest {
            method: method.into_raw(),
            url: url.into_raw(),
            protocol_version: protocol.into_raw(),
            headers_json: headers_json.into_raw(),
            body: body_ptr,
            body_len,
        }))
    }))
    .unwrap_or(ptr::null_mut())
}

/// # Safety
/// The pointer must be null or a live result of the corresponding PostGate function. Free it exactly once.
#[no_mangle]
pub unsafe extern "C" fn postgate_free_http_request(request: *mut CHTTPRequest) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if request.is_null() {
            return;
        }

        unsafe {
            let request = Box::from_raw(request);
            if !request.method.is_null() {
                let _ = CString::from_raw(request.method as *mut c_char);
            }
            if !request.url.is_null() {
                let _ = CString::from_raw(request.url as *mut c_char);
            }
            if !request.protocol_version.is_null() {
                let _ = CString::from_raw(request.protocol_version as *mut c_char);
            }
            if !request.headers_json.is_null() {
                let _ = CString::from_raw(request.headers_json as *mut c_char);
            }
            if !request.body.is_null() && request.body_len > 0 {
                let _ = Box::from_raw(ptr::slice_from_raw_parts_mut(
                    request.body as *mut u8,
                    request.body_len,
                ));
            }
        }
    }));
}

#[repr(C)]
pub struct CRuleMatch {
    pub rule_id: *const c_char,
    pub action_json: *const c_char,
}

/// # Safety
/// Non-null arguments must point to valid NUL-terminated strings for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn postgate_match_rule(
    rules_json: *const c_char,
    url: *const c_char,
    method: *const c_char,
) -> *mut CRuleMatch {
    catch_unwind(AssertUnwindSafe(|| {
        if rules_json.is_null() || url.is_null() || method.is_null() {
            return ptr::null_mut();
        }

        let Ok(rules_str) = (unsafe { CStr::from_ptr(rules_json) }).to_str() else {
            return ptr::null_mut();
        };
        let Ok(url_str) = (unsafe { CStr::from_ptr(url) }).to_str() else {
            return ptr::null_mut();
        };
        let Ok(method_str) = (unsafe { CStr::from_ptr(method) }).to_str() else {
            return ptr::null_mut();
        };

        let Ok(rules) = serde_json::from_str::<Vec<Rule>>(rules_str) else {
            return ptr::null_mut();
        };

        let Some(result) = match_rule(rules, url_str.to_string(), method_str.to_string()) else {
            return ptr::null_mut();
        };

        let Ok(rule_id) = CString::new(result.rule_id) else {
            return ptr::null_mut();
        };
        let Ok(action_str) = serde_json::to_string(&result.action) else {
            return ptr::null_mut();
        };
        let Ok(action_json) = CString::new(action_str) else {
            return ptr::null_mut();
        };

        Box::into_raw(Box::new(CRuleMatch {
            rule_id: rule_id.into_raw(),
            action_json: action_json.into_raw(),
        }))
    }))
    .unwrap_or(ptr::null_mut())
}

/// # Safety
/// The pointer must be null or a live result of the corresponding PostGate function. Free it exactly once.
#[no_mangle]
pub unsafe extern "C" fn postgate_free_rule_match(match_result: *mut CRuleMatch) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if match_result.is_null() {
            return;
        }

        unsafe {
            let match_result = Box::from_raw(match_result);
            if !match_result.rule_id.is_null() {
                let _ = CString::from_raw(match_result.rule_id as *mut c_char);
            }
            if !match_result.action_json.is_null() {
                let _ = CString::from_raw(match_result.action_json as *mut c_char);
            }
        }
    }));
}

/// # Safety
/// Non-null arguments must point to valid NUL-terminated strings for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn postgate_valid_regex(pattern: *const c_char) -> bool {
    catch_unwind(AssertUnwindSafe(|| {
        !pattern.is_null()
            && unsafe { CStr::from_ptr(pattern) }
                .to_str()
                .is_ok_and(|s| regex::Regex::new(s).is_ok())
    }))
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packet::verify_tcp_checksum;

    #[test]
    fn ffi_null_safety_and_packet_build_roundtrip() {
        unsafe {
            assert!(postgate_parse_ip_packet(ptr::null(), 10).is_null());
            assert!(postgate_parse_tcp_packet(ptr::null(), 10).is_null());
            assert!(postgate_parse_http_request(ptr::null(), 10).is_null());
            assert!(postgate_match_rule(ptr::null(), ptr::null(), ptr::null()).is_null());
            assert!(!postgate_valid_regex(ptr::null()));

            postgate_free_ip_packet(ptr::null_mut());
            postgate_free_tcp_packet(ptr::null_mut());
            postgate_free_http_request(ptr::null_mut());
            postgate_free_rule_match(ptr::null_mut());
            postgate_free_byte_buffer(ptr::null_mut());

            let src = CString::new("10.0.0.1").unwrap();
            let dst = CString::new("10.0.0.2").unwrap();
            let http = b"GET /health HTTP/1.1\r\nHost: example.com\r\n\r\n";

            let tcp_buf = postgate_build_tcp_packet(
                src.as_ptr(),
                dst.as_ptr(),
                50000,
                80,
                100,
                200,
                false,
                true,
                false,
                false,
                true,
                65535,
                http.as_ptr(),
                http.len(),
            );
            assert!(!tcp_buf.is_null());
            let tcp_slice = std::slice::from_raw_parts((*tcp_buf).data, (*tcp_buf).len);
            assert!(verify_tcp_checksum(
                "10.0.0.1".parse().unwrap(),
                "10.0.0.2".parse().unwrap(),
                tcp_slice
            ));

            let ip_buf = postgate_build_ip_packet(
                4,
                6,
                src.as_ptr(),
                dst.as_ptr(),
                (*tcp_buf).data,
                (*tcp_buf).len,
            );
            assert!(!ip_buf.is_null());

            let parsed_ip = postgate_parse_ip_packet((*ip_buf).data, (*ip_buf).len);
            assert!(!parsed_ip.is_null());
            let parsed_tcp =
                postgate_parse_tcp_packet((*parsed_ip).payload, (*parsed_ip).payload_len);
            assert!(!parsed_tcp.is_null());
            assert_eq!((*parsed_tcp).dest_port, 80);
            let parsed_http =
                postgate_parse_http_request((*parsed_tcp).payload, (*parsed_tcp).payload_len);
            assert!(!parsed_http.is_null());
            assert_eq!(
                CStr::from_ptr((*parsed_http).url).to_str().unwrap(),
                "/health"
            );

            postgate_free_http_request(parsed_http);
            postgate_free_tcp_packet(parsed_tcp);
            postgate_free_ip_packet(parsed_ip);
            postgate_free_byte_buffer(ip_buf);
            postgate_free_byte_buffer(tcp_buf);
        }
    }

    #[cfg(feature = "certificate-lab")]
    #[test]
    fn ffi_certificate_free_nulls_pointers_and_is_idempotent() {
        use certificate::{postgate_free_certificate, postgate_generate_certificate};

        unsafe {
            let null_res = postgate_generate_certificate(ptr::null());
            assert!(!null_res.success);

            let cn = CString::new("PostGate Test CA").unwrap();
            let mut res = postgate_generate_certificate(cn.as_ptr());
            assert!(res.success);
            assert!(!res.cert.certificate_pem.is_null());
            assert!(!res.cert.private_key_pem.is_null());
            assert!(!res.cert.common_name.is_null());

            postgate_free_certificate(&mut res.cert);
            assert!(res.cert.certificate_pem.is_null());
            assert!(res.cert.private_key_pem.is_null());
            assert!(res.cert.common_name.is_null());

            // Second free must be a safe no-op
            postgate_free_certificate(&mut res.cert);
        }
    }
}
