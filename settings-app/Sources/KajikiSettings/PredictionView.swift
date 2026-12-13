import SettingsCore
import SwiftUI

struct PredictionView: View {
    let viewModel: SettingsViewModel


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
                        in: KajikiSettings.minPredictionMinChars...KajikiSettings.maxPredictionMinChars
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
                        in: KajikiSettings.minPredictionCount...KajikiSettings.maxPredictionCount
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

                Toggle(isOn: viewModel.binding(\.typoCorrectionEnabled)) {
                    SettingRowLabel(
                        title: viewModel.text(.typoCorrectionLabel),
                        subtitle: viewModel.text(.typoCorrectionHelp)
                    )
                }
                .disabled(!viewModel.settings.predictionEnabled)
                .accessibilityHint(viewModel.text(.typoCorrectionHelp))

                Toggle(isOn: viewModel.binding(\.nextWordPredictionEnabled)) {
                    SettingRowLabel(
                        title: viewModel.text(.nextWordPredictionLabel),
                        subtitle: viewModel.text(.nextWordPredictionHelp)
                    )
                }
                .disabled(!viewModel.settings.predictionEnabled)
                .accessibilityHint(viewModel.text(.nextWordPredictionHelp))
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

                LabeledContent(viewModel.text(.candidateLayoutLabel)) {
                    Picker("", selection: viewModel.binding(\.candidateLayout)) {
                        Text(viewModel.text(.candidateLayoutVertical)).tag(CandidateLayout.list)
                        Text(viewModel.text(.candidateLayoutGrid)).tag(CandidateLayout.grid)
                    }
                    .labelsHidden()
                    .pickerStyle(.segmented)
                    .fixedSize()
                }

                Toggle(
                    viewModel.text(.showEmojiSymbolsLabel),
                    isOn: viewModel.binding(\.emojiCandidatesEnabled)
                )
            }
        }
        .formStyle(.grouped)
    }
}
