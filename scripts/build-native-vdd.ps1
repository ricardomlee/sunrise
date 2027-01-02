# Run in a VS x64 Developer PowerShell with Windows SDK 10.0.26100.
# Build only. No system-wide WDK, device setup, certificate or boot changes.
[CmdletBinding()]
param([string]$WdkPackage, [switch]$RestoreWdk, [switch]$VerifyInf, [switch]$Catalog, [switch]$Benchmark)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$root = Split-Path -Parent $PSScriptRoot
$out = Join-Path $root 'target\native-vdd'
$kit = '10.0.26100.0'
$umdfMinor = 31  # Windows 10 2004. Keep the header, stub and INF in sync.
$umdf = "2.$umdfMinor"
$version = '10.0.26100.6584'
$hash = 'C393D03DFB640B5C92F546B32F6770EF68CD3AAF691956E7D66D8E2C28A1B55E'
if ((Get-Content -LiteralPath "$root\drivers\sunrise-vdd\SunriseVdd.inf") -cnotcontains "UmdfLibraryVersion=$umdf.0") {
    throw "The Sunrise VDD INF must match the UMDF $umdf headers and stub."
}
if ($env:VSCMD_ARG_TGT_ARCH -ne 'x64') {throw 'Use a VS x64 Developer PowerShell'}
if (-not (Get-Command cl.exe -CommandType Application)) { throw 'Missing MSVC' }
if (-not (Test-Path (Join-Path $env:WindowsSdkDir "Include\$kit\um\Windows.h"))) {
    throw "Windows SDK $kit required"
}
New-Item -ItemType Directory -Force -Path $out | Out-Null
if (-not $WdkPackage) {
    $WdkPackage = Join-Path $out "microsoft.windows.wdk.x64.$version.nupkg"
}
if (-not (Test-Path -LiteralPath $WdkPackage)) {
    if (-not $RestoreWdk) { throw 'Pass -WdkPackage <path> or explicitly request -RestoreWdk' }
    $uri = "https://api.nuget.org/v3-flatcontainer/microsoft.windows.wdk.x64/$version/microsoft.windows.wdk.x64.$version.nupkg"
    $ProgressPreference = 'SilentlyContinue'
    Invoke-WebRequest -UseBasicParsing -Uri $uri -OutFile $WdkPackage
}
if ((Get-FileHash -Algorithm SHA256 -LiteralPath $WdkPackage).Hash -ne $hash) {
    throw 'Microsoft.Windows.WDK.x64 package checksum mismatch'
}
# Extract just the four include/lib trees to a fresh private directory.
Add-Type -AssemblyName System.IO.Compression.FileSystem
if ($Benchmark) {
    # Never overwrite the DLL and catalog consumed by the desktop package.
    $out = Join-Path $root 'target\bench-vdd'
    New-Item -ItemType Directory -Force -Path $out | Out-Null
}
$tmp = Join-Path $out ([guid]::NewGuid().ToString('N'))
$folders = @("c/Include/$kit/um/iddcx/1.2/","c/Include/wdf/umdf/$umdf/",
             "c/Lib/$kit/um/x64/iddcx/1.2/","c/Lib/wdf/umdf/x64/$umdf/")
$archive = [IO.Compression.ZipFile]::OpenRead((Resolve-Path -LiteralPath $WdkPackage).Path)
try {
    foreach ($entry in $archive.Entries) {
        $name = $entry.FullName
        if ($Catalog -and $name.StartsWith("c/bin/$kit/x86/") -and
            ($entry.Name -in @('Inf2Cat.exe','WindowsProtectedFiles.xml') -or
             $entry.Name -like 'Microsoft.UniversalStore.HardwareWorkflow.*.dll')) {
            [IO.Directory]::CreateDirectory($tmp) | Out-Null
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entry,(Join-Path $tmp $entry.Name))
            continue
        }
        if ($VerifyInf -and ($name.Replace('//','/') -eq "c/tools/$kit/x64/infverif.exe" -or
                             $name -eq "c/build/$kit/bin/x64/infverif.dll")) {
            [IO.Directory]::CreateDirectory($tmp) | Out-Null
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entry,(Join-Path $tmp $entry.Name))
            continue
        }
        $selected = $false
        foreach ($prefix in $folders) {
            if ($name.StartsWith($prefix,[StringComparison]::OrdinalIgnoreCase)) { $selected = $true }
        }
        if ($name -eq "c/Include/$kit/shared/bugcodes.h") { $selected = $true }
        if (-not $selected -or -not $entry.Name) {continue}
        $file = [IO.Path]::GetFullPath((Join-Path $tmp $name))
        if (-not $file.StartsWith("$tmp\",[StringComparison]::OrdinalIgnoreCase)) { throw 'Invalid archive path' }
        [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($file)) | Out-Null
        [IO.Compression.ZipFileExtensions]::ExtractToFile($entry,$file)
    }
} finally { $archive.Dispose() }

