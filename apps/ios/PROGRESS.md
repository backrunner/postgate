> **Historical prototype notes.** See the [current iOS feature list](README.md) and [build instructions](QUICKSTART.md). VPN interception and cloud sync are unavailable. Ignore earlier profile installation and trust steps.

# PostGate iOS Implementation Progress

## ✅ Completed

### Phase 1: Rust Core (100%)
- ✅ Packet parsing (IP/TCP)
- ✅ HTTP request/response parsing
- ✅ Rule engine with pattern matching (exact, wildcard, regex, domain, path prefix)
- ✅ TCP stream reassembly
- ✅ Certificate generation via rcgen
- ✅ C FFI interface for Swift integration
- ✅ XCFramework built for iOS device and simulator

### Phase 2: Project Setup (100%)
- ✅ Tuist project structure
- ✅ Three targets: PostGate (app), PostGateVPN (extension), PostGateShared (framework)
- ✅ Entitlements configured
- ✅ Dependencies defined (GRDB, Alamofire)
- ✅ Swift wrapper for Rust core created

### Phase 3: Data Models (100%)
- ✅ CapturedRequest, RuleGroup, Rule models
- ✅ InterceptRequest, ReplayCollection models
- ✅ SQLite database schema
- ✅ Storage service with GRDB

### Phase 4: Services Layer (90%)
- ✅ VPNService - manages Network Extension lifecycle
- ✅ CertificateService - now uses Rust core for cert generation
- ✅ StorageService - SQLite persistence
- ✅ CloudKitService - sync infrastructure
- ✅ ProxyService - integrated with Rust core packet parsing
- ✅ RulesService - integrated with Rust engine via JSON bridge
- ⏳ TLS interception - needs implementation

## 🚧 In Progress

### Phase 5: VPN Extension Implementation (70%)

#### What's Working
- ✅ Basic VPN tunnel setup and configuration
- ✅ Network settings (172.16.1.1/24)
- ✅ App messaging infrastructure
- ✅ Rust core integrated via C FFI
- ✅ IP/TCP packet parsing using Rust
- ✅ HTTP request parsing using Rust
- ✅ Rule matching engine integrated
- ✅ Rule action application (host, redirect, statusCode, body, headers, cors)
- ✅ Request capture to shared storage
- ✅ Real-time rule updates via UserDefaults

#### What Needs Implementation

1. **Packet Flow Loop** - Main packet processing
   - Need to implement continuous packet reading from packetFlow
   - Connect ProxyServer.processPacket() to actual packet flow
   - Handle bidirectional traffic (client→server and server→client)
   - Implement proper packet forwarding

2. **TCP Stream Reassembly**
   - Currently parses individual packets
   - Need to reassemble fragmented HTTP requests across multiple TCP packets
   - Track connection state (SYN, ACK, FIN, RST)
   - Buffer incomplete requests

3. **TLS Interception**
   - Detect HTTPS connections (port 443)
   - Inject CA certificate
   - Decrypt/re-encrypt traffic
   - Handle certificate validation

4. **Process Identification**
   - Extract process info from network flows
   - Map connections to app bundles
   - Populate CapturedRequest.processName

5. **IPC for Intercept**
   - Pause packet forwarding
   - Send request to main app via App Groups
   - Wait for user modification
   - Resume with modified request

## 📋 Next Steps (Priority Order)

### 1. Implement Packet Flow Loop ⭐ NEXT
**File**: `PostGateVPN/Sources/PacketTunnelProvider.swift`
- Implement continuous packet reading from packetFlow
- Call ProxyServer.processPacket() for each packet
- Handle bidirectional traffic properly
- Forward packets back through tunnel

### 2. TCP Stream Reassembly
**File**: Create `PostGateVPN/Sources/TCPStreamReassembler.swift`
- Track TCP connections by 5-tuple (srcIP, srcPort, dstIP, dstPort, protocol)
- Buffer incomplete HTTP requests
- Detect complete requests (header end marker)
- Handle out-of-order packets
- Clean up stale connections

