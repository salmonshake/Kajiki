import SettingsCore
import SwiftUI

struct InputView: View {
    let viewModel: SettingsViewModel

    @State private var katakanaEnabled = true
    @State private var fullwidthRomanEnabled = false
    @State private var halfwidthKatakanaEnabled = false
    @State private var typingMethod = 0

    var body: some View {
        Form {
            Section(viewModel.text(.inputSectionCharacters)) {
                LabeledContent(viewModel.text(.punctuationLabel)) {
                    Picker("", selection: viewModel.binding(\.punctuation)) {
                        Text(viewModel.text(.punctuationToutenKuten)).tag(Punctuation.toutenKuten)
                        Text(viewModel.text(.punctuationCommaPeriod)).tag(Punctuation.commaPeriod)
                        Text(viewModel.text(.punctuationToutenPeriod)).tag(Punctuation.toutenPeriod)
                        Text(viewModel.text(.punctuationCommaKuten)).tag(Punctuation.commaKuten)
                    }
                    .labelsHidden()
                    .pickerStyle(.menu)
                }

                LabeledContent(viewModel.text(.slashKeyLabel)) {
                    Picker("", selection: viewModel.binding(\.slashKey)) {
                        Text(viewModel.text(.slashKeyNakaguro)).tag(SlashKey.nakaguro)
                        Text(viewModel.text(.slashKeySlash)).tag(SlashKey.slash)
                    }
                    .labelsHidden()
                    .pickerStyle(.menu)
                }

                LabeledContent(viewModel.text(.yenKeyLabel)) {
                    Picker("", selection: viewModel.binding(\.yenKey)) {
                        Text(viewModel.text(.yenKeyYen)).tag(YenKey.yen)
                        Text(viewModel.text(.yenKeyBackslash)).tag(YenKey.backslash)
                    }
                    .labelsHidden()
                    .pickerStyle(.menu)
                }

                Toggle(isOn: viewModel.binding(\.fullwidthDigits)) {
                    SettingRowLabel(
                        title: viewModel.text(.fullwidthDigitsLabel),
                        subtitle: viewModel.text(.fullwidthDigitsHelp)
                    )
                }
                .accessibilityHint(viewModel.text(.fullwidthDigitsHelp))

                Toggle(isOn: viewModel.binding(\.spaceHalfwidth)) {
                    SettingRowLabel(
                        title: viewModel.text(.spaceHalfwidthLabel),
                        subtitle: viewModel.text(.spaceHalfwidthHelp)
                    )
                }
                .accessibilityHint(viewModel.text(.spaceHalfwidthHelp))
            }

            Section {
                LabeledContent {
                    HStack(spacing: Theme.spaceMD) {
                        Toggle(viewModel.text(.inputModeKatakana), isOn: $katakanaEnabled)
                            .toggleStyle(.checkbox)
                        Toggle(viewModel.text(.inputModeFullwidthRoman), isOn: $fullwidthRomanEnabled)
                            .toggleStyle(.checkbox)
                        Toggle(viewModel.text(.inputModeHalfwidthKatakana), isOn: $halfwidthKatakanaEnabled)
                            .toggleStyle(.checkbox)
                    }
                } label: {
                    SettingRowLabel(
                        title: viewModel.text(.inputModesLabel),
                        subtitle: viewModel.text(.inputModesHelp)
                    )
                }
                .disabled(true)

                LabeledContent {
                    Picker("", selection: $typingMethod) {
                        Text(viewModel.text(.typingMethodRomaji)).tag(0)
                        Text(viewModel.text(.typingMethodKana)).tag(1)
                    }
                    .labelsHidden()
                    .pickerStyle(.segmented)
                    .fixedSize()
                } label: {
                    SettingRowLabel(
                        title: viewModel.text(.typingMethodLabel),
                        subtitle: viewModel.text(.typingMethodHelp)
                    )
                }
                .disabled(true)
            } header: {
                HStack(spacing: Theme.spaceSM) {
                    Text(viewModel.text(.inputSectionModes))
                    ComingSoonBadge(text: viewModel.text(.comingSoonBadge))
                }
            }
        }
        .formStyle(.grouped)
    }
}
