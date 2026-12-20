#requires -Version 7.0
[CmdletBinding()]
param(
    [string]$Baseline = '0965184',
    [string]$Optimized = 'HEAD',
    [string]$OutputDirectory,
    [string]$CargoTarget,
    [ValidateRange(3, 20)]
    [int]$Repeats = 5
)

$ErrorActionPreference = 'Stop'
if (-not $IsWindows) { throw 'Windows x64 is required.' }
$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../..'))
if (-not $OutputDirectory) {
    $OutputDirectory = Join-Path $repo ('artifacts/performance/run-' + (Get-Date -Format 'yyyyMMdd-HHmmss-fff'))
}
$root = [IO.Path]::GetFullPath($OutputDirectory)
if (Test-Path -LiteralPath $root) { throw "Use a new output directory: $root" }
New-Item -ItemType Directory -Path $root | Out-Null
if (-not $CargoTarget) { $CargoTarget = Join-Path $root 'target' }
$target = [IO.Path]::GetFullPath($CargoTarget)
$env:CARGO_TARGET_DIR = $target
$env:CARGO_NET_OFFLINE = 'true'
if ($env:RUSTFLAGS -or $env:CARGO_ENCODED_RUSTFLAGS -or $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS) {
    throw 'Unset Rust flag overrides for the baseline and optimized builds.'
}

$revisions = @{ baseline = $Baseline; optimized = $Optimized }
$fixture = Join-Path $root 'fixture'
$env:TIEZ_PERF_FIXTURE = $fixture
$builds = @{}
$environment = [ordered]@{
    os = [Environment]::OSVersion.VersionString
    processor = $env:PROCESSOR_IDENTIFIER
    logicalProcessors = [Environment]::ProcessorCount
    rustc = (& rustc +1.100.1 -vV) -join "`n"
    target = 'x86_64-pc-windows-msvc'
    repeatsPerBuild = $Repeats
    fixtureRows = 12000
    fixtureImageWidth = 3840
    fixtureImageHeight = 2160
    viewportLogical = '362x752'
    idleSeconds = 6
    processCache = 'Fresh process on every run. Windows file cache is left in place.'
    variants = [ordered]@{}
}

foreach ($variant in @('baseline', 'optimized')) {
    $revision = & git -C $repo rev-parse --verify ($revisions[$variant] + '^{commit}')
    if ($LASTEXITCODE -ne 0) { throw "Invalid $variant revision." }
    $archive = Join-Path $root "$variant-source.zip"
    $checkout = Join-Path $root "$variant-source"
    & git -C $repo -c core.hooksPath=NUL archive --format=zip "--output=$archive" $revision
    if ($LASTEXITCODE -ne 0) { throw "Could not archive $variant source." }
    Expand-Archive -LiteralPath $archive -DestinationPath $checkout
    $src = Join-Path $checkout 'crates/tiez-gpui/src'
    $main = Join-Path $src 'main.rs'
    $desktop = Join-Path $src 'desktop/mod.rs'
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'harness.rs') -Destination (Join-Path $src 'performance_harness.rs')
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'isolated-desktop.rs') -Destination (Join-Path $src 'desktop/isolated_performance.rs')
    [IO.File]::AppendAllText($desktop, "`ninclude!(`"isolated_performance.rs`");`n")
    $mainText = [IO.File]::ReadAllText($main)
    $entry = @'
mod performance_harness;

fn main() {
    let mode = std::env::var_os("TIEZ_PERF_MODE").expect("isolated benchmark mode required");
    performance_harness::run(mode);
}

#[allow(dead_code)]
fn production_main() {
'@
    if (!$mainText.Contains('fn main() {')) { throw "Missing Windows binary entry in $variant." }
    [IO.File]::WriteAllText($main, $mainText.Replace('fn main() {', $entry))
    $decode = if (Test-Path -LiteralPath (Join-Path $src 'thumbnails.rs')) {
        'crate::thumbnails::decode_card(&crate::thumbnails::Key { path: path.into(), width: 512, height: 100, external: false })'
    } else {
        'crate::ui::decode_thumbnail(path)'
    }
    [IO.File]::AppendAllText((Join-Path $src 'performance_harness.rs'),
        "`nfn paint_card_fixture(path: &str) -> Option<std::sync::Arc<gpui::RenderImage>> { $decode }`n")
    Push-Location $checkout
    try {
        & cargo +1.100.1 build --locked --offline --release --target x86_64-pc-windows-msvc --manifest-path crates/tiez-gpui/Cargo.toml --bin tiez-gpui
        if ($LASTEXITCODE -ne 0) { throw "Could not compile $variant performance harness." }
    } finally {
        Pop-Location
    }
    $executable = Join-Path $root "TieZ-Performance-Harness-$variant.exe"
    Copy-Item -LiteralPath (Join-Path $target 'x86_64-pc-windows-msvc/release/tiez-gpui.exe') -Destination $executable
    $builds[$variant] = $executable
    $environment.variants[$variant] = $revision
}
$environment | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $root 'environment.json') -Encoding utf8

