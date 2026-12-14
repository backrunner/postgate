// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "PostGate",
    dependencies: [
        .package(url: "https://github.com/groue/GRDB.swift.git", from: "7.0.0"),
    ]
)
