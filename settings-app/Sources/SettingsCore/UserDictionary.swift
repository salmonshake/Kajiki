public enum UserPos: String, Codable, CaseIterable, Sendable, Equatable {
    case noun = "noun"
    case personalName = "personal_name"
    case placeName = "place_name"
    case properNoun = "proper_noun"
    case abbreviation = "abbreviation"
}

public struct UserDictEntry: Codable, Sendable, Equatable, Hashable, Identifiable {
    public var reading: String
    public var word: String
    public var pos: UserPos

    public var id: String {
        "\(reading)\u{0}\(word)"
    }

    public enum CodingKeys: String, CodingKey, CaseIterable {
        case reading
        case word
        case pos
    }

    public init(reading: String, word: String, pos: UserPos = .noun) {
        self.reading = reading
        self.word = word
        self.pos = pos
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        self.reading = try container.decode(String.self, forKey: .reading)
        self.word = try container.decode(String.self, forKey: .word)
        self.pos = try container.decodeIfPresent(UserPos.self, forKey: .pos) ?? .noun
    }
}

public struct UserDictionary: Codable, Sendable, Equatable {
    public static let currentVersion = 1
    public static let maxEntries = 10_000
    public static let maxReadingChars = 64
    public static let maxWordChars = 256

    public var version: Int
    public var entries: [UserDictEntry]

    public enum CodingKeys: String, CodingKey, CaseIterable {
        case version
        case entries
    }

    public init(version: Int = UserDictionary.currentVersion, entries: [UserDictEntry] = []) {
        self.version = version
        self.entries = entries
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        let defaults = UserDictionary()
        self.version = try container.decodeIfPresent(Int.self, forKey: .version) ?? defaults.version
        self.entries = try container.decodeIfPresent([UserDictEntry].self, forKey: .entries) ?? defaults.entries
    }

    public func sanitized() -> UserDictionary {
        var seen: Set<String> = []
        var kept: [UserDictEntry] = []
        kept.reserveCapacity(min(entries.count, Self.maxEntries))

        for entry in entries {
            guard SettingsCore.isValidReading(entry.reading),
                  SettingsCore.isValidWord(entry.word) else {
                continue
            }
            if seen.insert(entry.id).inserted {
                kept.append(entry)
                if kept.count >= Self.maxEntries {
                    break
                }
            }
        }
        return UserDictionary(version: version, entries: kept)
    }
}

public struct UserDictionaryDocument: Sendable, Equatable {
    public var dictionary: UserDictionary
    public var unknownFields: [String: JSONValue]

    public init(
        dictionary: UserDictionary = UserDictionary(),
        unknownFields: [String: JSONValue] = [:]
    ) {
        self.dictionary = dictionary
        self.unknownFields = unknownFields
    }
}

public enum UserDictionaryLoadError: Sendable, Equatable {
    case readFailed
    case invalidFormat
}

public struct UserDictionaryLoadResult: Sendable, Equatable {
    public var document: UserDictionaryDocument
    public var error: UserDictionaryLoadError?

    public init(document: UserDictionaryDocument = UserDictionaryDocument(), error: UserDictionaryLoadError? = nil) {
        self.document = document
        self.error = error
    }
}

public enum UserDictValidationError: Sendable, Equatable {
    case readingEmpty
    case readingTooLong
    case readingContainsInvalidCharacters
    case wordEmpty
    case wordTooLong
    case wordContainsControlCharacters
    case duplicateEntry
    case entryLimitReached
}

public struct UserDictionaryImportResult: Sendable, Equatable {
    public var dictionary: UserDictionary
    public var addedCount: Int
    public var skippedNonHiraganaCount: Int
    public var skippedDuplicateCount: Int
    public var skippedInvalidOrLimitCount: Int

