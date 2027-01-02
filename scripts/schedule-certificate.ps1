# Daily renewal with the same Windows identity that protected the token.
# This creates no stored task password and does not change execution policy.
[CmdletBinding()]
param([Parameter(Mandatory)][ValidatePattern('^[a-z0-9.-]+$')][string]$Domain)
$ErrorActionPreference = 'Stop'
if (!$IsWindows -or $Domain -notmatch '^[a-z0-9][a-z0-9.-]*\.[a-z]{2,}$' -or $Domain.Contains('..')) { throw 'Invalid DNS name or platform' }
$root = Join-Path $env:LOCALAPPDATA 'Sunrise\Certificates'
$destination = Join-Path $root 'renew-certificate.ps1'
if (!(Test-Path -LiteralPath (Join-Path $root "$Domain.xml"))) { throw 'Run configure-certificate.ps1 first' }
$program = Join-Path $env:ProgramFiles 'PowerShell\7\pwsh.exe'
if (!(Test-Path -LiteralPath $program)) { throw 'Install PowerShell 7.4 or later' }
$name = "Sunrise TLS - $Domain"
$user = [Security.Principal.WindowsIdentity]::GetCurrent().Name
$action = New-ScheduledTaskAction -Execute $program -WorkingDirectory $root -Argument (
    '-NoProfile -NonInteractive -WindowStyle Hidden -File "' + $destination + '" -Domain ' + $Domain)
$principal = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Limited
$trigger = New-ScheduledTaskTrigger -Daily -At '10:15'
$settings = New-ScheduledTaskSettingsSet -StartWhenAvailable -MultipleInstances IgnoreNew -ExecutionTimeLimit (New-TimeSpan -Minutes 20) -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 30)
$existing = Get-ScheduledTask -TaskPath '\' -TaskName $name -ErrorAction SilentlyContinue
if ($existing -and ($existing.Actions.Count -ne 1 -or $existing.Actions[0].Arguments -ne $action.Arguments -or
    $existing.Actions[0].Execute -ne $program -or $existing.Principal.RunLevel -ne 'Limited')) { throw 'Different task with same name' }
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'renew-certificate.ps1') -Destination $destination
if (!$existing) {
    Register-ScheduledTask -TaskName $name -Action $action -Principal $principal -Trigger $trigger -Settings $settings -Description 'Sunrise desktop HTTPS renewal using DNS-01' | Out-Null
}
Get-ScheduledTaskInfo -TaskName $name | Select-Object TaskName, NextRunTime
