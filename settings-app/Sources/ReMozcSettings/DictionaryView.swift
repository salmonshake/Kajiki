import SettingsCore
import SwiftUI

struct DictionaryView: View {
    let viewModel: SettingsViewModel

    private enum EditorMode: Identifiable {
        case add
        case edit(UserDictEntry)

        var id: String {
            switch self {
            case .add: return "add"
            case .edit(let entry): return entry.id
            }
        }
    }

    @State private var showResetConfirmation = false
    @State private var searchText = ""
    @State private var selection: Set<String> = []
    @State private var editorMode: EditorMode?
    @State private var pendingDeleteIDs: Set<String> = []
    @State private var showDeleteConfirmation = false

    private var filteredEntries: [UserDictEntry] {
        let query = searchText.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !query.isEmpty else {
            return viewModel.userDictionary.entries
        }
        return viewModel.userDictionary.entries.filter { entry in
            entry.reading.localizedCaseInsensitiveContains(query)
                || entry.word.localizedCaseInsensitiveContains(query)
        }
    }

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

            Section(viewModel.text(.dictionarySectionUserDict)) {
                VStack(alignment: .leading, spacing: Theme.spaceMD) {
                    if viewModel.userDictLoadFailed {
                        Text(viewModel.text(.dictLoadErrorBanner))
                            .font(.system(size: 12))
                            .foregroundStyle(Color.orange)
                    }

                    HStack(spacing: Theme.spaceSM) {
                        TextField(viewModel.text(.dictSearchPlaceholder), text: $searchText)
                            .textFieldStyle(.roundedBorder)
                        Button(viewModel.text(.dictImportButton)) {
                            viewModel.importFromMacOSUserDictionary()
                        }
                        Button(viewModel.text(.dictAddButton)) {
                            editorMode = .add
                        }
                        if !selection.isEmpty {
                            Button(viewModel.text(.dictDeleteSelectedButton), role: .destructive) {
                                pendingDeleteIDs = selection
                                showDeleteConfirmation = true
                            }
                        }
                    }

                    if let importMessage = viewModel.userDictImportMessage {
                        Text(importMessage)
                            .font(.system(size: 12, weight: .medium))
                            .foregroundStyle(Theme.successText)
                            .padding(.horizontal, Theme.spaceSM)
                            .padding(.vertical, 4)
                            .background(Theme.successBg, in: RoundedRectangle(cornerRadius: 6))
                    }

                    if viewModel.userDictionary.entries.isEmpty {
                        VStack(spacing: Theme.spaceSM) {
                            Image(systemName: "book")
                                .font(.system(size: 28))
                                .foregroundStyle(.secondary)
                            Text(viewModel.text(.dictEmptyTitle))
                                .font(.system(size: 13, weight: .semibold))
                            Text(viewModel.text(.dictEmptyBody))
                                .font(.system(size: 12))
                                .foregroundStyle(.secondary)
                                .multilineTextAlignment(.center)
                            HStack(spacing: Theme.spaceSM) {
                                Button(viewModel.text(.dictEmptyAddButton)) {
                                    editorMode = .add
                                }
                                .buttonStyle(.borderedProminent)
                                Button(viewModel.text(.dictEmptyImportButton)) {
                                    viewModel.importFromMacOSUserDictionary()
                                }
                            }
                            .padding(.top, 4)
                        }
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, Theme.spaceXL)
                    } else if filteredEntries.isEmpty {
                        Text(viewModel.text(.dictSearchEmpty))
                            .font(.system(size: 12))
                            .foregroundStyle(.secondary)
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, Theme.spaceXL)
                    } else {
                        Table(filteredEntries, selection: $selection) {
                            TableColumn(viewModel.text(.dictColumnReading)) { entry in
                                Text(entry.reading)
                                    .help(entry.reading)
                            }
                            TableColumn(viewModel.text(.dictColumnWord)) { entry in
                                Text(entry.word)
                                    .help(entry.word)
                            }
                            TableColumn(viewModel.text(.dictColumnPos)) { entry in
                                Text(viewModel.posText(entry.pos))
                            }
                            .width(min: 72, ideal: 90)
                            TableColumn(viewModel.text(.dictColumnActions)) { entry in
                                HStack(spacing: Theme.spaceSM) {
                                    Button(viewModel.text(.dictEditButton)) {
                                        editorMode = .edit(entry)
                                    }
                                    .buttonStyle(.borderless)
                                    Button(viewModel.text(.dictDeleteButton), role: .destructive) {
                                        pendingDeleteIDs = [entry.id]
                                        showDeleteConfirmation = true
                                    }
                                    .buttonStyle(.borderless)
                                }
                            }
                            .width(min: 96, ideal: 110)
                        }
                        .frame(minHeight: 200)

                        HStack {
                            Text(viewModel.userDictCountText(filteredCount: filteredEntries.count))
                                .font(.system(size: 11))
                                .foregroundStyle(.secondary)
                            Spacer()
                        }
                    }
                }
            }
        }
        .formStyle(.grouped)
        .sheet(item: $editorMode) { mode in
            switch mode {
            case .add:
                UserDictEditorSheet(viewModel: viewModel) { reading, word, pos in
                    viewModel.addUserDictEntry(reading: reading, word: word, pos: pos)
                }
            case .edit(let entry):
                UserDictEditorSheet(viewModel: viewModel, editingOriginal: entry) { reading, word, pos in
                    viewModel.updateUserDictEntry(original: entry, reading: reading, word: word, pos: pos)
                }
            }
        }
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
        .alert(viewModel.text(.dictDeleteConfirmTitle), isPresented: $showDeleteConfirmation) {
            Button(viewModel.text(.dictEditorCancel), role: .cancel) {
                pendingDeleteIDs = []
            }
            Button(viewModel.text(.dictDeleteConfirmButton), role: .destructive) {
                viewModel.deleteUserDictEntries(withIDs: pendingDeleteIDs)
                selection.subtract(pendingDeleteIDs)
                pendingDeleteIDs = []
            }
        } message: {
            Text(viewModel.text(.dictDeleteConfirmMessage))
        }
        .alert(
            viewModel.text(.dictOverwriteAlertTitle),
            isPresented: Bindable(viewModel).userDictOverwriteConfirmPresented
        ) {
            Button(viewModel.text(.dictEditorCancel), role: .cancel) {
                viewModel.cancelPendingUserDictOverwrite()
            }
            Button(viewModel.text(.dictOverwriteAlertConfirm), role: .destructive) {
                viewModel.confirmPendingUserDictOverwrite()
            }
        } message: {
            Text(viewModel.text(.dictOverwriteAlertMessage))
        }
        .alert(
            viewModel.text(.dictSaveErrorTitle),
            isPresented: Bindable(viewModel).userDictSaveErrorAlertPresented
        ) {
            Button("OK", role: .cancel) {}
        }
    }
}
