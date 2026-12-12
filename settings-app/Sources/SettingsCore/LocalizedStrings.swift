public enum StringKey: String, CaseIterable, Sendable {
    case windowTitle
    case categoryGeneral
    case categoryInput
    case categoryPrediction
    case categoryDictionary
    case autoSaveStatus
    case comingSoonBadge
    case unregisteredBannerTitle
    case unregisteredBannerBody
    case unregisteredBannerButton

    case generalSectionLanguage
    case uiLanguageLabel
    case uiLanguageHelp
    case uiLanguageSystem
    case uiLanguageJa
    case uiLanguageEn

    case inputSectionCharacters
    case punctuationLabel
    case punctuationToutenKuten
    case punctuationCommaPeriod
    case punctuationToutenPeriod
    case punctuationCommaKuten
    case slashKeyLabel
    case slashKeyNakaguro
    case slashKeySlash
    case yenKeyLabel
    case yenKeyYen
    case yenKeyBackslash
    case fullwidthDigitsLabel
    case fullwidthDigitsHelp
    case spaceHalfwidthLabel
    case spaceHalfwidthHelp
    case inputSectionModes
    case inputModesLabel
    case inputModesHelp
    case inputModeKatakana
    case inputModeFullwidthRoman
    case inputModeHalfwidthKatakana
    case typingMethodLabel
    case typingMethodHelp
    case typingMethodRomaji
    case typingMethodKana

    case predictionSectionPredictions
    case predictionEnabledLabel
    case predictionEnabledHelp
    case predictionMinCharsLabel
    case predictionMinCharsHelp
    case predictionMinCharsUnit
    case predictionCountLabel
    case predictionCountHelp
    case predictionCountUnit
    case typoCorrectionLabel
    case typoCorrectionHelp
    case predictionSectionCandidateWindow
    case candidateFontSizeLabel
    case candidateFontSizeSmall
    case candidateFontSizeMedium
    case candidateFontSizeLarge
    case candidateLayoutLabel
    case candidateLayoutVertical
    case candidateLayoutGrid
    case showEmojiSymbolsLabel

    case dictionarySectionLearning
    case learningEnabledLabel
    case learningEnabledHelp
    case resetLearningLabel
    case resetLearningHelp
    case resetButton
    case resetCompletedBadge
    case resetErrorTitle
    case resetAlertTitle
    case resetAlertMessage
    case resetAlertCancel
    case resetAlertConfirm
    case dictionarySectionUserDict
    case dictSearchPlaceholder
    case dictImportButton
    case dictAddButton
    case dictColumnReading
    case dictColumnWord
    case dictColumnPos
    case dictColumnActions
    case dictEmptyTitle
    case dictEmptyBody
    case dictEmptyAddButton
    case dictEmptyImportButton
    case dictSearchEmpty
    case dictDeleteSelectedButton
    case dictEditButton
    case dictDeleteButton
    case dictEditorAddTitle
    case dictEditorEditTitle
    case dictEditorReadingLabel
    case dictEditorReadingHelp
    case dictEditorWordLabel
    case dictEditorPosLabel
    case dictEditorPosHelp
    case dictEditorCancel
    case dictEditorSave
    case posNoun
    case posPersonalName
    case posPlaceName
    case posProperNoun
    case posAbbreviation
    case dictErrorReadingEmpty
    case dictErrorReadingTooLong
    case dictErrorReadingInvalidChars
    case dictErrorWordEmpty
    case dictErrorWordTooLong
    case dictErrorWordControlChars
    case dictErrorDuplicate
    case dictErrorLimitReached
    case dictDeleteConfirmTitle
    case dictDeleteConfirmMessage
    case dictDeleteConfirmButton
    case dictLoadErrorBanner
    case dictOverwriteAlertTitle
    case dictOverwriteAlertMessage
    case dictOverwriteAlertConfirm
    case dictSaveErrorTitle
}

public enum LocalizedStrings {
    public static func text(_ key: StringKey, language: ResolvedLanguage) -> String {
        switch language {
        case .ja:
            return ja[key] ?? key.rawValue
        case .en:
            return en[key] ?? key.rawValue
        }
    }

