# ReMozc 設定ウインドウ 設計仕様書

## 概要
ReMozc（日本語入力メソッド）に同梱する、macOS 14 以降向け SwiftUI 製の設定アプリです。日本語を毎日入力する Mac ユーザーが、入力メニューの「ReMozc の設定…」から開いて 1〜2 項目を素早く変更して閉じる用途を想定しています。macOS 純正「システム設定 › キーボード › 入力ソース › 日本語」と同等の項目を、SwiftUI 標準部品（`NavigationSplitView` と `Form(.grouped)`）で静かかつ分かりやすく構成し、変更はその場で即時保存・反映されます。

## 情報設計

### 画面構成の判断（サイドバー方式の採用）
全 18 項目（表示言語を含む）を 1 画面に縦積みするとスクロールが長くなり、将来有効化する「ユーザー辞書（一覧・検索）」の操作領域も圧迫されます。上部タブ（`TabView`）と比較し、以下の理由から **左サイドバー方式（固定 4 カテゴリ、`NavigationSplitView` 相当）** を採用します。

1. **2 クリック以内の達成**: 初期選択を「一般」としても、他カテゴリ（「入力」「予測と候補」「学習と辞書」）へ「サイドバー選択（1 クリック）＋項目操作（1 クリック）」の 2 クリック以内で到達できます。
2. **macOS 14 純正との親和性**: システム設定と同じ「左サイドバー＋右 `Form(.grouped)`」の構図となり、並べて表示しても違和感がありません。
3. **辞書一覧の視認性**: 「学習と辞書」画面でテーブル表示と検索バーに十分な幅・高さを確保できます。

### 画面一覧と遷移
| 画面 ID | 画面名 | 種別 | 役割 | モックアップ |
| :--- | :--- | :--- | :--- | :--- |
| `settings-general` | 設定ウインドウ（一般） | メイン（初期画面） | 表示言語の設定 | [settings-general.html](mockups/settings-general.html) |
| `settings-general-unregistered` | 設定ウインドウ（一般・入力ソース未追加時） | メイン状態差分 | ReMozc がシステム入力ソースに未追加のときの案内バナー表示 | [settings-general-unregistered.html](mockups/settings-general-unregistered.html) |
| `settings-general-en` | 設定ウインドウ（一般・英語表示） | 英語版見本 | 表示言語を English にしたときの「一般」画面 | [settings-general-en.html](mockups/settings-general-en.html) |
| `settings-input` | 設定ウインドウ（入力） | メイン | 文字・記号、入力モード・入力方式の設定 | [settings-input.html](mockups/settings-input.html) |
| `settings-input-en` | 設定ウインドウ（入力・英語表示） | 英語版見本 | 表示言語を English にしたときの「入力」画面 | [settings-input-en.html](mockups/settings-input-en.html) |
| `settings-prediction` | 設定ウインドウ（予測と候補） | メイン | 予測候補の条件と候補ウインドウ表示の設定 | [settings-prediction.html](mockups/settings-prediction.html) |
| `settings-dictionary` | 設定ウインドウ（学習と辞書） | メイン | 変換学習の制御・リセット、ユーザー辞書一覧 | [settings-dictionary.html](mockups/settings-dictionary.html) |
| `settings-dictionary-empty` | ユーザー辞書（空状態） | メイン状態差分 | 登録 0 件時のエンプティステート表示 | [settings-dictionary-empty.html](mockups/settings-dictionary-empty.html) |
| `dictionary-editor` | ユーザー辞書 単語の編集 | モーダルシート | 単語の追加・編集（よみ・単語・品詞） | [dictionary-editor.html](mockups/dictionary-editor.html) |
| `reset-confirmation` | 変換学習リセット確認 | 確認ダイアログ（アラート） | 取り消せない操作の最終確認 | [reset-confirmation.html](mockups/reset-confirmation.html) |