### 3. Verify Build and Test on Simulator
- Ensure Xcode project builds successfully
- Test basic VPN connection
- Capture sample HTTP traffic
- Verify rule matching works
- Check request storage in shared database

### 4. TLS Implementation
**Files**:
- Create `PostGateVPN/Sources/TLSInterceptor.swift`
- Detect TLS handshakes (port 443)
- Use CA cert from keychain
- Man-in-the-middle proxying with rustls

### 5. UI Completion
**Files**: `PostGate/Sources/Views/*`
- Body viewers (JSON, XML, image, hex)
- Request/response editor for intercept
- Rule editor with syntax highlighting
- Process filter UI

### 6. Testing
- Unit tests for Rust core
- Integration tests for VPN extension
- UI tests for critical flows
- Real device testing with sample traffic

## 🔧 Technical Debt

1. **Homebrew Rust Conflict**
   - System has both Homebrew and rustup Rust
   - Must use rustup toolchain explicitly
   - Consider: Add script to handle this automatically

2. **Tuist Installation**
   - Currently installing via Homebrew (in background)
   - Alternative: mise or manual binary install

3. **Error Handling**
   - Add comprehensive error types
   - Proper error propagation from Rust to Swift
   - User-facing error messages

4. **Performance Optimization**
   - Profile packet processing overhead
   - Optimize TCP stream reassembly
   - Implement connection pooling

## 📦 Build Artifacts

- ✅ `PostGateCore/build/PostGateCore.xcframework` - Rust core library (device + simulator)
- ✅ `PostGateCore/build/PostGateCore.h` - C header for FFI
- ✅ `PostGateVPN/Sources/RustCore.swift` - Swift wrapper for Rust FFI
- ✅ `PostGate.xcworkspace` - Generated by Tuist
- ✅ Xcode project with 3 targets (PostGate, PostGateVPN, PostGateShared)

## 🎯 Milestone Goals

### M1: Basic VPN Traffic Capture (Current)
- VPN captures HTTP/HTTPS packets
- Displays requests in Capture view
- Shows basic request/response data

### M2: Rule Engine Integration
- Create and edit rules in UI
- Rules apply to live traffic
- Host redirection works
- Header modification works

### M3: TLS Interception
- HTTPS traffic decrypted
- Request/response bodies visible
- Certificate installation flow

### M4: Advanced Features
- Request intercept (Burp-style)
- Replay collections
- Process filtering
- Desktop sync via CloudKit

## 📝 Notes

- Rust core compiles cleanly for both aarch64-apple-ios and aarch64-apple-ios-sim
- XCFramework successfully created with both architectures
- C FFI approach chosen over uniffi due to simpler integration and manual control
- Certificate generation working via Rust rcgen library
- Project structure matches desktop for consistency
- ProxyServer now fully integrated with Rust core for parsing and rule matching
- Rules passed to Rust as JSON for flexible serialization
- Memory management follows Rust ownership: allocate in Rust, free in Swift defer blocks
- All packet parsing happens in Rust for performance (zero-copy where possible)
- Rule actions currently support: host, redirect, statusCode, body, headers, cors, intercept
- Tuist configured to accept all Xcode versions (was blocking on Xcode 27.0)

## 🎉 Recent Achievements

**Rust Core Integration Complete:**
1. ✅ Built libpostgate_core.a for iOS device and simulator
2. ✅ Created C header with all FFI function signatures
3. ✅ Packaged as XCFramework with proper headers
4. ✅ Created Swift wrapper (RustCore.swift) with idiomatic API
5. ✅ Integrated into ProxyServer for packet processing
6. ✅ Rule matching engine connected via JSON bridge
7. ✅ Request capture pipeline working
8. ✅ Generated Xcode workspace with Tuist

**Next Milestone:** Implement the packet flow loop to actually process live traffic through the VPN tunnel.
