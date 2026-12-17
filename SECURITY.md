# Security policy

Kajiki is an input method: it sees everything you type. Security reports
are very welcome.

## Reporting a vulnerability

Please **do not open a public issue**. Report it privately through GitHub:
on this repository's **Security** tab, choose **Report a vulnerability**
([direct link](https://github.com/salmonshake/Kajiki/security/advisories/new)).

Include what you found, how to reproduce it, and the version (shown in
`Kajiki.app/Contents/Info.plist`, or the git tag/commit you built). You will
get an answer as soon as possible; this is a personal project, so please
allow a few days.

## Supported versions

Only the latest release (and `main`) gets fixes.

## What Kajiki does to protect you

- It never uses the network.
- What it learns is kept in `~/Library/Application Support/Kajiki/`,
  readable only by you and encrypted with a key in your login keychain
  (AES-256-CBC, HMAC-SHA256).
- With the key, only an authenticated history is loaded: a plain or altered
  file is set aside, never used. “Reset learning data” also deletes the
  set-aside copies.
- Text that looks secret (4+ digits in a row, e-mail addresses, URLs,
  password-like strings) is never learned, judged on each word and on the
  whole commit; Secret Mode stops learning.
- A settings file that cannot be read, or whose learning setting cannot be,
  turns learning off rather than back on, until the file is fixed.
- Logs never contain what you type.
- The app is built with the hardened runtime.

## Known limits

- The secret-text check is a pattern check. A 3-digit code, or a password of
  letters only, does not match: use Secret Mode when typing those. (macOS
  itself bypasses input methods in password fields.)
- Kajiki is not sandboxed and is signed ad hoc. Installed under
  `~/Library/Input Methods`, it can be replaced by any program running as
  you; `scripts/install.sh --system` installs it under `/Library` instead,
  where that takes an administrator.
- Settings and the user dictionary are plain files of yours: a program
  running as you can change them.
- The key is held in memory while Kajiki runs and is wiped when it is
  dropped; copies made inside macOS's own frameworks are out of reach.
