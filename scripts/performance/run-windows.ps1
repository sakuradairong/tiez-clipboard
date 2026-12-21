#requires -Version 7.0
[CmdletBinding()]
param(
    [string]$Baseline = '0965184',
    [string]$Optimized = 'HEAD',
    [string]$OutputDirectory,
    [string]$CargoTarget,
    [ValidateSet(12000, 100000, 500000)]
    [int[]]$Rows = @(12000),
    [switch]$TagOnly,
    [switch]$Round3,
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
$env:TIEZ_PERF_ROUND3 = if ($Round3) { '1' } else { '0' }
if ($Round3 -and $TagOnly) { throw 'Round 3 uses the full scenario.' }
if ($env:RUSTFLAGS -or $env:CARGO_ENCODED_RUSTFLAGS -or $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS) {
    throw 'Unset Rust flag overrides for the baseline and optimized builds.'
}

$revisions = @{ baseline = $Baseline; optimized = $Optimized }
$builds = @{}
$environment = [ordered]@{
    os = [Environment]::OSVersion.VersionString
    processor = $env:PROCESSOR_IDENTIFIER
    logicalProcessors = [Environment]::ProcessorCount
    rustc = (& rustc +1.100.1 -vV) -join "`n"
    target = 'x86_64-pc-windows-msvc'
    repeatsPerBuild = $Repeats
    fixtureRows = 0
    tagOnly = [bool]$TagOnly
    round3 = [bool]$Round3
    fixtureImageWidth = 3840
    fixtureImageHeight = 2160
    viewportLogical = '362x752'
    idleSeconds = 6
    processCache = 'Fresh process on every run. Windows file cache is left in place.'
    variants = [ordered]@{}
}

function Replace-Source([string]$Path, [string]$Before, [string]$After) {
    $source = [IO.File]::ReadAllText($Path).Replace("`r`n", "`n")
    if (!$source.Contains($Before)) { throw "Missing timing marker in $Path" }
    [IO.File]::WriteAllText($Path, $source.Replace($Before, $After))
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
    if ([IO.File]::ReadAllText($desktop).Contains('recovering: Option<u64>')) {
        Replace-Source (Join-Path $src 'desktop/isolated_performance.rs') 'previously_paused: false,' @'
previously_paused: false,
        recovering: None,
'@
    }
    $core = Join-Path $checkout 'crates/tiez-core/src'
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'capture-timing.rs') -Destination (Join-Path $core 'performance_capture_timing.rs')
    [IO.File]::AppendAllText((Join-Path $core 'lib.rs'), "`npub mod performance_capture_timing;`n")
    $pipeline = Join-Path $core 'services/clipboard/pipeline.rs'
    Replace-Source $pipeline 'for stage in &self.stages {' @'
for (index, stage) in self.stages.iter().enumerate() {
            let phase = ["discovery", "transformation", "validation", "persistence", "distribution"][index];
            let _timer = crate::performance_capture_timing::scope(phase);
'@
    Replace-Source $pipeline 'let conn = db_state.conn.lock().unwrap();' @'
let conn = {
                let _timer = crate::performance_capture_timing::scope("db_lock");
                db_state.conn.lock().unwrap()
            };
'@
    Replace-Source $pipeline 'if let Ok(id) = db_state.repo.save_with_conn(&conn, entry, Some(&data_dir)) {' @'
let saved = {
                let _timer = crate::performance_capture_timing::scope("save");
                db_state.repo.save_with_conn(&conn, entry, Some(&data_dir))
            };
            if let Ok(id) = saved {
'@
    Replace-Source $pipeline 'if let Ok(deleted_ids) = db_state' @'
let _limit_timer = crate::performance_capture_timing::scope("limit");
                if let Ok(deleted_ids) = db_state
'@
    $repoSource = Join-Path $core 'infrastructure/repository/clipboard_repo.rs'
    $checkpoint = Join-Path $core 'wal_checkpoint.rs'
    if (Test-Path -LiteralPath $checkpoint) {
        Replace-Source $checkpoint 'let _ = conn.query_row("PRAGMA main.wal_checkpoint(PASSIVE)", [], |_| Ok(()));' @'
crate::performance_capture_timing::background_checkpoint(|| {
                        let _ = conn.query_row("PRAGMA main.wal_checkpoint(PASSIVE)", [], |_| Ok(()));
                    });
'@
    }
    Replace-Source $repoSource 'Ok(value) => match conn.execute_batch(&format!("RELEASE SAVEPOINT {SAVEPOINT};")) {' @'
Ok(value) => match {
            let _timer = crate::performance_capture_timing::scope("release");
            conn.execute_batch(&format!("RELEASE SAVEPOINT {SAVEPOINT};"))
        } {
'@
    Replace-Source $repoSource 'if content_type == Some("image") {' @'
let _timer = crate::performance_capture_timing::scope("dedup_query");
        if content_type == Some("image") {
'@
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
    $hasCache = Test-Path -LiteralPath (Join-Path $core 'thumbnail_cache.rs')
    $decode = if ($hasCache) {
        'crate::thumbnails::decode_card(&crate::thumbnails::Key { path: path.into(), width: 512, height: 100, external: false }, &std::sync::atomic::AtomicBool::new(false))'
    } elseif (Test-Path -LiteralPath (Join-Path $src 'thumbnails.rs')) {
        'crate::thumbnails::decode_card(&crate::thumbnails::Key { path: path.into(), width: 512, height: 100, external: false })'
    } else {
        'crate::ui::decode_thumbnail(path)'
    }
    [IO.File]::AppendAllText((Join-Path $src 'performance_harness.rs'),
        "`nfn paint_card_fixture(path: &str) -> Option<std::sync::Arc<gpui::RenderImage>> { $decode }`n")
    $indexReady = if (Test-Path -LiteralPath (Join-Path $core 'infrastructure/repository/search_index.rs')) {
        'core.db.conn.lock().unwrap().query_row("SELECT ready FROM tiez_search.tiez_progress", [], |row| row.get(0)).unwrap_or(false)'
    } else { 'true' }
    [IO.File]::AppendAllText((Join-Path $src 'performance_harness.rs'),
        "`nfn fixture_index_ready(_core: &Core) -> bool { $($indexReady.Replace('core.db','_core.db')) }`n")
    $paintPersistent = if ($hasCache) {
        @'
let cancelled = std::sync::atomic::AtomicBool::new(false);
    let card = crate::thumbnails::Key { path: path.into(), width: 512, height: 100, external: true };
    let key = tiez_core::thumbnail_cache::Key::new(_id, Path::new(path), card.width, card.height).unwrap();
    if let Some(image) = _core.read_card_thumbnail(&key, &cancelled)
        .and_then(|bytes| crate::thumbnails::card_from_bytes(&card, bytes)) {
        return (Some(image), true);
    }
    let image = crate::thumbnails::decode_card(&card, &cancelled);
    if let Some(bytes) = image.as_deref().and_then(crate::thumbnails::card_bytes) {
        _core.write_card_thumbnail(&key, &bytes, &cancelled);
    }
    (image, false)
'@
    } else { '(paint_card_fixture(path), false)' }
    [IO.File]::AppendAllText((Join-Path $src 'performance_harness.rs'),
        "`nfn paint_persistent_card(_core: &Core, _id: i64, path: &str) -> (Option<Arc<gpui::RenderImage>>, bool) { $paintPersistent }`n")
    $page = if ([IO.File]::ReadAllText((Join-Path $core 'panel.rs')).Contains('pub fn history_from(')) {
        'core.history_from(101, None, (i32::from(anchor.is_pinned), anchor.pinned_order, anchor.timestamp, anchor.id)).unwrap()'
    } else {
        'core.history(101, _offset, None).unwrap()'
    }
    [IO.File]::AppendAllText((Join-Path $src 'performance_harness.rs'),
        "`nfn load_fixture_page(core: &Core, _offset: i32, _anchor: &tiez_core::domain::models::ClipboardEntry) -> Vec<tiez_core::domain::models::ClipboardEntry> { let _ = _anchor; $($page.Replace('anchor.', '_anchor.')) }`n")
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
function Invoke-PerformanceProcess([string]$Executable, [string]$Mode, [string]$Destination) {
    $env:TIEZ_PERF_MODE = $Mode
    $env:TIEZ_PERF_OUTPUT = $Destination
    $process = Start-Process -FilePath $Executable -WindowStyle Hidden -PassThru -WorkingDirectory $root `
        -RedirectStandardError (Join-Path $Destination 'stderr.txt') `
        -RedirectStandardOutput (Join-Path $Destination 'stdout.txt')
    if (!$process.WaitForExit(600000)) {
        Stop-Process -InputObject $process -Force
        throw "Isolated performance process exceeded 600 seconds: $Destination"
    }
    if ($process.ExitCode -ne 0) {
        throw "Isolated performance process exited with $($process.ExitCode): $Destination"
    }
}

function Measure-Fixture([string]$Directory, [int]$FixtureRows) {
$fixture = Join-Path $Directory 'fixture'
$env:TIEZ_PERF_FIXTURE = $fixture
$env:TIEZ_PERF_ROWS = $FixtureRows.ToString([CultureInfo]::InvariantCulture)
$environment.fixtureRows = $FixtureRows
$environment | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $Directory 'environment.json') -Encoding utf8

New-Item -ItemType Directory -Path $fixture | Out-Null
Invoke-PerformanceProcess $builds.baseline seed $fixture
if (!(Test-Path -LiteralPath (Join-Path $fixture 'clipboard.db') -PathType Leaf)) { throw 'Fixture seed failed.' }

$all = foreach ($round in 1..$Repeats) {
    $order = if (($round % 2) -eq 1) { @('baseline', 'optimized') } else { @('optimized', 'baseline') }
    foreach ($variant in $order) {
        $run = Join-Path $Directory ('{0:D2}-{1}' -f $round, $variant)
        $dbDir = Join-Path $run 'fixture'
        New-Item -ItemType Directory -Path $dbDir -Force | Out-Null
        Copy-Item -LiteralPath (Join-Path $fixture 'clipboard.db') -Destination (Join-Path $dbDir 'clipboard.db')
        Write-Host "Measuring $FixtureRows rows, round $round, $variant"
        $measureMode = if ($TagOnly) { 'measure_tag' } else { 'measure' }
        $env:TIEZ_PERF_CARD_DIR = Join-Path $run 'card-cache'
        Invoke-PerformanceProcess $builds[$variant] $measureMode $run
        $samples = Join-Path $run 'samples.csv'
        if (!(Test-Path -LiteralPath $samples -PathType Leaf)) { throw "Missing samples: $samples" }
        $inputs = @($samples)
        if ($Round3) {
            $hot = (New-Item -ItemType Directory -Path (Join-Path $run 'hot')).FullName
            Invoke-PerformanceProcess $builds[$variant] measure_hot $hot
            $inputs += Join-Path $hot 'samples.csv'
        }
        foreach ($sample in Import-Csv -LiteralPath $inputs) {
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
$all | Export-Csv -LiteralPath (Join-Path $Directory 'samples.csv') -NoTypeInformation
if ($Round3) {
    foreach ($group in ($all | Where-Object { $_.metric -match '^search_.*_rows$' } | Group-Object metric)) {
        $counts = @($group.Group.value | Sort-Object -Unique)
        if ($counts.Count -ne 1) { throw "Search result counts differ for $FixtureRows rows, $($group.Name): $counts" }
    }
    $optimizedHot = @($all | Where-Object { $_.variant -eq 'optimized' -and $_.metric -eq 'card_after_restart_hits' })
    if ($optimizedHot.Count -ne 12 * $Repeats -or @($optimizedHot | Where-Object value -NE 1).Count) {
        throw "The optimized image cache did not hit across processes for $FixtureRows rows."
    }
}

$summary = foreach ($variant in @('baseline', 'optimized')) {
    $all | Where-Object variant -EQ $variant | Group-Object metric | ForEach-Object {
        $name = $_.Name
        $subsets = if ($name -eq 'card_decode' -or $name -match '^((search_|page_)|capture_(disk|memory)_(batch|cpu|discovery|transformation|validation|persistence|distribution|db_lock|save|release|limit|dedup_query|auto_checkpoint|background_checkpoint))' -and $_.Group[0].unit -eq 'ms') {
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
$summary | Export-Csv -LiteralPath (Join-Path $Directory 'summary.csv') -NoTypeInformation
Get-Item -LiteralPath (Join-Path $Directory 'samples.csv'), (Join-Path $Directory 'summary.csv'), (Join-Path $Directory 'environment.json') |
    Select-Object FullName, Length
}

foreach ($size in $Rows | Select-Object -Unique) {
    $directory = if ($Rows.Count -eq 1) { $root } else {
        (New-Item -ItemType Directory -Path (Join-Path $root "rows-$size")).FullName
    }
    Measure-Fixture $directory $size
}
