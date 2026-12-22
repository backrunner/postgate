## 2026-12-22 - Request Fidelity Fixes

### Summary

Requests, rules and archives now keep what you entered or imported, and PostGate says so when it can't.

### Changes

1. **Replay**
   - URLs with characters such as [ ] and | are percent-encoded instead of rejected, including imported ones
   - Details and exports show the HTTP version the server negotiated
   - Plain HTTP to a public host explains why iOS blocks it
   - Slow Throttle Response rules no longer run into the connection timeout
   - The keyboard no longer turns quotes and dashes into typographic ones

2. **cURL**
   - Import reads combined and attached short options such as -sX DELETE and -d'{}'
   - Forms, file references, unsupported methods and similar options show an error instead of importing a different request
   - Export uses --compressed in place of Accept-Encoding, pipes binary bodies and says when a body wasn't recorded

3. **Rules**
   - Wildcards ignore case in the host, and https://example.com/* also matches https://example.com
   - Rename works from an open group

4. **Capture**
   - Import says how many requests fall outside the latest 1,000
   - Repeated headers are joined instead of keeping the last one
   - Text in the charset its Content-Type declares is readable instead of shown as binary

5. **Settings**
   - The storage note describes the file protection the database uses

## 2026-12-15 - Desktop Color Theme

### Summary

The app now uses PostGate Desktop's black and white zinc theme instead of indigo. Color is kept for meaning: methods, status codes, JSON values, warnings and destructive actions.

### Changes

1. **Theme**
   - The accent is near-black in light appearance and near-white in dark, the desktop's primary color
   - Filled buttons use the accent with a contrasting title, and switches are near-black in light appearance and light gray in dark
   - Rule, action and group icons sit in neutral tiles instead of colored ones
   - On iPad the selected request has a quiet gray fill and keeps its normal text colors, and in dark appearance the sidebar highlights its selection in gray

2. **Methods and bodies**
   - Methods use the desktop's colors: GET emerald, POST blue, PUT and PATCH amber, DELETE red and others gray
   - JSON previews use the desktop's colors: purple keys, amber strings, emerald numbers and orange literals

## 2026-12-15 - Layout and Design Polish

### Summary

Reviewed every screen on iPhone and iPad in light and dark appearance, portrait and landscape, and small to accessibility text sizes, and fixed the layouts that crowded, clipped or hid content.

### Changes

1. **Capture**
   - On iPad the list column widens with the window and with larger text, and a narrow row drops the source, then the duration, before shortening the host
   - With no history, iPad shows the ways to start in the detail beside a quiet list, and search appears once there are requests to search
   - Empty states scroll when they don't fit, so no button sits beneath the tab bar in landscape on iPhone

2. **Replay**
   - The URL matches the method chip's size, so a typical host fits on the first line instead of leaving "https://" on its own
   - At accessibility text sizes, Add Header and Presets stack instead of wrapping side by side, and on iPhone the URL takes the full width below the method
   - View Full Response opens on the Response section; View Details beside the response opens on Overview
   - Save to Collection opens as a centered sheet on iPad instead of a tall panel at the bottom of the screen

3. **Rules**
   - Action names in the picker use the primary text color instead of the accent tint
   - Status code, delay and rate are labeled rows with their unit and a menu of common values; at accessibility text sizes the label sits above the value
   - A group's Edit Rules command moved into its More menu, so the group name keeps its place in the bar
   - At accessibility text sizes, rule and group names move below the icon when they can't share a line with the switch

4. **Settings and help**
   - Clear Capture History and Erase Workspace dim when unavailable, with matching icon and title colors
   - Help & Support and Privacy Policy use primary text and name the current buttons and menus; the website copies match

5. **Collections**
   - Saved requests stack the method above the name at accessibility text sizes

## 2026-12-15 - Replay Redesign and iPad Layout

### Summary

Rebuilt Replay around the request line and its response, and fixed iPad layouts where titles, content and the Capture list sat apart from each other or out of view.

### Changes

1. **Replay**
   - The method menu and URL lead the editor in one row; the title stays inline in the bar
   - The response card shows the status, timing, size, type and a highlighted body preview, and links to the full response; the form scrolls to it when a response arrives
   - On iPads wide enough for both, the response appears beside the request with its body and headers
   - Header presets open from a labeled Presets menu that shows each preset's value
   - Done appears only on iPhone; on iPad the keyboard's own key dismisses it, so Send never moves into an overflow menu beside the tab bar

2. **iPad layout**
   - On iPad the tab bar names each tab instead of a large title, and the Capture list shows its title and count as a column header
   - The Capture list stays beside the detail, including in narrow portrait windows
   - Content kept to a readable width is centered in the area beside the sidebar

3. **Tests and screenshots**
   - UI tests start in portrait, select tabs from the sidebar when it's shown, handle iPad and hardware keyboards, and scroll to rule actions that larger text pushes out of view
   - App Store screenshots regenerated for the new layout

## 2026-12-14 - Interface Redesign

### Summary

Rebuilt the iPhone and iPad interface on standard SwiftUI components so it follows the Human Interface Guidelines and adopts Liquid Glass on iOS 26 and later while still supporting iOS 17.

### Changes

