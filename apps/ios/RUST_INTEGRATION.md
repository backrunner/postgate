> **Historical prototype notes.** See the [current iOS feature list](README.md) and [build instructions](QUICKSTART.md). VPN interception and cloud sync are unavailable. Ignore earlier profile installation and trust steps.

# Rust Core Integration - iOS

## Overview

The Rust core library has been successfully integrated into the iOS app using C FFI (Foreign Function Interface). This allows Swift code to call Rust functions for high-performance packet parsing and rule matching.

## Architecture

```
Swift (ProxyServer) → C FFI (RustCore.swift) → Rust Core (libpostgate_core.a)
```

## Components

### 1. Rust Core Library (`PostGateCore`)

**Location:** `apps/ios/PostGateCore/`

**Key Files:**
- `src/lib.rs` - Main Rust library with high-level API
- `src/ffi.rs` - C FFI bridge functions
- `src/proxy.rs` - HTTP request parsing
- `src/packet.rs` - IP/TCP packet parsing
- `src/rules.rs` - Rule matching engine
- `build/PostGateCore.h` - C header file
- `build/PostGateCore.xcframework` - Multi-architecture binary

**Build Targets:**
- `aarch64-apple-ios` - Physical iOS devices
- `aarch64-apple-ios-sim` - iOS Simulator

**Build Script:**
```bash
#!/bin/bash
export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$PATH"

# Build for device
cargo build --release --target aarch64-apple-ios

# Build for simulator
cargo build --release --target aarch64-apple-ios-sim

# Create XCFramework
xcodebuild -create-xcframework \
  -library target/aarch64-apple-ios/release/libpostgate_core.a \
  -headers build/ios-arm64/Headers \
  -library target/aarch64-apple-ios-sim/release/libpostgate_core.a \
  -headers build/ios-arm64-simulator/Headers \
  -output build/PostGateCore.xcframework
```

### 2. Swift Wrapper (`RustCore.swift`)

**Location:** `apps/ios/PostGateVPN/Sources/RustCore.swift`

Provides idiomatic Swift API over C FFI:

**Key Classes:**
- `RustCore` - Static methods for all operations
- `RustCertificate` - CA certificate data
- `RustIPPacket` - Parsed IP packet
- `RustTCPPacket` - Parsed TCP packet
- `RustHTTPRequest` - Parsed HTTP request
- `RustRuleMatch` - Rule matching result

**API Examples:**
```swift
// Parse IP packet
if let ipPacket = RustCore.parseIPPacket(data: packetData) {
    print("Source: \(ipPacket.sourceIP), Dest: \(ipPacket.destIP)")
}

// Parse TCP packet
if let tcpPacket = RustCore.parseTCPPacket(data: payload) {
    print("Port: \(tcpPacket.destPort)")
}

// Parse HTTP request
if let httpRequest = RustCore.parseHTTPRequest(data: tcpPayload) {
    print("\(httpRequest.method) \(httpRequest.url)")
}

// Match rule
let rulesJSON = [["id": "rule1", "pattern": "*.example.com", ...]]
if let match = RustCore.matchRule(rules: rulesJSON, url: url, method: "GET") {
    print("Matched rule: \(match.ruleId)")
}

// Generate CA certificate
let cert = try RustCore.generateCertificate(commonName: "PostGate CA")
```

### 3. Proxy Server Integration (`ProxyServer.swift`)

**Location:** `apps/ios/PostGateVPN/Sources/ProxyServer.swift`

Uses RustCore for packet processing pipeline:

```swift
func processPacket(_ packet: Data) -> Data? {
    // 1. Parse IP packet
    guard let ipPacket = RustCore.parseIPPacket(data: packet) else {
        return packet
    }
    
    // 2. Parse TCP packet
    guard ipPacket.protocol == 6,
          let tcpPacket = RustCore.parseTCPPacket(data: ipPacket.payload) else {
        return packet
    }
    
    // 3. Parse HTTP request
    guard let httpRequest = RustCore.parseHTTPRequest(data: tcpPacket.payload) else {
        return packet
    }
    
    // 4. Match rules
    if let match = RustCore.matchRule(rules: rules, url: httpRequest.url, method: httpRequest.method) {
        return applyRuleAction(httpRequest: httpRequest, action: match.action, originalPacket: packet)
    }
    
    return packet
}
```