    public static let ja: [StringKey: String] = [
        .windowTitle: "ReMozc 設定",
        .categoryGeneral: "一般",
        .categoryInput: "入力",
        .categoryPrediction: "予測と候補",
        .categoryDictionary: "学習と辞書",
        .autoSaveStatus: "変更は自動で保存されます",
        .comingSoonBadge: "準備中",
        .unregisteredBannerTitle: "ReMozc が入力ソースに追加されていません",
        .unregisteredBannerBody: "システム設定 › キーボード › 入力ソース から ReMozc を追加すると日本語入力に使えます。ここでの設定変更はあらかじめ保存されます。",
        .unregisteredBannerButton: "入力ソースを開く…",

        .generalSectionLanguage: "言語",
        .uiLanguageLabel: "表示言語",
        .uiLanguageHelp: "設定ウインドウ・候補ウインドウ・入力メニューの言語",
        .uiLanguageSystem: "システムに合わせる",
        .uiLanguageJa: "日本語",
        .uiLanguageEn: "English",

        .inputSectionCharacters: "文字と記号",
        .punctuationLabel: "句読点の種類",
        .punctuationToutenKuten: "、。",
        .punctuationCommaPeriod: "，．",
        .punctuationToutenPeriod: "、．",
        .punctuationCommaKuten: "，。",
        .slashKeyLabel: "「/」キーで入力する文字",
        .slashKeyNakaguro: "・（中黒）",
        .slashKeySlash: "/（スラッシュ）",
        .yenKeyLabel: "「¥」キーで入力する文字",
        .yenKeyYen: "¥（円記号）",
        .yenKeyBackslash: "\\（バックスラッシュ）",
        .fullwidthDigitsLabel: "数字を全角で入力",
        .fullwidthDigitsHelp: "オフにすると半角数字で入力します",
        .spaceHalfwidthLabel: "スペースを常に半角で入力",
        .spaceHalfwidthHelp: "Shift キーを押さずに半角スペースを入力します",
        .inputSectionModes: "入力モードと方式",
        .inputModesLabel: "使用する入力モード",
        .inputModesHelp: "ひらがな・英字に加えて入力メニューに表示するモード",
        .inputModeKatakana: "カタカナ",
        .inputModeFullwidthRoman: "全角英字",
        .inputModeHalfwidthKatakana: "半角カナ",
        .typingMethodLabel: "入力方式",
        .typingMethodHelp: "日本語のキー配列を選択します",
        .typingMethodRomaji: "ローマ字",
        .typingMethodKana: "かな",

        .predictionSectionPredictions: "予測候補",
        .predictionEnabledLabel: "予測候補を表示",
        .predictionEnabledHelp: "入力中の文字から変換候補を自動で表示します",
        .predictionMinCharsLabel: "予測を出し始める文字数",
        .predictionMinCharsHelp: "1〜3 文字の範囲で指定できます",
        .predictionMinCharsUnit: "文字",
        .predictionCountLabel: "予測候補の件数",
        .predictionCountHelp: "3〜9 件の範囲で指定できます",
        .predictionCountUnit: "件",
        .typoCorrectionLabel: "ローマ字の打ち間違いを補正",
        .typoCorrectionHelp: "打ち間違いと思われる入力を修正した候補を出します",
        .predictionSectionCandidateWindow: "候補ウインドウ",
        .candidateFontSizeLabel: "候補の文字サイズ",
        .candidateFontSizeSmall: "小",
        .candidateFontSizeMedium: "中",
        .candidateFontSizeLarge: "大",
        .candidateLayoutLabel: "候補の並べ方",
        .candidateLayoutVertical: "縦一列",
        .candidateLayoutGrid: "グリッド",
        .showEmojiSymbolsLabel: "絵文字と記号を候補に出す",

        .dictionarySectionLearning: "変換学習",
        .learningEnabledLabel: "変換を学習する",
        .learningEnabledHelp: "よく選ぶ変換候補の順位を自動で調整します",
        .resetLearningLabel: "変換学習をリセット",
        .resetLearningHelp: "これまで学習した変換候補の履歴をすべて消去します",
        .resetButton: "リセット…",
        .resetCompletedBadge: "✓ 学習データをリセットしました",
        .resetErrorTitle: "学習データをリセットできませんでした",
        .resetAlertTitle: "変換学習をリセットしますか？",
        .resetAlertMessage: "これまで学習した変換候補の優先順位がすべて消去されます。この操作は取り消せません。",
        .resetAlertCancel: "キャンセル",
        .resetAlertConfirm: "リセット",
        .dictionarySectionUserDict: "ユーザー辞書",
        .dictSearchPlaceholder: "よみ・単語で検索",
        .dictImportButton: "macOS から読み込む…",
        .dictAddButton: "＋ 追加…",
        .dictColumnReading: "よみ",
        .dictColumnWord: "単語",
        .dictColumnPos: "品詞",
        .dictColumnActions: "操作",
        .dictEmptyTitle: "登録されている単語はありません",
        .dictEmptyBody: "よく使う固有名詞やメールアドレスなどを登録すると、よみから変換できるようになります。",
        .dictEmptyAddButton: "単語を追加…",
        .dictEmptyImportButton: "macOS のユーザ辞書から読み込む…",
        .dictSearchEmpty: "一致する単語が見つかりませんでした",
        .dictDeleteSelectedButton: "選択を削除…",
        .dictEditButton: "編集",
        .dictDeleteButton: "削除",
        .dictEditorAddTitle: "単語を追加",
        .dictEditorEditTitle: "単語を編集",
        .dictEditorReadingLabel: "よみ（ひらがな）",
        .dictEditorReadingHelp: "全角ひらがなで入力します",
        .dictEditorWordLabel: "単語",
        .dictEditorPosLabel: "品詞",
        .dictEditorPosHelp: "メールアドレスや定型文は「短縮よみ」にすると変換しやすくなります",
        .dictEditorCancel: "キャンセル",
        .dictEditorSave: "保存",
        .posNoun: "名詞",
        .posPersonalName: "人名",
        .posPlaceName: "地名",
        .posProperNoun: "固有名詞",
        .posAbbreviation: "短縮よみ",
        .dictErrorReadingEmpty: "よみを入力してください",
        .dictErrorReadingTooLong: "よみは 64 文字以内で入力してください",
        .dictErrorReadingInvalidChars: "よみに空白や制御文字は使えません",
        .dictErrorWordEmpty: "単語を入力してください",
        .dictErrorWordTooLong: "単語は 256 文字以内で入力してください",
        .dictErrorWordControlChars: "単語に制御文字は使えません",
        .dictErrorDuplicate: "同じよみと単語の組み合わせがすでに登録されています",
        .dictErrorLimitReached: "登録できる単語の上限（10,000 件）に達しています",
        .dictDeleteConfirmTitle: "選択した単語を削除しますか？",
        .dictDeleteConfirmMessage: "この操作は取り消せません。",
        .dictDeleteConfirmButton: "削除",
        .dictLoadErrorBanner: "ユーザー辞書ファイルを読み込めませんでした。変更を保存すると、現在の内容で上書きされます。",
        .dictOverwriteAlertTitle: "ユーザー辞書を上書きしますか？",
        .dictOverwriteAlertMessage: "既存のユーザー辞書ファイルを読み込めなかったため、このまま保存すると元のファイルは上書きされます。",
        .dictOverwriteAlertConfirm: "上書きして保存",
        .dictSaveErrorTitle: "ユーザー辞書を保存できませんでした"
    ]

