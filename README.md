# TieZ GPUI

[简体中文](README.zh-CN.md) · [Changelog](CHANGELOG.md) · [Contributing](CONTRIBUTING.md)

TieZ is a community-maintained, local-first clipboard manager. This branch uses
GPUI and the shared Rust `tiez-core` on **Windows x64**. The former React/Tauri
host and its Node/Vite/WebView2 build chain have been removed on this branch.
Linux and macOS application packages are not supported here.

The native host includes clipboard history, search, tags, pinning, paste actions,
settings and preview windows, tray controls, themes, WebDAV/HTTP sync, LAN transfer,
emoji and OCR. These are source capabilities, not a claim of release acceptance.
See the [stage 3 integration report](docs/stage3-integration-report.md) and
[stage 4 packaging report](docs/stage4-gpui-packaging-report.md) for limitations.
Native transparent materials, store-theme rendering and rich HTML preview remain
limited. MQTT and other legacy-only integrations were not ported to GPUI.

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
