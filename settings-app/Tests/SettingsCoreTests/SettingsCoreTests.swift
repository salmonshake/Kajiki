import Darwin
import Foundation
import Testing
import SettingsCore

private func makeTempDir(_ name: String) throws -> URL {
    let url = FileManager.default.temporaryDirectory
        .appendingPathComponent("kajiki-settings-check-\(name)-\(UUID().uuidString)", isDirectory: true)
    try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
    return url
}

@Suite("SettingsCore") struct SettingsCoreTests {
    @Test("1. 既定値")
    func defaults() throws {
        let s = Settings()
        #expect(s.version == 1, "default version")
        #expect(s.punctuation == .toutenKuten, "default punctuation")
        #expect(s.slashKey == .nakaguro, "default slashKey")
        #expect(s.yenKey == .yen, "default yenKey")
        #expect(s.fullwidthDigits == true, "default fullwidthDigits")
        #expect(s.spaceHalfwidth == true, "default spaceHalfwidth")
        #expect(s.predictionEnabled == true, "default predictionEnabled")
        #expect(s.predictionMinChars == 1, "default predictionMinChars")
        #expect(s.predictionCount == 5, "default predictionCount")
        #expect(s.candidateFontSize == .medium, "default candidateFontSize")
        #expect(s.candidateLayout == .list, "default candidateLayout")
        #expect(s.uiLanguage == .system, "default uiLanguage")
        #expect(s.inputModes == InputModes(), "default inputModes")
        #expect(s.typoCorrectionEnabled == true, "default typoCorrectionEnabled")
        #expect(s.nextWordPredictionEnabled == true, "default nextWordPredictionEnabled")
        do {
            var t = Settings()
            t.typoCorrectionEnabled = false
            let data = try SettingsCore.encodeDocument(SettingsDocument(settings: t))
            let text = String(decoding: data, as: UTF8.self)
            #expect(text.contains("\"typo_correction_enabled\" : false"), "typo_correction_enabled is written")
            #expect(SettingsCore.decodeDocument(from: data).settings.typoCorrectionEnabled == false, "typo_correction_enabled round-trips")
        }
        #expect(s.learningEnabled == true, "default learningEnabled")
        #expect(s.emojiCandidatesEnabled == true, "default emojiCandidatesEnabled")
        #expect(s.resetHistorySeq == 0, "default resetHistorySeq")
    }

    @Test("2. 全キーの読み書き往復と通知呼び出し・0700 ディレクトリ作成")
    func roundtripAllKeys() throws {
        let base = try makeTempDir("roundtrip")
        defer { try? FileManager.default.removeItem(at: base) }
        let dir = base.appendingPathComponent("nested", isDirectory: true)

        let custom = Settings(
            version: 1,
            punctuation: .commaKuten,
            slashKey: .slash,
            yenKey: .backslash,
            fullwidthDigits: false,
            spaceHalfwidth: false,
            predictionEnabled: false,
            predictionMinChars: 3,
            predictionCount: 9,
            candidateFontSize: .large,
            candidateLayout: .grid,
            uiLanguage: .en,
            inputModes: InputModes(katakana: false, fullwidthRoman: true, halfwidthKatakana: false),
            learningEnabled: false,
            emojiCandidatesEnabled: false,
            resetHistorySeq: 42
        )
        var notifiedCount = 0
        try SettingsCore.save(SettingsDocument(settings: custom), to: dir) {
            notifiedCount += 1
        }
        #expect(notifiedCount == 1, "notify called once")

        let attrs = try FileManager.default.attributesOfItem(atPath: dir.path)
        let perms = (attrs[.posixPermissions] as? NSNumber)?.intValue
        #expect(perms == 0o700, "directory permissions 0700")

        let fileAttrs = try FileManager.default.attributesOfItem(atPath: dir.appendingPathComponent("settings.json").path)
        #expect((fileAttrs[.posixPermissions] as? NSNumber)?.intValue == 0o600, "settings file permissions 0600")

        let loaded = SettingsCore.load(from: dir)
        #expect(loaded.settings == custom, "roundtrip settings match")
        #expect(loaded.unknownFields.isEmpty, "no unknown fields")
    }

