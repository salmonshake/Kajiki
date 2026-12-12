import AppKit
import SettingsCore
import SwiftUI

/// Quits when the settings window is closed, like System Settings: otherwise
/// the app stays in the Dock with no window, and clicking it does not bring one back.
@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate {
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        true
    }
}

@main
struct ReMozcSettingsApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var appDelegate
    @State private var viewModel = SettingsViewModel()

    var body: some Scene {
        // One settings window (no File > New Window).
        Window(viewModel.text(.windowTitle), id: "settings") {
            ContentView(viewModel: viewModel)
                .frame(minWidth: Theme.windowMinWidth, minHeight: Theme.windowMinHeight)
        }
        .defaultSize(width: Theme.windowWidth, height: Theme.windowHeight)
        .windowResizability(.contentMinSize)
    }
}

struct ContentView: View {
    let viewModel: SettingsViewModel
    @State private var selectedCategory: SidebarCategory? = .general

    var body: some View {
        NavigationSplitView {
            List(SidebarCategory.allCases, selection: $selectedCategory) { category in
                Label(viewModel.text(category.titleKey), systemImage: category.systemImage)
                    .tag(category)
            }
            .listStyle(.sidebar)
            .navigationSplitViewColumnWidth(
                min: Theme.sidebarWidth,
                ideal: Theme.sidebarWidth,
                max: Theme.sidebarWidth
            )
        } detail: {
            let active = selectedCategory ?? .general
            VStack(spacing: 0) {
                HStack {
                    Text(viewModel.text(active.titleKey))
                        .font(.system(size: 17, weight: .semibold))
                    Spacer()
                    Text(viewModel.text(.autoSaveStatus))
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                }
                .padding(.horizontal, Theme.spaceXL)
                .padding(.vertical, Theme.spaceMD)

                Divider()

                switch active {
                case .general:
                    GeneralView(viewModel: viewModel)
                case .input:
                    InputView(viewModel: viewModel)
                case .prediction:
                    PredictionView(viewModel: viewModel)
                case .dictionary:
                    DictionaryView(viewModel: viewModel)
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
            .background(Color(nsColor: .windowBackgroundColor))
        }
        .onChange(of: selectedCategory) {
            viewModel.clearResetBadge()
        }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            viewModel.checkInputSourceRegistration()
        }
    }
}
