#ifndef POSTGATE_CORE_H
#define POSTGATE_CORE_H

#include <stddef.h>
#include <stdint.h>
#include <stdbool.h>

#if !defined(__clang__)
#ifndef _Nonnull
#define _Nonnull
#endif
#ifndef _Nullable
#define _Nullable
#endif
#endif

#ifdef __cplusplus
extern "C" {
#endif

#ifdef POSTGATE_CERTIFICATE_LAB
// Certificate structure
typedef struct {
    const char* _Nullable certificate_pem;
    const char* _Nullable private_key_pem;
    const char* _Nullable common_name;
    int64_t expires_at;
} CACertificate;

// Error codes
typedef enum {
    ProxyError_InvalidRequest = 0,
    ProxyError_RuleEvaluationFailed = 1,
    ProxyError_CertificateGenerationFailed = 2,
    ProxyError_NetworkError = 3,
} ProxyError;

// Result type for certificate generation
typedef struct {
    CACertificate cert;
    ProxyError error;
    bool success;
} CertificateResult;

// Generate CA certificate
CertificateResult postgate_generate_certificate(const char* _Nullable common_name);

// Free certificate memory
void postgate_free_certificate(CACertificate* _Nullable cert);

#endif

// Owned byte buffer returned by packet builders
typedef struct {
    uint8_t* _Nullable data;
    size_t len;
} ByteBuffer;

void postgate_free_byte_buffer(ByteBuffer* _Nullable buffer);

// Parse & build IP packet
typedef struct {
    uint8_t version;
    uint8_t protocol;
    const char* _Nullable source_ip;
    const char* _Nullable dest_ip;
    const uint8_t* _Nullable payload;
    size_t payload_len;
} IPPacket;

IPPacket* _Nullable postgate_parse_ip_packet(const uint8_t* _Nullable data, size_t len);
void postgate_free_ip_packet(IPPacket* _Nullable packet);

ByteBuffer* _Nullable postgate_build_ip_packet(
    uint8_t version,
    uint8_t protocol,
    const char* _Nonnull source_ip,
    const char* _Nonnull dest_ip,
    const uint8_t* _Nullable payload,
    size_t payload_len
);

// Parse & build TCP packet
typedef struct {
    uint16_t source_port;
    uint16_t dest_port;
    uint32_t seq_number;
    uint32_t ack_number;
    bool flag_syn;
    bool flag_ack;
    bool flag_fin;
    bool flag_rst;
    const uint8_t* _Nullable payload;
    size_t payload_len;
} TCPPacket;

TCPPacket* _Nullable postgate_parse_tcp_packet(const uint8_t* _Nullable data, size_t len);
void postgate_free_tcp_packet(TCPPacket* _Nullable packet);

ByteBuffer* _Nullable postgate_build_tcp_packet(
    const char* _Nullable source_ip,
    const char* _Nullable dest_ip,
    uint16_t source_port,
    uint16_t dest_port,
    uint32_t seq_number,
    uint32_t ack_number,
    bool flag_syn,
    bool flag_ack,
    bool flag_fin,
    bool flag_rst,
    bool flag_psh,
    uint16_t window_size,
    const uint8_t* _Nullable payload,
    size_t payload_len
);

// HTTP request parsing
typedef struct {
    const char* _Nullable method;
    const char* _Nullable url;
    const char* _Nullable protocol_version;
    const char* _Nullable headers_json;  // JSON string of headers
    const uint8_t* _Nullable body;
    size_t body_len;
} HTTPRequest;

HTTPRequest* _Nullable postgate_parse_http_request(const uint8_t* _Nullable data, size_t len);
void postgate_free_http_request(HTTPRequest* _Nullable request);

bool postgate_valid_regex(const char* _Nullable pattern);

// Rule matching
typedef struct {
    const char* _Nullable rule_id;
    const char* _Nullable action_json;  // JSON string of action
} RuleMatch;

RuleMatch* _Nullable postgate_match_rule(
    const char* _Nonnull rules_json,
    const char* _Nonnull url,
    const char* _Nonnull method
);
void postgate_free_rule_match(RuleMatch* _Nullable match);

#ifdef __cplusplus
}
#endif

#endif // POSTGATE_CORE_H
