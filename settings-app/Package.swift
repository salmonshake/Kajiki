// swift-tools-version: 6.0
// ReMozc's settings application (bundled inside ReMozc.app/Contents/Resources).
// Build the .app with scripts/build-settings-app.sh.
import PackageDescription

let package = Package(
    name: "ReMozcSettings",
    platforms: [.macOS(.v14)],
    targets: [
        // Settings model, settings.json I/O, localization: no UI, checked by SettingsCoreCheck.
        .target(name: "SettingsCore"),
        // The SwiftUI app.
        .executableTarget(name: "ReMozcSettings", dependencies: ["SettingsCore"]),
        // `swift test` needs Xcode; this runner checks SettingsCore with the Command Line Tools.
        .executableTarget(name: "SettingsCoreCheck", dependencies: ["SettingsCore"]),
    ]
)
