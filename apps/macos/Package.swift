// swift-tools-version: 6.0
import PackageDescription
import Foundation

// Keep experimental Rust archives separate from the universal release library.
let coreDir = ProcessInfo.processInfo.environment["OPENUU_TSNET_TRIPLE"]
    .map { "../../target/\($0)/release" } ?? "../../target/release"

let package = Package(
    name: "OpenUUMacOS",
    platforms: [
        .macOS(.v14)
    ],
    products: [
        .executable(name: "OpenUUApp", targets: ["OpenUUApp"])
    ],
    targets: [
        .systemLibrary(
            name: "COpenUUCore",
            path: "Sources/COpenUUCore"
        ),
        .executableTarget(
            name: "OpenUUApp",
            dependencies: ["COpenUUCore"],
            path: "Sources/OpenUUApp",
            linkerSettings: [
                .unsafeFlags(["-L\(coreDir)", "-lopenuu_core"]),
                .linkedFramework("ScreenCaptureKit"),
                .linkedFramework("VideoToolbox"),
                .linkedFramework("CoreMedia"),
                .linkedFramework("CoreVideo"),
                .linkedFramework("AVFoundation"),
                .linkedFramework("AudioToolbox"),
                .linkedFramework("CoreAudio"),
                .linkedFramework("AppKit"),
                .linkedFramework("CoreGraphics"),
                .linkedFramework("Security"),
                .linkedFramework("ServiceManagement"),
                .linkedFramework("SystemConfiguration"),
                .linkedFramework("IOKit"),
            ]
        )
    ]
)
