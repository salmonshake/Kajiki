import SettingsCore
import SwiftUI

struct InputView: View {
    let viewModel: SettingsViewModel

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

            Section(viewModel.text(.inputSectionModes)) {
                LabeledContent {
                    HStack(spacing: Theme.spaceMD) {
                        Toggle(viewModel.text(.inputModeKatakana), isOn: viewModel.binding(\.inputModes.katakana))
                            .toggleStyle(.checkbox)
                        Toggle(viewModel.text(.inputModeFullwidthRoman), isOn: viewModel.binding(\.inputModes.fullwidthRoman))
                            .toggleStyle(.checkbox)
                        Toggle(viewModel.text(.inputModeHalfwidthKatakana), isOn: viewModel.binding(\.inputModes.halfwidthKatakana))
                            .toggleStyle(.checkbox)
                    }
                } label: {
                    SettingRowLabel(
                        title: viewModel.text(.inputModesLabel),
                        subtitle: viewModel.text(.inputModesHelp)
                    )
                }
                .accessibilityHint(viewModel.text(.inputModesHelp))

                LabeledContent {
                    HStack(spacing: Theme.spaceSM) {
                        ComingSoonBadge(text: viewModel.text(.comingSoonBadge))
                        Picker("", selection: $typingMethod) {
                            Text(viewModel.text(.typingMethodRomaji)).tag(0)
                            Text(viewModel.text(.typingMethodKana)).tag(1)
                        }
                        .labelsHidden()
                        .pickerStyle(.segmented)
                        .fixedSize()
                        .disabled(true)
                    }
                } label: {
                    SettingRowLabel(
                        title: viewModel.text(.typingMethodLabel),
                        subtitle: viewModel.text(.typingMethodHelp)
                    )
                }
            }
        }
        .formStyle(.grouped)
    }
}
