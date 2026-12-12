import Darwin
import Foundation
import SettingsCore

func expect(_ condition: @autoclosure () -> Bool, _ message: String) {
    if !condition() {
        fputs("FAIL: \(message)\n", stderr)
        exit(1)
    }
}

func makeTempDir(_ name: String) -> URL {
    let url = FileManager.default.temporaryDirectory
        .appendingPathComponent("remozc-settings-check-\(name)-\(UUID().uuidString)", isDirectory: true)
    try! FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
    return url
}

// 1. 既定値
do {
    let s = Settings()
    expect(s.version == 1, "default version")
    expect(s.punctuation == .toutenKuten, "default punctuation")
    expect(s.slashKey == .nakaguro, "default slashKey")
    expect(s.yenKey == .yen, "default yenKey")
    expect(s.fullwidthDigits == true, "default fullwidthDigits")
    expect(s.spaceHalfwidth == true, "default spaceHalfwidth")
    expect(s.predictionEnabled == true, "default predictionEnabled")
    expect(s.predictionMinChars == 1, "default predictionMinChars")
    expect(s.predictionCount == 5, "default predictionCount")
    expect(s.candidateFontSize == .medium, "default candidateFontSize")
    expect(s.uiLanguage == .system, "default uiLanguage")
    expect(s.learningEnabled == true, "default learningEnabled")
    expect(s.resetHistorySeq == 0, "default resetHistorySeq")
}

// 2. 全キーの読み書き往復と通知呼び出し・0700 ディレクトリ作成
do {
    let base = makeTempDir("roundtrip")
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
        uiLanguage: .en,
        learningEnabled: false,
        resetHistorySeq: 42
    )
    var notifiedCount = 0
    try! SettingsCore.save(SettingsDocument(settings: custom), to: dir) {
        notifiedCount += 1
    }
    expect(notifiedCount == 1, "notify called once")

    let attrs = try! FileManager.default.attributesOfItem(atPath: dir.path)
    let perms = (attrs[.posixPermissions] as? NSNumber)?.intValue
    expect(perms == 0o700, "directory permissions 0700")

    let loaded = SettingsCore.load(from: dir)
    expect(loaded.settings == custom, "roundtrip settings match")
    expect(loaded.unknownFields.isEmpty, "no unknown fields")
}

// 3. 未知キーの保持
do {
    let dir = makeTempDir("unknown")
    defer { try? FileManager.default.removeItem(at: dir) }
    let json = """
    {
      "punctuation": "touten_period",
      "future_flag": true,
      "future_nested": { "items": [1, "two"] }
    }
    """.data(using: .utf8)!
    try! json.write(to: dir.appendingPathComponent("settings.json"))

    var doc = SettingsCore.load(from: dir)
    expect(doc.settings.punctuation == .toutenPeriod, "loaded punctuation")
    expect(doc.unknownFields["future_flag"] == .bool(true), "unknown bool preserved")

    doc.settings.punctuation = .commaPeriod
    try! SettingsCore.save(doc, to: dir) {}

    let reloaded = SettingsCore.load(from: dir)
    expect(reloaded.settings.punctuation == .commaPeriod, "updated punctuation")
    expect(reloaded.unknownFields["future_flag"] == .bool(true), "unknown bool kept after save")
    expect(
        reloaded.unknownFields["future_nested"] == .object(["items": .array([.int(1), .string("two")])]),
        "unknown nested object kept after save"
    )
}

// 4. 壊れた JSON は既定値
do {
    let dir = makeTempDir("broken")
    defer { try? FileManager.default.removeItem(at: dir) }
    try! "{ not valid json".data(using: .utf8)!.write(to: dir.appendingPathComponent("settings.json"))
    let doc = SettingsCore.load(from: dir)
    expect(doc.settings == Settings(), "broken json falls back to default")
    expect(doc.unknownFields.isEmpty, "broken json clears unknown fields")
}

// 5. 範囲外のクランプ
do {
    let dir = makeTempDir("clamp")
    defer { try? FileManager.default.removeItem(at: dir) }
    let json = #"{"prediction_min_chars":0,"prediction_count":99}"#.data(using: .utf8)!
    try! json.write(to: dir.appendingPathComponent("settings.json"))
    let doc = SettingsCore.load(from: dir)
    expect(doc.settings.predictionMinChars == 1, "clamp min chars low")
    expect(doc.settings.predictionCount == 9, "clamp prediction count high")
}

// 6. リセット番号の計算
do {
    let dir = makeTempDir("reset-seq")
    defer { try? FileManager.default.removeItem(at: dir) }
    expect(SettingsCore.nextResetHistorySeq(current: 0, directory: dir) == 1, "missing history.json")

    try! #"{"reset_seq":10}"#.data(using: .utf8)!.write(to: dir.appendingPathComponent("history.json"))
    expect(SettingsCore.nextResetHistorySeq(current: 3, directory: dir) == 11, "history seq larger")
    expect(SettingsCore.nextResetHistorySeq(current: 20, directory: dir) == 21, "current seq larger")
}

// 7. 言語の解決
do {
    expect(UiLanguage.ja.resolve(preferredLanguages: ["en-US"]) == .ja, "explicit ja")
    expect(UiLanguage.en.resolve(preferredLanguages: ["ja-JP"]) == .en, "explicit en")
    expect(UiLanguage.system.resolve(preferredLanguages: ["ja-JP"]) == .ja, "system ja-JP")
    expect(UiLanguage.system.resolve(preferredLanguages: ["ja"]) == .ja, "system ja")
    expect(UiLanguage.system.resolve(preferredLanguages: ["en-US"]) == .en, "system en-US")
    expect(UiLanguage.system.resolve(preferredLanguages: []) == .en, "system empty")
}

// 8. 日英の文字列表に同じキーがそろっていること
do {
    let allKeys = Set(StringKey.allCases)
    let jaKeys = Set(LocalizedStrings.ja.keys)
    let enKeys = Set(LocalizedStrings.en.keys)
    expect(jaKeys == allKeys, "ja dictionary has all StringKey cases")
    expect(enKeys == allKeys, "en dictionary has all StringKey cases")
    for key in StringKey.allCases {
        expect(!(LocalizedStrings.ja[key] ?? "").isEmpty, "ja value non-empty for \(key.rawValue)")
        expect(!(LocalizedStrings.en[key] ?? "").isEmpty, "en value non-empty for \(key.rawValue)")
    }
}

print("SettingsCoreCheck: all 8 check groups passed")