function Invoke-PerformanceProcess([string]$Executable, [string]$Mode, [string]$Destination) {
    $env:TIEZ_PERF_MODE = $Mode
    $env:TIEZ_PERF_OUTPUT = $Destination
    $process = Start-Process -FilePath $Executable -WindowStyle Hidden -PassThru -WorkingDirectory $root `
        -RedirectStandardError (Join-Path $Destination 'stderr.txt') `
        -RedirectStandardOutput (Join-Path $Destination 'stdout.txt')
    if (!$process.WaitForExit(120000)) {
        Stop-Process -InputObject $process -Force
        throw "Isolated performance process exceeded 120 seconds: $Destination"
    }
    if ($process.ExitCode -ne 0) {
        throw "Isolated performance process exited with $($process.ExitCode): $Destination"
    }
}

New-Item -ItemType Directory -Path $fixture | Out-Null
Invoke-PerformanceProcess $builds.baseline seed $fixture
if (!(Test-Path -LiteralPath (Join-Path $fixture 'clipboard.db') -PathType Leaf)) { throw 'Fixture seed failed.' }

$all = foreach ($round in 1..$Repeats) {
    $order = if (($round % 2) -eq 1) { @('baseline', 'optimized') } else { @('optimized', 'baseline') }
    foreach ($variant in $order) {
        $run = Join-Path $root ('{0:D2}-{1}' -f $round, $variant)
        $dbDir = Join-Path $run 'fixture'
        New-Item -ItemType Directory -Path $dbDir -Force | Out-Null
        Copy-Item -LiteralPath (Join-Path $fixture 'clipboard.db') -Destination (Join-Path $dbDir 'clipboard.db')
        Write-Host "Measuring round $round, $variant"
        Invoke-PerformanceProcess $builds[$variant] measure $run
        $samples = Join-Path $run 'samples.csv'
        if (!(Test-Path -LiteralPath $samples -PathType Leaf)) { throw "Missing samples: $samples" }
        foreach ($sample in Import-Csv -LiteralPath $samples) {
            [pscustomobject]@{
                variant = $variant
                round = $round
                metric = $sample.metric
                sample = [int]$sample.sample
                unit = $sample.unit
                value = [double]::Parse($sample.value, [System.Globalization.CultureInfo]::InvariantCulture)
            }
        }
    }
}
$all | Export-Csv -LiteralPath (Join-Path $root 'samples.csv') -NoTypeInformation

$summary = foreach ($variant in @('baseline', 'optimized')) {
    $all | Where-Object variant -EQ $variant | Group-Object metric | ForEach-Object {
        $name = $_.Name
        $subsets = if ($name -in @('card_decode', 'search_sparse', 'search_tag', 'search_no_match',
                'capture_disk_batch_100', 'capture_disk_cpu_100', 'capture_memory_batch_100', 'capture_memory_cpu_100')) {
            @(
                @{ stage = 'first-in-process'; items = @($_.Group | Where-Object sample -EQ 0) }
                @{ stage = 'warm'; items = @($_.Group | Where-Object sample -GT 0) }
            )
        } else {
            @{ stage = 'all'; items = @($_.Group) }
        }
        foreach ($subset in $subsets) {
            $items = @($subset.items)
            $sorted = @($items.value | Sort-Object)
            $n = $sorted.Count
            if ($n -eq 0) { continue }
            $middle = [int][Math]::Floor($n / 2)
            $median = if ($n % 2) { $sorted[$middle] } else { ($sorted[$middle - 1] + $sorted[$middle]) / 2 }
            [pscustomobject]@{
                variant = $variant
                metric = $name
                stage = $subset.stage
                unit = $items[0].unit
                n = $n
                median = [Math]::Round($median, 6)
                p95 = [Math]::Round($sorted[[int][Math]::Ceiling($n * 0.95) - 1], 6)
            }
        }
    }
}
$summary | Export-Csv -LiteralPath (Join-Path $root 'summary.csv') -NoTypeInformation
Get-Item -LiteralPath (Join-Path $root 'samples.csv'), (Join-Path $root 'summary.csv'), (Join-Path $root 'environment.json') |
    Select-Object FullName, Length
