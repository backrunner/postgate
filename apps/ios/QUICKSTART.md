# PostGate iOS quick start

Install Xcode with a simulator runtime, Tuist 4, pnpm and Rust via rustup. From the repository root run

    pnpm ios:build
    pnpm ios:generate
    open apps/ios/PostGate.xcworkspace

Choose the PostGate scheme and an iPhone or iPad simulator. For a physical device configure the signing team and the shared App Group. No VPN or CA profile is required.

To try the app offline, add a group in Rules and create a wildcard rule for *.test/* with a mock status of 200. Send https://example.test/demo in Replay. Open Capture to inspect the saved transaction. The source should be Mock.

See [the current feature list and test instructions](README.md) for limitations.