    public static let en: [StringKey: String] = [
        .windowTitle: "ReMozc Settings",
        .categoryGeneral: "General",
        .categoryInput: "Input",
        .categoryPrediction: "Predictions & Candidates",
        .categoryDictionary: "Learning & Dictionary",
        .autoSaveStatus: "Changes are saved automatically",
        .comingSoonBadge: "Coming Soon",
        .unregisteredBannerTitle: "ReMozc is not added to Input Sources",
        .unregisteredBannerBody: "Add ReMozc in System Settings › Keyboard › Input Sources to use Japanese input. Changes made here are saved in advance.",
        .unregisteredBannerButton: "Open Input Sources…",

        .generalSectionLanguage: "Language",
        .uiLanguageLabel: "Display Language",
        .uiLanguageHelp: "Language for the settings window, candidate window, and input menu.",
        .uiLanguageSystem: "Follow System",
        .uiLanguageJa: "日本語",
        .uiLanguageEn: "English",

        .inputSectionCharacters: "Characters & Symbols",
        .punctuationLabel: "Punctuation",
        .punctuationToutenKuten: "、。",
        .punctuationCommaPeriod: "，．",
        .punctuationToutenPeriod: "、．",
        .punctuationCommaKuten: "，。",
        .slashKeyLabel: "Character for \"/\" key",
        .slashKeyNakaguro: "・ (Middle Dot)",
        .slashKeySlash: "/ (Slash)",
        .yenKeyLabel: "Character for \"¥\" key",
        .yenKeyYen: "¥ (Yen)",
        .yenKeyBackslash: "\\ (Backslash)",
        .fullwidthDigitsLabel: "Full-width numerals",
        .fullwidthDigitsHelp: "When off, half-width numerals are entered.",
        .spaceHalfwidthLabel: "Always enter half-width space",
        .spaceHalfwidthHelp: "Enter a half-width space without holding the Shift key.",
        .inputSectionModes: "Input Modes & Typing Method",
        .inputModesLabel: "Input modes",
        .inputModesHelp: "Modes shown in the input menu in addition to Hiragana and Alphanumeric.",
        .inputModeKatakana: "Katakana",
        .inputModeFullwidthRoman: "Full-width Roman",
        .inputModeHalfwidthKatakana: "Half-width Katakana",
        .typingMethodLabel: "Typing method",
        .typingMethodHelp: "Choose the Japanese keyboard layout.",
        .typingMethodRomaji: "Romaji",
        .typingMethodKana: "Kana",

        .predictionSectionPredictions: "Predictions",
        .predictionEnabledLabel: "Show predictions",
        .predictionEnabledHelp: "Automatically show conversion candidates while typing.",
        .predictionMinCharsLabel: "Characters before showing predictions",
        .predictionMinCharsHelp: "Specify between 1 and 3 characters.",
        .predictionMinCharsUnit: "characters",
        .predictionCountLabel: "Number of predictions",
        .predictionCountHelp: "Specify between 3 and 9 items.",
        .predictionCountUnit: "items",
        .typoCorrectionLabel: "Correct Romaji typos",
        .typoCorrectionHelp: "Suggest candidates correcting likely typing mistakes.",
        .predictionSectionCandidateWindow: "Candidate Window",
        .candidateFontSizeLabel: "Candidate font size",
        .candidateFontSizeSmall: "Small",
        .candidateFontSizeMedium: "Medium",
        .candidateFontSizeLarge: "Large",
        .candidateLayoutLabel: "Candidate layout",
        .candidateLayoutVertical: "Vertical list",
        .candidateLayoutGrid: "Grid",
        .showEmojiSymbolsLabel: "Show emoji and symbols",

        .dictionarySectionLearning: "Learning",
        .learningEnabledLabel: "Learn conversions",
        .learningEnabledHelp: "Automatically adjust candidate order based on your selections.",
        .resetLearningLabel: "Reset learning data",
        .resetLearningHelp: "Erase all learned conversion history.",
        .resetButton: "Reset…",
        .resetCompletedBadge: "✓ Learning data reset",
        .resetErrorTitle: "Could not reset learning data",
        .resetAlertTitle: "Reset learning data?",
        .resetAlertMessage: "All learned conversion candidate rankings will be erased. This action cannot be undone.",
        .resetAlertCancel: "Cancel",
        .resetAlertConfirm: "Reset",
        .dictionarySectionUserDict: "User Dictionary",
        .dictSearchPlaceholder: "Search by reading or word",
        .dictImportButton: "Import from macOS…",
        .dictAddButton: "+ Add…",
        .dictColumnReading: "Reading",
        .dictColumnWord: "Word",
        .dictColumnPos: "Part of Speech",
        .dictColumnActions: "Actions",
        .dictEmptyTitle: "No words registered",
        .dictEmptyBody: "Register frequently used proper nouns or email addresses to convert them from their readings.",
        .dictEmptyAddButton: "Add Word…",
        .dictEmptyImportButton: "Import from macOS User Dictionary…",
        .dictSearchEmpty: "No matching words found",
        .dictDeleteSelectedButton: "Delete Selected…",
        .dictEditButton: "Edit",
        .dictDeleteButton: "Delete",
        .dictEditorAddTitle: "Add Word",
        .dictEditorEditTitle: "Edit Word",
        .dictEditorReadingLabel: "Reading (Hiragana)",
        .dictEditorReadingHelp: "Enter in full-width Hiragana.",
        .dictEditorWordLabel: "Word",
        .dictEditorPosLabel: "Part of Speech",
        .dictEditorPosHelp: "Choose \"Abbreviation\" for email addresses or fixed phrases for easier conversion.",
        .dictEditorCancel: "Cancel",
        .dictEditorSave: "Save",
        .posNoun: "Noun",
        .posPersonalName: "Personal Name",
        .posPlaceName: "Place Name",
        .posProperNoun: "Proper Noun",
        .posAbbreviation: "Abbreviation",
        .dictErrorReadingEmpty: "Enter a reading.",
        .dictErrorReadingTooLong: "Reading must be 64 characters or fewer.",
        .dictErrorReadingInvalidChars: "Reading cannot contain spaces or control characters.",
        .dictErrorWordEmpty: "Enter a word.",
        .dictErrorWordTooLong: "Word must be 256 characters or fewer.",
        .dictErrorWordControlChars: "Word cannot contain control characters.",
        .dictErrorDuplicate: "An entry with the same reading and word already exists.",
        .dictErrorLimitReached: "The maximum limit of 10,000 entries has been reached.",
        .dictDeleteConfirmTitle: "Delete selected words?",
        .dictDeleteConfirmMessage: "This action cannot be undone.",
        .dictDeleteConfirmButton: "Delete",
        .dictLoadErrorBanner: "Could not load the user dictionary file. Saving changes will overwrite it with the current contents.",
        .dictOverwriteAlertTitle: "Overwrite user dictionary?",
        .dictOverwriteAlertMessage: "The existing user dictionary file could not be loaded. Saving will overwrite the original file.",
        .dictOverwriteAlertConfirm: "Overwrite & Save",
        .dictSaveErrorTitle: "Could not save user dictionary"
    ]

