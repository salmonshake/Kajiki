import SettingsCore
import SwiftUI

struct UserDictEditorSheet: View {
    let viewModel: SettingsViewModel
    let editingOriginal: UserDictEntry?
    let onSave: (String, String, UserPos) -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var reading: String
    @State private var word: String
    @State private var pos: UserPos
    @State private var hasEdited = false

    init(
        viewModel: SettingsViewModel,
        editingOriginal: UserDictEntry? = nil,
        onSave: @escaping (String, String, UserPos) -> Void
    ) {
        self.viewModel = viewModel
        self.editingOriginal = editingOriginal
        self.onSave = onSave
        _reading = State(initialValue: editingOriginal?.reading ?? "")
        _word = State(initialValue: editingOriginal?.word ?? "")
        _pos = State(initialValue: editingOriginal?.pos ?? .noun)
    }

    private var validationError: UserDictValidationError? {
        SettingsCore.validateUserDictEntry(
            reading: reading,
            word: word,
            existingEntries: viewModel.userDictionary.entries,
            editingOriginal: editingOriginal
        )
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Text(
                viewModel.text(
                    editingOriginal == nil ? .dictEditorAddTitle : .dictEditorEditTitle
                )
            )
            .font(.system(size: 15, weight: .semibold))
            .padding(.horizontal, Theme.spaceXL)
            .padding(.vertical, Theme.spaceMD)

            Divider()

            VStack(alignment: .leading, spacing: Theme.spaceMD) {
                VStack(alignment: .leading, spacing: 4) {
                    Text(viewModel.text(.dictEditorReadingLabel))
                        .font(.system(size: 13, weight: .medium))
                    TextField("めあど", text: $reading)
                        .textFieldStyle(.roundedBorder)
                        .onChange(of: reading) { hasEdited = true }
                    Text(viewModel.text(.dictEditorReadingHelp))
                        .font(.system(size: 12))
                        .foregroundStyle(.secondary)
                }

                VStack(alignment: .leading, spacing: 4) {
                    Text(viewModel.text(.dictEditorWordLabel))
                        .font(.system(size: 13, weight: .medium))
                    TextField("mail@example.com", text: $word)
                        .textFieldStyle(.roundedBorder)
                        .onChange(of: word) { hasEdited = true }
                }

                VStack(alignment: .leading, spacing: 4) {
                    Text(viewModel.text(.dictEditorPosLabel))
                        .font(.system(size: 13, weight: .medium))
                    Picker("", selection: $pos) {
                        ForEach(UserPos.allCases, id: \.self) { item in
                            Text(viewModel.posText(item)).tag(item)
                        }
                    }
                    .labelsHidden()
                    .pickerStyle(.menu)
                    Text(viewModel.text(.dictEditorPosHelp))
                        .font(.system(size: 12))
                        .foregroundStyle(.secondary)
                }

                if hasEdited, let error = validationError {
                    Text(viewModel.validationErrorText(error))
                        .font(.system(size: 12))
                        .foregroundStyle(Color.red)
                }
            }
            .padding(Theme.spaceXL)

            Divider()

            HStack {
                Spacer()
                Button(viewModel.text(.dictEditorCancel)) {
                    dismiss()
                }
                .keyboardShortcut(.cancelAction)

                Button(viewModel.text(.dictEditorSave)) {
                    onSave(reading, word, pos)
                    dismiss()
                }
                .keyboardShortcut(.defaultAction)
                .buttonStyle(.borderedProminent)
                .disabled(validationError != nil)
            }
            .padding(.horizontal, Theme.spaceXL)
            .padding(.vertical, Theme.spaceMD)
        }
        .frame(width: 440)
    }
}
