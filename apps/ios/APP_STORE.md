# PostGate iOS release checklist

The iOS store product covers Replay, HTTP inspection, local rules, saved collections and HAR exchange. All reviewer workflows below work offline. Keep the desktop proxy and experimental extension out of the mobile listing. Review the current [App Review Guidelines](https://developer.apple.com/app-store/review/guidelines/) before submission, especially sections 2.1, 2.3, 4.2, 5.1, 5.4 and 5.5.

## Proposed English listing

| Field | Proposed value |
| --- | --- |
| Name | PostGate |
| Subtitle | HTTP Replay & HAR Inspector |
| Primary category | Developer Tools |
| Keywords | api,debug,rest,json,headers,requests,responses,testing,mock,network,developer,client |
| Support URL | https://postgate.alkinum.io/ios/support |
| Privacy policy URL | https://postgate.alkinum.io/ios/privacy |

Inspect an HTTP exchange, edit a request and test how your app handles a different response. PostGate opens HAR archives on your iPhone or iPad and lets you build a reusable collection of requests.

- Search by URL, filter by method or status, and check headers, timing and body previews.
- Try sample traffic offline. Mock a status, text response, file or redirect with local rules.
- Review a destination change before sending. Simulate latency or slower response delivery.
- Export a single transaction to Files. Pause Replay history or clear the workspace when testing is complete.

PostGate only shows imported traffic, examples and requests you initiate. No account is required. Use test data and review URLs, headers and bodies before sending or sharing.

## Notes for App Review

1. In Capture, choose Try Example Requests to inspect a bundled sample HAR. Open the first GET and select Response to see headers and JSON. In Overview, Export as HAR shows a privacy warning before opening Files.
2. Open Rules, tap New Group and name it. Tap + to add a wildcard rule for https://example.test/* with Mock Status 200. Save the rule.
3. In Replay, enter https://example.test/demo and tap Send (paper plane). The response is generated locally and labeled Mock. Open More (…) and choose Save to Collection. Reopen the request from Collections (books icon).
4. Change the rule action to Review Before Sending. Tap Send again and choose Drop. Dropping never contacts a server.
5. In Settings, review Privacy Policy, turn off Save Replay History or choose Erase Workspace. No sign-in, special hardware or permission is required for the example.
6. A request to a local development server can prompt for Local Network access. The app uses URLSession and the system trust store. It provides no VPN, configuration profile, certificate installation or traffic monitoring of other apps.

## Packaging and evidence

From the repository root run the build and generation commands in [Quick start](QUICKSTART.md). From apps/ios run the following local checks. Use separate paths for each candidate.

    python3 scripts/store_pages.py
    xcodebuild -workspace PostGate.xcworkspace -scheme PostGate -configuration Release -destination 'generic/platform=iOS' -derivedDataPath build/StoreDD CODE_SIGNING_ALLOWED=NO archive -archivePath build/PostGate.xcarchive
    python3 scripts/check_store.py build/PostGate.xcarchive
    python3 scripts/notices.py build/StoreDD

Review any changed license files and rebuild if needed. The static check inspects the bundle and linked dependencies. It cannot verify Apple account configuration, user consent, accessibility or App Review eligibility.

For English screenshots run PostGateUITests/testExampleArchive and PostGateUITests/testChangeHostRequiresReview in the PostGate scheme on an English iPhone 17 and 13-inch iPad Pro simulator. Supply the combined result bundle to the export script. It validates the actual PNG sizes and absence of alpha before copying originals. Check [current screenshot slots](https://developer.apple.com/help/app-store-connect/reference/app-information/screenshot-specifications/) each release.

    python3 scripts/store_screenshots.py path/to/Screens.xcresult build/StoreReview/Screenshots

## Before submission

- [ ] Confirm the seller, bundle ID com.postgate.ios, group.com.postgate.ios entitlement, availability, app name, version/build number and contact details in App Store Connect. Supply the actual review contact privately in App Store Connect.
- [ ] Publish the approved support and privacy pages through the docs release workflow. Verify both proposed URLs on a public network. Keep the app policy, generated public text and developer identity consistent.
- [ ] Confirm [App Privacy answers](https://developer.apple.com/app-store/app-privacy-details/) against the actual build and service practices. The app has no tracking or developer-operated data collection. The proposed answer is Data Not Collected. Users initiate requests to their own destinations. Review any support, hosting, analytics or SDK changes before confirming. Complete the age rating and rights questionnaires for the actual markets.
- [ ] Check the privacy report in Organizer. App preferences use CA92.1. The shared framework has C617.1 for file metadata access by Rust symbolication within the app bundle. GRDB supplies its own manifest. See [Apple API reasons](https://developer.apple.com/documentation/bundleresources/app-privacy-configuration/nsprivacyaccessedapitypes/nsprivacyaccessedapitype).
- [ ] Reassess [export compliance](https://developer.apple.com/help/app-store-connect/reference/app-information/export-compliance-documentation-for-encryption/) if dependencies change. This build uses system TLS and file protection. The release graph excludes the prototype CA and its crypto library. ITSAppUsesNonExemptEncryption is false on this basis.
- [ ] Test the signed installation on physical devices including permission denial, local HTTPS, Files import/export, cancellation, device lock, upgrade, backgrounding, VoiceOver and deletion. Include the oldest supported OS. Replace prototype installations only after dealing with any legacy CA as described in the README.
- [ ] Archive with the authorized team, validate in Xcode Organizer, and export for App Store Connect. Check the exported app with the command below. Check App Store Connect processing, run a TestFlight smoke test and obtain publication approval before submitting. These are separate milestones.

    python3 scripts/check_store.py path/to/Payload/PostGate.app --distribution