    public init(
        dictionary: UserDictionary,
        addedCount: Int,
        skippedNonHiraganaCount: Int,
        skippedDuplicateCount: Int,
        skippedInvalidOrLimitCount: Int
    ) {
        self.dictionary = dictionary
        self.addedCount = addedCount
        self.skippedNonHiraganaCount = skippedNonHiraganaCount
        self.skippedDuplicateCount = skippedDuplicateCount
        self.skippedInvalidOrLimitCount = skippedInvalidOrLimitCount
    }
}

extension SettingsCore {
    public static func isValidReading(_ reading: String) -> Bool {
        !reading.isEmpty
            && reading.unicodeScalars.count <= UserDictionary.maxReadingChars
            && !reading.contains(where: { isWhitespaceOrControl($0) })
    }

    public static func isValidWord(_ word: String) -> Bool {
        !word.isEmpty
            && word.unicodeScalars.count <= UserDictionary.maxWordChars
            && !word.unicodeScalars.contains(where: { $0.properties.generalCategory == .control })
    }

    public static func validateUserDictEntry(
        reading: String,
        word: String,
        existingEntries: [UserDictEntry],
        editingOriginal: UserDictEntry? = nil
    ) -> UserDictValidationError? {
        if reading.isEmpty {
            return .readingEmpty
        }
        if reading.unicodeScalars.count > UserDictionary.maxReadingChars {
            return .readingTooLong
        }
        if reading.contains(where: { isWhitespaceOrControl($0) }) {
            return .readingContainsInvalidCharacters
        }
        if word.isEmpty {
            return .wordEmpty
        }
        if word.unicodeScalars.count > UserDictionary.maxWordChars {
            return .wordTooLong
        }
        if word.unicodeScalars.contains(where: { $0.properties.generalCategory == .control }) {
            return .wordContainsControlCharacters
        }
        if editingOriginal == nil && existingEntries.count >= UserDictionary.maxEntries {
            return .entryLimitReached
        }
        let candidateKey = UserDictEntry(reading: reading, word: word).id
        let isDuplicate = existingEntries.contains { entry in
            if let editingOriginal, entry == editingOriginal {
                return false
            }
            return entry.id == candidateKey
        }
        if isDuplicate {
            return .duplicateEntry
        }
        return nil
    }

    public static func isHiraganaOnly(_ text: String) -> Bool {
        guard !text.isEmpty else {
            return false
        }
        return text.unicodeScalars.allSatisfy { scalar in
            let v = scalar.value
            return (0x3041...0x3096).contains(v)
                || (0x309D...0x309E).contains(v)
                || v == 0x30FC
        }
    }

    public static func importMacOSReplacements(
        _ replacements: [String: String],
        into existing: UserDictionary
    ) -> UserDictionaryImportResult {
        var entries = existing.entries
        var seen = Set(entries.map(\.id))
        var addedCount = 0
        var skippedNonHiraganaCount = 0
        var skippedDuplicateCount = 0
        var skippedInvalidOrLimitCount = 0

        for reading in replacements.keys.sorted() {
            guard let word = replacements[reading] else { continue }
            guard isHiraganaOnly(reading) else {
                skippedNonHiraganaCount += 1
                continue
            }
            let entry = UserDictEntry(reading: reading, word: word, pos: .abbreviation)
            if seen.contains(entry.id) {
                skippedDuplicateCount += 1
                continue
            }
            guard isValidReading(reading),
                  isValidWord(word),
                  entries.count < UserDictionary.maxEntries else {
                skippedInvalidOrLimitCount += 1
                continue
            }
            entries.append(entry)
            seen.insert(entry.id)
            addedCount += 1
        }

        return UserDictionaryImportResult(
            dictionary: UserDictionary(version: existing.version, entries: entries),
            addedCount: addedCount,
            skippedNonHiraganaCount: skippedNonHiraganaCount,
            skippedDuplicateCount: skippedDuplicateCount,
            skippedInvalidOrLimitCount: skippedInvalidOrLimitCount
        )
    }

    private static func isWhitespaceOrControl(_ character: Character) -> Bool {
        character.isWhitespace
            || character.unicodeScalars.contains(where: { $0.properties.generalCategory == .control })
    }
}
