use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::ptr;

use crate::packet::{parse_ip_packet, parse_tcp_packet};
use crate::{match_rule, parse_request, Rule};

#[cfg(feature = "certificate-lab")]
mod certificate {
    use super::*;
    use crate::{generate_certificate, ProxyError};

    #[repr(C)]
    pub struct CCACertificate {
        certificate_pem: *const c_char,
        private_key_pem: *const c_char,
        common_name: *const c_char,
        expires_at: i64,
    }

    #[repr(C)]
    pub struct CertificateResult {
        cert: CCACertificate,
        error: u32,
        success: bool,
    }

    /// # Safety
    /// Non-null arguments must point to valid NUL-terminated strings for the duration of the call.
    #[no_mangle]
    pub unsafe extern "C" fn postgate_generate_certificate(
        common_name: *const c_char,
    ) -> CertificateResult {
        if common_name.is_null() {
            return CertificateResult {
                cert: CCACertificate {
                    certificate_pem: ptr::null(),
                    private_key_pem: ptr::null(),
                    common_name: ptr::null(),
                    expires_at: 0,
                },
                error: ProxyError::InvalidRequest as u32,
                success: false,
            };
        }

        let c_str = unsafe { CStr::from_ptr(common_name) };
        let name = match c_str.to_str() {
            Ok(s) => s.to_string(),
            Err(_) => {
                return CertificateResult {
                    cert: CCACertificate {
                        certificate_pem: ptr::null(),
                        private_key_pem: ptr::null(),
                        common_name: ptr::null(),
                        expires_at: 0,
                    },
                    error: ProxyError::InvalidRequest as u32,
                    success: false,
                };
            }
        };

        match generate_certificate(name) {
            Ok(cert) => {
                let cert_pem = CString::new(cert.certificate_pem).unwrap();
                let key_pem = CString::new(cert.private_key_pem).unwrap();
                let cn = CString::new(cert.common_name).unwrap();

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
            Err(e) => CertificateResult {
                cert: CCACertificate {
                    certificate_pem: ptr::null(),
                    private_key_pem: ptr::null(),
                    common_name: ptr::null(),
                    expires_at: 0,
                },
                error: e as u32,
                success: false,
            },
        }
    }

    /// # Safety
    /// The pointer must be null or a live result of the corresponding PostGate function. Free it exactly once.
    #[no_mangle]
    pub unsafe extern "C" fn postgate_free_certificate(cert: *mut CCACertificate) {
        if cert.is_null() {
            return;
        }

        unsafe {
            let cert = &*cert;
            if !cert.certificate_pem.is_null() {
                let _ = CString::from_raw(cert.certificate_pem as *mut c_char);
            }
            if !cert.private_key_pem.is_null() {
                let _ = CString::from_raw(cert.private_key_pem as *mut c_char);
            }
            if !cert.common_name.is_null() {
                let _ = CString::from_raw(cert.common_name as *mut c_char);
            }
        }
    }
}

#[repr(C)]
pub struct CIPPacket {
    version: u8,
    protocol: u8,
    source_ip: *const c_char,
    dest_ip: *const c_char,
    payload: *const u8,
    payload_len: usize,
}

/// # Safety
/// Non-null data must be readable for len bytes for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn postgate_parse_ip_packet(data: *const u8, len: usize) -> *mut CIPPacket {
    if data.is_null() || len == 0 {
        return ptr::null_mut();
    }

    let slice = unsafe { std::slice::from_raw_parts(data, len) };
    let packet = match parse_ip_packet(slice) {
        Some(p) => p,
        None => return ptr::null_mut(),
    };

    let source_ip = CString::new(packet.source_ip.to_string()).unwrap();
    let dest_ip = CString::new(packet.dest_ip.to_string()).unwrap();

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
}

/// # Safety
/// The pointer must be null or a live result of the corresponding PostGate function. Free it exactly once.
#[no_mangle]
pub unsafe extern "C" fn postgate_free_ip_packet(packet: *mut CIPPacket) {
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
}

