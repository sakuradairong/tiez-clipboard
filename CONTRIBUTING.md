# Contributing to TieZ

Thanks for helping maintain this fork of TieZ.

## Scope

This repository is currently maintained as a community fork. The short-term goal is stability:

- reproducible builds
- reliable releases
- bug fixes
- maintenance-oriented improvements

**Platform focus:** Windows x64 remains the validated release target. macOS Apple Silicon now has a local compile and unsigned packaging path; desktop runtime acceptance is still outstanding. Please note cross-platform impact when a change cannot stay Windows-local.

Large feature work is welcome, but please discuss it in an issue first so it does not conflict with ongoing stabilization work.

## Development setup

### Prerequisites

- Windows x64 and PowerShell 7
- Rust 1.100.1 (`x86_64-pc-windows-msvc`)
- Visual Studio 2022 Build Tools: C++ desktop tools and Windows SDK
- Unicode NSIS 3 for packaging (standard includes and System plugin)

### Local development

```powershell
./scripts/build-windows.ps1
```

macOS Apple Silicon:

```sh
./scripts/build-macos.sh
```

The GPUI host and shared core are separate Cargo projects under `crates/`, with
committed lockfiles. The build script uses `--locked`. It does not launch the app
or installer. The former Node/React/Tauri host is absent on this branch.

### Build check

```powershell
./scripts/build-windows.ps1 -Package -MakeNsis 'C:\path\to\NSIS\makensis.exe'
```

See [upgrade/rollback instructions](docs/GPUI-UPGRADE.md) and
[stage 4 evidence](docs/stage4-gpui-packaging-report.md). This stage permits only
static inspection, normal compilation and local packaging: do not run tests,
smoke suites, hashes, GitNexus/hooks, applications or installers, access real
user data/services, change system settings, sign or publish. Commits must use
command-level `git -c core.hooksPath=NUL`; do not change global Git settings.
Both update-policy confirmations stay false until key ownership and release
acceptance are established. The release workflow deliberately refuses publishing.

## Pull request guidelines

Please keep pull requests focused and easy to review.

Before opening a PR:

1. Make sure the change has a clear purpose.
2. Keep the diff as small as reasonably possible.
3. Record the allowed build/static evidence and distinguish it from runtime acceptance.
4. Update docs when behavior, setup, or release expectations change.
5. Add a changelog entry when the change affects users or contributors.

## Good first maintenance areas

- release workflow fixes
- cross-platform build issues
- broken links and outdated project metadata
- dependency updates with low regression risk
- small UI or UX regressions
- contributor and security documentation

## Reporting bugs

Use the repository's bug report template and include:

- app version
- platform and OS version
- reproduction steps
- expected behavior
- actual behavior
- logs or screenshots when available

## Security issues

Please do not post sensitive exploit details in public issues. Review [SECURITY.md](./SECURITY.md) first.
