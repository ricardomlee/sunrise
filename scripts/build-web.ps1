# Windows x64. Prerequisites: Rust, wasm32-unknown-unknown, wasm-bindgen-cli 0.2.121.
[CmdletBinding()]
param([switch]$DesktopRelease, [switch]$Benchmark)
if ($DesktopRelease -and $Benchmark) { throw 'Select either the desktop or benchmark build' }
$ErrorActionPreference = "Stop"
$previousViewer = $env:SUNRISE_VIEWER_DIR
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    $bindgenVersion = & wasm-bindgen --version
    if ($LASTEXITCODE -ne 0 -or $bindgenVersion -ne 'wasm-bindgen 0.2.121') {
        throw "Use wasm-bindgen-cli 0.2.121 to match Cargo.lock"
    }
    $metadata = & cargo metadata --no-deps --format-version 1 --locked
    if ($LASTEXITCODE -ne 0) { throw "cargo metadata failed" }
    $targetDir = ($metadata | ConvertFrom-Json).target_directory
    $viewerDir = Join-Path $targetDir $(if ($Benchmark) { 'viewer-bench' } else { 'viewer' })
    $wasm = Join-Path $targetDir "wasm32-unknown-unknown/release/sunrise_viewer.wasm"
    $viewerArgs = @('build','--locked','--release','--target','wasm32-unknown-unknown','-p','sunrise-viewer')
    if ($Benchmark) { $viewerArgs += @('--features','bench') }
    & cargo @viewerArgs
    if ($LASTEXITCODE -ne 0) { throw "Viewer build failed" }
    & wasm-bindgen --target web --no-typescript --out-name viewer --out-dir $viewerDir $wasm
    if ($LASTEXITCODE -ne 0) { throw "WASM bindings failed" }
    $env:SUNRISE_VIEWER_DIR = $viewerDir
    $features = if ($DesktopRelease) { 'desktop-release' } else { 'native-nvenc' }
    if($DesktopRelease){
        $res=& "$PSScriptRoot\build-version.ps1" -FileName sunrise-web.exe -OutputDirectory $targetDir
        & cargo rustc --locked --release -p sunrise-web --bin sunrise-web --features $features -- -C "link-arg=$res"
    } elseif ($Benchmark) {
        & cargo build --locked --release -p sunrise-bench --bins
    } else {
        & cargo build --locked --release -p sunrise-web --features $features
    }
    if ($LASTEXITCODE -ne 0) { throw "Host build failed" }
    $binary = if ($Benchmark) { 'sunrise-bench' } else { 'sunrise-web' }
    Write-Host (Join-Path $targetDir "release/$binary.exe")
} finally {
    $env:SUNRISE_VIEWER_DIR = $previousViewer
    Pop-Location
}
