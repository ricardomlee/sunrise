# Windows x64. Prerequisites: Rust, wasm32-unknown-unknown, wasm-bindgen-cli 0.2.105.
[CmdletBinding()]
param()
$ErrorActionPreference = "Stop"
$previousViewer = $env:SUNRISE_VIEWER_DIR
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    $bindgenVersion = & wasm-bindgen --version
    if ($LASTEXITCODE -ne 0 -or $bindgenVersion -ne 'wasm-bindgen 0.2.105') {
        throw "Use wasm-bindgen-cli 0.2.105 to match Cargo.lock"
    }
    $metadata = & cargo metadata --no-deps --format-version 1 --locked
    if ($LASTEXITCODE -ne 0) { throw "cargo metadata failed" }
    $targetDir = ($metadata | ConvertFrom-Json).target_directory
    $viewerDir = Join-Path $targetDir "viewer"
    $wasm = Join-Path $targetDir "wasm32-unknown-unknown/release/sunrise_viewer.wasm"
    & cargo build --locked --release --target wasm32-unknown-unknown -p sunrise-viewer
    if ($LASTEXITCODE -ne 0) { throw "Viewer build failed" }
    & wasm-bindgen --target web --no-typescript --out-name viewer --out-dir $viewerDir $wasm
    if ($LASTEXITCODE -ne 0) { throw "WASM bindings failed" }
    $env:SUNRISE_VIEWER_DIR = $viewerDir
    & cargo build --locked --release -p sunrise-web --features native-nvenc
    if ($LASTEXITCODE -ne 0) { throw "Host build failed" }
    Write-Host (Join-Path $targetDir "release/sunrise-web.exe")
} finally {
    $env:SUNRISE_VIEWER_DIR = $previousViewer
    Pop-Location
}