```mermaid
flowchart LR
  Menu["入力メニュー: ReMozc の設定…"] --> General["settings-general (一般)"]
  General <-->|"サイドバー切替 (1クリック)"| Input["settings-input (入力)"]
  General <-->|"サイドバー切替 (1クリック)"| Prediction["settings-prediction (予測と候補)"]
  General <-->|"サイドバー切替 (1クリック)"| Dict["settings-dictionary (学習と辞書)"]
  Input <--> Prediction
  Prediction <--> Dict
  General -.->|"入力ソース未追加時"| Banner["未追加案内バナー → システム設定を開く"]
  Dict -->|"リセット…"| ResetAlert["reset-confirmation (確認ダイアログ)"]
  ResetAlert -->|"リセット実行"| Dict
  Dict -->|"＋ 追加… / 編集"| Editor["dictionary-editor (単語編集シート)"]
  Editor -->|"保存 / キャンセル"| Dict
```

## ユーザーフロー

### 1. 基本の設定変更（例: 句読点やスペース設定の変更）
1. 入力メニューの「ReMozc の設定…」からウインドウを開く（初期表示は「入力」）。
2. 必要に応じて左サイドバーで「予測と候補」「学習と辞書」を選ぶ。
3. `Picker` / `Toggle` / `Stepper` を操作した瞬間に設定ファイルへ即時保存し、入力メソッド本体へ反映する（「適用」ボタンは設けない）。
4. **迷いやすい点への対処**: 「適用」ボタンが無いため、ウインドウ右上に控えめな文言「変更は自動で保存されます」を常時表示し、閉じてよいことがすぐ分かるようにする。

### 2. ReMozc が入力ソースに未追加のときの案内
1. アプリ起動時（またはアクティブ化時）に `TISCopyInputSourceForProperties` 等で ReMozc の有効化状態を確認する。
2. 未追加の場合、メインペイン最上部に警告バナーを表示し、「入力ソースを開く…」ボタンを提供する。
3. **迷いやすい点への対処**: 未追加でも設定変更自体は可能とし、「ここでの設定変更はあらかじめ保存されます」と明記してユーザーが落胆しないようにする。

### 3. 変換学習のリセット
1. 「学習と辞書」画面で「リセット…」ボタンを押す。
2. 確認ダイアログ（`reset-confirmation`）が開き、取り消せない旨を表示する。
3. 「リセット」を押すと学習データを消去し、ダイアログを閉じてセクション見出し横に完了表示「✓ 学習データをリセットしました」を表示する（数秒後にフェードアウト、または他画面へ移動で消去）。

### 4. ユーザー辞書の管理（第 2 段以降で有効化）
1. 「学習と辞書」画面の検索欄で「よみ」「単語」を絞り込む。
2. 「＋ 追加…」または行の「編集」から `dictionary-editor` シートを開き、よみ・単語・品詞を入力して「保存」する。
3. 「macOS から読み込む…」でシステムのユーザ辞書を取り込む。
4. **迷いやすい点への対処**: 第 1 段で未実装の間は、セクション見出し横に「準備中」バッジを表示し、全コントロールを `.disabled(true)` にして誤操作を防ぐ。

## 画面仕様

### 全画面共通要素
- **ウインドウサイズ**: デフォルト `720 × 520 pt`（最小 `640 × 440 pt`）。
- **左サイドバー**: 幅 `196 pt`。アプリアイコン＋「ReMozc」タイトル、4 つのカテゴリ項目（「一般」「入力」「予測と候補」「学習と辞書」）。
  - 状態: 通常 / ホバー（`--color-surface` 背景）/ 選択中（`--color-primary` 背景＋`--color-on-primary` 文字）/ フォーカス（2px `--color-focus` 枠）。
- **メインペインヘッダー**: 左に現在カテゴリ名（17px Semibold）、右に「変更は自動で保存されます」（11px `--color-text-muted`）。
- **英語表示時のレイアウト耐性**: 英語ラベルは日本語より長くなるため、ラベル側（`.row-label-group`）を伸縮可能（`flex: 1 1 0%; min-width: 0`）とし、右側コントロール（`Picker` / `Toggle` / `Segmented`）を `flex-shrink: 0` で固定幅維持することで行崩れを防ぎます。チェックボックス群は折り返し（`flex-wrap: wrap`）を許可します。

