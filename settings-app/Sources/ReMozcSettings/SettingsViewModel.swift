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
    private let directory: URL?

    public var didResetLearning = false
    public var resetErrorAlertPresented = false
    public var isInputSourceRegistered = true

    public init(directory: URL? = nil) {
        self.directory = directory
        let doc = SettingsCore.load(from: directory)
        self.settings = doc.settings
        self.unknownFields = doc.unknownFields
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
}
