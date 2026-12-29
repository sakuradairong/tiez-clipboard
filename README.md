# TieZ GPUI

[简体中文](README.zh-CN.md) · [Changelog](CHANGELOG.md) · [Contributing](CONTRIBUTING.md)

TieZ is a community-maintained, local-first clipboard manager. This branch uses
GPUI and the shared Rust `tiez-core`. Windows x64 remains the validated release
target. macOS Apple Silicon can be compiled and packaged locally; desktop GUI
behavior has not been accepted on a real Mac session. The former React/Tauri
host and its Node/Vite/WebView2 build chain have been removed on this branch.

The native host includes clipboard history, search, tags, pinning, paste actions,
settings and previews, tray controls, themes, WebDAV/HTTP sync, LAN chat and file
transfer, emoji and OCR. Default and portable builds can reuse a local FTS5 cache
after a clean exit. History queries fall back to SQLite while the cache is checked
or rebuilt. The cache stays out of backups and sync.

Optional features include short-lived MQTT codes, manually confirmed AI actions
on eligible text, local JSON exchange and Windows 11 backdrops. The main panel
uses a solid background by default. Rich previews render a safe subset of HTML.
See the [feature comparison and build report](docs/gpui-stage-next-feature-parity-fts5-report.md)
for compatibility limits and outstanding desktop and performance checks.

## Build locally

Use Windows x64, Visual Studio 2022 Build Tools (C++ desktop/MSVC and Windows SDK),
Rust **1.100.1** (`x86_64-pc-windows-msvc`), and PowerShell 7. Packaging additionally
needs Unicode NSIS 3 with the bundled `System` plugin and standard includes.
Node.js, Tauri CLI, WebView2 SDK/runtime and private signing keys are not needed.
Rust dependencies must already be cached for an offline build.
The explicit MSVC target uses static CRT linking from `.cargo/config.toml`.
Runtime graphics/ICU/Windows APIs still depend on the operating system; supported
Windows 10/11 versions and GPU behavior require separate runtime acceptance.

```powershell
./scripts/build-windows.ps1
./scripts/build-windows.ps1 -Package -MakeNsis 'C:\path\to\NSIS\makensis.exe'
```

These commands compile and optionally package; they do not run the application,
installer, tests, hashes or signing tools. Outputs are in `artifacts/windows/`.

macOS Apple Silicon local build, without launching the app or signing:

```sh
./scripts/build-macos.sh
./scripts/build-macos.sh --dmg
```

The script writes `artifacts/macos/TieZ GPUI.app` and optionally an unsigned
`.dmg`. `--target x86_64-apple-darwin` and `--universal` are reserved for hosts
that already have those toolchains. Tray, Spaces, Accessibility paste, Keychain,
Vision OCR and login items still need real desktop acceptance.
Version comes from `crates/tiez-gpui/Cargo.toml` and its lockfile. The installed
application is `tiez-gpui.exe`; the NSIS product and uninstall entry are **TieZ GPUI**.
The generated dependency license bundle accompanies the installer.
Exact-version local license supplements and remaining evidence gaps are recorded
in [the follow-up report](docs/stage4-license-session-followup.md).

## Upgrade and rollback

Read [GPUI upgrade instructions](docs/GPUI-UPGRADE.md) before switching a real
installation. Exit legacy TieZ and disable its auto-start explicitly. The installer
keeps the legacy installation, uses a separate per-user directory, never starts
GPUI on a normal install, and never removes user data during uninstall.
Default storage and redirect/portable resolution remain in the shared core.
Installed files do not include a database or a default `data/` directory.
Admission now checks the current user SID across sessions, refusing an observed
other session or an unreliable check before opening data. The global GPUI guard
is per user. Future legacy launches and cross-user shared directories cannot be
fully fenced; multi-session shared storage remains unsupported.

Automatic download and installation remain blocked. The inherited public key's
ownership and the full installation/restart behavior have not been confirmed;
both release-policy flags stay false. No production publishing workflow is enabled.

GPL-3.0; see [LICENSE](LICENSE) and [third-party notices](THIRD-PARTY-NOTICES.md).
