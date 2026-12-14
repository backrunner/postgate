> **Historical prototype notes.** See the [current iOS feature list](README.md) and [build instructions](QUICKSTART.md). VPN interception and cloud sync are unavailable. Ignore earlier profile installation and trust steps.

# PostGate iOS - Complete Implementation Guide

This document provides a complete guide for setting up and building the PostGate iOS app from scratch.

## Overview

PostGate iOS is a mobile-first MITM proxy with VPN-based traffic capture, featuring:
- System-wide packet interception via Network Extension
- CA certificate management with Keychain/CloudKit sync
- Process-level filtering for traffic inspection
- Burp-style request/response intercept and modification
- Graphical rule configuration (Whistle-compatible)
- Desktop sync via CloudKit

## Architecture

```
apps/ios/
├── PostGate/                      # Main app target (SwiftUI)
├── PostGateVPN/                   # Network Extension target
├── PostGateCore/                  # Shared Rust core (uniffi)
├── Shared/                        # Shared Swift code
└── Project.swift                  # Tuist project definition
```

## Prerequisites

1. **macOS**: Latest version recommended
2. **Xcode 16+**: Download from App Store
3. **Rust toolchain**: With iOS targets
4. **Tuist** (optional): For Xcode project generation
5. **Apple Developer Account**: Required for Network Extension entitlement

## Setup Instructions

### 1. Install Rust and iOS targets

```bash
# Install Rust if not already installed
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh

# Add iOS targets
rustup target add aarch64-apple-ios aarch64-apple-ios-sim x86_64-apple-ios

# Install cargo-lipo for creating universal binaries
cargo install cargo-lipo
```

### 2. Build Rust Core

```bash
cd apps/ios/PostGateCore

# Build XCFramework for all iOS architectures
./build-xcframework.sh
```

This creates `PostGateCore.xcframework` which will be linked into the iOS app.

### 3. Install Tuist (recommended)

```bash
curl -Ls https://install.tuist.io | bash
```

### 4. Generate Xcode Project

```bash
cd apps/ios

# Fetch dependencies and generate project
tuist install
tuist generate
```

This creates `PostGate.xcworkspace` with all targets configured.

### 5. Configure Bundle IDs and Signing

Open `PostGate.xcworkspace` in Xcode:

1. Select the **PostGate** target
   - Change Bundle ID to your team's identifier (e.g., `com.yourteam.postgate.ios`)
   - Enable "Automatically manage signing"
   - Select your development team

2. Select the **PostGateVPN** target
   - Change Bundle ID to `com.yourteam.postgate.ios.vpn`
   - Enable "Automatically manage signing"
   - Select your development team

3. Select the **PostGateShared** target
   - Change Bundle ID to `com.yourteam.postgate.ios.shared`
   - Enable signing

### 6. Configure Capabilities

For **PostGate** target, enable:
- ✅ Network Extensions
- ✅ App Groups: `group.com.yourteam.postgate.ios`
- ✅ Keychain Sharing: `$(AppIdentifierPrefix)com.yourteam.postgate.ios`
- ✅ iCloud: Container `iCloud.com.yourteam.postgate.ios`

For **PostGateVPN** target, enable:
- ✅ Network Extensions (Packet Tunnel Provider)
- ✅ App Groups: `group.com.yourteam.postgate.ios` (same as main app)
- ✅ Keychain Sharing: `$(AppIdentifierPrefix)com.yourteam.postgate.ios`

### 7. Request Network Extension Entitlement

Network Extension requires special entitlement from Apple:

1. Go to https://developer.apple.com/contact/request/network-extension/
2. Fill out the form explaining PostGate's use case
3. Wait for approval (typically 1-2 weeks)
4. Once approved, the entitlement will be available in your provisioning profiles

### 8. Build and Run

**Important**: Network Extension only works on real devices, not simulators.

1. Connect an iOS device (iOS 17.0+)
2. Select the PostGate scheme
3. Choose your device as the destination
4. Click Run (⌘R)

On first launch:
1. Install the CA certificate in Settings
2. Enable VPN configuration when prompted
3. Grant permissions for local network access

## Development Workflow

### Hot Reload

SwiftUI views support hot reload:
1. Make changes to SwiftUI code
2. Save file
3. Changes appear immediately (no rebuild needed)

### Rust Changes

When modifying Rust core:
```bash
cd apps/ios/PostGateCore
./build-xcframework.sh
```

Then rebuild the app in Xcode (⌘B).

### Debugging

**Main App Debugging:**
- Standard Xcode debugger works normally
- Use Console app to view logs from all targets

**VPN Extension Debugging:**
1. Launch app on device
2. In Xcode: Debug > Attach to Process by PID or Name
3. Type "PostGateVPN" and attach
4. Set breakpoints in PacketTunnelProvider.swift

**Network Logs:**
```bash
# View VPN logs on device
log stream --predicate 'subsystem == "com.postgate.ios.vpn"'
```

## Testing

### Unit Tests

```bash
# Run all tests
⌘U in Xcode

# Or via command line
xcodebuild test -workspace PostGate.xcworkspace -scheme PostGate -destination 'platform=iOS Simulator,name=iPhone 15 Pro'
```

### Integration Testing

Network Extension requires real device testing:

1. Install app on device
2. Connect VPN
3. Use Safari or any app to browse
4. Verify requests appear in Capture view
5. Test rule application
6. Test intercept functionality

### Testing Certificate Sync