1. **Navigation and layout**
   - Tabs reordered to Capture, Replay, Rules, Settings with clearer symbols; iPad uses an adaptable sidebar
   - Capture uses a split view: list beside the detail on iPad, push navigation on iPhone
   - Forms and lists use inset grouped styles at a readable width; custom outlined fields and black buttons removed
   - Indigo accent color with high-contrast variants; status and method colors meet WCAG AA in both appearances

2. **Capture and details**
   - Method chips and colored status codes; swipe to delete or replay; context menu to copy URL or cURL and filter by host
   - Pinned Overview / Request / Response control that remembers the last section
   - JSON formatted and highlighted without reordering keys; image previews; hex dump for binary bodies

3. **Replay**
   - Send in the toolbar (Command-Return on a keyboard), inline URL and header validation
   - Header rows with presets and a Bulk Edit mode; Format JSON and one-tap Content-Type fix
   - Paste a cURL command into the URL field to import it; Copy as cURL; response summary with preview

4. **Rules**
   - Action icons and descriptions, typed inputs with common values, live Try It pattern check
   - Duplicate, delete and enable from context menus; unsaved edits are protected

5. **Quality**
   - AppState uses Observation so typing in Replay no longer re-renders every tab
   - Titled error alerts, transient confirmations with haptics and VoiceOver announcements
   - New unit tests for cURL, header rows, JSON formatting, filters and storage; UI tests updated

## 2026-10-07 - iOS App Initial Structure

### Summary

Created the complete initial structure for PostGate iOS, a mobile-first MITM proxy with VPN-based traffic capture.

### What Was Built

1. **Project Structure**
   - Tuist-based project configuration
   - Three targets: PostGate (main app), PostGateVPN (Network Extension), PostGateShared (shared framework)
   - Proper entitlements for Network Extension, App Groups, Keychain Sharing, and CloudKit

2. **SwiftUI Views**
   - CaptureView: Traffic inspection with process filtering
   - RulesView: Graphical rule configuration
   - ReplayView: Request replay (stub)
   - SettingsView: CA certificate management, VPN control
   - InterceptView: Burp-style request modification modal

3. **Service Layer**
   - VPNService: Manages Network Extension lifecycle
   - CertificateService: CA cert generation, Keychain storage, CloudKit sync
   - StorageService: SQLite persistence via GRDB
   - KeychainService: Secure credential storage
   - CloudKitService: iCloud sync for certs and rules
   - ProxyService: Local HTTP proxy (fallback mode)

4. **Data Models**
   - CapturedRequest: Request/response capture with process info
   - RuleGroup & Rule: Whistle-compatible rule system
   - InterceptRequest: In-flight request modification
   - CACertificate: Certificate with sync metadata

5. **Network Extension**
   - PacketTunnelProvider: VPN entry point
   - ProxyServer: Packet processing and HTTP proxy
   - IP packet parsing foundation
   - Process information extraction (stub)

6. **Rust Core (uniffi)**
   - Certificate generation with rcgen
   - Rule matching engine (wildcard, regex, domain patterns)
   - HTTP request parsing and modification
   - Swift bindings via uniffi
   - Build script for XCFramework

7. **Documentation**
   - IMPLEMENTATION.md: Complete setup and development guide
   - QUICKSTART.md: Quick start instructions
   - TODO.md: Comprehensive task list
   - README.md: Project overview

### Architecture Highlights

- **VPN-based capture**: System-wide packet interception via Network Extension
- **Process filtering**: Identify traffic by app/process (iOS limitations apply)
- **Rust core**: Shared proxy logic with desktop via uniffi FFI
- **CloudKit sync**: Share CA certificates and rules with desktop
- **Burp-style intercept**: Pause and modify requests/responses in-flight

### What's Not Done Yet

The structure is complete but needs implementation of:

1. **Core VPN Logic**
   - Full IP packet parsing and TCP reassembly
   - TLS interception with CA certificate
   - HTTP/2 and WebSocket handling

2. **Intercept Flow**
   - IPC between VPN extension and main app
   - Request queueing and timeout handling

3. **UI Polish**
   - Request body viewers (JSON, images, etc.)
   - Timing waterfall charts
   - Advanced filtering

4. **Desktop Integration**
   - Bidirectional CloudKit sync
   - HAR import/export

See TODO.md for complete list.

### Development Workflow

```bash
# Build Rust core
cd apps/ios/PostGateCore
./build-xcframework.sh

# Generate Xcode project
cd apps/ios
tuist generate

# Open in Xcode
open PostGate.xcworkspace
```

### Important Notes

- **Network Extension entitlement required**: Must request from Apple (1-2 week approval)
- **Device-only testing**: VPN doesn't work in iOS Simulator
- **iOS 17.0+ required**: Uses latest Network Extension APIs
- **Paid Apple Developer account**: Required for Network Extension

### Next Steps

1. Request Network Extension entitlement from Apple
2. Implement TCP stream reassembly in ProxyServer
3. Add TLS interception with CA certificate
4. Build intercept IPC mechanism
5. Implement request body viewers
6. Test on real device with various apps

This provides a solid foundation for building a full-featured iOS MITM proxy that syncs with the desktop version.
