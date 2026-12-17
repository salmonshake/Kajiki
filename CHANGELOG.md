# Changelog

## 0.2.3 — 2026-12-17

Security review (2026-12-17):

- A settings file that cannot be read (broken JSON, not a regular file, a
  read error) no longer brings back the defaults with learning on: the input
  method keeps the settings it had (the defaults at startup) and turns
  learning off until the file is fixed. A `learning_enabled` value that does
  not fit also turns learning off; other unusable fields still keep their
  defaults.
- Reading a settings file with one unusable field no longer takes time
  quadratic in the number of keys (1 MiB of unknown keys could hold up the
  input method for about two minutes): only the fields Kajiki knows are tried.

## 0.2.2 — 2026-12-17

- **About 70 MB less memory while typing.** The candidate panel is drawn on
  the CPU into one bitmap in the window's color space; Core Animation's GPU
  drawing of it kept about 70 MB of graphics memory while the panel was in
  use. Measured while typing: 13–20 MB instead of 27–104 MB. A frame of the
  panel takes about 0.4 ms longer (a keystroke stays around 2 ms).
- The panel typesets each string once (the sizes measured for its layout are
  reused when drawing).
- Signposts around key handling, conversion and candidate drawing, so
  Instruments can time each keystroke on device (names only, never text).
- `scripts/bundle.sh --dev --profiling` builds Kajiki Dev so Instruments,
  heap, vmmap and leaks can attach to it (for measuring only; the everyday
  build cannot be built that way). Options are checked: unknown ones exit 2.
- The settings app is tested with Swift Testing (`swift test`, needs Xcode)
  instead of a hand-rolled runner; the same 106 checks.
- docs/design.md §14: on-device measurements of keystroke time and memory.

## 0.2.1 — 2026-12-15

Security review (2026-12-15):

- With a key, a learning history that is not an encrypted snapshot is no
  longer loaded (it is set aside like any unreadable history). Plain
  histories only ever existed in development builds before 0.1.0.
- “Reset learning data” also deletes the set-aside copies of unreadable
  histories and a stale temp file.
- What is learned before the keychain key arrives is discarded explicitly
  when the history is loaded, and counted in the log; it is never merged.
- A commit that looks secret as a whole is not learned word by word.
- Settings and the user dictionary are read with size limits, regular files
  only (input method and settings app).
- The history is saved 30 s after a commit instead of 2 s (each save rewrites
  and flushes the whole file).
- The key is kept in one place in memory and wiped when dropped.
- `scripts/install.sh --system` installs under `/Library/Input Methods`
  (root-owned). Options can be given in any order; unknown ones are refused.
- CI: actions pinned to commits, the toolchain installed with the runner's
  rustup, and a `cargo audit` job.

Structure (no change in behaviour; conversions and the built dictionary are
identical):

- The input method is built without the regex crates: the parsers of Mozc's
  source files that need them are behind ime-dict's `source-parsers` feature.
- The settings schema, defined in both Rust and Swift, is tested against one
  shared fixture.
- History storage and learning moved out of `Engine` into their own type.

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
