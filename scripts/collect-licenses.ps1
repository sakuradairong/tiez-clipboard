#requires -Version 7.0
[CmdletBinding()]
param([Parameter(Mandatory)][string]$OutputPath)
$ErrorActionPreference = 'Stop'
$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$json = & cargo +1.100.1 metadata --offline --locked --format-version 1 --filter-platform x86_64-pc-windows-msvc --manifest-path (Join-Path $repo 'crates/tiez-gpui/Cargo.toml')
if ($LASTEXITCODE -ne 0) { throw 'Cannot enumerate the locked dependency graph.' }
$metadata = ($json -join "`n") | ConvertFrom-Json
$reachable = [Collections.Generic.HashSet[string]]::new()
foreach ($node in $metadata.resolve.nodes) { [void]$reachable.Add($node.id) }
$text = [Text.StringBuilder]::new()
[void]$text.AppendLine('TieZ GPUI Windows dependency licenses. Includes build-time dependencies; generated from Cargo.lock without executing application code.')
foreach ($pkg in ($metadata.packages | Where-Object { $reachable.Contains($_.id) } | Sort-Object name,version)) {
    [void]$text.AppendLine("`n=== $($pkg.name) $($pkg.version) ===")
    [void]$text.AppendLine("License: $($pkg.license)`nRepository: $($pkg.repository)")
    $dir = Split-Path -Parent $pkg.manifest_path
    $files = if (-not $pkg.source) { @(Join-Path $repo 'LICENSE') } else { @(Get-ChildItem -LiteralPath $dir -File -Recurse | Where-Object {
        $_.FullName -notmatch '[\\/]target[\\/]' -and $_.Name -match '^(LICENSE|LICENCE|COPYING|COPYRIGHT|NOTICE|OFL)([.\-_].*)?$'
    } | Select-Object -ExpandProperty FullName) }
    if ($pkg.license_file) {
        $explicit = Join-Path $dir $pkg.license_file
        if (Test-Path -LiteralPath $explicit -PathType Leaf) { $files += $explicit }
    }
    foreach ($file in ($files | Sort-Object -Unique)) {
        [void]$text.AppendLine("--- $([IO.Path]::GetRelativePath($dir, $file)) ---")
        [void]$text.AppendLine([IO.File]::ReadAllText($file))
    }
    if (-not $files) { [void]$text.AppendLine('No separate license text in this crate archive; see its SPDX expression and upstream repository. Review before public distribution.') }
}
[IO.File]::WriteAllText([IO.Path]::GetFullPath($OutputPath), $text.ToString(), [Text.UTF8Encoding]::new($false))