### 0. 設定ウインドウ — 一般（`settings-general` / `settings-general-unregistered` / `settings-general-en`）
- **構成**: `Form(.grouped)` に 1 セクション（「言語」）。ReMozc がシステム入力ソースに未追加の場合は、最上部に案内バナーを配置します。
- **表示言語の変更時挙動**: `Picker`（`システムに合わせる`（既定）／`日本語`／`English`）を変更した瞬間に設定ウインドウ自身の表示言語も即時切り替わります（再起動不要）。
- **バナー（未追加時のみ）**:
  - タイトル: 「ReMozc が入力ソースに追加されていません」
  - 本文: 「システム設定 › キーボード › 入力ソース から ReMozc を追加すると日本語入力に使えます。ここでの設定変更はあらかじめ保存されます。」
  - ボタン: 「入力ソースを開く…」（`x-apple.systempreferences:com.apple.Keyboard-Settings.extension` を開く）

| セクション | 項目名 | 部品 | 選択肢・範囲・既定値 | 補足文言（1行） | 第1段の状態 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| 言語 | 表示言語 | `Picker` (.menu) | `システムに合わせる`（既定）／ `日本語` ／ `English` | 「設定ウインドウ・候補ウインドウ・入力メニューの言語」 | 有効 |

### 1. 設定ウインドウ — 入力（`settings-input` / `settings-input-en`）
- **構成**: `Form(.grouped)` に 2 セクション。

| セクション | 項目名 | 部品 | 選択肢・範囲・既定値 | 補足文言（1行） | 第1段の状態 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| 文字と記号 | 句読点の種類 | `Picker` (.menu) | `、。`（既定）／ `，．` ／ `、．` ／ `，。` | なし | 有効 |
| 文字と記号 | 「/」キーで入力する文字 | `Picker` (.menu) | `・（中黒）`（既定）／ `/（スラッシュ）` | なし | 有効 |
| 文字と記号 | 「¥」キーで入力する文字 | `Picker` (.menu) | `¥（円記号）`（既定）／ `\（バックスラッシュ）` | なし | 有効 |
| 文字と記号 | 数字を全角で入力 | `Toggle` | オン／オフ（既定: オフ） | 「オフにすると半角数字で入力します」 | 有効 |
| 文字と記号 | スペースを常に半角で入力 | `Toggle` | オン／オフ（既定: オン） | 「Shift キーを押さずに半角スペースを入力します」 | 有効 |
| 入力モードと方式 | 使用する入力モード | チェックボックス群 | カタカナ（既定オン）／全角英字／半角カナ | 「ひらがな・英字に加えて入力メニューに表示するモード」 | 無効（準備中） |
| 入力モードと方式 | 入力方式 | `Picker` (.segmented) | `ローマ字`（既定）／ `かな` | 「日本語のキー配列を選択します」 | 無効（準備中） |

### 2. 設定ウインドウ — 予測と候補（`settings-prediction`）
- **構成**: `Form(.grouped)` に 2 セクション（「予測候補」「候補ウインドウ」）。
- **連動状態**: 「予測候補を表示」がオフのとき、「予測を出し始める文字数」「予測候補の件数」は連動して無効（`.disabled(true)`）にする。

| セクション | 項目名 | 部品 | 選択肢・範囲・既定値 | 補足文言（1行） | 第1段の状態 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| 予測候補 | 予測候補を表示 | `Toggle` | オン／オフ（既定: オン） | 「入力中の文字から変換候補を自動で表示します」 | 有効 |
| 予測候補 | 予測を出し始める文字数 | `Stepper` | `1〜3 文字`（既定: 2 文字） | 「1〜3 文字の範囲で指定できます」 | 有効 |
| 予測候補 | 予測候補の件数 | `Stepper` | `3〜9 件`（既定: 5 件） | 「3〜9 件の範囲で指定できます」 | 有効 |
| 予測候補 | ローマ字の打ち間違いを補正 | `Toggle` | オン／オフ（既定: オフ） | 「打ち間違いと思われる入力を修正した候補を出します」 | 無効（準備中） |
| 候補ウインドウ | 候補の文字サイズ | `Picker` (.segmented) | `小` ／ `中`（既定）／ `大` | なし | 有効 |
| 候補ウインドウ | 候補の並べ方 | `Picker` (.segmented) | `縦一列`（既定）／ `グリッド` | なし | 無効（準備中） |
| 候補ウインドウ | 絵文字と記号を候補に出す | `Toggle` | オン／オフ（既定: オフ） | なし | 無効（準備中） |

