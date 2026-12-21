#requires -Version 7.0
[CmdletBinding()]
param(
    [string]$MakeNsis = $env:TIEZ_MAKENSIS,
    [ValidatePattern('^[a-z0-9]+(?:-[a-z0-9]+)*$')]
    [string]$ArtifactSuffix,
    [switch]$Package
)

$ErrorActionPreference = 'Stop'
$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$manifest = Join-Path $repo 'crates/tiez-gpui/Cargo.toml'
$version = [regex]::Match([IO.File]::ReadAllText($manifest), '(?m)^version = "([^"]+)"').Groups[1].Value
if (-not $IsWindows) { throw 'Windows x64 is required.' }
if ($env:CARGO_TARGET_DIR -or $env:CARGO_BUILD_TARGET) { throw 'Unset CARGO_TARGET_DIR and CARGO_BUILD_TARGET for this fixed-layout build.' }
if ($env:RUSTFLAGS -or $env:CARGO_ENCODED_RUSTFLAGS -or $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS) { throw 'Unset Rust flag overrides so the checked-in static CRT configuration applies.' }
if ($Package) {
    if (-not $MakeNsis) { $MakeNsis = Join-Path $env:LOCALAPPDATA 'tauri/NSIS/makensis.exe' }
    if (-not (Test-Path -LiteralPath $MakeNsis -PathType Leaf)) { throw 'Pass -MakeNsis <NSIS 3 makensis.exe>, or set TIEZ_MAKENSIS. No tools are installed automatically.' }
}

Push-Location $repo
try {
    $hostInfo = & rustc +1.100.1 -vV
    if ($LASTEXITCODE -ne 0 -or $hostInfo -notcontains 'host: x86_64-pc-windows-msvc') { throw 'Use Rust 1.100.1 for x86_64-pc-windows-msvc.' }
    # Only normal compilation. No npm, application execution, test or signer steps.
    $offline = if ($env:CARGO_NET_OFFLINE -eq 'true') { @('--offline') } else { @() }
    & cargo +1.100.1 build --locked @offline --release --target x86_64-pc-windows-msvc --manifest-path $manifest --bin tiez-gpui
    if ($LASTEXITCODE -ne 0) { throw 'GPUI release build failed.' }
    $binary = Join-Path $repo 'crates/tiez-gpui/target/x86_64-pc-windows-msvc/release/tiez-gpui.exe'
    if (-not (Test-Path -LiteralPath $binary -PathType Leaf)) { throw 'Missing release executable.' }
    $outDir = Join-Path $repo 'artifacts/windows'
    New-Item -ItemType Directory -Force -Path $outDir | Out-Null
    $artifactName = if ($ArtifactSuffix) { "TieZ-GPUI-$version-$ArtifactSuffix" } else { "TieZ-GPUI-$version" }
    $portable = Join-Path $outDir "$artifactName-windows-x64.exe"
    $installer = Join-Path $outDir "$artifactName-windows-x64-setup.exe"
    $licenses = if ($ArtifactSuffix) { Join-Path $outDir "DEPENDENCY-LICENSES-$ArtifactSuffix.txt" } else { Join-Path $outDir 'DEPENDENCY-LICENSES.txt' }
    if ($ArtifactSuffix -and ((Test-Path -LiteralPath $portable) -or
            ($Package -and ((Test-Path -LiteralPath $installer) -or (Test-Path -LiteralPath $licenses))))) {
        throw 'Use a fresh artifact suffix.'
    }
    Copy-Item -LiteralPath $binary -Destination $portable
    if ($Package) {
        & (Join-Path $PSScriptRoot 'collect-licenses.ps1') -OutputPath $licenses
        # /NOCONFIG prevents an external nsisconf.nsh from injecting compile-time commands.
        & $MakeNsis '/NOCONFIG' '/V3' "/DVERSION=$version" "/DREPO=$repo" "/DAPP_EXE=$binary" "/DOUTPUT=$installer" "/DDEPENDENCY_LICENSES=$licenses" (Join-Path $repo 'packaging/windows/tiez-gpui.nsi')
        if ($LASTEXITCODE -ne 0) { throw 'NSIS packaging failed.' }
        Get-Item -LiteralPath $installer | Select-Object FullName, Length
    }
} finally {
    Pop-Location
}
