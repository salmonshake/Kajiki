import AppKit
import SettingsCore
import SwiftUI

enum Theme {
    static let sidebarWidth: CGFloat = 196
    static let windowWidth: CGFloat = 720
    static let windowHeight: CGFloat = 520
    static let windowMinWidth: CGFloat = 640
    static let windowMinHeight: CGFloat = 440

    static let spaceXS: CGFloat = 4
    static let spaceSM: CGFloat = 8
    static let spaceMD: CGFloat = 12
    static let spaceLG: CGFloat = 16
    static let spaceXL: CGFloat = 20

    static let radiusLG: CGFloat = 10

    static let warningBg = adaptiveColor(light: 0xFFF4DB, dark: 0x332611)
    static let warningBorder = adaptiveColor(light: 0xB26A00, dark: 0xD4901F)
    static let warningText = adaptiveColor(light: 0x663D00, dark: 0xFFD68A)
    static let successBg = adaptiveColor(light: 0xE6F6EC, dark: 0x153322)
    static let successText = adaptiveColor(light: 0x135E32, dark: 0x7EE2A8)
    static let badgeBg = adaptiveColor(light: 0xE5E5EA, dark: 0x3A3A3F)

    private static func adaptiveColor(light: UInt32, dark: UInt32) -> Color {
        Color(nsColor: NSColor(name: nil) { appearance in
            let isDark = appearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
            let hex = isDark ? dark : light
            let r = CGFloat((hex >> 16) & 0xFF) / 255.0
            let g = CGFloat((hex >> 8) & 0xFF) / 255.0
            let b = CGFloat(hex & 0xFF) / 255.0
            return NSColor(srgbRed: r, green: g, blue: b, alpha: 1.0)
        })
    }
}

enum SidebarCategory: String, CaseIterable, Identifiable {
    case general
    case input
    case prediction
    case dictionary

    var id: String { rawValue }

    var titleKey: StringKey {
        switch self {
        case .general: return .categoryGeneral
        case .input: return .categoryInput
        case .prediction: return .categoryPrediction
        case .dictionary: return .categoryDictionary
        }
    }

    var systemImage: String {
        switch self {
        case .general: return "gearshape"
        case .input: return "keyboard"
        case .prediction: return "wand.and.stars"
        case .dictionary: return "book.closed"
        }
    }
}

struct ComingSoonBadge: View {
    let text: String

    var body: some View {
        Text(text)
            .font(.system(size: 11, weight: .medium))
            .foregroundStyle(.secondary)
            .padding(.horizontal, Theme.spaceSM)
            .padding(.vertical, 2)
            .background(Theme.badgeBg, in: Capsule())
    }
}

struct SettingRowLabel: View {
    let title: String
    var subtitle: String? = nil

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(title)
            if let subtitle {
                Text(subtitle)
                    .font(.system(size: 11))
                    .foregroundStyle(.secondary)
            }
        }
    }
}

struct UnregisteredBannerView: View {
    let viewModel: SettingsViewModel

    var body: some View {
        HStack(alignment: .top, spacing: Theme.spaceMD) {
            Image(systemName: "exclamationmark.triangle.fill")
                .foregroundStyle(Theme.warningText)
                .padding(.top, 2)
            VStack(alignment: .leading, spacing: Theme.spaceXS) {
                Text(viewModel.text(.unregisteredBannerTitle))
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(Theme.warningText)
                Text(viewModel.text(.unregisteredBannerBody))
                    .font(.system(size: 12))
                    .foregroundStyle(Theme.warningText)
            }
            Spacer(minLength: Theme.spaceSM)
            Button(viewModel.text(.unregisteredBannerButton)) {
                viewModel.openInputSourcesSettings()
            }
        }
        .padding(Theme.spaceMD)
        .background(Theme.warningBg, in: RoundedRectangle(cornerRadius: Theme.radiusLG))
        .overlay(
            RoundedRectangle(cornerRadius: Theme.radiusLG)
                .stroke(Theme.warningBorder, lineWidth: 1)
        )
    }
}
