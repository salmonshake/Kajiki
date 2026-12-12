import AppKit
import Carbon
import Foundation
import Observation
import SettingsCore
import SwiftUI

@MainActor
@Observable
public final class SettingsViewModel {
    public private(set) var settings: RemozcSettings
    private var unknownFields: [String: JSONValue]
    public private(set) var userDictionary: UserDictionary
    private var userDictUnknownFields: [String: JSONValue]
    public private(set) var userDictLoadFailed: Bool
    private var pendingUserDictSave: UserDictionary?
    private let directory: URL?

    public var didResetLearning = false
    public var resetErrorAlertPresented = false
    public var userDictSaveErrorAlertPresented = false
    public var userDictOverwriteConfirmPresented = false
    public var userDictImportMessage: String?
    public var isInputSourceRegistered = true

    public init(directory: URL? = nil) {
        self.directory = directory
        let doc = SettingsCore.load(from: directory)
        self.settings = doc.settings
        self.unknownFields = doc.unknownFields
        let dictResult = SettingsCore.loadUserDictionary(from: directory)
        self.userDictionary = dictResult.document.dictionary
        self.userDictUnknownFields = dictResult.document.unknownFields
        self.userDictLoadFailed = dictResult.error != nil
        checkInputSourceRegistration()
    }

    public var resolvedLanguage: ResolvedLanguage {
        settings.uiLanguage.resolve()
    }

    public func text(_ key: StringKey) -> String {
        LocalizedStrings.text(key, language: resolvedLanguage)
    }

    public func binding<T>(_ keyPath: WritableKeyPath<RemozcSettings, T>) -> Binding<T> {
        Binding(
            get: { self.settings[keyPath: keyPath] },
            set: { newValue in
                self.settings[keyPath: keyPath] = newValue
                self.save()
            }
        )
    }

    public func save() {
        let doc = SettingsDocument(settings: settings, unknownFields: unknownFields)
        try? SettingsCore.save(doc, to: directory)
    }

    public func resetLearningHistory() {
        let nextSeq = SettingsCore.nextResetHistorySeq(
            current: settings.resetHistorySeq,
            directory: directory
        )
        var updated = settings
        updated.resetHistorySeq = nextSeq
        let doc = SettingsDocument(settings: updated, unknownFields: unknownFields)
        do {
            try SettingsCore.save(doc, to: directory)
            settings = updated
            didResetLearning = true
        } catch {
            resetErrorAlertPresented = true
        }
    }

    public func clearResetBadge() {
        didResetLearning = false
    }

    public func checkInputSourceRegistration() {
        let filter = [kTISPropertyInputSourceID as String: "dev.remozc.inputmethod.ReMozc"] as CFDictionary
        let list = TISCreateInputSourceList(filter, false)?.takeRetainedValue() as? [TISInputSource]
        isInputSourceRegistered = !(list?.isEmpty ?? true)
    }

    public func openInputSourcesSettings() {
        if let url = URL(string: "x-apple.systempreferences:com.apple.Keyboard-Settings.extension") {
            NSWorkspace.shared.open(url)
        }
    }

    public func posText(_ pos: UserPos) -> String {
        LocalizedStrings.userPosText(pos, language: resolvedLanguage)
    }

    public func validationErrorText(_ error: UserDictValidationError) -> String {
        LocalizedStrings.userDictValidationErrorText(error, language: resolvedLanguage)
    }

    public func userDictCountText(filteredCount: Int? = nil) -> String {
        LocalizedStrings.userDictCountText(
            total: userDictionary.entries.count,
            filtered: filteredCount,
            language: resolvedLanguage
        )
    }

    public func addUserDictEntry(reading: String, word: String, pos: UserPos) {
        var updated = userDictionary
        updated.entries.append(UserDictEntry(reading: reading, word: word, pos: pos))
        commitUserDictionary(updated)
    }

    public func updateUserDictEntry(
        original: UserDictEntry,
        reading: String,
        word: String,
        pos: UserPos
    ) {
        var updated = userDictionary
        if let index = updated.entries.firstIndex(of: original) {
            updated.entries[index] = UserDictEntry(reading: reading, word: word, pos: pos)
            commitUserDictionary(updated)
        }
    }

    public func deleteUserDictEntries(withIDs ids: Set<String>) {
        var updated = userDictionary
        updated.entries.removeAll { ids.contains($0.id) }
        commitUserDictionary(updated)
    }

    public func importFromMacOSUserDictionary() {
        let replacements = NSSpellChecker.shared.userReplacementsDictionary
        let result = SettingsCore.importMacOSReplacements(replacements, into: userDictionary)
        userDictImportMessage = LocalizedStrings.userDictImportResultText(
            result,
            language: resolvedLanguage
        )
        if result.addedCount > 0 {
            commitUserDictionary(result.dictionary)
        }
    }

    public func confirmPendingUserDictOverwrite() {
        guard let pending = pendingUserDictSave else { return }
        pendingUserDictSave = nil
        persistUserDictionary(pending)
    }

    public func cancelPendingUserDictOverwrite() {
        pendingUserDictSave = nil
    }

    private func commitUserDictionary(_ updated: UserDictionary) {
        if userDictLoadFailed {
            pendingUserDictSave = updated
            userDictOverwriteConfirmPresented = true
            return
        }
        persistUserDictionary(updated)
    }

    private func persistUserDictionary(_ updated: UserDictionary) {
        let doc = UserDictionaryDocument(
            dictionary: updated,
            unknownFields: userDictUnknownFields
        )
        do {
            try SettingsCore.saveUserDictionary(doc, to: directory)
            userDictionary = updated
            userDictLoadFailed = false
        } catch {
            userDictSaveErrorAlertPresented = true
        }
    }
}
