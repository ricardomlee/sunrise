#requires -Version 7.4
# Read-only unless the local operator explicitly selects -Install.
[CmdletBinding()]
param([switch]$Install)
$ErrorActionPreference='Stop'
if(!$IsWindows -or [Runtime.InteropServices.RuntimeInformation]::OSArchitecture -ne 'X64' -or
    [Runtime.InteropServices.RuntimeInformation]::ProcessArchitecture -ne 'X64' -or
    [Environment]::OSVersion.Version.Build -lt 19041){throw 'Use Windows 10 2004 (build 19041) or later, x64 OS and PowerShell.'}
$driver=Join-Path $PSScriptRoot driver
$index=Get-Content -LiteralPath (Join-Path $PSScriptRoot SHA256SUMS)
foreach($name in 'SunriseVdd.inf','SunriseVdd.dll','SunriseVdd.cat','sunrise-vdd-setup.exe'){
    $file=Join-Path $driver $name
    $entry="$((Get-FileHash -LiteralPath $file).Hash)  driver/$name"
    if($index -cnotcontains $entry -or (Get-Item -LiteralPath $file).LinkType){throw "Changed driver package: $name"}
}
$inf=Join-Path $driver 'SunriseVdd.inf'
$tool=Join-Path $driver 'sunrise-vdd-setup.exe'
if((Get-Content -Raw -LiteralPath $inf) -notmatch '(?m)^DriverVer=\d+/\d+/\d+,(\d+\.\d+\.\d+\.\d+)\s*$'){
    throw 'Invalid Sunrise VDD version'
}
$target=[version]$Matches[1]
$signature=Get-AuthenticodeSignature -LiteralPath (Join-Path $driver 'SunriseVdd.cat')
Write-Output "Sunrise VDD $target. Windows catalog signature: $($signature.Status)"
if($signature.Status -ne 'Valid'){
    Write-Warning 'No trusted driver signature. This package cannot install a VDD. Test mode alone does not sign a driver.'
    if($Install){throw 'Installation stopped before staging. Use a verified signed package.'}
}
if($signature.SignerCertificate){Write-Output "Publisher: $($signature.SignerCertificate.Subject)"}
& $tool --check
if($LASTEXITCODE){throw 'Could not verify existing root devices.'}
function Get-SunriseDevice {
    $devices=@(Get-PnpDevice | Where-Object HardwareID -Contains 'Root\SunriseVddBench')
    if($devices.Count -gt 1){throw 'Multiple Sunrise devices. Inspect Device Manager first.'}
    if(!$devices.Count){return}
    $device=$devices[0]
    if(!$device.Present -or $device.InstanceId -notlike 'ROOT\*'){throw 'Disconnected or unexpected Sunrise instance.'}
    $version=Get-PnpDeviceProperty -InstanceId $device.InstanceId -KeyName DEVPKEY_Device_DriverVersion
    [pscustomobject]@{Version=[version]$version.Data;Status=$device.Status}
}
$prior=Get-SunriseDevice
if($prior){
    Write-Output "Installed Sunrise VDD $($prior.Version) ($($prior.Status))"
    if($prior.Version -eq $target -and $prior.Status -eq 'OK'){Write-Output 'Already installed.';return}
    if($prior.Version -gt $target){throw 'A newer Sunrise VDD is installed. Downgrade refused.'}
}
if(!$Install){Write-Output 'Check only. No changes made.';return}
$principal=[Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
if(!$principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)){throw 'Run -Install locally in an elevated PowerShell.'}
if(Get-Process -Name sunrise-web -ErrorAction SilentlyContinue){throw 'Stop Sunrise before installing its display driver.'}
# Windows stages and validates the whole catalog before we register a root node.
& "$env:SystemRoot\System32\pnputil.exe" /add-driver $inf
if($LASTEXITCODE){throw "Driver staging failed ($LASTEXITCODE). No device was created."}
& $tool --bind-staged
if($LASTEXITCODE -eq 3010){Write-Warning 'Restart required. No restart was initiated.';return}
if($LASTEXITCODE){throw "Sunrise device installation failed ($LASTEXITCODE)"}
for($attempt=0;$attempt -lt 20;$attempt++){
    Start-Sleep -Milliseconds 500
    $current=Get-SunriseDevice
    if($current.Version -eq $target -and $current.Status -eq 'OK'){
        Write-Output "Sunrise VDD $target installed."
        return
    }
}
throw 'Sunrise VDD not ready. Check the device status or roll back the driver before starting Sunrise.'