### 3. 設定ウインドウ — 学習と辞書（`settings-dictionary` / `settings-dictionary-empty`）
- **セクション 1「変換学習」**:
  - 「変換を学習する」（`Toggle`、既定オン、補足:「よく選ぶ変換候補の順位を自動で調整します」）
  - 「変換学習をリセット」（ボタン「リセット…」、補足:「これまで学習した変換候補の履歴をすべて消去します」）
  - リセット実行後: セクション見出し右に完了バッジ「✓ 学習データをリセットしました」を表示。エラー時（削除失敗）は標準アラートで「学習データをリセットできませんでした」を表示。
- **セクション 2「ユーザー辞書」**（第 1 段は「準備中」バッジ＋全コントロール無効）:
  - ツールバー: 検索フィールド（プレースホルダ「よみ・単語で検索」）、ボタン「macOS から読み込む…」、ボタン「＋ 追加…」
  - テーブル列: 「よみ」「単語」「品詞」「操作（編集／削除）」
  - フッター: 登録件数（「全 200 件」等）。長い単語（例: `しんじゅくさんちょうめ` → `新宿三丁目駅前クリニック`）は折り返しまたはツールチップで省略しない。
  - **空状態（0 件）**: テーブルを隠して「登録されている単語はありません」「よく使う固有名詞やメールアドレスなどを登録すると、よみから変換できるようになります。」＋「単語を追加…」「macOS のユーザ辞書から読み込む…」を表示。
  - **検索結果 0 件**: 「一致する単語が見つかりませんでした」を表示。
  - **読み込み中**: 「読み込み中…」インジケータ（`ProgressView`）を表示。

### 4. ユーザー辞書 単語の編集シート（`dictionary-editor`）
- **レイアウト**: モーダルシート（幅 `440 pt`）。タイトルは追加時「単語を追加」、編集時「単語を編集」。
- **構成要素**:
  - `よみ（ひらがな）`: `TextField`（例: `めあど`）。補足「全角ひらがなで入力します」。
  - `単語`: `TextField`（例: `mail@example.com`）。
  - `品詞`: `Picker`（`名詞` / `人名` / `地名` / `固有名詞` / `短縮よみ`）。補足「メールアドレスや定型文は「短縮よみ」にすると変換しやすくなります」。
  - フッター: 「キャンセル」ボタン、「保存」ボタン（Primary、よみ・単語のいずれかが空の間は無効）。
- **エラー状態**: よみにひらがな以外が含まれる場合、フィールド下に赤文字（`--color-danger`）で「よみは全角ひらがなで入力してください」を表示。

### 5. 変換学習リセット確認ダイアログ（`reset-confirmation`）
- **実装**: SwiftUI `.alert("変換学習をリセットしますか？", ...)`
- **本文**: 「これまで学習した変換候補の優先順位がすべて消去されます。この操作は取り消せません。」
- **ボタン**: 「キャンセル」（`.cancel`）、「リセット」（`.destructive`）

### 全項目の日英対訳表
実装時はこの表の文字列を使用してローカライズリソースを構築します（英語表記は macOS 純正の日本語入力設定に準拠）。

#### 共通・カテゴリ・ステータス
| 種別 | 日本語 | English |
| :--- | :--- | :--- |
| ウインドウタイトル | ReMozc 設定 | ReMozc Settings |
| カテゴリ 1 | 一般 | General |
| カテゴリ 2 | 入力 | Input |
| カテゴリ 3 | 予測と候補 | Predictions &amp; Candidates |
| カテゴリ 4 | 学習と辞書 | Learning &amp; Dictionary |
| 自動保存ステータス | 変更は自動で保存されます | Changes are saved automatically |
| 準備中バッジ | 準備中 | Coming Soon |
| 未追加バナータイトル | ReMozc が入力ソースに追加されていません | ReMozc is not added to Input Sources |
| 未追加バナー本文 | システム設定 › キーボード › 入力ソース から ReMozc を追加すると日本語入力に使えます。ここでの設定変更はあらかじめ保存されます。 | Add ReMozc in System Settings › Keyboard › Input Sources to use Japanese input. Changes made here are saved in advance. |
| 未追加バナーボタン | 入力ソースを開く… | Open Input Sources… |