1. Install PostGate Desktop on Mac
2. Sign in to iCloud on both devices
3. Generate certificate on iOS
4. Click "Sync with Desktop"
5. Open PostGate Desktop, verify certificate appears

## Deployment

### TestFlight

```bash
# Archive for distribution
xcodebuild archive \
  -workspace PostGate.xcworkspace \
  -scheme PostGate \
  -archivePath PostGate.xcarchive \
  -destination "generic/platform=iOS"

# Export IPA
xcodebuild -exportArchive \
  -archivePath PostGate.xcarchive \
  -exportPath ./build \
  -exportOptionsPlist ExportOptions.plist
```

### App Store

1. Ensure Network Extension entitlement is approved
2. Submit binary via Xcode or Transporter
3. Fill out App Store Connect metadata
4. Submit for review

**Important**: Clearly explain to App Review:
- PostGate is a developer tool for local testing
- It does not capture data from other apps without user consent
- All data stays on device (optional iCloud sync)
- Requires manual CA certificate installation

## Troubleshooting

### "Network Extension entitlement not found"

Wait for Apple to approve your entitlement request. Without it, VPN will fail to start.

### "Failed to start VPN tunnel"

1. Check that CA certificate is installed in Settings
2. Verify VPN profile is installed (Settings > VPN)
3. Check Console for error messages
4. Restart device

### "GRDB module not found"

```bash
cd apps/ios
tuist install
tuist generate
```

### Rust build errors

```bash
# Clean and rebuild
cd apps/ios/PostGateCore
cargo clean
./build-xcframework.sh
```

### Swift compilation errors

1. Clean build folder: ⇧⌘K
2. Delete DerivedData: `rm -rf ~/Library/Developer/Xcode/DerivedData`
3. Regenerate project: `tuist generate`

## Project Status

### ✅ Completed

- Project structure and configuration
- SwiftUI views for all screens
- Service layer architecture
- Network Extension setup
- Rust core with uniffi bindings
- CA certificate generation
- Rule engine implementation
- Storage (SQLite via GRDB)
- Keychain integration
- CloudKit sync foundation

### 🚧 To Implement

1. **VPN Packet Processing**
   - Full IP packet parsing and reconstruction
   - TCP/UDP stream reassembly
   - HTTP/HTTPS protocol handling
   - TLS interception with CA certificate

2. **Process Filtering**
   - Extract process info from network flows
   - iOS process identification APIs
   - Process name/bundle ID mapping

3. **Request Intercept**
   - Pause request/response at VPN level
   - Send to main app for modification
   - Resume with modified data
   - Timeout handling

4. **Replay Collection**
   - Save request/response pairs
   - Edit and replay functionality
   - Burp-style intercept mode
   - Request history management

5. **Advanced Rules**
   - File action (serve local files)
   - JavaScript injection
   - WebSocket rule support
   - SSE (Server-Sent Events) handling

6. **Desktop Integration**
   - Bidirectional CloudKit sync
   - Rule group synchronization
   - Certificate rotation
   - HAR export/import

7. **UI Polish**
   - Request body viewer (JSON, XML, images)
   - Syntax highlighting for code
   - Request timing waterfall
   - Filter improvements

8. **Performance**
   - Virtual list optimization
   - Background processing
   - Memory management
   - Battery optimization

### 📋 Enhancement Ideas

- **Request search**: Full-text search across headers/body
- **Request collections**: Organize related requests
- **Comparison view**: Diff two requests/responses
- **Export**: HAR, cURL, Postman format
- **Statistics**: Bandwidth, timing analytics
- **Dark mode**: Fully optimized dark theme
- **iPad support**: Split-view layouts
- **Widgets**: Quick stats on home screen

## Architecture Details

### Network Flow

```
iOS App → VPN Interface → PacketTunnelProvider
  → Parse IP packets
  → Extract TCP/UDP streams
  → Identify HTTP/HTTPS traffic
  → Apply rule engine (Rust core)
  → Decrypt HTTPS with CA cert
  → Modify request/response
  → Re-encrypt and forward
  → Emit to main app for display
```

### Data Sync

```
CA Certificate:
  iOS Keychain ←→ CloudKit ←→ macOS Keychain

Rule Groups:
  iOS SQLite ←→ CloudKit ←→ macOS SQLite

Replay Collections:
  iOS Files ←→ iCloud Drive ←→ macOS Files
```

### Rust-Swift Bridge

```
Rust Core (postgate_core)
  ├─ Certificate generation (rcgen)
  ├─ Rule matching engine
  ├─ HTTP parsing and modification
  └─ Pattern matching (wildcard, regex)
       ↓ (uniffi)
Swift (PostGateCore.xcframework)
  ├─ Generated Swift bindings
  └─ Linked into VPN Extension
```

## Contributing

See root CLAUDE.md for contribution guidelines. iOS-specific:

1. Follow Swift conventions: SwiftLint rules apply
2. Use SwiftUI for all UI (no UIKit unless necessary)
3. Write unit tests for services
4. Integration tests require device testing
5. Document VPN extension changes thoroughly

## Resources

- [Network Extension Programming Guide](https://developer.apple.com/documentation/networkextension)
- [Uniffi Documentation](https://mozilla.github.io/uniffi-rs/)
- [Whistle Rule Syntax](https://wproxy.org/whistle/)
- [PostGate Desktop](../../desktop/)

## License

Same as PostGate Desktop - see root LICENSE file.
