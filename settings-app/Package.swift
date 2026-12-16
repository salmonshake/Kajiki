// swift-tools-version: 6.0
// Kajiki's settings application (bundled inside Kajiki.app/Contents/Resources).
// Build the .app with scripts/build-settings-app.sh.
import PackageDescription

let package = Package(
    name: "KajikiSettings",
    platforms: [.macOS(.v14)],
    targets: [
        // Settings model, settings.json I/O, localization: no UI, tested by SettingsCoreTests.
        .target(name: "SettingsCore"),
        // The SwiftUI app.
        .executableTarget(name: "KajikiSettings", dependencies: ["SettingsCore"]),
        // `swift test`: Swift Testing. Needs Xcode (its macro plugins are not in the
        // Command Line Tools); the app itself still builds with either.
        .testTarget(name: "SettingsCoreTests", dependencies: ["SettingsCore"]),
    ]
)
