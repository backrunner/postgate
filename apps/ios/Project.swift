import ProjectDescription

let project = Project(
    name: "PostGate",
    organizationName: "PostGate",
    packages: [
        .remote(url: "https://github.com/groue/GRDB.swift.git", requirement: .exact("7.11.1"))
    ],
    settings: .settings(base: [
        "SWIFT_VERSION": "6.0",
        "MARKETING_VERSION": "0.1.0",
        "CURRENT_PROJECT_VERSION": "1",
    ]),
    targets: [
        .target(
            name: "PostGate",
            destinations: .iOS,
            product: .app,
            bundleId: "com.postgate.ios",
            deploymentTargets: .iOS("17.0"),
            infoPlist: .extendingDefault(with: [
                "UILaunchScreen": [:],
                "ITSAppUsesNonExemptEncryption": false,
                "UIRequiredDeviceCapabilities": ["arm64"],
                "UTImportedTypeDeclarations": [
                    [
                        "UTTypeIdentifier": "com.postgate.har",
                        "UTTypeDescription": "HTTP Archive",
                        "UTTypeConformsTo": ["public.json"],
                        "UTTypeTagSpecification": ["public.filename-extension": ["har"]],
                    ]
                ],
                "CFBundleShortVersionString": "$(MARKETING_VERSION)",
                "CFBundleDisplayName": "PostGate",
                "UIApplicationSceneManifest": ["UIApplicationSupportsMultipleScenes": false],
                "NSLocalNetworkUsageDescription": "Replay requests to development servers on your local network.",
                "NSAppTransportSecurity": ["NSAllowsLocalNetworking": true],
            ]),
            sources: ["PostGate/Sources/**"],
            resources: ["PostGate/Resources/**"],
            entitlements: .file(path: "PostGate/PostGate.entitlements"),
            dependencies: [.target(name: "PostGateShared")],
            settings: .settings(base: ["ASSETCATALOG_COMPILER_APPICON_NAME": "AppIcon"])
        ),
        // Keep the experimental extension buildable separately. No tunnel transport
        // is available yet, so the app must not embed or provision it.
        .target(
            name: "PostGateVPN",
            destinations: .iOS,
            product: .appExtension,
            bundleId: "com.postgate.ios.vpn",
            deploymentTargets: .iOS("17.0"),
            infoPlist: .extendingDefault(with: [
                "NSExtension": [
                    "NSExtensionPointIdentifier": "com.apple.networkextension.packet-tunnel",
                    "NSExtensionPrincipalClass": "$(PRODUCT_MODULE_NAME).PacketTunnelProvider",
                ]
            ]),
            sources: ["PostGateVPN/Sources/PacketTunnelProvider.swift"],
            entitlements: .file(path: "PostGateVPN/PostGateVPN.entitlements")
        ),
        .target(
            name: "PostGateShared",
            destinations: .iOS,
            product: .framework,
            bundleId: "com.postgate.ios.shared",
            deploymentTargets: .iOS("17.0"),
            infoPlist: .default,
            sources: ["Shared/Sources/**"],
            resources: ["Shared/Resources/**"],
            dependencies: [
                .package(product: "GRDB"),
                .xcframework(path: "PostGateCore/build/PostGateCore.xcframework"),
            ],
            settings: .settings(base: [
                "SWIFT_OBJC_BRIDGING_HEADER": "$(SRCROOT)/Shared/Sources/PostGateShared-Bridging-Header.h"
            ])
        ),
        .target(
            name: "PostGateTests",
            destinations: .iOS,
            product: .unitTests,
            bundleId: "com.postgate.ios.tests",
            deploymentTargets: .iOS("17.0"),
            infoPlist: .default,
            sources: ["PostGate/Tests/**"],
            dependencies: [.target(name: "PostGate"), .target(name: "PostGateShared")]
        ),
        .target(
            name: "PostGateUITests",
            destinations: .iOS,
            product: .uiTests,
            bundleId: "com.postgate.ios.uitests",
            deploymentTargets: .iOS("17.0"),
            infoPlist: .default,
            sources: ["PostGate/UITests/**"],
            dependencies: [.target(name: "PostGate")]
        ),
    ]
)