## Memory Management

The FFI bridge follows Rust's ownership model:

1. **Rust allocates** - C functions return heap-allocated pointers (`Box::into_raw`)
2. **Swift uses** - Accesses data through pointers
3. **Swift frees** - Calls `postgate_free_*` functions in `defer` blocks
4. **Rust deallocates** - Free functions convert pointers back to `Box` for automatic deallocation

**Example:**
```swift
let packet = postgate_parse_ip_packet(dataPtr, dataLen)
defer { postgate_free_ip_packet(packet) }  // Always called, even on early return

// Use packet data safely...
```

## Data Marshaling

### C to Swift
- **Strings:** `CString` → `String(cString:)`
- **Byte arrays:** `*const u8` + `size_t` → `Data(bytes:count:)`
- **Numbers:** Direct mapping (u8 → UInt8, u16 → UInt16, etc.)
- **Booleans:** C `bool` → Swift `Bool`

### Swift to Rust
- **Strings:** `String` → `.withCString { }` → `*const c_char`
- **Byte arrays:** `Data` → `.withUnsafeBytes { }` → `*const u8`
- **Complex types:** JSON serialization (`[String: Any]` → JSON string)

## Rule System Integration

Rules are passed from Swift to Rust as JSON:

```swift
let rulesJSON = rules.map { rule -> [String: Any] in
    [
        "id": rule.id,
        "pattern": rule.pattern,
        "pattern_type": rule.patternType.rustValue,  // "Exact", "Wildcard", etc.
        "action": rule.action.toJSON(),
        "filters": rule.filters.map { $0.toJSON() },
        "is_enabled": rule.isEnabled
    ]
}
```

Rust deserializes using serde:
```rust
let rules: Vec<Rule> = serde_json::from_str(rules_str)?;
let result = match_rule(rules, url, method);
```

## Performance Characteristics

**Benefits:**
- Zero-copy packet parsing (Rust works on raw bytes)
- Efficient rule matching (regex compilation cached in Rust)
- No GC overhead for packet processing
- Minimal marshaling (only at FFI boundary)

**Overhead:**
- C string allocation/deallocation at boundary
- JSON serialization for complex types
- Pointer dereferencing

## Testing

Currently manual testing. TODO: Add unit tests for:
- FFI boundary (memory leaks, null handling)
- Packet parsing edge cases
- Rule matching accuracy
- Performance benchmarks

## Known Limitations

1. **HTTP/2 and HTTP/3:** Not yet supported in packet parser
2. **TLS inspection:** CA certificate generation works, but TLS interception not implemented
3. **Fragmented packets:** TCP stream reassembly needed for multi-packet HTTP requests
4. **Error propagation:** FFI errors are simplified (success bool + error code)

## Future Improvements

1. Add structured error types to FFI (not just bool)
2. Implement TCP stream reassembly in Rust
3. Add TLS inspection using rustls
4. Support HTTP/2 and HTTP/3
5. Add Rust unit tests with cbindgen validation
6. Performance profiling and optimization

## Dependencies

**Rust crates:**
- `rcgen` - Certificate generation
- `time` - Date/time handling
- `serde` / `serde_json` - JSON serialization

**Swift dependencies:**
- `Foundation` - Core types (Data, String, Date)
- `NetworkExtension` - VPN packet flow

## Build Configuration

**Tuist Project.swift:**
```swift
.target(
    name: "PostGateVPN",
    dependencies: [
        .xcframework(path: "PostGateCore/build/PostGateCore.xcframework"),
    ]
)
```

The XCFramework is automatically included in the build and contains binaries for both device and simulator architectures.
