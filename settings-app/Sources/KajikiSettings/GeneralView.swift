import SettingsCore
import SwiftUI

struct GeneralView: View {
    let viewModel: SettingsViewModel

    var body: some View {
        VStack(alignment: .leading, spacing: Theme.spaceMD) {
            if !viewModel.isInputSourceRegistered {
                UnregisteredBannerView(viewModel: viewModel)
                    .padding(.horizontal, Theme.spaceXL)
                    .padding(.top, Theme.spaceSM)
            }

            Form {
                Section(viewModel.text(.generalSectionLanguage)) {
                    LabeledContent {
                        Picker("", selection: viewModel.binding(\.uiLanguage)) {
                            Text(viewModel.text(.uiLanguageSystem)).tag(UiLanguage.system)
                            Text(viewModel.text(.uiLanguageJa)).tag(UiLanguage.ja)
                            Text(viewModel.text(.uiLanguageEn)).tag(UiLanguage.en)
                        }
                        .labelsHidden()
                        .pickerStyle(.menu)
                        .frame(minWidth: 160, alignment: .trailing)
                    } label: {
                        SettingRowLabel(
                            title: viewModel.text(.uiLanguageLabel),
                            subtitle: viewModel.text(.uiLanguageHelp)
                        )
                    }
                    .accessibilityHint(viewModel.text(.uiLanguageHelp))
                }
            }
            .formStyle(.grouped)
        }
    }
}
