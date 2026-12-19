#requires -Version 7.0
[CmdletBinding()]
param([Parameter(Mandatory)][string]$OutputPath)
$ErrorActionPreference = 'Stop'
$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$json = & cargo +1.100.1 metadata --offline --locked --format-version 1 --filter-platform x86_64-pc-windows-msvc --manifest-path (Join-Path $repo 'crates/tiez-gpui/Cargo.toml')
if ($LASTEXITCODE -ne 0) { throw 'Cannot enumerate the locked dependency graph.' }
$metadata = ($json -join "`n") | ConvertFrom-Json
$supplementRoot = Join-Path $repo 'third-party/licenses'
$catalog = Get-Content -LiteralPath (Join-Path $supplementRoot 'catalog.json') -Raw | ConvertFrom-Json
$supplements = @{}
foreach ($entry in $catalog.packages) { $supplements["$($entry.name)@$($entry.version)"] = $entry }
$reachable = [Collections.Generic.HashSet[string]]::new()
$nodes = @{}
foreach ($node in $metadata.resolve.nodes) { $nodes[$node.id] = $node }
$pending = [Collections.Generic.Stack[string]]::new()
$pending.Push($metadata.resolve.root)
while ($pending.Count) {
    $id = $pending.Pop()
    if (-not $reachable.Add($id)) { continue }
    foreach ($dep in $nodes[$id].deps) {
        # Metadata includes dev-only nodes as well. Ship notices for the root's
        # normal/build graph, not every unrelated node in the resolver output.
        if (@($dep.dep_kinds | Where-Object { $_.kind -ne 'dev' }).Count) { $pending.Push($dep.pkg) }
    }
}
$text = [Text.StringBuilder]::new()
[void]$text.AppendLine('TieZ GPUI Windows dependency licenses. Includes build-time dependencies; generated from Cargo.lock without executing application code.')
[void]$text.AppendLine('Supplement provenance and unresolved original notices: third-party/licenses/catalog.json and docs/stage4-license-session-followup.md in the matching source tree. Standard terms are not represented as recovered project-specific originals.')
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
    $supplement = $supplements["$($pkg.name)@$($pkg.version)"]
    if ($supplement) {
        [void]$text.AppendLine("Selected license: $($supplement.selected_license)`nBuild relationship: $($supplement.build_relationship)`nDependency chain: $($supplement.dependency_chain)`nExact-version source: $($supplement.source)`nRemaining: $($supplement.remaining)")
        $source = @($catalog.common_sources | Where-Object { $_.file -ceq $supplement.terms })
        [void]$text.AppendLine("Terms provenance: $($source.source)")
        foreach ($relative in @($supplement.terms) + @($supplement.exact_version_files)) {
            $file = [IO.Path]::GetFullPath((Join-Path $supplementRoot $relative))
            if (-not $file.StartsWith($supplementRoot + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)) { throw 'Supplement escaped its source directory.' }
            [void]$text.AppendLine("--- supplemental $relative ---")
            [void]$text.AppendLine([IO.File]::ReadAllText($file))
        }
    } elseif (-not $files) {
        [void]$text.AppendLine('No separate license text or reviewed supplement for this exact version. Review before public distribution.')
    }
}
[IO.File]::WriteAllText([IO.Path]::GetFullPath($OutputPath), $text.ToString(), [Text.UTF8Encoding]::new($false))