#### 一般（General）
| 項目 / 要素 | 日本語 | English |
| :--- | :--- | :--- |
| セクション見出し | 言語 | Language |
| 項目名 | 表示言語 | Display Language |
| 補足 | 設定ウインドウ・候補ウインドウ・入力メニューの言語 | Language for the settings window, candidate window, and input menu. |
| 選択肢 1 | システムに合わせる | Follow System |
| 選択肢 2 | 日本語 | 日本語 |
| 選択肢 3 | English | English |

#### 入力（Input）
| 項目 / 要素 | 日本語 | English |
| :--- | :--- | :--- |
| セクション見出し 1 | 文字と記号 | Characters &amp; Symbols |
| 項目名 | 句読点の種類 | Punctuation |
| 選択肢 | 、。 ／ ，． ／ 、． ／ ，。 | 、。 / ，． / 、． / ，。 |
| 項目名 | 「/」キーで入力する文字 | Character for "/" key |
| 選択肢 | ・（中黒） ／ /（スラッシュ） | ・ (Middle Dot) / / (Slash) |
| 項目名 | 「¥」キーで入力する文字 | Character for "¥" key |
| 選択肢 | ¥（円記号） ／ \（バックスラッシュ） | ¥ (Yen) / \ (Backslash) |
| 項目名 | 数字を全角で入力 | Full-width numerals |
| 補足 | オフにすると半角数字で入力します | When off, half-width numerals are entered. |
| 項目名 | スペースを常に半角で入力 | Always enter half-width space |
| 補足 | Shift キーを押さずに半角スペースを入力します | Enter a half-width space without holding the Shift key. |
| セクション見出し 2 | 入力モードと方式 | Input Modes &amp; Typing Method |
| 項目名 | 使用する入力モード | Input modes |
| 補足 | ひらがな・英字に加えて入力メニューに表示するモード | Modes shown in the input menu in addition to Hiragana and Alphanumeric. |
| 選択肢 | カタカナ ／ 全角英字 ／ 半角カナ | Katakana / Full-width Roman / Half-width Katakana |
| 項目名 | 入力方式 | Typing method |
| 補足 | 日本語のキー配列を選択します | Choose the Japanese keyboard layout. |
| 選択肢 | ローマ字 ／ かな | Romaji / Kana |

#### 予測と候補（Predictions &amp; Candidates）
| 項目 / 要素 | 日本語 | English |
| :--- | :--- | :--- |
| セクション見出し 1 | 予測候補 | Predictions |
| 項目名 | 予測候補を表示 | Show predictions |
| 補足 | 入力中の文字から変換候補を自動で表示します | Automatically show conversion candidates while typing. |
| 項目名 | 予測を出し始める文字数 | Characters before showing predictions |
| 補足 | 1〜3 文字の範囲で指定できます | Specify between 1 and 3 characters. |
| 単位 | 文字 | characters |
| 項目名 | 予測候補の件数 | Number of predictions |
| 補足 | 3〜9 件の範囲で指定できます | Specify between 3 and 9 items. |
| 単位 | 件 | items |
| 項目名 | ローマ字の打ち間違いを補正 | Correct Romaji typos |
| 補足 | 打ち間違いと思われる入力を修正した候補を出します | Suggest candidates correcting likely typing mistakes. |
| セクション見出し 2 | 候補ウインドウ | Candidate Window |
| 項目名 | 候補の文字サイズ | Candidate font size |
| 選択肢 | 小 ／ 中 ／ 大 | Small / Medium / Large |
| 項目名 | 候補の並べ方 | Candidate layout |
| 選択肢 | 縦一列 ／ グリッド | Vertical list / Grid |
| 項目名 | 絵文字と記号を候補に出す | Show emoji and symbols |

