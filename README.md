# ReMozc

[日本語](README.ja.md)

A Japanese input method for macOS, written in Rust. It is built on the
dictionary data of [Mozc](https://github.com/google/mozc) (the open-source
core of Google Japanese Input), with a new conversion engine, user interface
and macOS integration.

ReMozc is an independent personal project and is not affiliated with or
endorsed by Google.

## Features

- Romaji input with conversion and prediction (hiragana, katakana, half-width
  katakana, full-width and half-width alphanumerics as separate input sources,
  switched with the standard macOS keys)
- Segment editing: move between segments, grow or shrink them; the edited
  boundaries are learned
- Learning of your choices and of the next word you usually type (zero-query
  suggestions after a commit)
- Romaji typo correction that knows which keys are next to each other
- Emoji, symbols and emoticons as candidates
- User dictionary, list or grid candidate window, Japanese or English UI
- A settings app (ReMozc 設定)

On Mozc's own regression set and on held-out Tatoeba sentences, ReMozc
converts more sentences correctly than the current Mozc OSS engine, about
5–6 times faster and with less memory. Details (in Japanese):
[docs/mozc-comparison.md](docs/mozc-comparison.md).

## Privacy

- ReMozc never uses the network.
- What it learns stays on your Mac, in
  `~/Library/Application Support/ReMozc/`, encrypted (AES-256 with HMAC-SHA256)
  with a key kept in your login keychain.
- Text that looks secret is never learned: runs of 4 or more digits (card
  numbers, PINs, phone numbers), e-mail addresses, URLs and password-like
  strings. Secret Mode (in the input menu) stops learning altogether.
- Logs (`~/Library/Logs/ReMozc/`) never contain what you type.

## Requirements

- macOS 14 or later on Apple Silicon (arm64)
- A recent stable Rust toolchain (edition 2024; developed with Rust 1.100)
- Xcode or the Command Line Tools (Swift, for the settings app and icons)
- git, curl, python3 (to fetch and convert the dictionary sources)

## Build and install

```sh
git clone https://github.com/salmonshake/ReMozc.git
cd ReMozc

# 1. Fetch the dictionary sources (pinned versions, about 220 MB) and compile
#    data/mozc/remozc.dic
scripts/build-dictionary.sh

# 2. Build ReMozc.app (the input method, with the settings app inside)
scripts/bundle.sh

# 3. Install it into ~/Library/Input Methods
scripts/install.sh
```

Then quit System Settings (⌘Q) if it is open, open it again, and add ReMozc
under Keyboard → Input Sources → Edit… → + → Japanese. macOS only lets you
add input sources there.

The app is signed ad hoc, which is enough for a build made on your own Mac.
Each rebuilt version is a new binary to macOS, so after an update macOS asks
once whether ReMozc may use its key in the keychain: choose “Always Allow”.
(If you refuse, ReMozc still works but does not save what it learns in that
session; nothing is lost.)

To update, pull and run the three steps again. To remove ReMozc:

```sh
scripts/install.sh --remove
```

and remove it from Input Sources in System Settings. Your learning history
stays in `~/Library/Application Support/ReMozc/` until you delete it (or use
“Reset learning data” in the settings app).

## Development

```sh
cargo test --workspace     # uses the small test dictionary in data/test
cargo run --release -p ime-core --example convert -- data/mozc/remozc.dic kyouhaiitenkidesu
cargo run --release -p ime-core --example evaluate -- data/mozc/remozc.dic \
    data/mozc/repo/src/data/dictionary_oss/evaluation.tsv
```

To try changes without touching the ReMozc you use every day, build and
install the development build. It is a separate input source, “ReMozc Dev”,
with its own learning history, settings, logs and keychain key:

```sh
scripts/bundle.sh --dev
scripts/install.sh --dev           # scripts/install.sh --dev --remove to remove it
```

| Crate | What it does |
|---|---|
| `crates/ime-dict` | Mozc source parsers, the compact binary dictionary format and its mmap reader |
| `crates/ime-dictc` | dictionary compiler |
| `crates/ime-core` | romaji to kana, lattice, Viterbi and N-best search, segmentation, rewriters, learning |
| `crates/ime-session` | the input state machine (composing, converting, segments, candidates, modes) |
| `crates/ime-bridge` | the InputMethodKit server (ReMozc.app) and the candidate panels |
| `settings-app` | the SwiftUI settings app |

The design notes are in [docs/design.md](docs/design.md) (Japanese).
Comparing with Mozc OSS needs Mozc's own build (see
`scripts/compare_mozc.py`).

## License

The code is under the [BSD 3-Clause License](LICENSE).

The dictionary `remozc.dic` is compiled from third-party data, and the app
carries their notices (`licenses/`, copied into
`ReMozc.app/Contents/Resources/Licenses`):

- Mozc OSS dictionary data: BSD 3-Clause and the terms in Mozc's LICENSE
  (not included in this repository; fetched by `scripts/build-dictionary.sh`)
- SudachiDict by Works Applications Co., Ltd.: Apache License 2.0, including
  UniDic (BSD 3-Clause) and part of mecab-unidic-NEologd (fetched the same way)
- The cost tables in `data/tuning` are statistics from
  [Tatoeba](https://tatoeba.org/) (CC-BY 2.0 FR) and
  [Japanese Wikipedia](https://ja.wikipedia.org/) (CC BY-SA 4.0). Because of
  the Wikipedia part, `data/tuning/lex_bigrams.tsv` and a dictionary built
  with it are under CC BY-SA 4.0: give the same attribution and share it
  under the same terms if you redistribute them. See
  [data/tuning/ATTRIBUTION.md](data/tuning/ATTRIBUTION.md).