    @Test("3. 未知キーの保持")
    func unknownFields() throws {
        let dir = try makeTempDir("unknown")
        defer { try? FileManager.default.removeItem(at: dir) }
        let json = """
        {
          "punctuation": "touten_period",
          "future_flag": true,
          "future_nested": { "items": [1, "two"] }
        }
        """.data(using: .utf8)!
        try json.write(to: dir.appendingPathComponent("settings.json"))

        var doc = SettingsCore.load(from: dir)
        #expect(doc.settings.punctuation == .toutenPeriod, "loaded punctuation")
        #expect(doc.unknownFields["future_flag"] == .bool(true), "unknown bool preserved")

        doc.settings.punctuation = .commaPeriod
        try SettingsCore.save(doc, to: dir) {}

        let reloaded = SettingsCore.load(from: dir)
        #expect(reloaded.settings.punctuation == .commaPeriod, "updated punctuation")
        #expect(reloaded.unknownFields["future_flag"] == .bool(true), "unknown bool kept after save")
        #expect(
            reloaded.unknownFields["future_nested"] == .object(["items": .array([.int(1), .string("two")])]),
            "unknown nested object kept after save"
        )
    }

    @Test("4. 壊れた JSON は既定値")
    func brokenJSONFallsBackToDefault() throws {
        let dir = try makeTempDir("broken")
        defer { try? FileManager.default.removeItem(at: dir) }
        try "{ not valid json".data(using: .utf8)!.write(to: dir.appendingPathComponent("settings.json"))
        let doc = SettingsCore.load(from: dir)
        #expect(doc.settings == Settings(), "broken json falls back to default")
        #expect(doc.unknownFields.isEmpty, "broken json clears unknown fields")
    }

    @Test("5. 範囲外のクランプ")
    func outOfRangeClamp() throws {
        let dir = try makeTempDir("clamp")
        defer { try? FileManager.default.removeItem(at: dir) }
        let json = #"{"prediction_min_chars":0,"prediction_count":99}"#.data(using: .utf8)!
        try json.write(to: dir.appendingPathComponent("settings.json"))
        let doc = SettingsCore.load(from: dir)
        #expect(doc.settings.predictionMinChars == 1, "clamp min chars low")
        #expect(doc.settings.predictionCount == 9, "clamp prediction count high")
    }

    @Test("6. リセット番号の計算")
    func resetHistorySeq() throws {
        let dir = try makeTempDir("reset-seq")
        defer { try? FileManager.default.removeItem(at: dir) }
        let historyURL = dir.appendingPathComponent("history.json")
        #expect(SettingsCore.nextResetHistorySeq(current: 0, directory: dir) == 1, "missing history.json")

        try #"{"reset_seq":10}"#.data(using: .utf8)!.write(to: historyURL)
        #expect(SettingsCore.nextResetHistorySeq(current: 3, directory: dir) == 11, "history seq larger")
        #expect(SettingsCore.nextResetHistorySeq(current: 20, directory: dir) == 21, "current seq larger")

        func makeBinaryHistory(resetSeq: UInt64, version: UInt8 = 1) -> Data {
            var data = Data("RMZCHIST".utf8)
            data.append(contentsOf: [version, 0, 0, 0])
            for index in 0..<8 {
                data.append(UInt8((resetSeq >> UInt64(index * 8)) & 0xFF))
            }
            return data
        }

        try makeBinaryHistory(resetSeq: 42).write(to: historyURL)
        #expect(
            SettingsCore.nextResetHistorySeq(current: 10, directory: dir) == 43,
            "binary history seq larger"
        )
        #expect(
            SettingsCore.nextResetHistorySeq(current: 50, directory: dir) == 51,
            "binary current seq larger"
        )

        try makeBinaryHistory(resetSeq: 77, version: 2).write(to: historyURL)
        #expect(
            SettingsCore.nextResetHistorySeq(current: 10, directory: dir) == 78,
            "encrypted history seq is read from the clear header"
        )
        try makeBinaryHistory(resetSeq: 77, version: 3).write(to: historyURL)
        #expect(
            SettingsCore.nextResetHistorySeq(current: 10, directory: dir) == 11,
            "unknown history version falls back to 0"
        )

        var badMagic = makeBinaryHistory(resetSeq: 42)
        badMagic[0] = UInt8(ascii: "X")
        try badMagic.write(to: historyURL)
        #expect(
            SettingsCore.nextResetHistorySeq(current: 0, directory: dir) == 1,
            "binary history with invalid magic falls back to 0"
        )

        try Data("RMZCHIST".utf8).write(to: historyURL)
        #expect(
            SettingsCore.nextResetHistorySeq(current: 0, directory: dir) == 1,
            "short binary history falls back to 0"
        )
    }

    @Test("7. 言語の解決")
    func languageResolution() {
        #expect(UiLanguage.ja.resolve(preferredLanguages: ["en-US"]) == .ja, "explicit ja")
        #expect(UiLanguage.en.resolve(preferredLanguages: ["ja-JP"]) == .en, "explicit en")
        #expect(UiLanguage.system.resolve(preferredLanguages: ["ja-JP"]) == .ja, "system ja-JP")
        #expect(UiLanguage.system.resolve(preferredLanguages: ["ja"]) == .ja, "system ja")
        #expect(UiLanguage.system.resolve(preferredLanguages: ["en-US"]) == .en, "system en-US")
        #expect(UiLanguage.system.resolve(preferredLanguages: []) == .en, "system empty")
    }

    @Test("8. 日英の文字列表に同じキーがそろっていること")
    func localizedStringKeysMatch() {
        let allKeys = Set(StringKey.allCases)
        let jaKeys = Set(LocalizedStrings.ja.keys)
        let enKeys = Set(LocalizedStrings.en.keys)
        #expect(jaKeys == allKeys, "ja dictionary has all StringKey cases")
        #expect(enKeys == allKeys, "en dictionary has all StringKey cases")
        for key in StringKey.allCases {
            #expect(!(LocalizedStrings.ja[key] ?? "").isEmpty, "ja value non-empty for \(key.rawValue)")
            #expect(!(LocalizedStrings.en[key] ?? "").isEmpty, "en value non-empty for \(key.rawValue)")
        }
    }

    @Test("9. input_modes の部分指定と emoji_candidates_enabled / candidate_layout")
    func partialInputModesAndNewKeys() throws {
        let dir = try makeTempDir("partial-new-keys")
        defer { try? FileManager.default.removeItem(at: dir) }
        let json = #"{"input_modes":{"halfwidth_katakana":false},"emoji_candidates_enabled":false,"candidate_layout":"grid"}"#.data(using: .utf8)!
        try json.write(to: dir.appendingPathComponent("settings.json"))
        let doc = SettingsCore.load(from: dir)
        #expect(doc.settings.inputModes.katakana == true, "partial input_modes katakana")
        #expect(doc.settings.inputModes.fullwidthRoman == true, "partial input_modes fullwidthRoman")
        #expect(doc.settings.inputModes.halfwidthKatakana == false, "partial input_modes halfwidthKatakana")
        #expect(doc.settings.emojiCandidatesEnabled == false, "emoji_candidates_enabled false")
        #expect(doc.settings.candidateLayout == .grid, "candidate_layout grid")
    }

    @Test("10. ユーザー辞書の往復・未知キー保持・0600 パーミッション・通知")
    func userDictionaryRoundtrip() throws {
        let dir = try makeTempDir("user-dict-roundtrip")
        defer { try? FileManager.default.removeItem(at: dir) }

        let initial = SettingsCore.loadUserDictionary(from: dir)
        #expect(initial.error == nil, "missing user_dictionary.json has no error")
        #expect(initial.document.dictionary == UserDictionary(), "missing user_dictionary.json is empty")

        let entries = [
            UserDictEntry(reading: "めあど", word: "mail@example.com", pos: .abbreviation),
            UserDictEntry(reading: "とうきょう", word: "東京", pos: .placeName),
        ]
        let doc = UserDictionaryDocument(
            dictionary: UserDictionary(version: 1, entries: entries),
            unknownFields: ["future_flag": .bool(true)]
        )
        var notifiedCount = 0
        try SettingsCore.saveUserDictionary(doc, to: dir) {
            notifiedCount += 1
        }
        #expect(notifiedCount == 1, "user dict notify called once")

        let fileURL = dir.appendingPathComponent(SettingsCore.userDictionaryFileName)
        let attrs = try FileManager.default.attributesOfItem(atPath: fileURL.path)
        let perms = (attrs[.posixPermissions] as? NSNumber)?.intValue
        #expect(perms == 0o600, "user_dictionary.json permissions 0600")

        let loaded = SettingsCore.loadUserDictionary(from: dir)
        #expect(loaded.error == nil, "valid user_dictionary.json has no error")
        #expect(loaded.document.dictionary.entries == entries, "user dict entries roundtrip")
        #expect(loaded.document.unknownFields["future_flag"] == .bool(true), "user dict unknown key preserved")
    }

    @Test("11. 壊れたユーザー辞書の読み込み失敗区別")
    func brokenUserDictionary() throws {
        let dir = try makeTempDir("user-dict-broken")
        defer { try? FileManager.default.removeItem(at: dir) }
        try "{ broken".data(using: .utf8)!.write(to: dir.appendingPathComponent(SettingsCore.userDictionaryFileName))
        let loaded = SettingsCore.loadUserDictionary(from: dir)
        #expect(loaded.error == .invalidFormat, "broken user dict reports invalidFormat")
        #expect(loaded.document.dictionary.entries.isEmpty, "broken user dict falls back to empty")
    }

    @Test("12. ユーザー辞書の検証規則（境界値・重複・上限）")
    func userDictionaryValidation() {
        let existing = [UserDictEntry(reading: "よみ", word: "語", pos: .noun)]
        #expect(SettingsCore.validateUserDictEntry(reading: "", word: "語", existingEntries: existing) == .readingEmpty, "empty reading")
        #expect(SettingsCore.validateUserDictEntry(reading: String(repeating: "あ", count: 64), word: "語", existingEntries: existing) == nil, "64-char reading allowed")
        #expect(SettingsCore.validateUserDictEntry(reading: String(repeating: "あ", count: 65), word: "語", existingEntries: existing) == .readingTooLong, "65-char reading rejected")
        #expect(SettingsCore.validateUserDictEntry(reading: "あ い", word: "語", existingEntries: existing) == .readingContainsInvalidCharacters, "space in reading rejected")
        #expect(SettingsCore.validateUserDictEntry(reading: "あ\nい", word: "語", existingEntries: existing) == .readingContainsInvalidCharacters, "newline in reading rejected")
        #expect(SettingsCore.validateUserDictEntry(reading: "よみ", word: "", existingEntries: existing) == .wordEmpty, "empty word")
        #expect(SettingsCore.validateUserDictEntry(reading: "よみ2", word: String(repeating: "あ", count: 256), existingEntries: existing) == nil, "256-char word allowed")
        #expect(SettingsCore.validateUserDictEntry(reading: "よみ2", word: String(repeating: "あ", count: 257), existingEntries: existing) == .wordTooLong, "257-char word rejected")
        #expect(SettingsCore.validateUserDictEntry(reading: "よみ2", word: "スペース 入り", existingEntries: existing) == nil, "space in word allowed")
        #expect(SettingsCore.validateUserDictEntry(reading: "よみ2", word: "改\n行", existingEntries: existing) == .wordContainsControlCharacters, "control char in word rejected")
        #expect(SettingsCore.validateUserDictEntry(reading: "よみ", word: "語", existingEntries: existing) == .duplicateEntry, "duplicate rejected")
        #expect(SettingsCore.validateUserDictEntry(reading: "よみ", word: "語", existingEntries: existing, editingOriginal: existing[0]) == nil, "editing same entry allowed")

        let fullEntries = (0..<UserDictionary.maxEntries).map {
            UserDictEntry(reading: "よみ\($0)", word: "語\($0)", pos: .noun)
        }
        #expect(SettingsCore.validateUserDictEntry(reading: "しんき", word: "新規", existingEntries: fullEntries) == .entryLimitReached, "limit reached rejected")
    }

    @Test("13. ひらがな判定と macOS ユーザ辞書取り込みの純粋関数")
    func hiraganaAndImportReplacements() {
        #expect(SettingsCore.isHiraganaOnly("めあど"), "hiragana only")
        #expect(SettingsCore.isHiraganaOnly("らーめん"), "hiragana with prolonged mark")
        #expect(!SettingsCore.isHiraganaOnly(""), "empty not hiragana")
        #expect(!SettingsCore.isHiraganaOnly("カタカナ"), "katakana not hiragana")
        #expect(!SettingsCore.isHiraganaOnly("mail"), "ascii not hiragana")
        #expect(!SettingsCore.isHiraganaOnly("あ い"), "space not hiragana")

        let existing = UserDictionary(entries: [
            UserDictEntry(reading: "めあど", word: "old@example.com", pos: .noun),
            UserDictEntry(reading: "じゅうしょ", word: "東京都", pos: .placeName),
        ])
        let replacements: [String: String] = [
            "めあど": "old@example.com",
            "てすと": "テスト",
            "じゅうしょ": "大阪府",
            "btw": "by the way",
            "カタカナ": "片仮名",
        ]
        let imported = SettingsCore.importMacOSReplacements(replacements, into: existing)
        #expect(imported.addedCount == 2, "imported 2 entries")
        #expect(imported.skippedNonHiraganaCount == 2, "skipped 2 non-hiragana entries")
        #expect(imported.skippedDuplicateCount == 1, "skipped 1 duplicate entry")
        #expect(imported.dictionary.entries.contains(UserDictEntry(reading: "てすと", word: "テスト", pos: .abbreviation)), "imported entry uses abbreviation")
        #expect(imported.dictionary.entries.contains(UserDictEntry(reading: "じゅうしょ", word: "大阪府", pos: .abbreviation)), "same reading different word imported")
    }

    // A planted symlink at the temp path is not followed, and a loose existing
    // directory is tightened to 0700.
    @Test("Secure writes")
    func secureWrites() throws {
        let dir = try makeTempDir("secure-write")
        defer { try? FileManager.default.removeItem(at: dir) }
        chmod(dir.path, 0o755)
        let victim = dir.appendingPathComponent("victim.txt")
        try Data("keep".utf8).write(to: victim)
        try FileManager.default.createSymbolicLink(
            at: dir.appendingPathComponent(SettingsCore.settingsTempFileName), withDestinationURL: victim)
        try SettingsCore.save(SettingsDocument(), to: dir) {}
        #expect((try? String(contentsOf: victim, encoding: .utf8)) == "keep", "symlinked temp file is not followed")
        let attrs = try FileManager.default.attributesOfItem(atPath: dir.path)
        #expect((attrs[.posixPermissions] as? NSNumber)?.intValue == 0o700, "existing directory tightened to 0700")
        let fileAttrs = try FileManager.default.attributesOfItem(atPath: dir.appendingPathComponent("settings.json").path)
        #expect(fileAttrs[.type] as? FileAttributeType == .typeRegular, "settings file is a regular file")
    }

    // An oversized settings file and a FIFO in its place give the defaults (at
    // once), instead of being read into memory or blocking.
    @Test("Bounded reads")
    func boundedReads() throws {
        let dir = try makeTempDir("bounded-read")
        defer { try? FileManager.default.removeItem(at: dir) }
        let settingsURL = dir.appendingPathComponent("settings.json")
        var big = Data("{\"prediction_count\": 7, \"pad\": \"".utf8)
        big.append(Data(repeating: 0x61, count: 1024 * 1024))
        big.append(Data("\"}".utf8))
        try big.write(to: settingsURL)
        #expect(SettingsCore.load(from: dir).settings == Settings(), "oversized settings file is not read")
        try FileManager.default.removeItem(at: settingsURL)
        #expect(mkfifo(settingsURL.path, 0o600) == 0, "mkfifo")
        #expect(SettingsCore.load(from: dir).settings == Settings(), "a FIFO is refused without blocking")
        let dictURL = dir.appendingPathComponent("user_dictionary.json")
        #expect(mkfifo(dictURL.path, 0o600) == 0, "mkfifo")
        #expect(SettingsCore.loadUserDictionary(from: dir).error == .readFailed, "a FIFO user dictionary is a read failure")
    }

    // The input method (Rust, crates/ime-core/src/settings.rs) defines the
    // settings a second time. Both sides read data/test/settings/all-fields.json
    // and must write it back unchanged, so a field added on one side only fails a
    // test: here when the input method knows a field the settings app does not,
    // in ime-core's tests the other way round.
    @Test("Shared schema fixture")
    func sharedSchemaFixture() throws {
        let fixtureURL = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()  // SettingsCoreTests
            .deletingLastPathComponent()  // Tests
            .deletingLastPathComponent()  // settings-app
            .deletingLastPathComponent()  // repository root
            .appendingPathComponent("data/test/settings/all-fields.json")
        let data = try #require(try? Data(contentsOf: fixtureURL), "shared settings fixture not found at \(fixtureURL.path)")
        let doc = SettingsCore.decodeDocument(from: data)
        #expect(
            doc.unknownFields.isEmpty,
            "the shared fixture has fields the settings app does not know: \(doc.unknownFields.keys.sorted())"
        )
        let written = try SettingsCore.encodeDocument(SettingsDocument(settings: doc.settings))
        let expected = try JSONSerialization.jsonObject(with: data) as! NSDictionary
        let actual = try JSONSerialization.jsonObject(with: written) as! NSDictionary
        #expect(actual == expected, "the settings app writes the shared fixture back unchanged")
        #expect(doc.settings != Settings(), "the shared fixture is not the defaults")
    }

    @Test("Without Info.plist keys, the everyday build's folder and notification")
    func defaultFolderAndNotification() {
        #expect(SettingsCore.dataName == "Kajiki", "default data folder name")
        #expect(SettingsCore.inputMethodID == "io.github.salmonshake.inputmethod.Kajiki", "default input method id")
        #expect(
            SettingsCore.settingsChangedNotification.rawValue == "io.github.salmonshake.inputmethod.Kajiki.SettingsChanged",
            "default notification name"
        )
        #expect(SettingsCore.defaultDirectoryURL().lastPathComponent == "Kajiki", "default directory")
    }
}
