import Foundation

public enum Punctuation: String, Codable, CaseIterable, Sendable, Equatable {
    case toutenKuten = "touten_kuten"
    case commaPeriod = "comma_period"
    case toutenPeriod = "touten_period"
    case commaKuten = "comma_kuten"
}

public enum SlashKey: String, Codable, CaseIterable, Sendable, Equatable {
    case nakaguro = "nakaguro"
    case slash = "slash"
}

public enum YenKey: String, Codable, CaseIterable, Sendable, Equatable {
    case yen = "yen"
    case backslash = "backslash"
}

public enum CandidateFontSize: String, Codable, CaseIterable, Sendable, Equatable {
    case small = "small"
    case medium = "medium"
    case large = "large"
}

public enum CandidateLayout: String, Codable, CaseIterable, Sendable, Equatable {
    case list = "list"
    case grid = "grid"
}

public struct InputModes: Codable, Sendable, Equatable {
    public var katakana: Bool
    public var fullwidthRoman: Bool
    public var halfwidthKatakana: Bool

    public enum CodingKeys: String, CodingKey, CaseIterable {
        case katakana
        case fullwidthRoman = "fullwidth_roman"
        case halfwidthKatakana = "halfwidth_katakana"
    }

    public init(
        katakana: Bool = true,
        fullwidthRoman: Bool = true,
        halfwidthKatakana: Bool = true
    ) {
        self.katakana = katakana
        self.fullwidthRoman = fullwidthRoman
        self.halfwidthKatakana = halfwidthKatakana
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        let defaults = InputModes()
        self.katakana = try container.decodeIfPresent(Bool.self, forKey: .katakana) ?? defaults.katakana
        self.fullwidthRoman = try container.decodeIfPresent(Bool.self, forKey: .fullwidthRoman) ?? defaults.fullwidthRoman
        self.halfwidthKatakana = try container.decodeIfPresent(Bool.self, forKey: .halfwidthKatakana) ?? defaults.halfwidthKatakana
    }
}

public enum UiLanguage: String, Codable, CaseIterable, Sendable, Equatable {
    case system = "system"
    case ja = "ja"
    case en = "en"

    public func resolve(preferredLanguages: [String] = Locale.preferredLanguages) -> ResolvedLanguage {
        switch self {
        case .ja:
            return .ja
        case .en:
            return .en
        case .system:
            if let first = preferredLanguages.first, first.lowercased().hasPrefix("ja") {
                return .ja
            }
            return .en
        }
    }
}

public enum ResolvedLanguage: String, Sendable, Equatable {
    case ja
    case en
}

public struct Settings: Codable, Sendable, Equatable {
    public static let currentVersion = 1
    public static let minPredictionMinChars = 1
    public static let maxPredictionMinChars = 3
    public static let minPredictionCount = 3
    public static let maxPredictionCount = 9

    public var version: Int
    public var punctuation: Punctuation
    public var slashKey: SlashKey
    public var yenKey: YenKey
    public var fullwidthDigits: Bool
    public var spaceHalfwidth: Bool
    public var predictionEnabled: Bool
    public var predictionMinChars: Int
    public var predictionCount: Int
    public var candidateFontSize: CandidateFontSize
    public var candidateLayout: CandidateLayout
    public var uiLanguage: UiLanguage
    public var inputModes: InputModes
    public var learningEnabled: Bool
    public var emojiCandidatesEnabled: Bool
    public var typoCorrectionEnabled: Bool
    public var nextWordPredictionEnabled: Bool
    public var resetHistorySeq: UInt64

    public enum CodingKeys: String, CodingKey, CaseIterable {
        case version
        case punctuation
        case slashKey = "slash_key"
        case yenKey = "yen_key"
        case fullwidthDigits = "fullwidth_digits"
        case spaceHalfwidth = "space_halfwidth"
        case predictionEnabled = "prediction_enabled"
        case predictionMinChars = "prediction_min_chars"
        case predictionCount = "prediction_count"
        case candidateFontSize = "candidate_font_size"
        case candidateLayout = "candidate_layout"
        case uiLanguage = "ui_language"
        case inputModes = "input_modes"
        case learningEnabled = "learning_enabled"
        case emojiCandidatesEnabled = "emoji_candidates_enabled"
        case typoCorrectionEnabled = "typo_correction_enabled"
        case nextWordPredictionEnabled = "next_word_prediction_enabled"
        case resetHistorySeq = "reset_history_seq"
    }

