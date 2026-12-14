#ifndef POSTGATE_CORE_H
#define POSTGATE_CORE_H

#include <stddef.h>
#include <stdint.h>
#include <stdbool.h>

#ifdef __cplusplus
extern "C" {
#endif

#ifdef POSTGATE_CERTIFICATE_LAB
// Certificate structure
typedef struct {
    const char* certificate_pem;
    const char* private_key_pem;
    const char* common_name;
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
CertificateResult postgate_generate_certificate(const char* common_name);

// Free certificate memory
void postgate_free_certificate(CACertificate* cert);

#endif

// Parse IP packet
typedef struct {
    uint8_t version;
    uint8_t protocol;
    const char* source_ip;
    const char* dest_ip;
    const uint8_t* payload;
    size_t payload_len;
} IPPacket;

IPPacket* postgate_parse_ip_packet(const uint8_t* data, size_t len);
void postgate_free_ip_packet(IPPacket* packet);

// Parse TCP packet
typedef struct {
    uint16_t source_port;
    uint16_t dest_port;
    uint32_t seq_number;
    uint32_t ack_number;
    bool flag_syn;
    bool flag_ack;
    bool flag_fin;
    bool flag_rst;
    const uint8_t* payload;
    size_t payload_len;
} TCPPacket;

TCPPacket* postgate_parse_tcp_packet(const uint8_t* data, size_t len);
void postgate_free_tcp_packet(TCPPacket* packet);

// HTTP request parsing
typedef struct {
    const char* method;
    const char* url;
    const char* protocol_version;
    const char* headers_json;  // JSON string of headers
    const uint8_t* body;
    size_t body_len;
} HTTPRequest;

HTTPRequest* postgate_parse_http_request(const uint8_t* data, size_t len);
void postgate_free_http_request(HTTPRequest* request);

bool postgate_valid_regex(const char* pattern);

// Rule matching
typedef struct {
    const char* rule_id;
    const char* action_json;  // JSON string of action
} RuleMatch;

RuleMatch* postgate_match_rule(const char* rules_json, const char* url, const char* method);
void postgate_free_rule_match(RuleMatch* match);

#ifdef __cplusplus
}
#endif

#endif // POSTGATE_CORE_H
