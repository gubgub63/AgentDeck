// swift-tools-version:5.9
import PackageDescription

let package = Package(
    name: "AudioBridge",
    platforms: [
        .macOS(.v13)
    ],
    products: [
        .library(
            name: "AudioBridge",
            type: .static,
            targets: ["AudioBridge"])
    ],
    targets: [
        .target(
            name: "AudioBridge",
            path: "Sources/AudioBridge")
    ]
)
