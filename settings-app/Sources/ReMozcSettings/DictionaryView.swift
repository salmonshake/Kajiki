import SettingsCore
import SwiftUI

struct DictionaryView: View {
    let viewModel: SettingsViewModel

    @State private var showResetConfirmation = false
    @State private var searchText = ""

    var body: some View {
        Form {
            Section {
                Toggle(isOn: viewModel.binding(\.learningEnabled)) {
                    SettingRowLabel(
                        title: viewModel.text(.learningEnabledLabel),
                        subtitle: viewModel.text(.learningEnabledHelp)
                    )
                }
                .accessibilityHint(viewModel.text(.learningEnabledHelp))

                LabeledContent {
                    Button(role: .destructive) {
                        showResetConfirmation = true
                    } label: {
                        Text(viewModel.text(.resetButton))
                    }
                } label: {
                    SettingRowLabel(
                        title: viewModel.text(.resetLearningLabel),
                        subtitle: viewModel.text(.resetLearningHelp)
                    )
                }
                .accessibilityHint(viewModel.text(.resetLearningHelp))
            } header: {
                HStack(spacing: Theme.spaceSM) {
                    Text(viewModel.text(.dictionarySectionLearning))
                    if viewModel.didResetLearning {
                        Text(viewModel.text(.resetCompletedBadge))
                            .font(.system(size: 12, weight: .medium))
                            .foregroundStyle(Theme.successText)
                            .padding(.horizontal, Theme.spaceSM)
                            .padding(.vertical, 2)
                            .background(Theme.successBg, in: Capsule())
                    }
                }
            }

            Section {
                VStack(alignment: .leading, spacing: Theme.spaceMD) {
                    HStack(spacing: Theme.spaceSM) {
                        TextField(viewModel.text(.dictSearchPlaceholder), text: $searchText)
                            .textFieldStyle(.roundedBorder)
                        Button(viewModel.text(.dictImportButton)) {}
                        Button(viewModel.text(.dictAddButton)) {}
                    }

                    VStack(spacing: Theme.spaceSM) {
                        Text(viewModel.text(.dictEmptyTitle))
                            .font(.system(size: 13, weight: .semibold))
                        Text(viewModel.text(.dictEmptyBody))
                            .font(.system(size: 12))
                            .foregroundStyle(.secondary)
                            .multilineTextAlignment(.center)
                    }
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, Theme.spaceXL)
                }
                .disabled(true)
            } header: {
                HStack(spacing: Theme.spaceSM) {
                    Text(viewModel.text(.dictionarySectionUserDict))
                    ComingSoonBadge(text: viewModel.text(.comingSoonBadge))
                }
            }
        }
        .formStyle(.grouped)
        .alert(viewModel.text(.resetAlertTitle), isPresented: $showResetConfirmation) {
            Button(viewModel.text(.resetAlertCancel), role: .cancel) {}
            Button(viewModel.text(.resetAlertConfirm), role: .destructive) {
                viewModel.resetLearningHistory()
            }
        } message: {
            Text(viewModel.text(.resetAlertMessage))
        }
        .alert(
            viewModel.text(.resetErrorTitle),
            isPresented: Bindable(viewModel).resetErrorAlertPresented
        ) {
            Button("OK", role: .cancel) {}
        }
    }
}
