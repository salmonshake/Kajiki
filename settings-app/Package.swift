// swift-tools-version: 6.0
// Kajiki's settings application (bundled inside Kajiki.app/Contents/Resources).
// Build the .app with scripts/build-settings-app.sh.
import PackageDescription

let package = Package(
    name: "KajikiSettings",
    platforms: [.macOS(.v14)],
    targets: [
        // Settings model, settings.json I/O, localization: no UI, checked by SettingsCoreCheck.
        .target(name: "SettingsCore"),
        // The SwiftUI app.
        .executableTarget(name: "KajikiSettings", dependencies: ["SettingsCore"]),
        // `swift test` needs Xcode; this runner checks SettingsCore with the Command Line Tools.
        .executableTarget(name: "SettingsCoreCheck", dependencies: ["SettingsCore"]),
    ]
)
