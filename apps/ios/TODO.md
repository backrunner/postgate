> **Historical prototype notes.** See the [current iOS feature list](README.md) and [build instructions](QUICKSTART.md). VPN interception and cloud sync are unavailable. Ignore earlier profile installation and trust steps.

# PostGate iOS - TODO

## ✅ DONE - Phase 1: Core Infrastructure Complete

- [x] Project structure with Tuist
- [x] Rust FFI integration (postgate.xcframework)
- [x] All models public and Sendable
- [x] VPN extension implementation
- [x] Proxy server with RustCore integration
- [x] Packet reading loop
- [x] Basic rule actions (Host, Redirect, StatusCode, Body, Headers, CORS)
- [x] IPC between app and extension
- [x] SQLite storage setup
- [x] Certificate service with Rust generation
- [x] **ALL TARGETS BUILD SUCCESSFULLY** ✅

## 🚀 TODO - Phase 2: Core Features

### Priority 1: Critical Path

- [ ] **TLS Interception** (Required for HTTPS) - Complex, deferred
  - [ ] Integrate CA cert into VPN tunnel
  - [ ] Implement TLS handshake MITM
  - [ ] Certificate chain validation
  - [ ] Test with HTTPS sites
  - NOTE: SNI extraction implemented, full handshake needs more work

- [x] **Response Capture** (Currently request-only) - DONE
  - [x] Parse response packets
  - [x] Store response data in CapturedRequest
  - [x] Match responses to requests
  - [x] Database integration complete

- [ ] **CaptureView UI** (Show captured traffic)
  - [x] Request list with basic UI
  - [ ] Request detail view improvements
  - [ ] Headers display (currently basic)
  - [ ] Body preview with syntax highlighting
  - [ ] Timing chart
  - [x] Search/filter requests (basic)

- [x] **Certificate Installation** (Enable HTTPS capture) - DONE
  - [x] Generate .mobileconfig profile
  - [x] Share profile UI with instructions
  - [x] Installation instructions view
  - [x] Trust verification check
  - NOTE: Full TLS interception still needs handshake implementation

### Priority 2: Essential Features

- [ ] **Complete Rule Actions**
  - [ ] File action (serve local files)
  - [ ] Delay action (add latency)
  - [ ] Speed action (throttle bandwidth)
  - [ ] Test all actions end-to-end

- [x] **RulesView UI** - DONE
  - [x] Rule group list with reordering
  - [x] Rule editor form with action builder
  - [x] Pattern type selector
  - [x] Action type picker with all actions
  - [x] Enable/disable toggles
  - [x] Add/delete rule groups and rules
  - [x] Database integration

- [ ] **Process Identification**
  - [ ] Extract process name from flows
  - [ ] Map to bundle IDs
  - [ ] Show app icons in UI
  - [ ] Per-app filtering

- [ ] **InterceptView**
  - [ ] Intercept queue display
  - [ ] Request editor (modify before send)
  - [ ] Continue/drop actions
  - [ ] Real-time updates

### Priority 3: Polish & UX

- [ ] **Error Handling**
  - [ ] Surface service errors to UI
  - [ ] Alert dialogs for failures
  - [ ] Retry mechanisms
  - [ ] Graceful degradation

- [ ] **Settings**
  - [ ] Certificate management UI
  - [ ] VPN auto-start toggle
  - [ ] Storage limits
  - [ ] Theme selection
  - [ ] About page

- [ ] **CloudKit Sync**
  - [ ] Rules sync implementation
  - [ ] Certificate sync
  - [ ] Conflict resolution
  - [ ] Sync status UI

- [ ] **Replay Functionality**
  - [ ] Collection management
  - [ ] Request editor
  - [ ] Replay executor
  - [ ] Response comparison

### Priority 4: Advanced

- [ ] **Protocol Support**
  - [ ] WebSocket capture
  - [ ] Server-Sent Events (SSE)
  - [ ] HTTP/2 optimization
  - [ ] QUIC/HTTP/3 (optional)

- [ ] **Export/Import**
  - [ ] Export to HAR format
  - [ ] Import Whistle rules
  - [ ] Import Charles rules
  - [ ] Share collections

- [ ] **Testing**
  - [ ] Unit tests for rule matching
  - [ ] Integration tests for proxy
  - [ ] UI automation tests
  - [ ] Performance testing

## 🔨 How to Continue Development

### 1. Build & Run
```bash
cd apps/ios
tuist generate  # If project structure changes
open PostGate.xcodeproj
# Select PostGate scheme, run on simulator
```

### 2. Key Files to Know

**Main App:**
- `PostGate/Sources/App/AppState.swift` - Central state
- `PostGate/Sources/Views/` - SwiftUI views (TODO: implement)
- `PostGate/Sources/Services/` - All services

**VPN Extension:**
- `PostGateVPN/Sources/PacketTunnelProvider.swift` - Entry point
- `PostGateVPN/Sources/ProxyServer.swift` - Core proxy logic

**Shared:**
- `Shared/Sources/Models/Models.swift` - All data models
- `Shared/Sources/RustCore/RustCore.swift` - FFI wrapper

### 3. Adding a New Rule Action

Example: Implement "Delay" action

1. **Update ProxyServer.swift:**
```swift
case "delay":
    if let seconds = action["value"] as? TimeInterval {
        Thread.sleep(forTimeInterval: seconds)
        return originalPacket
    }
```

2. **Test with rule:**
```json
{
  "pattern": "*.example.com",
  "action": {"type": "delay", "value": 2.0}
}
```

### 4. Debugging VPN Extension

- Enable VPN extension logging in Console.app
- Filter by subsystem: `com.postgate.ios.vpn`
- Check ProxyServer logs for packet processing
- Verify rules loaded via `getStatus` IPC message

### 5. Testing HTTPS Interception

1. Generate certificate in Settings
2. Install .mobileconfig profile on device
3. Trust certificate in Settings > General > About > Certificate Trust
4. Enable VPN
5. Visit https:// site
6. Check CaptureView for captured request

## 📝 Code Patterns

### Adding a New Service

```swift
import Foundation
import PostGateShared

@MainActor
class MyService: ObservableObject {
    @Published var state: SomeState
    
    private let storage: StorageService
    
    init(storage: StorageService) {
        self.storage = storage
    }
    
    func doSomething() async throws {
        // Implementation
    }
}
```

### Adding a New View

```swift
import SwiftUI
import PostGateShared

struct MyView: View {
    @EnvironmentObject private var appState: AppState
    
    var body: some View {
        VStack {
            // UI
        }
        .navigationTitle("My View")
    }
}
```

### IPC Message to VPN Extension

```swift
// From main app
let message = AppMessage(type: "updateRules", payload: rulesData)
let data = try JSONEncoder().encode(message)

try await vpnManager.connection.sendProviderMessage(data) { response in
    // Handle response
}
```

## 🐛 Common Issues

**Issue:** Build fails with "No such module PostGateShared"  
**Fix:** Clean build folder (Cmd+Shift+K), rebuild Shared framework first

**Issue:** VPN tunnel fails to start  
**Fix:** Check entitlements, verify App Group ID matches

**Issue:** Rules not updating in extension  
**Fix:** Verify IPC message encoding, check extension logs

**Issue:** Can't capture HTTPS traffic  
**Fix:** Certificate must be installed AND trusted on device

## 📚 Useful Links

- [STATUS.md](./STATUS.md) - Detailed implementation status
- [CLAUDE.md](../../CLAUDE.md) - Full project specification
- [Tuist Documentation](https://docs.tuist.io)
- [Network Extension Guide](https://developer.apple.com/documentation/networkextension)