    public static func userPosText(_ pos: UserPos, language: ResolvedLanguage) -> String {
        switch pos {
        case .noun: return text(.posNoun, language: language)
        case .personalName: return text(.posPersonalName, language: language)
        case .placeName: return text(.posPlaceName, language: language)
        case .properNoun: return text(.posProperNoun, language: language)
        case .abbreviation: return text(.posAbbreviation, language: language)
        }
    }

    public static func userDictValidationErrorText(
        _ error: UserDictValidationError,
        language: ResolvedLanguage
    ) -> String {
        switch error {
        case .readingEmpty: return text(.dictErrorReadingEmpty, language: language)
        case .readingTooLong: return text(.dictErrorReadingTooLong, language: language)
        case .readingContainsInvalidCharacters: return text(.dictErrorReadingInvalidChars, language: language)
        case .wordEmpty: return text(.dictErrorWordEmpty, language: language)
        case .wordTooLong: return text(.dictErrorWordTooLong, language: language)
        case .wordContainsControlCharacters: return text(.dictErrorWordControlChars, language: language)
        case .duplicateEntry: return text(.dictErrorDuplicate, language: language)
        case .entryLimitReached: return text(.dictErrorLimitReached, language: language)
        }
    }

    public static func userDictCountText(
        total: Int,
        filtered: Int?,
        language: ResolvedLanguage
    ) -> String {
        switch language {
        case .ja:
            if let filtered, filtered != total {
                return "\(filtered) / \(total) 件"
            }
            return "全 \(total) 件"
        case .en:
            if let filtered, filtered != total {
                return "\(filtered) of \(total) items"
            }
            return "\(total) items"
        }
    }

    public static func userDictImportResultText(
        _ result: UserDictionaryImportResult,
        language: ResolvedLanguage
    ) -> String {
        switch language {
        case .ja:
            return "\(result.addedCount) 件を追加、\(result.skippedNonHiraganaCount) 件はひらがな以外のため対象外、\(result.skippedDuplicateCount) 件は登録済み"
        case .en:
            return "Added \(result.addedCount), skipped \(result.skippedNonHiraganaCount) non-Hiragana, \(result.skippedDuplicateCount) already registered"
        }
    }
}
