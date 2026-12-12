import SettingsCore
import SwiftUI

struct PredictionView: View {
    let viewModel: SettingsViewModel

    @State private var typoCorrection = false
    @State private var candidateLayout = 0
    @State private var showEmojiSymbols = false

    var body: some View {
        Form {
            Section(viewModel.text(.predictionSectionPredictions)) {
                Toggle(isOn: viewModel.binding(\.predictionEnabled)) {
                    SettingRowLabel(
                        title: viewModel.text(.predictionEnabledLabel),
                        subtitle: viewModel.text(.predictionEnabledHelp)
                    )
                }
                .accessibilityHint(viewModel.text(.predictionEnabledHelp))

                LabeledContent {
                    Stepper(
                        value: viewModel.binding(\.predictionMinChars),
                        in: RemozcSettings.minPredictionMinChars...RemozcSettings.maxPredictionMinChars
                    ) {
                        Text("\(viewModel.settings.predictionMinChars) \(viewModel.text(.predictionMinCharsUnit))")
                            .monospacedDigit()
                    }
                } label: {
                    SettingRowLabel(
                        title: viewModel.text(.predictionMinCharsLabel),
                        subtitle: viewModel.text(.predictionMinCharsHelp)
                    )
                }
                .disabled(!viewModel.settings.predictionEnabled)
                .accessibilityHint(viewModel.text(.predictionMinCharsHelp))

                LabeledContent {
                    Stepper(
                        value: viewModel.binding(\.predictionCount),
                        in: RemozcSettings.minPredictionCount...RemozcSettings.maxPredictionCount
                    ) {
                        Text("\(viewModel.settings.predictionCount) \(viewModel.text(.predictionCountUnit))")
                            .monospacedDigit()
                    }
                } label: {
                    SettingRowLabel(
                        title: viewModel.text(.predictionCountLabel),
                        subtitle: viewModel.text(.predictionCountHelp)
                    )
                }
                .disabled(!viewModel.settings.predictionEnabled)
                .accessibilityHint(viewModel.text(.predictionCountHelp))

                LabeledContent {
                    HStack(spacing: Theme.spaceSM) {
                        ComingSoonBadge(text: viewModel.text(.comingSoonBadge))
                        Toggle("", isOn: $typoCorrection)
                            .labelsHidden()
                            .disabled(true)
                    }
                } label: {
                    SettingRowLabel(
                        title: viewModel.text(.typoCorrectionLabel),
                        subtitle: viewModel.text(.typoCorrectionHelp)
                    )
                }
            }

            Section(viewModel.text(.predictionSectionCandidateWindow)) {
                LabeledContent(viewModel.text(.candidateFontSizeLabel)) {
                    Picker("", selection: viewModel.binding(\.candidateFontSize)) {
                        Text(viewModel.text(.candidateFontSizeSmall)).tag(CandidateFontSize.small)
                        Text(viewModel.text(.candidateFontSizeMedium)).tag(CandidateFontSize.medium)
                        Text(viewModel.text(.candidateFontSizeLarge)).tag(CandidateFontSize.large)
                    }
                    .labelsHidden()
                    .pickerStyle(.segmented)
                    .fixedSize()
                }

                LabeledContent {
                    HStack(spacing: Theme.spaceSM) {
                        ComingSoonBadge(text: viewModel.text(.comingSoonBadge))
                        Picker("", selection: $candidateLayout) {
                            Text(viewModel.text(.candidateLayoutVertical)).tag(0)
                            Text(viewModel.text(.candidateLayoutGrid)).tag(1)
                        }
                        .labelsHidden()
                        .pickerStyle(.segmented)
                        .fixedSize()
                        .disabled(true)
                    }
                } label: {
                    Text(viewModel.text(.candidateLayoutLabel))
                }

                LabeledContent {
                    HStack(spacing: Theme.spaceSM) {
                        ComingSoonBadge(text: viewModel.text(.comingSoonBadge))
                        Toggle("", isOn: $showEmojiSymbols)
                            .labelsHidden()
                            .disabled(true)
                    }
                } label: {
                    Text(viewModel.text(.showEmojiSymbolsLabel))
                }
            }
        }
        .formStyle(.grouped)
    }
}