Push-Location $root
$savedFlags = $env:CARGO_ENCODED_RUSTFLAGS
try {
    $triple = 'x86_64-pc-windows-msvc'
    $target = Join-Path $root 'target\vdd-build'
    $env:CARGO_ENCODED_RUSTFLAGS = @("--remap-path-prefix=$env:USERPROFILE=/build","--remap-path-prefix=$root=/sunrise") -join [char]31
    $features = if ($Benchmark) { 'driver-allocator,bench' } else { 'driver-allocator' }
    cargo rustc --release --locked --target $triple --target-dir $target -p sunrise-media-engine --features $features --lib --crate-type staticlib
    if ($LASTEXITCODE) {throw 'Rust static library build failed'}
    $rust = Join-Path $target "$triple\release\sunrise_media_engine.lib"
    $src = Join-Path $root 'drivers\sunrise-vdd'
    $obj = Join-Path $tmp 'Driver.obj'
    $dll = Join-Path $tmp 'SunriseVdd.dll'
    $c = Join-Path $tmp 'c'
    $flags = @('/nologo','/std:c++17','/MD','/O2','/W3','/c','/guard:cf','/DUNICODE','/D_UNICODE',
               '/DUMDF_DRIVER=2','/DUMDF_VERSION_MAJOR=2',"/DUMDF_VERSION_MINOR=$umdfMinor","/DUMDF_MINIMUM_VERSION_REQUIRED=$umdfMinor",
               '/DIDDCX_VERSION_MAJOR=1','/DIDDCX_VERSION_MINOR=2','/D_WIN32_WINNT=0x0A00',
               "/I$c\Include\wdf\umdf\$umdf","/I$c\Include\$kit\um\iddcx\1.2","/I$c\Include\$kit\shared","/Fo$obj")
    if ($Benchmark) { $flags += '/DSUNRISE_BENCH' }
    cl.exe @flags "$src\Driver.cpp"
    if ($LASTEXITCODE) { throw 'WDK callback compilation failed' }
    $libs = @("$c\Lib\wdf\umdf\x64\$umdf\WdfDriverStubUm.lib","$c\Lib\$kit\um\x64\iddcx\1.2\IddCxStub.lib",
              'ntdll.lib','kernel32.lib','avrt.lib','userenv.lib','ws2_32.lib','dbghelp.lib','advapi32.lib','ole32.lib',
              'user32.lib','gdi32.lib','d3d11.lib','d3dcompiler.lib','dxgi.lib','cfgmgr32.lib','runtimeobject.lib','powrprof.lib','dwmapi.lib')
    $versionResource=& "$PSScriptRoot\build-version.ps1" -FileName SunriseVdd.dll -OutputDirectory $tmp
    link.exe /NOLOGO /DLL /MACHINE:X64 /SUBSYSTEM:WINDOWS /INCLUDE:FxDriverEntryUm /OPT:REF /OPT:ICF /GUARD:CF /DYNAMICBASE /NXCOMPAT "/OUT:$dll" $obj $rust $versionResource @libs
    if ($LASTEXITCODE) { throw 'UMDF link failed' }
    $exports = dumpbin.exe /nologo /exports $dll
    if ($LASTEXITCODE -or -not ($exports -match '\bFxDriverEntryUm\b')) {throw 'Missing UMDF entry point'}
    if ($VerifyInf) {
        Copy-Item -LiteralPath "$src\SunriseVdd.inf" -Destination $tmp
        & "$tmp\infverif.exe" /w "$tmp\SunriseVdd.inf"
        if ($LASTEXITCODE) { throw 'InfVerif /w failed' }
        Write-Output 'InfVerif /w passed'
    }
    Copy-Item -LiteralPath $dll -Destination $out -Force
    Copy-Item -LiteralPath "$src\SunriseVdd.inf" -Destination $out -Force
    if ($Catalog) {
        $stage=Join-Path $tmp 'package'
        New-Item -ItemType Directory -Path $stage | Out-Null
        Copy-Item -LiteralPath "$out\SunriseVdd.inf","$out\SunriseVdd.dll" -Destination $stage
        # VB covers Windows 10 2004 through 22H2. Check the Windows 11 branch too.
        & "$tmp\Inf2Cat.exe" "/driver:$stage" '/os:10_VB_X64,10_CO_X64,10_NI_X64,10_GE_X64' /uselocaltime
        if ($LASTEXITCODE -or !(Test-Path "$stage\SunriseVdd.cat")) {throw 'Inf2Cat failed'}
        Copy-Item -LiteralPath "$stage\SunriseVdd.cat" -Destination "$out\SunriseVdd.cat" -Force
    }
    Write-Output "Unsigned x64 UMDF build passed. FxDriverEntryUm present. DLL bytes $((Get-Item -LiteralPath $dll).Length)"
} finally {
    $env:CARGO_ENCODED_RUSTFLAGS = $savedFlags
    Pop-Location
    if (Test-Path -LiteralPath $tmp) { Remove-Item -LiteralPath $tmp -Recurse -Force }
}
