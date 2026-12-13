import SettingsCore
import SwiftUI

struct InputView: View {
    let viewModel: SettingsViewModel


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
        }
        .formStyle(.grouped)
    }
}