    public init(
        version: Int = Settings.currentVersion,
        punctuation: Punctuation = .toutenKuten,
        slashKey: SlashKey = .nakaguro,
        yenKey: YenKey = .yen,
        fullwidthDigits: Bool = true,
        spaceHalfwidth: Bool = true,
        predictionEnabled: Bool = true,
        predictionMinChars: Int = 1,
        predictionCount: Int = 5,
        candidateFontSize: CandidateFontSize = .medium,
        candidateLayout: CandidateLayout = .list,
        uiLanguage: UiLanguage = .system,
        inputModes: InputModes = InputModes(),
        learningEnabled: Bool = true,
        emojiCandidatesEnabled: Bool = true,
        typoCorrectionEnabled: Bool = true,
        nextWordPredictionEnabled: Bool = true,
        resetHistorySeq: UInt64 = 0
    ) {
        self.version = version
        self.punctuation = punctuation
        self.slashKey = slashKey
        self.yenKey = yenKey
        self.fullwidthDigits = fullwidthDigits
        self.spaceHalfwidth = spaceHalfwidth
        self.predictionEnabled = predictionEnabled
        self.predictionMinChars = predictionMinChars
        self.predictionCount = predictionCount
        self.candidateFontSize = candidateFontSize
        self.candidateLayout = candidateLayout
        self.uiLanguage = uiLanguage
        self.inputModes = inputModes
        self.learningEnabled = learningEnabled
        self.emojiCandidatesEnabled = emojiCandidatesEnabled
        self.typoCorrectionEnabled = typoCorrectionEnabled
        self.nextWordPredictionEnabled = nextWordPredictionEnabled
        self.resetHistorySeq = resetHistorySeq
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        let defaults = Settings()
        self.version = try container.decodeIfPresent(Int.self, forKey: .version) ?? defaults.version
        self.punctuation = try container.decodeIfPresent(Punctuation.self, forKey: .punctuation) ?? defaults.punctuation
        self.slashKey = try container.decodeIfPresent(SlashKey.self, forKey: .slashKey) ?? defaults.slashKey
        self.yenKey = try container.decodeIfPresent(YenKey.self, forKey: .yenKey) ?? defaults.yenKey
        self.fullwidthDigits = try container.decodeIfPresent(Bool.self, forKey: .fullwidthDigits) ?? defaults.fullwidthDigits
        self.spaceHalfwidth = try container.decodeIfPresent(Bool.self, forKey: .spaceHalfwidth) ?? defaults.spaceHalfwidth
        self.predictionEnabled = try container.decodeIfPresent(Bool.self, forKey: .predictionEnabled) ?? defaults.predictionEnabled
        self.predictionMinChars = try container.decodeIfPresent(Int.self, forKey: .predictionMinChars) ?? defaults.predictionMinChars
        self.predictionCount = try container.decodeIfPresent(Int.self, forKey: .predictionCount) ?? defaults.predictionCount
        self.candidateFontSize = try container.decodeIfPresent(CandidateFontSize.self, forKey: .candidateFontSize) ?? defaults.candidateFontSize
        self.candidateLayout = try container.decodeIfPresent(CandidateLayout.self, forKey: .candidateLayout) ?? defaults.candidateLayout
        self.uiLanguage = try container.decodeIfPresent(UiLanguage.self, forKey: .uiLanguage) ?? defaults.uiLanguage
        self.inputModes = try container.decodeIfPresent(InputModes.self, forKey: .inputModes) ?? defaults.inputModes
        self.learningEnabled = try container.decodeIfPresent(Bool.self, forKey: .learningEnabled) ?? defaults.learningEnabled
        self.emojiCandidatesEnabled = try container.decodeIfPresent(Bool.self, forKey: .emojiCandidatesEnabled) ?? defaults.emojiCandidatesEnabled
        self.typoCorrectionEnabled = try container.decodeIfPresent(Bool.self, forKey: .typoCorrectionEnabled) ?? defaults.typoCorrectionEnabled
        self.nextWordPredictionEnabled = try container.decodeIfPresent(Bool.self, forKey: .nextWordPredictionEnabled) ?? defaults.nextWordPredictionEnabled
        self.resetHistorySeq = try container.decodeIfPresent(UInt64.self, forKey: .resetHistorySeq) ?? defaults.resetHistorySeq
    }

    public func normalized() -> Settings {
        var copy = self
        copy.predictionMinChars = min(max(copy.predictionMinChars, Self.minPredictionMinChars), Self.maxPredictionMinChars)
        copy.predictionCount = min(max(copy.predictionCount, Self.minPredictionCount), Self.maxPredictionCount)
        return copy
    }
}

public enum JSONValue: Codable, Sendable, Equatable {
    case null
    case bool(Bool)
    case int(Int64)
    case uint(UInt64)
    case double(Double)
    case string(String)
    case array([JSONValue])
    case object([String: JSONValue])

    public init(from decoder: Decoder) throws {
        let container = try decoder.singleValueContainer()
        if container.decodeNil() {
            self = .null
        } else if let b = try? container.decode(Bool.self) {
            self = .bool(b)
        } else if let i = try? container.decode(Int64.self) {
            self = .int(i)
        } else if let u = try? container.decode(UInt64.self) {
            self = .uint(u)
        } else if let d = try? container.decode(Double.self) {
            self = .double(d)
        } else if let s = try? container.decode(String.self) {
            self = .string(s)
        } else if let a = try? container.decode([JSONValue].self) {
            self = .array(a)
        } else if let o = try? container.decode([String: JSONValue].self) {
            self = .object(o)
        } else {
            throw DecodingError.dataCorruptedError(in: container, debugDescription: "Unsupported JSON value")
        }
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.singleValueContainer()
        switch self {
        case .null: try container.encodeNil()
        case .bool(let b): try container.encode(b)
        case .int(let i): try container.encode(i)
        case .uint(let u): try container.encode(u)
        case .double(let d): try container.encode(d)
        case .string(let s): try container.encode(s)
        case .array(let a): try container.encode(a)
        case .object(let o): try container.encode(o)
        }
    }
}

public struct SettingsDocument: Sendable, Equatable {
    public var settings: Settings
    public var unknownFields: [String: JSONValue]

    public init(settings: Settings = Settings(), unknownFields: [String: JSONValue] = [:]) {
        self.settings = settings
        self.unknownFields = unknownFields
    }
}

/// `Settings` under a name that does not collide with SwiftUI's `Settings` scene
/// (the module also has an `enum SettingsCore`, so `SettingsCore.Settings` does not resolve).
public typealias KajikiSettings = Settings
