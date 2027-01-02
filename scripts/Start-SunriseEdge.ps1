#Requires -Version 7.0
# Start one isolated viewer, or follow one existing Playwright game benchmark.
# Use a normal, non-elevated console. No flags or settings for other Edge instances.
[CmdletBinding(DefaultParameterSetName='Viewer',SupportsShouldProcess)]
param(
    [Parameter(ParameterSetName='Viewer')][switch]$LoopbackV6,
    [Parameter(ParameterSetName='Viewer')][Parameter(ParameterSetName='Tailnet')][switch]$Trial,
    [Parameter(Mandatory,ParameterSetName='Tailnet')]
    [ValidatePattern('\A[a-zA-Z0-9][a-zA-Z0-9-]{0,62}\.[a-zA-Z0-9][a-zA-Z0-9-]{0,62}\.ts\.net\z')]
    [string]$TailnetHost,
    [Parameter(Mandatory,ParameterSetName='Bench')][switch]$Benchmark,
    [ValidateRange(10,7200)][int]$Seconds = 600
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (!$IsWindows) { throw 'Windows only.' }
if (([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator)) { throw 'Run as a normal desktop user.' }
$session = (Get-Process -Id $PID).SessionId
$edgePath = Join-Path ${env:ProgramFiles(x86)} 'Microsoft\Edge\Application\msedge.exe'
if ($session -eq 0 -or !(Test-Path -LiteralPath $edgePath -PathType Leaf)) { throw 'Expected desktop Edge.' }

function Get-SunrisePinnedProcess {
    param($Record)
    $p = Get-Process -Id $Record.ProcessId
    $null = $p.Handle
    if ($p.HasExited -or $p.SessionId -ne $session -or $p.Path -ne $Record.ExecutablePath -or
        [math]::Abs(($p.StartTime - $Record.CreationDate).TotalMilliseconds) -gt 10) {
        throw 'Process identity changed.'
    }
    return $p
}

$web = $null
if ($Benchmark) {
    $hosts = @(Get-CimInstance Win32_Process -Filter "Name='sunrise-web.exe' AND SessionId=$session" |
        Where-Object { $_.CommandLine -match '\s--bench-iddcx-game(?:\s|$)' })
    if ($hosts.Count -ne 1) { throw 'Expected one split game host.' }
    $web = Get-SunrisePinnedProcess $hosts[0]
    $root = $hosts[0].ParentProcessId
    $parent = Get-CimInstance Win32_Process -Filter "ProcessId=$root"
    if ($parent.Name -ne 'python.exe' -or $parent.CommandLine -notmatch '\bweb-latency\.py\b' -or
        $parent.CommandLine -notmatch '\s--game(?:\s|$)' -or $parent.CommandLine -notmatch '\s--split(?:\s|$)') {
        throw 'Expected the Sunrise benchmark.'
    }
    $harness = Get-SunrisePinnedProcess $parent
    $nodes = @(Get-CimInstance Win32_Process -Filter "Name='node.exe' AND ParentProcessId=$root" |
        Where-Object { $_.CommandLine -match 'playwright' -and $_.CommandLine -match 'run-driver' })
    if ($nodes.Count -ne 1) { throw 'Expected one Playwright driver.' }
    $node = Get-SunrisePinnedProcess $nodes[0]
    $instances = @(Get-CimInstance Win32_Process -Filter "Name='msedge.exe' AND ParentProcessId=$($node.Id)" |
        Where-Object { $_.ExecutablePath -eq $edgePath -and $_.CommandLine -match ' --headless' -and
            $_.CommandLine -notmatch ' --type=' -and $_.CommandLine -match '--remote-debugging-pipe' -and
            $_.CommandLine -match 'playwright.*profile' })
    if ($instances.Count -ne 1) { throw 'No unique headless test instance.' }
    $edge = Get-SunrisePinnedProcess $instances[0]
    if ($web.StartTime -lt $harness.StartTime -or $node.StartTime -lt $harness.StartTime -or
        $edge.StartTime -lt $node.StartTime) { throw 'Unexpected process ancestry.' }
    if (!$PSCmdlet.ShouldProcess('Isolated benchmark Edge renderers', "Use High up to $Seconds seconds")) { return }
} else {
    $address = if ($LoopbackV6) { '[::1]' } else { '127.0.0.1' }
    $port = if ($Trial) { 18092 } else { 18091 }
    $origin = "http://$($address):$port/"
    if ($PSCmdlet.ParameterSetName -eq 'Tailnet') {
        $https = if ($Trial) { 8445 } else { 8444 }
        $origin = "https://$($TailnetHost):$https/"
    }
    if (!$PSCmdlet.ShouldProcess($origin, "Launch isolated Edge and use High for renderers up to $Seconds seconds")) { return }
    # Use a separate profile. Never pass the bearer secret on the command line.
    $profileDir = Join-Path ([IO.Path]::GetTempPath()) 'Sunrise-Edge-Viewer'
    $info = [Diagnostics.ProcessStartInfo]::new($edgePath)
    $info.UseShellExecute = $false
    foreach ($arg in @("--user-data-dir=$profileDir",'--inprivate','--no-first-run','--no-default-browser-check',"--app=$origin")) {
        $info.ArgumentList.Add($arg)
    }
    # Request both graphics capability probes at startup. Windows Chromium
    # can otherwise create a second GPU process two minutes into playback.
    $info.ArgumentList.Add('--collect-dawn-info-eagerly')
    $info.ArgumentList.Add('--no-delay-for-dx12-vulkan-info-collection')
    $edge = [Diagnostics.Process]::Start($info)
    $launched = $edge.StartTime
    if ($edge.WaitForExit(600)) {
        # Some installations relaunch Edge through a compatibility stub.
        # Only follow a direct child of the exact instance we just created.
        $roots = @(Get-CimInstance Win32_Process -Filter "Name='msedge.exe' AND ParentProcessId=$($edge.Id) AND SessionId=$session" |
            Where-Object {
                if ($_.ExecutablePath -ne $edgePath -or !$_.CommandLine) { return $false }
                $cmd = $_.CommandLine.Replace('"', '') + ' '
                $cmd -notmatch ' --type=' -and $cmd.Contains(" --user-data-dir=$profileDir ") -and
                    $cmd.Contains(" --app=$origin ") -and $cmd.Contains(' --inprivate ')
            })
        if ($roots.Count -ne 1) { throw 'No unique viewer. Close any prior Sunrise viewer and retry.' }
        $edge = Get-SunrisePinnedProcess $roots[0]
    }
    if ($edge.HasExited -or $edge.StartTime -lt $launched -or $edge.Path -ne $edgePath -or $edge.SessionId -ne $session) {
        throw 'Close the previous Sunrise viewer before starting another one.'
    }
}

# Pin handles until exit so PID reuse cannot redirect a write. No GPU, network,
# browser broker or other desktop processes. Rescan only on process churn.
$tracked = @{}
$previous = ''
$timer = [Diagnostics.Stopwatch]::StartNew()
try {
    while (!$edge.HasExited -and $timer.Elapsed.TotalSeconds -lt $Seconds -and (!$web -or !$web.HasExited)) {
        foreach ($id in @($tracked.Keys)) {
            if ($tracked[$id].Process.HasExited) {
                $tracked[$id].Process.Dispose()
                $tracked.Remove($id)
            }
        }
        $ids = @(Get-Process -Name msedge -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Id)
        $current = ($ids | Sort-Object) -join ','
        if ($current -ne $previous) {
            $previous = $current
            $children = @(Get-CimInstance Win32_Process -Filter "Name='msedge.exe' AND ParentProcessId=$($edge.Id) AND SessionId=$session" |
                Where-Object {
                    $_.ExecutablePath -eq $edgePath -and $_.CommandLine -match ' --type=renderer(?:\s|$)' -and
                        $_.CommandLine -notmatch ' --extension-process(?:\s|$)'
                })
            if ($children.Count -gt 4) { throw 'Too many renderers for a dedicated viewer.' }
            foreach ($child in $children) {
                $id = [int]$child.ProcessId
                if ($tracked.ContainsKey($id)) { continue }
                try { $p = Get-SunrisePinnedProcess $child } catch { $previous = ''; continue }
                if ($edge.HasExited -or $p.StartTime -lt $edge.StartTime) { throw 'Edge identity changed.' }
                $old = $p.PriorityClass
                if ($old -notin @('Normal','AboveNormal')) { $p.Dispose(); continue }
                $tracked[$id] = @{ Process=$p; Original=$old }
                $p.PriorityClass = [System.Diagnostics.ProcessPriorityClass]::High
                $p.Refresh()
                Write-Output "Renderer priority $old -> $($p.PriorityClass)"
            }
        }
        if ($edge.WaitForExit(750)) { break }
    }
} finally {
    foreach ($t in $tracked.Values) {
        try {
            if (!$t.Process.HasExited) {
                $t.Process.Refresh()
                if ($t.Process.PriorityClass -eq 'High') {
                    $t.Process.PriorityClass = $t.Original
                    Write-Output "Restored $($t.Original)"
                }
            }
        } catch { Write-Warning 'Check the isolated viewer priority.' }
        $t.Process.Dispose()
    }
}