#### 学習と辞書（Learning &amp; Dictionary）
| 項目 / 要素 | 日本語 | English |
| :--- | :--- | :--- |
| セクション見出し 1 | 変換学習 | Learning |
| 項目名 | 変換を学習する | Learn conversions |
| 補足 | よく選ぶ変換候補の順位を自動で調整します | Automatically adjust candidate order based on your selections. |
| 項目名 | 変換学習をリセット | Reset learning data |
| 補足 | これまで学習した変換候補の履歴をすべて消去します | Erase all learned conversion history. |
| ボタン | リセット… | Reset… |
| 完了表示 | ✓ 学習データをリセットしました | ✓ Learning data reset |
| セクション見出し 2 | ユーザー辞書 | User Dictionary |
| 検索プレースホルダ | よみ・単語で検索 | Search by reading or word |
| ボタン（読み込み） | macOS から読み込む… | Import from macOS… |
| ボタン（追加） | ＋ 追加… | + Add… |
| 列ヘッダー | よみ ／ 単語 ／ 品詞 ／ 操作 | Reading / Word / Part of Speech / Actions |
| 行ボタン | 編集 ／ 削除 | Edit / Delete |
| 空状態タイトル | 登録されている単語はありません | No words registered |
| 空状態本文 | よく使う固有名詞やメールアドレスなどを登録すると、よみから変換できるようになります。 | Register frequently used proper nouns or email addresses to convert them from their readings. |
| 空状態ボタン | 単語を追加… ／ macOS のユーザ辞書から読み込む… | Add Word… / Import from macOS User Dictionary… |
| 検索結果 0 件 | 一致する単語が見つかりませんでした | No matching words found |
| エラー（リセット失敗） | 学習データをリセットできませんでした | Could not reset learning data |

#### モーダル（単語編集シート・リセット確認ダイアログ）
| 画面 / 要素 | 日本語 | English |
| :--- | :--- | :--- |
| シートタイトル（追加／編集） | 単語を追加 ／ 単語を編集 | Add Word / Edit Word |
| フィールド 1 | よみ（ひらがな） | Reading (Hiragana) |
| フィールド 1 補足 | 全角ひらがなで入力します | Enter in full-width Hiragana. |
| フィールド 1 エラー | よみは全角ひらがなで入力してください | Enter the reading in full-width Hiragana. |
| フィールド 2 | 単語 | Word |
| フィールド 3 | 品詞 | Part of Speech |
| 品詞選択肢 | 名詞 ／ 人名 ／ 地名 ／ 固有名詞 ／ 短縮よみ | Noun / Personal Name / Place Name / Proper Noun / Abbreviation |
| フィールド 3 補足 | メールアドレスや定型文は「短縮よみ」にすると変換しやすくなります | Choose "Abbreviation" for email addresses or fixed phrases for easier conversion. |
| シートボタン | キャンセル ／ 保存 | Cancel / Save |
| ダイアログタイトル | 変換学習をリセットしますか？ | Reset learning data? |
| ダイアログ本文 | これまで学習した変換候補の優先順位がすべて消去されます。この操作は取り消せません。 | All learned conversion candidate rankings will be erased. This action cannot be undone. |
| ダイアログボタン | キャンセル ／ リセット | Cancel / Reset |

## コンポーネント

| コンポーネント名 | 用途 | バリエーション・サイズ | 対応トークン（SwiftUI 対応） |
| :--- | :--- | :--- | :--- |
| サイドバー項目 | カテゴリ切替 | 通常 / ホバー / 選択中 / フォーカス。高さ最小 44px | `--color-primary`, `--color-on-primary`, `--color-surface`（SwiftUI `List` 選択色） |
| `Form(.grouped)` カード | 設定項目グループ | 角丸 `--radius-lg` (10px)、行の最小高さ 44px | `--color-surface`, `--color-divider`（SwiftUI `Form(.grouped)`） |
| 準備中バッジ | 未実装項目の明示 | ピル型（`--radius-pill`）、11px Medium | `--color-badge-bg`, `--color-text-muted` |
| `Toggle` / `Picker` / `Stepper` | 値変更コントロール | クリック領域最小 44×44px。通常 / 無効 / フォーカス | `--color-primary`, `--color-border`, `--color-disabled-text`, `--color-focus` |
| 案内バナー | 未追加通知 | 警告（Warning）1 種。角丸 10px | `--color-warning-bg`, `--color-warning-border`, `--color-warning-text` |
| 完了フィードバック | リセット完了通知 | 成功（Success）1 種。12px Medium | `--color-success-bg`, `--color-success-text` |
| 破壊的ボタン | 学習リセット実行 | アウトライン（画面内）/ 塗り（確認ダイアログ） | `--color-danger`, `--color-on-danger` |

