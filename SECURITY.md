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
- Text that looks secret (4+ digits in a row, e-mail addresses, URLs,
  password-like strings) is never learned; Secret Mode stops learning.
- Logs never contain what you type.
- The app is built with the hardened runtime.
