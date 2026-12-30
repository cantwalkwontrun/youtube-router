# Security

Security fixes target the [latest release](https://github.com/cantwalkwontrun/youtube-router/releases/latest).

Please [report a vulnerability privately](https://github.com/cantwalkwontrun/youtube-router/security/advisories/new)
instead of opening a public issue. Include the Router version, Windows and browser
versions, steps to reproduce with a fresh profile, and the impact you observed.

Please leave out cookies, pairing codes, account details, browser profile folders
and personal file paths. If you include a screenshot or log, redact those details first.

Windows builds are unsigned. Download the ZIP and its matching SHA-256 file from
the same release. Compare the checksum before extracting the archive:

```powershell
Get-FileHash -Algorithm SHA256 -LiteralPath .\YouTube-Router-v0.3.10-win-x64.zip
```

A checksum detects a corrupt or mismatched download. It is not a publisher signature.
