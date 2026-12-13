# Changelog

## 0.2.0 — 2026-12-14

- **Renamed from ReMozc to Kajiki** (the sailfish). Bundle ids are now
  `io.github.salmonshake.inputmethod.Kajiki` and `…KajikiDev`; data and logs
  live in `Kajiki` folders. On its first start the everyday build takes over
  ReMozc's learning history, logs and keychain key. Remove ReMozc from Input
  Sources before installing Kajiki, then add Kajiki.
- The development build (`scripts/bundle.sh --dev`, “Kajiki Dev”) installs
  next to the everyday one, with its own history, settings, logs and key.
- README: how Kajiki builds on Mozc, a comparison with Mozc OSS, and
  acknowledgements.

## 0.1.0 — 2026-12-13

First tagged version (as ReMozc).

- Input method for macOS on Apple Silicon: romaji input; hiragana, katakana,
  half-width katakana, full-width and plain alphanumerics as separate input
  sources; conversion with segment editing; prediction and next-word
  suggestions; romaji typo correction aware of neighbouring keys; emoji,
  symbols and emoticons; user dictionary; list or grid candidates; Japanese
  or English UI; a settings app.
- Dictionary from Mozc OSS, tuned with Tatoeba and Wikipedia statistics,
  plus about 230,000 nouns from SudachiDict; a compact format (15 MB) with
  a whole-file checksum.
- Learning history encrypted with a key in the login keychain; secret-looking
  text is never learned; hardened runtime.
- About 5–6 times faster than the Mozc OSS engine on the same inputs, with
  more sentences converted correctly (see `docs/mozc-comparison.md`).