## デザイントークン

実装時はシステムセマンティックカラー（`Color.accentColor`, `NSColor.windowBackgroundColor`, `NSColor.controlBackgroundColor`, `NSColor.labelColor` 等）を優先し、HTML モックアップおよびコントラスト検証用の基準値として `out/tokens.json` と `out/tokens.css` を定義しています。

| トークン名 | Light | Dark | 用途 / SwiftUI 対応 |
| :--- | :--- | :--- | :--- |
| `color.*.bg` | `#f5f5f7` | `#1e1e20` | ウインドウ背景（`.windowBackgroundColor`） |
| `color.*.surface` | `#ffffff` | `#2a2a2d` | グループカード・入力欄背景（`.controlBackgroundColor`） |
| `color.*.surface-secondary` | `#ebebef` | `#252528` | サイドバー・テーブルヘッダー背景 |
| `color.*.text` | `#1d1d1f` | `#f5f5f7` | 本文・ラベル（`.labelColor`） |
| `color.*.text-muted` | `#595960` | `#a1a1a8` | 補足文・セクション見出し（`.secondaryLabelColor`） |
| `color.*.primary` | `#0060df` | `#5aa9ff` | 選択中状態・主ボタン・オン状態のトグル（`Color.accentColor`） |
| `color.*.on-primary` | `#ffffff` | `#0c1a2e` | Primary 上の文字・アイコン |
| `color.*.border` | `#8a8a91` | `#787880` | 入力欄・ボタン枠線（3:1 以上確保） |
| `color.*.divider` | `#d2d2d7` | `#3a3a3f` | 行・ペイン間の区切り線（`.separatorColor`） |
| `color.*.focus` | `#0055cc` | `#66b2ff` | キーボードフォーカスリング |
| `color.*.danger` | `#c92a2a` | `#ff6961` | リセットボタン・エラー表示（`Color.red`） |
| `color.*.on-danger` | `#ffffff` | `#2b0908` | 破壊的ボタン上の文字 |
| `color.*.warning-bg` / `border` / `text` | `#fff4db` / `#b26a00` / `#663d00` | `#332611` / `#d4901f` / `#ffd68a` | 入力ソース未追加バナー |
| `color.*.success-bg` / `text` | `#e6f6ec` / `#135e32` | `#153322` / `#7ee2a8` | リセット完了表示 |
| `color.*.disabled-text` | `#76767d` | `#8e8e95` | 準備中・無効項目の文字 |
| `color.*.badge-bg` | `#e5e5ea` | `#3a3a3f` | 「準備中」バッジ背景 |
| `space.*` | `xs: 4px`, `sm: 8px`, `md: 12px`, `lg: 16px`, `xl: 20px`, `2xl: 24px` | 同左 | 余白・ギャップ |
| `radius.*` | `sm: 5px`, `md: 8px`, `lg: 10px`, `xl: 12px`, `pill: 9999px` | 同左 | 角丸 |
| `font.*` | システムサンセリフ、11px〜17px、行間 1.3〜1.45 | 同左 | タイポグラフィ |
| `size.*` | `sidebar-width: 196px`, `window-width: 720px`, `window-height: 520px`, `row-min-height: 44px`, `control-min-height: 44px` | 同左 | レイアウト寸法・最小操作領域 |

## アクセシビリティ
- **コントラスト比**:
  - 本文（`text` on `bg` / `surface`）: Light 15.5:1 以上、Dark 13.2:1 以上（基準 4.5:1 を充足）。
  - 補足文（`text-muted` on `bg` / `surface`）: Light 6.4:1 以上、Dark 5.5:1 以上（基準 4.5:1 を充足）。
  - UI 部品境界・フォーカス（`border`, `focus`, `primary`）: Light / Dark ともに 3.1:1 以上（基準 3:1 を充足）。
