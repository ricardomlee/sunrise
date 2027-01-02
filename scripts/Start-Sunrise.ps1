#requires -Version 7.3
# Start from an ordinary PowerShell window in an extracted desktop package.
[CmdletBinding(DefaultParameterSetName='Host')]
param(
    [Parameter(Mandatory,ParameterSetName='Host')]
    [ValidatePattern('^[a-z0-9][a-z0-9.-]*\.[a-z]{2,}$')][string]$Domain,
    [Parameter(Mandatory,ParameterSetName='Host')][ipaddress]$IPv6,
    [Parameter(ParameterSetName='Host')][switch]$ViewOnly,
    [Parameter(ParameterSetName='Host')][switch]$Gamepad,
    [Parameter(ParameterSetName='Host')][switch]$Audio,
    [Parameter(ParameterSetName='Host')][switch]$Tailscale,
    [switch]$AdminInput,
    [Parameter(Mandatory,ParameterSetName='Workers')][int]$WorkersFor,
    [Parameter(Mandatory,ParameterSetName='Workers')][long]$Started,
    [Parameter(Mandatory,ParameterSetName='Workers')][ValidatePattern('^[A-F0-9]{64}$')][string]$ExpectedHash,
    [Parameter(Mandatory,ParameterSetName='Check')][switch]$CheckOnly
)
$ErrorActionPreference='Stop'
if(!$IsWindows -or [Runtime.InteropServices.RuntimeInformation]::OSArchitecture -ne 'X64' -or
    [Runtime.InteropServices.RuntimeInformation]::ProcessArchitecture -ne 'X64' -or
    [Environment]::OSVersion.Version.Build -lt 19041){throw 'Use Windows 10 2004 (build 19041) or later, x64 OS and PowerShell.'}