#[repr(C)]
pub struct CTCPPacket {
    source_port: u16,
    dest_port: u16,
    seq_number: u32,
    ack_number: u32,
    flag_syn: bool,
    flag_ack: bool,
    flag_fin: bool,
    flag_rst: bool,
    payload: *const u8,
    payload_len: usize,
}

/// # Safety
/// Non-null data must be readable for len bytes for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn postgate_parse_tcp_packet(data: *const u8, len: usize) -> *mut CTCPPacket {
    if data.is_null() || len == 0 {
        return ptr::null_mut();
    }

    let slice = unsafe { std::slice::from_raw_parts(data, len) };
    let packet = match parse_tcp_packet(slice) {
        Some(p) => p,
        None => return ptr::null_mut(),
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
}

/// # Safety
/// The pointer must be null or a live result of the corresponding PostGate function. Free it exactly once.
#[no_mangle]
pub unsafe extern "C" fn postgate_free_tcp_packet(packet: *mut CTCPPacket) {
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
}

#[repr(C)]
pub struct CHTTPRequest {
    method: *const c_char,
    url: *const c_char,
    protocol_version: *const c_char,
    headers_json: *const c_char,
    body: *const u8,
    body_len: usize,
}

/// # Safety
/// Non-null data must be readable for len bytes for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn postgate_parse_http_request(
    data: *const u8,
    len: usize,
) -> *mut CHTTPRequest {
    if data.is_null() || len == 0 {
        return ptr::null_mut();
    }

    let slice = unsafe { std::slice::from_raw_parts(data, len) };
    let request = match parse_request(slice) {
        Ok(r) => r,
        Err(_) => return ptr::null_mut(),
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
    let headers_json =
        CString::new(serde_json::to_string(&request.headers).unwrap_or_default()).unwrap();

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
}

/// # Safety
/// The pointer must be null or a live result of the corresponding PostGate function. Free it exactly once.
#[no_mangle]
pub unsafe extern "C" fn postgate_free_http_request(request: *mut CHTTPRequest) {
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
}

#[repr(C)]
pub struct CRuleMatch {
    rule_id: *const c_char,
    action_json: *const c_char,
}

/// # Safety
/// Non-null arguments must point to valid NUL-terminated strings for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn postgate_match_rule(
    rules_json: *const c_char,
    url: *const c_char,
    method: *const c_char,
) -> *mut CRuleMatch {
    if rules_json.is_null() || url.is_null() || method.is_null() {
        return ptr::null_mut();
    }

    let rules_str = unsafe { CStr::from_ptr(rules_json).to_str().unwrap_or("[]") };
    let url_str = unsafe { CStr::from_ptr(url).to_str().unwrap_or("") };
    let method_str = unsafe { CStr::from_ptr(method).to_str().unwrap_or("GET") };

    let rules: Vec<Rule> = match serde_json::from_str(rules_str) {
        Ok(r) => r,
        Err(_) => return ptr::null_mut(),
    };

    let result = match match_rule(rules, url_str.to_string(), method_str.to_string()) {
        Some(m) => m,
        None => return ptr::null_mut(),
    };

    let Ok(rule_id) = CString::new(result.rule_id) else {
        return ptr::null_mut();
    };
    let action_json =
        CString::new(serde_json::to_string(&result.action).unwrap_or_default()).unwrap();

    Box::into_raw(Box::new(CRuleMatch {
        rule_id: rule_id.into_raw(),
        action_json: action_json.into_raw(),
    }))
}

/// # Safety
/// The pointer must be null or a live result of the corresponding PostGate function. Free it exactly once.
#[no_mangle]
pub unsafe extern "C" fn postgate_free_rule_match(match_result: *mut CRuleMatch) {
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
}

/// # Safety
/// Non-null arguments must point to valid NUL-terminated strings for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn postgate_valid_regex(pattern: *const c_char) -> bool {
    !pattern.is_null()
        && unsafe { CStr::from_ptr(pattern) }
            .to_str()
            .is_ok_and(|s| regex::Regex::new(s).is_ok())
}
