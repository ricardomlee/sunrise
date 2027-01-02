#requires -Version 7.4
# The default path requires a trusted driver. Preview builds never consume a
# prebuilt driver or an existing test certificate from the build machine.
[CmdletBinding(DefaultParameterSetName='SignedDriver')]
param(
    [Parameter(ParameterSetName='SignedDriver')]
    [string]$VddPackage=(Join-Path $PSScriptRoot '..\target\signed-vdd'),
    [Parameter(Mandatory,ParameterSetName='Preview')][switch]$UnsignedPreview,
    [Parameter(ParameterSetName='Preview')][switch]$RestoreWdk
)
$ErrorActionPreference='Stop'
if(!$IsWindows -or [Runtime.InteropServices.RuntimeInformation]::ProcessArchitecture -ne 'X64'){
    throw 'Use PowerShell 7.4 x64 on Windows with the Rust MSVC toolchain.'
}
$root=Split-Path -Parent $PSScriptRoot
if($UnsignedPreview){
    & "$PSScriptRoot\build-native-vdd.ps1" -VerifyInf -Catalog -RestoreWdk:$RestoreWdk
    $driverInput=Join-Path $root 'target\native-vdd'
}else{
    $driverInput=(Resolve-Path -LiteralPath $VddPackage).Path
}
$signTool=Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin\10.0.26100.0\x64\signtool.exe'
if(!(Test-Path -LiteralPath $signTool)){throw 'Install the Windows SDK 10.0.26100 x64 signing tools.'}
Push-Location -LiteralPath $root
$previousTarget=$env:CARGO_TARGET_DIR
$previousFlags=$env:CARGO_ENCODED_RUSTFLAGS
$previousCFlags=$env:CFLAGS_x86_64_pc_windows_msvc
$previousCL=$env:CL
try {
    $env:CARGO_TARGET_DIR=Join-Path $root 'target\desktop'
    $flags=@('--cfg=web_sys_unstable_apis')
    if($env:CARGO_HOME){$flags+="--remap-path-prefix=$env:CARGO_HOME=/cargo"}
    if($env:RUSTUP_HOME){$flags+="--remap-path-prefix=$env:RUSTUP_HOME=/rustup"}
    $flags+="--remap-path-prefix=$env:USERPROFILE=/build"
    $flags+="--remap-path-prefix=$root=/sunrise"
    $env:CARGO_ENCODED_RUSTFLAGS=$flags -join [char]31
    # MSVC's __FILE__ also includes absolute paths from native dependencies.
    # CL handles a quoted profile path even when it contains spaces.
    $env:CFLAGS_x86_64_pc_windows_msvc="$previousCFlags /experimental:deterministic".Trim()
    $env:CL=("$previousCL " + '"/pathmap:' + $env:USERPROFILE + '=BUILD"').Trim()
    $inf=Join-Path $driverInput 'SunriseVdd.inf'
    if((Get-FileHash -LiteralPath $inf).Hash -ne (Get-FileHash -LiteralPath 'drivers\sunrise-vdd\SunriseVdd.inf').Hash){
        throw 'Use a signed copy of the exact Sunrise VDD build for this checkout.'
    }
    if((Get-Content -Raw -LiteralPath $inf) -notmatch '(?m)^DriverVer=\d+/\d+/\d+,(\d+\.\d+\.\d+\.\d+)\s*$'){
        throw 'Invalid INF version.'
    }
    $driverVersion=$Matches[1]
    $cat=Join-Path $driverInput 'SunriseVdd.cat'
    $sig=Get-AuthenticodeSignature -LiteralPath $cat
    if($UnsignedPreview){
        if($sig.Status -ne 'NotSigned'){throw 'Expected a fresh unsigned catalog.'}
        $suffix='-unsigned-preview'
    }else{
        if($sig.Status -ne 'Valid'){throw 'A trusted signed Sunrise VDD catalog is required.'}
        $suffix=if($sig.SignerCertificate.Subject -eq $sig.SignerCertificate.Issuer){'-local-test'}else{''}
    }
    & "$PSScriptRoot\build-web.ps1" -DesktopRelease
    $res=& "$PSScriptRoot\build-version.ps1" -FileName sunrise-vdd-setup.exe -OutputDirectory $env:CARGO_TARGET_DIR
    & cargo rustc --locked --release -p sunrise-media-engine --bin sunrise-vdd-setup -- -C "link-arg=$res"
    if($LASTEXITCODE){throw 'VDD setup build failed'}
    $setup=Join-Path $env:CARGO_TARGET_DIR 'release\sunrise-vdd-setup.exe'
    $exe=Join-Path $env:CARGO_TARGET_DIR 'release\sunrise-web.exe'
    $version=& $exe --version
    if($LASTEXITCODE -or $version -cnotmatch '^Sunrise (\d+\.\d+\.\d+) \(desktop\)$'){throw 'Expected a release desktop build'}
    $release=$Matches[1]
    $name="Sunrise-$release-windows-x64-vdd-$driverVersion$suffix"
    foreach($binary in $exe,$setup){
        if([Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($binary)).Contains($env:USERPROFILE,[StringComparison]::OrdinalIgnoreCase)){
            throw 'The release executable contains a local user directory.'
        }
    }
    $stage=Join-Path $env:CARGO_TARGET_DIR ("package-"+[guid]::NewGuid().ToString('N'))
    $scripts=Join-Path $stage 'scripts'
    New-Item -Path $scripts -ItemType Directory | Out-Null
    $driver=Join-Path $stage 'driver'
    New-Item -Path $driver -ItemType Directory | Out-Null
    foreach($file in 'SunriseVdd.inf','SunriseVdd.dll','SunriseVdd.cat'){
        Copy-Item -LiteralPath (Join-Path $driverInput $file) -Destination (Join-Path $driver $file)
    }
    if(!$UnsignedPreview){
        foreach($file in 'SunriseVdd.inf','SunriseVdd.dll'){
            & $signTool verify /q /pa /c (Join-Path $driver 'SunriseVdd.cat') (Join-Path $driver $file)
            if($LASTEXITCODE){throw "Invalid catalog membership for $file"}
        }
    }
    Copy-Item -LiteralPath $setup -Destination $driver
    Copy-Item -LiteralPath "$PSScriptRoot\Install-SunriseVdd.ps1" -Destination $stage
    Copy-Item -LiteralPath $exe -Destination $stage
    Copy-Item -LiteralPath "$PSScriptRoot\Start-Sunrise.ps1" -Destination $stage
    Copy-Item -LiteralPath 'docs\windows-package.md' -Destination (Join-Path $stage 'README.md')
    Copy-Item -LiteralPath 'LICENSE-MIT','LICENSE-APACHE','docs\code-signing.md' -Destination $stage
    if($UnsignedPreview){
        Copy-Item -LiteralPath 'docs\unsigned-preview.md' -Destination (Join-Path $stage 'UNSIGNED.md')
        foreach($file in "$driver\SunriseVdd.dll","$driver\sunrise-vdd-setup.exe","$stage\sunrise-web.exe"){
            $meta=[Diagnostics.FileVersionInfo]::GetVersionInfo($file)
            $expected=if($file.EndsWith('.dll')){$driverVersion}else{"$release.0"}
            if($meta.ProductName -cne 'Sunrise' -or $meta.ProductVersion -cne $release -or
               $meta.FileVersion -cne $expected -or $meta.OriginalFilename -cne (Split-Path $file -Leaf) -or
               (Get-AuthenticodeSignature -LiteralPath $file).Status -ne 'NotSigned'){
                throw "Unexpected metadata or signature for $file"
            }
        }
    }
    $helpers=@('configure-certificate','renew-certificate','schedule-certificate','pair-device','set-admin-password')
    foreach($tool in $helpers){
        $file="$tool.ps1"
        $source=Get-Content -LiteralPath (Join-Path $PSScriptRoot $file) -Raw
        if($tool -in 'pair-device','set-admin-password'){
            $old='..\target\release\sunrise-web.exe'
            if(!$source.Contains($old)){throw "Review package path in $file"}
            $source=$source.Replace($old,'..\sunrise-web.exe')
        }
        [IO.File]::WriteAllText((Join-Path $scripts $file),$source)
    }
    foreach($file in Get-ChildItem -LiteralPath $stage -Recurse -File -Filter '*.ps1'){
        $parseErrors=$null
        $null=[Management.Automation.Language.Parser]::ParseFile($file.FullName,[ref]$null,[ref]$parseErrors)
        if($parseErrors){throw "PowerShell syntax error in $($file.Name)"}
    }
    # Cargo reports license expressions from the locked manifests. Local package
    # paths, build dependencies and the test harness are not distributed.
    $tree=@('tree','--locked','--edges','normal','--prefix','none','--format','{p}  {l}')
    $native=& cargo @tree --target x86_64-pc-windows-msvc -p sunrise-web --features desktop-release
    if($LASTEXITCODE){throw 'Failed to list host dependencies'}
    if($native -match '^windows-capture '){throw 'Monitor test dependencies in desktop package'}
    $viewer=& cargo @tree --target wasm32-unknown-unknown -p sunrise-viewer
    if($LASTEXITCODE){throw 'Failed to list viewer dependencies'}
    $vdd=& cargo @tree --target x86_64-pc-windows-msvc -p sunrise-media-engine --features driver-allocator
    if($LASTEXITCODE){throw 'Failed to list VDD dependencies'}
    $native+$viewer+$vdd | Where-Object {$_ -notmatch '^sunrise-'} |
        ForEach-Object {$_ -replace ' \(\*\)$',''} | Sort-Object -Unique |
        Set-Content -LiteralPath (Join-Path $stage 'DEPENDENCIES.txt') -Encoding utf8NoBOM
    $index=foreach($file in Get-ChildItem -LiteralPath $stage -Recurse -File | Sort-Object FullName){
        $relative=[IO.Path]::GetRelativePath($stage,$file.FullName).Replace('\','/')
        "$((Get-FileHash -LiteralPath $file.FullName).Hash)  $relative"
    }
    $index | Set-Content -LiteralPath (Join-Path $stage 'SHA256SUMS') -Encoding ascii
    & (Join-Path $stage 'Start-Sunrise.ps1') -CheckOnly
    $output=Join-Path $root 'target\packages'
    New-Item -Path $output -ItemType Directory -Force | Out-Null
    $zip=Join-Path $output "$name.zip"
    $pending=Join-Path $env:CARGO_TARGET_DIR ("$name-"+[guid]::NewGuid().ToString('N')+'.zip')
    [IO.Compression.ZipFile]::CreateFromDirectory($stage,$pending)
    $verify=Join-Path $env:CARGO_TARGET_DIR ("verify package "+[guid]::NewGuid().ToString('N'))
    [IO.Compression.ZipFile]::ExtractToDirectory($pending,$verify)
    & (Join-Path $verify 'Start-Sunrise.ps1') -CheckOnly
    [IO.File]::Move($pending,$zip,$true)
    "$((Get-FileHash -LiteralPath $zip).Hash)  $name.zip" |
        Set-Content -LiteralPath "$zip.sha256" -Encoding ascii
    Write-Output $zip
} finally {
    $env:CARGO_TARGET_DIR=$previousTarget
    $env:CARGO_ENCODED_RUSTFLAGS=$previousFlags
    $env:CFLAGS_x86_64_pc_windows_msvc=$previousCFlags
    $env:CL=$previousCL
    Pop-Location
}
