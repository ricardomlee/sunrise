#Requires -Version 7.0
# Run once from the user's own RDP desktop before closing the RDP client.
# No task, web endpoint, saved credential or user-supplied session ID.
[CmdletBinding()]
param([switch]$CheckOnly, [switch]$Dialog)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (!$IsWindows) { throw 'Windows only.' }

function Get-SunriseReturnState {
    $session = (Get-Process -Id $PID).SessionId
    if (!$session -or ![Environment]::UserInteractive) { throw '请在自己的 Windows 桌面运行。' }
    $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    $shells = @(Get-CimInstance Win32_Process -Filter "Name='explorer.exe'")
    if ($shells.Count -eq 0 -or ($shells | Where-Object SessionId -ne $session)) {
        throw '检测到其他桌面或未找到当前桌面，未切换会话。'
    }
    foreach ($shell in $shells) {
        if ((Invoke-CimMethod -InputObject $shell -MethodName GetOwnerSid).Sid -ne $sid) {
            throw '桌面所有者与当前用户不符，未切换会话。'
        }
    }

    $listener = Get-NetTCPConnection -State Listen -LocalPort 48443 -ErrorAction SilentlyContinue
    $web = @($listener | Where-Object { $_ } | ForEach-Object { Get-Process -Id $_.OwningProcess } |
        Where-Object { $_.ProcessName -eq 'sunrise-web' -and $_.SessionId -eq $session })
    if ($web.Count -ne 1) { throw '当前会话中没有正在监听 48443 的 Sunrise 桌面服务。' }

    $adapters = @(Get-PnpDevice -Class Display -PresentOnly | Where-Object {
        $_.Status -eq 'OK' -and (Get-PnpDeviceProperty -InstanceId $_.InstanceId -KeyName DEVPKEY_Device_HardwareIds).Data -contains 'Root\SunriseVddBench'
    })
    if ($adapters.Count -ne 1) { throw '未找到唯一可用的 Sunrise VDD。' }
    $virtual = 0
    $remote = 0
    foreach ($monitor in Get-PnpDevice -Class Monitor -PresentOnly) {
        $parent = (Get-PnpDeviceProperty -InstanceId $monitor.InstanceId -KeyName DEVPKEY_Device_Parent).Data
        if ($parent -eq $adapters[0].InstanceId -and $monitor.Status -eq 'OK') { $virtual++ }
        elseif ($parent -like 'SWD\RemoteDisplayEnum\RdpIdd_IndirectDisplay&SessionId_*') { $remote++ }
        else { throw '发现其他显示器。为避免把桌面显示到现场屏幕，本次未切换。' }
    }
    if ($virtual -ne 1) { throw '未检测到可用的 Sunrise 虚拟屏。' }

    # Do not parse localized output from query session or rely on SESSIONNAME,
    # which a process can inherit from an earlier connection.
    $console = Get-ItemPropertyValue -LiteralPath 'HKLM:\SYSTEM\CurrentControlSet\Control\Terminal Server' -Name GlassSessionId
    if ($session -ne $console -and !$remote) { throw '请在 RDP 窗口仍连接时运行此工具。' }
    [pscustomobject]@{ Session = $session; OnConsole = ($session -eq $console); WebPid = $web[0].Id }
}

try {
    $state = Get-SunriseReturnState
    if ($CheckOnly) { $state; return }
    if ($state.OnConsole) {
        $message = '当前桌面已在 Sunrise VDD 上。可直接用浏览器连接。'
        if ($Dialog) {
            Add-Type -AssemblyName PresentationFramework
            [void][Windows.MessageBox]::Show($message, 'Sunrise')
        } else { Write-Output $message }
        return
    }
    # Ask Windows to transfer this interactive session only. The caller
    # cannot nominate a target user or supply a password through this script.
    $tool = Join-Path ([Environment]::SystemDirectory) 'tscon.exe'
    $transfer = Start-Process -FilePath $tool -WindowStyle Hidden -Verb RunAs -PassThru -Wait -ArgumentList @(
        [string]$state.Session, '/dest:console')
    if ($transfer.ExitCode -ne 0) { throw 'Windows 未完成切换，请在当前桌面确认权限后重试。' }
} catch {
    if (!$Dialog) { throw }
    Add-Type -AssemblyName PresentationFramework
    [void][Windows.MessageBox]::Show($_.Exception.Message, 'Sunrise')
    exit 1
}
