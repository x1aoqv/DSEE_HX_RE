# Security policy

## Report a vulnerability privately

**[Report a vulnerability on GitHub](https://github.com/x1aoqv/DSEE_HX_RE/security/advisories/new)** · 私密报告安全漏洞 · 脆弱性を非公開で報告

Please do not post a suspected vulnerability, exploit, sensitive log or crash dump in a public issue or pull request. Reports in English, 简体中文 and 日本語 are welcome.

Include the affected release or commit, OS and CPU, relevant FFmpeg/FFprobe versions, the impact and the smallest safe reproduction you have. Note whether you used the desktop build, the Rust API or the C kernel. Redact local paths and secrets. Use synthetic media rather than private audio. If you suspect a modified download, include the source URL and SHA-256, and do not run it again.

## Scope and updates

Please test against `main` or the [latest Windows release](https://github.com/x1aoqv/DSEE_HX_RE/releases/latest) when safe. Older builds may help identify a regression, but fixes are not guaranteed to be backported. Please coordinate disclosure with the maintainer.

For ordinary playback, export or UI issues, use the [public issue forms](https://github.com/x1aoqv/DSEE_HX_RE/issues/new/choose). For a problem that only affects an external tool, report it to that tool’s maintainers.