$exe=(Resolve-Path -LiteralPath (Join-Path $PSScriptRoot 'sunrise-web.exe')).Path
$hash=(Get-FileHash -LiteralPath $exe).Hash
$admin=([Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if($CheckOnly){
    if(Test-Path -LiteralPath (Join-Path $PSScriptRoot 'UNSIGNED.md')){
        Write-Warning 'Unsigned preview. The manifest checks file integrity only. A separately installed Sunrise VDD is required.'
    }
    $files=@{}
    foreach($line in Get-Content -LiteralPath (Join-Path $PSScriptRoot 'SHA256SUMS')){
        if($line -cnotmatch '^([A-F0-9]{64})  ((?:(?:scripts|driver)/)?[A-Za-z0-9_][A-Za-z0-9_.-]*)$'){throw 'Malformed package index'}
        $name=$Matches[2]
        $expected=$Matches[1]
        if($files.ContainsKey($name)){throw 'Duplicate package entry'}
        $files[$name]=$expected
        if((Get-FileHash -LiteralPath (Join-Path $PSScriptRoot $name)).Hash -ne $expected){throw "Package file changed: $name"}
    }
    foreach($mandatory in 'sunrise-web.exe','Start-Sunrise.ps1','Install-SunriseVdd.ps1',
        'driver/SunriseVdd.inf','driver/SunriseVdd.dll','driver/SunriseVdd.cat','driver/sunrise-vdd-setup.exe'){
        if(!$files.ContainsKey($mandatory)){throw "Missing package entry: $mandatory"}
    }
    # Hosted Windows builders can run elevated. Check the manifest there
    # without launching a packaged binary from an administrator process.
    if($admin){Write-Output 'Manifest verified. Check the executable as an ordinary user.';return}
    $version=& $exe --version
    if($LASTEXITCODE -or $version -cnotmatch '^Sunrise \d+\.\d+\.\d+ \(desktop\)$'){throw 'Cannot start the desktop binary.'}
    Write-Output $version
    return
}
if($PSCmdlet.ParameterSetName -eq 'Workers'){
    if(!$admin -or $hash -ne $ExpectedHash){throw 'Invalid worker context or binary.'}
    $owner=Get-Process -Id $WorkersFor
    if($owner.Path -ne $exe -or $owner.StartTime.ToUniversalTime().Ticks -ne $Started -or
       $owner.SessionId -ne (Get-Process -Id $PID).SessionId){throw 'Desktop host changed.'}
    function Start-SunriseWorker([string]$Role,[string]$Channel) {
        $until=[datetime]::UtcNow.AddSeconds(30)
        $pipe="\\.\pipe\Sunrise-Desktop-$Channel-$WorkersFor"
        while($pipe -notin [IO.Directory]::EnumerateFiles('\\.\pipe\')){
            if($owner.HasExited -or [datetime]::UtcNow -gt $until){throw "Host did not open the $Channel channel."}
            Start-Sleep -Milliseconds 80
        }
        if($owner.HasExited -or (Get-FileHash -LiteralPath $exe).Hash -ne $ExpectedHash){throw 'Host changed.'}
        $arguments=@($Role, $WorkersFor)
        if($Channel -eq 'Input'){
            $file=Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'Sunrise-DesktopInput\admin.phc'
            if(!(Test-Path -LiteralPath $file -PathType Leaf)){throw 'Set the local Sunrise password before using -AdminInput.'}
            $arguments+=@('--password-file',('"{0}"' -f $file))
        }
        Start-Process -FilePath $exe -WindowStyle Hidden -PassThru -ArgumentList $arguments
    }
    $capture=Start-SunriseWorker '--desktop-worker' 'Capture'
    if($AdminInput){$inputWorker=Start-SunriseWorker '--desktop-input-worker' 'Input'}
    # Keep one elevated supervisor for the lifetime of the exact host.
    # Only capture is restartable. Never replay input grants or request UAC again.
    $backoff=65
    $uptime=[Diagnostics.Stopwatch]::StartNew()
    while(!$owner.HasExited){
        # Wake on capture exit. The timeout bounds checks of the two other owners.
        [void]$capture.WaitForExit(150)
        if($owner.HasExited){break}
        if($AdminInput -and $inputWorker.HasExited){throw 'Local input worker exited.'}
        if(!$capture.HasExited){continue}
        if($uptime.Elapsed.TotalSeconds -ge 10){$backoff=65}
        $capture.Dispose()
        if($owner.WaitForExit($backoff)){break}
        $capture=Start-SunriseWorker '--desktop-worker' 'Capture'
        $uptime.Restart()
        $backoff=[Math]::Min(5000,2*$backoff)
    }
    return
}
if($admin){throw 'Start Sunrise from a non-administrator PowerShell window.'}
if($ViewOnly -and ($AdminInput -or $Gamepad)){throw 'View-only mode does not accept input options.'}
if($IPv6.AddressFamily -ne 'InterNetworkV6' -or ($IPv6.GetAddressBytes()[0] -band 0xe0) -ne 0x20){throw 'Specify a local public IPv6 address.'}
if($Domain -cnotmatch '^[a-z0-9][a-z0-9.-]*\.[a-z]{2,}$' -or $Domain.Contains('..')){throw 'Use a lower-case hostname.'}
if(!(Test-Path -LiteralPath (Join-Path $env:LOCALAPPDATA "Sunrise\$Domain\tls.pem"))){throw 'Configure the TLS bundle first.'}
$info=[Diagnostics.ProcessStartInfo]::new($exe)
$info.UseShellExecute=$false
$info.CreateNoWindow=$true
foreach($key in @($info.Environment.Keys)){if($key -like 'SUNRISE_*'){[void]$info.Environment.Remove($key)}}
$info.Environment['SUNRISE_DOMAIN']=$Domain
$info.ArgumentList.Add('--ipv6-desktop')
$info.ArgumentList.Add($IPv6.ToString())
if(!$ViewOnly){$info.ArgumentList.Add('--allow-input')}
if($AdminInput){$info.ArgumentList.Add('--admin-input')}
if($Gamepad){$info.ArgumentList.Add('--gamepad')}
if($Audio){$info.ArgumentList.Add('--audio')}
if($Tailscale){$info.ArgumentList.Add('--tailscale')}
$web=[Diagnostics.Process]::Start($info)
try{
    $shell=Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'PowerShell\7\pwsh.exe'
    $arguments=@('-NoProfile','-NonInteractive','-File',('"{0}"' -f $PSCommandPath),'-WorkersFor',$web.Id,'-Started',$web.StartTime.ToUniversalTime().Ticks,'-ExpectedHash',$hash)
    if($AdminInput){$arguments+='-AdminInput'}
    $workers=Start-Process -FilePath $shell -WindowStyle Hidden -Verb RunAs -PassThru -ArgumentList $arguments
    Write-Host "Sunrise starting  https://${Domain}:48443/  (Ctrl+C to stop)"
    while(!$web.WaitForExit(500)){
        if($workers.HasExited){throw 'Check the local VDD, administrator password setup and worker approval.'}
    }
    if($web.ExitCode){throw 'Desktop host exited. Check the IPv6 address, TLS certificate and dedicated VDD.'}
} finally {
    if(!$web.HasExited){$web.Kill();[void]$web.WaitForExit(5000)}
    $web.Dispose()
}
