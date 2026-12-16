# Kajiki

[日本語](README.ja.md)

A Japanese input method for macOS, written in Rust, with speed as its main
goal.

Kajiki was inspired by [Mozc](https://github.com/google/mozc), the
open-source core of Google Japanese Input, and is built on it: the system
dictionary, the parts of speech and connection costs, the segmentation rules,
the emoji and symbol data, the typing model and the regression test set all
come from Mozc. The conversion engine, the dictionary format, the user
interface and the macOS integration are new, written from scratch in Rust.

The name: Mozc is read *mozuku*, a seaweed. Kajiki (カジキ) is the sailfish,
said to be the fastest fish in the sea. (It was called ReMozc before 0.2.0.)

Kajiki is an independent personal project and is not affiliated with or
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
- A settings app (Kajiki 設定)

## Compared with Mozc

Both engines convert the same readings (whole-sentence first candidate, no
learning), Mozc OSS built from source with `-c opt`, on Apple Silicon.
Reproduce with `scripts/compare_mozc.py`; the full report (in Japanese) is
[docs/mozc-comparison.md](docs/mozc-comparison.md).

| Sentences converted correctly | Mozc OSS | Kajiki |
|---|---:|---:|
| Mozc's regression set (614, Mozc's own pass rule) | 76.2% | **81.8%** |
| Long sentences (60, 38 chars on average) | 73.3% | **85.0%** |
| Everyday sentences (100) | 75.0% | **91.0%** |
| Tatoeba test (500, never used for tuning) | 66.2% | **74.0%** |
| Recent words and names (25) | 18 | **21** |

| Speed and size | Mozc OSS | Kajiki |
|---|---:|---:|
| One conversion, long sentence | 1.73 ms | **0.27 ms** |
| One conversion, Tatoeba sentence | 777 µs | **145 µs** |
| Instructions per conversion | 7.5–10.5× more | — |
| Peak resident memory | 36.5 MB | **22.8 MB** |
| Start and convert one word | 11.2 ms | **5.6 ms** |
| Dictionary / data file | 18.9 MB | **15.0 MB** |

Read the accuracy numbers with care: the long, everyday and regression sets
were looked at while developing Kajiki, and Kajiki's costs were tuned on
other Tatoeba sentences, so its spelling preferences lean toward Tatoeba's.
This compares the conversion engines only, not the whole input method
experience (Google Japanese Input, Mozc's commercial sibling, was not
measured).

## Privacy

- Kajiki never uses the network.
- What it learns stays on your Mac, in
  `~/Library/Application Support/Kajiki/`, encrypted (AES-256 with HMAC-SHA256)
  with a key kept in your login keychain.
- Text that looks secret is never learned: runs of 4 or more digits (card
  numbers, PINs, phone numbers), e-mail addresses, URLs and password-like
  strings (8 or more letters and digits mixed). This is a pattern check, not
  a guarantee: a 3-digit code or a password made of letters only does not
  match. Secret Mode (in the input menu) stops learning altogether.
- Logs (`~/Library/Logs/Kajiki/`) never contain what you type.

## Requirements

- macOS 14 or later on Apple Silicon (arm64)
- A recent stable Rust toolchain (edition 2024; developed with Rust 1.100)
- Xcode or the Command Line Tools (Swift, for the settings app and icons)
- git, curl, python3 (to fetch and convert the dictionary sources)

## Build and install

```sh
git clone https://github.com/salmonshake/Kajiki.git
cd Kajiki

# 1. Fetch the dictionary sources (pinned versions, about 220 MB) and compile
#    data/mozc/kajiki.dic
scripts/build-dictionary.sh

# 2. Build Kajiki.app (the input method, with the settings app inside)
scripts/bundle.sh

# 3. Install it into ~/Library/Input Methods
scripts/install.sh
```

Then quit System Settings (⌘Q) if it is open, open it again, and add Kajiki
under Keyboard → Input Sources → Edit… → + → Japanese. macOS only lets you
add input sources there.

The app is signed ad hoc, which is enough for a build made on your own Mac.
Each rebuilt version is a new binary to macOS, so after an update macOS asks
once whether Kajiki may use its key in the keychain: choose “Always Allow”.
(If you refuse, Kajiki still works but does not save what it learns in that
session; nothing is lost.)

To update, pull and run the three steps again. To remove Kajiki:

```sh
scripts/install.sh --remove
```

and remove it from Input Sources in System Settings. Your learning history
stays in `~/Library/Application Support/Kajiki/` until you delete it (or use
“Reset learning data” in the settings app).

### Installing for the whole Mac (optional, safer)

An input method sees every key you press. Under `~/Library/Input Methods`
any program running as you can replace Kajiki without asking. To make that
take an administrator, install it under `/Library/Input Methods` instead:

```sh
scripts/install.sh --system
```

It asks for your password (sudo), removes the copy in your home folder, and
installs a copy owned by root, which every account on this Mac can then add.
Update with the same command; `scripts/install.sh --remove` removes it. If
Kajiki is missing from the input menu afterwards, add it again in System
Settings. This raises the bar but is not complete protection: software
running as you can still register a different input method of its own.

## Development

```sh
cargo test --workspace     # uses the small test dictionary in data/test
swift test --package-path settings-app   # the settings app (needs Xcode)
cargo run --release -p ime-core --example convert -- data/mozc/kajiki.dic kyouhaiitenkidesu
cargo run --release -p ime-core --example evaluate -- data/mozc/kajiki.dic \
    data/mozc/repo/src/data/dictionary_oss/evaluation.tsv
```

To try changes without touching the Kajiki you use every day, build and
install the development build. It is a separate input source, “Kajiki Dev”,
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
| `crates/ime-bridge` | the InputMethodKit server (Kajiki.app) and the candidate panels |
| `settings-app` | the SwiftUI settings app |

The design notes are in [docs/design.md](docs/design.md) (Japanese).
Comparing with Mozc OSS needs Mozc's own build (see
`scripts/compare_mozc.py`).

## Acknowledgements

Kajiki would not exist without Mozc. Many thanks to the Mozc developers at
Google and to everyone who has contributed to Mozc and its dictionary for
releasing their work as open source.

Thanks also to Works Applications for SudachiDict, to the UniDic and
NEologd projects, to the Tatoeba contributors and to the Wikipedia
contributors, whose data the dictionary is built from.

## Contributing and security

Issues and pull requests are welcome. Please report security problems
privately, as described in [SECURITY.md](SECURITY.md). Changes are listed
in [CHANGELOG.md](CHANGELOG.md).

## License

The code is under the [BSD 3-Clause License](LICENSE).

The dictionary `kajiki.dic` is compiled from third-party data, and the app
carries their notices (`licenses/`, copied into
`Kajiki.app/Contents/Resources/Licenses`):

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
