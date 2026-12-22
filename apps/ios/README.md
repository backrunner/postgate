# PostGate for iPhone and iPad

PostGate for iOS 17 and later inspects HAR files and HTTP requests sent from Replay. It uses SwiftUI, GRDB, SQLite and a Rust rule matcher. For setup see [Quick start](QUICKSTART.md). The [store checklist and review notes](APP_STORE.md) describe the shipping target.

## Work with requests

- **Capture** can load example requests or import a HAR archive up to 16 MiB. The list, filters and search cover the latest 1,000 requests. On iPad the list sits beside the selected request; on iPhone a request opens on its own page. Swipe a row to delete it or open it in Replay. Touch and hold a row to copy its URL or a cURL command, or to show only its host. Filters cover method, status class, source and host. The More menu imports another archive or clears history, which deletes all records, including those hidden by filters. Pull to refresh.
- **Details** loads headers, timing and body previews on demand. JSON bodies are formatted and highlighted without reordering keys, images preview inline and binary bodies show a hex dump. Copy URL, Copy as cURL and Export as HAR are in the More menu and at the end of Overview. Export writes one transaction to a destination you choose. Edit in Replay copies a text request into a draft without sending it.
- **Replay** uses an ephemeral URLSession with normal iOS trust and transport policy, so plain HTTP reaches only local addresses. Redirects stop at the first response. Text request bodies are limited to 1 MiB and response captures to 4 MiB. Choose the HTTP method beside the URL. Edit headers as rows with common presets, or choose Bulk Edit for Name: Value text. Paste a cURL command into the URL field to import its method, URL, headers and body. A command Replay can’t represent, such as a form or file upload, shows an error and leaves the draft unchanged. Send from the toolbar, or press Command-Return on a hardware keyboard. The response appears below the request with a body preview, or beside it on a wide iPad; open it for timing, headers and the full body. The More menu saves a copy to a collection, copies the request as cURL or clears it. Collections opens and manages saved requests, which survive clearing history.
- **Rules** uses the first enabled match in the ordered groups. Match by URL, pattern and optional method, and use Try It to check a URL against the pattern before saving. Mock status, mock body, mock file and redirect create local responses. File rules store a snapshot of at most 1 MiB. Delay and Response speed simulate slower requests and response consumption in Replay. CORS changes the captured response header. Request headers applies to outgoing traffic. Change host requires review and keeps only Accept and Content-Type. Review before sending lets you edit, forward once or drop. To reorder or delete rules in a group, choose Edit Rules in its More menu.
- **Settings** controls the appearance and whether Replay saves new history. Imports are explicit writes and always persist. Clear Capture History deletes captured requests only. Erase Workspace deletes the history, collections, rules, file copies, and draft while retaining preferences. Read the privacy policy, support instructions and licenses offline.

PostGate masks common credential headers in history and exported transactions. Saved requests omit these headers. URLs, bodies, custom headers and rules can still contain private data. Use test data and check exports before sharing. The App Group keeps earlier installations on the same database. The database stays encrypted after a restart until the device is first unlocked and is excluded from backup.

## Scope

Only requests initiated by the user in Replay and explicitly opened archives are available. PostGate does not configure a VPN, intercept other applications, install certificates or sync with a cloud service. The experimental PostGateVPN target has no transport and fails before configuring routes. The app has no dependency on that target. See [Apple TN3120](https://developer.apple.com/documentation/technotes/tn3120-expected-use-cases-for-network-extension-packet-tunnel-providers).

The files in Development are preserved prototype sources outside the app and test targets. The default Rust build omits certificate-lab. If you used the older development prototype, remove its CA in that build before replacing it. Remove any installed test profile separately in iOS Settings. Erase Workspace applies to the current app database and draft.

## Build and test

Build the XCFramework before generating the workspace. It contains device arm64 and simulator arm64/x86_64 slices. Rebuild after editing Rust. Run from apps/ios after setup, using an installed simulator.

    cargo test --locked --manifest-path PostGateCore/Cargo.toml
    cargo clippy --locked --manifest-path PostGateCore/Cargo.toml --all-targets -- -D warnings
    xcodebuild -workspace PostGate.xcworkspace -scheme PostGate -destination 'platform=iOS Simulator,name=iPhone 17e' -parallel-testing-enabled NO test

The UI tests use isolated preferences and a temporary database in Debug simulator builds. Network integration tests bind a temporary loopback listener. Signed device builds require the App Group in PostGate.entitlements.