- **キーボード操作・フォーカス順**:
  - Tab / Shift+Tab で「サイドバー → メインペイン各項目（上から順）」へ移動。
  - `⌘,` で設定ウインドウを開く、`Esc` でシート／ダイアログを閉じる、`Return` でデフォルトアクションを実行。
  - フォーカスリングは標準のシステムフォーカス表示（モックアップ上は 2px `--color-focus`）を維持し、絶対に消さない。
- **ラベル・読み上げ（VoiceOver）**:
  - すべての `Toggle` / `Picker` / `Stepper` / 検索欄に明確な日本語ラベルを関連付け、補足文は `.accessibilityHint` で読み上げる。
  - 準備中項目は `.disabled(true)` により VoiceOver で「淡色表示（dimmed）」として読み上げられる。
  - 完了表示・未追加バナーには `role="status"`（SwiftUI では `AccessibilityNotification.Announcement`）を併用する。
- **モーション軽減**:
  - `@Environment(\.accessibilityReduceMotion)` が有効な場合、リセット完了表示のフェードやシートアニメーションを即時切替または簡略化する。

## レスポンシブ
- **標準デスクトップ（1440×900 ノート等）**: `720 × 520 pt` のウインドウが画面中央に余裕をもって収まる。
- **ウインドウ縮小（最小幅 640 pt まで）**: 左サイドバー幅（`196 pt`）を維持し、メインペイン内のテーブルや行タイトルが自然に折り返す。
- **狭い表示幅（640 px 未満、モックアップ閲覧時等）**: サイドバーが上部ナビゲーションへ折り返し、フォーム行のラベルとコントロールが縦並びになって横スクロールを防ぐ。

## 実装メモ
- **システムカラーへの追従**: SwiftUI 実装では `tokens.json` の固定 HEX 値をハードコードせず、`Color.accentColor`・`Color(nsColor: .windowBackgroundColor)`・`Color(nsColor: .controlBackgroundColor)` 等を使用すること（macOS のアクセシビリティ設定「コントラストを上げる」「アクセントカラー」に自動追従するため）。
- **即時保存の実装**: `@AppStorage` または設定ストアの `didSet` から分散せずに 1 箇所で永続化し、IME プロセスへ通知（`DistributedNotificationCenter` または共有設定ファイル監視）する。
- **未決事項・ブリーフで不足していた情報**:
  1. `design/candidate-window/` がワークスペース内に存在しなかったため、候補ウインドウの「文字サイズ（小・中・大）」の具体的なポイント数（例: 12pt / 14pt / 16pt 等）は候補ウインドウ側の実装に合わせて定義する必要があります。
  2. 「入力ソースに未追加」の判定ロジックと、「入力ソースを開く…」ボタンで遷移する macOS 14/15 のシステム設定 URL スキームの動作確認が実装時に必要です。
  3. 第 2 段で実装する「ユーザー辞書」の最大登録件数上限や、macOS「ユーザ辞書（`~/Library/KeyboardServices` 等）」からの読み込み形式・重複時の挙動（上書き／スキップ）の仕様決めが必要です。

## 変更履歴
- **2026-12-13 (`feedback-2.md` 対応)**:
  - サイドバー一番上に「一般」カテゴリを新設し、「表示言語」Picker（システムに合わせる／日本語／English）を追加。変更時は設定ウインドウの文言も即時切り替わる仕様を明記。
  - ReMozc が入力ソースに未追加のときの案内バナーを「一般」画面（[settings-general-unregistered.html](mockups/settings-general-unregistered.html)）へ移動。
  - 英語版モックアップ 2 枚（[settings-general-en.html](mockups/settings-general-en.html)、[settings-input-en.html](mockups/settings-input-en.html)）を追加し、長い英語ラベルでも行崩れしないレイアウトを確認・反映。
  - `design.md` に全項目の日英対訳表（項目名・補足・選択肢）を追加。
