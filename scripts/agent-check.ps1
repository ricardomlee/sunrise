[CmdletBinding()]
param(
    [switch]$CaptureWindows,
    [switch]$NativeNvenc,
    [switch]$MoonlightSmoke,
    [ValidateSet("annex-b", "qsv", "native-nvenc")]
    [string]$VideoSource = "annex-b",
    [ValidateSet("", "dxgi", "wgc")]
    [string]$CaptureBackend = "",
    [string]$MoonlightPath = "C:\Program Files\Moonlight Game Streaming\Moonlight.exe"
)

$ErrorActionPreference = "Stop"

function Invoke-AgentStep {
    param(
        [string]$Name,
        [scriptblock]$Body
    )

    Write-Host "==> $Name"
    $started = Get-Date
    & $Body
    $elapsed = (Get-Date) - $started
    Write-Host ("<== {0} completed in {1:n1}s" -f $Name, $elapsed.TotalSeconds)
}

$repoRoot = Resolve-Path "$PSScriptRoot\.."
$repoRoot = $repoRoot.Path

Push-Location $repoRoot
try {
    Invoke-AgentStep "workspace tests" {
        cargo test --workspace
    }

    Invoke-AgentStep "daemon build" {
        cargo build -p sunrise-daemon
    }

    if ($CaptureWindows -or $VideoSource -eq "qsv") {
        Invoke-AgentStep "capture-windows build" {
            cargo build -p sunrise-daemon --features capture-windows --target-dir target\agent-capture
        }
    }

    if ($NativeNvenc -or $VideoSource -eq "native-nvenc") {
        Invoke-AgentStep "native-nvenc build" {
            cargo build -p sunrise-daemon --features native-nvenc --target-dir target\agent-nvenc
        }
    }

    if ($MoonlightSmoke) {
        $smokeArgs = @(
            "-ResetConfig",
            "-RunStream",
            "-VideoSource", $VideoSource,
            "-InspectVideoRtpDump",
            "-RequireVideoRtp",
            "-MoonlightPath", $MoonlightPath
        )

        if (![string]::IsNullOrWhiteSpace($CaptureBackend)) {
            $smokeArgs += @("-CaptureBackend", $CaptureBackend)
        }

        if ($VideoSource -eq "qsv" -or $VideoSource -eq "native-nvenc") {
            $smokeArgs += @(
                "-InspectH264Preflight",
                "-RequireH264Idr",
                "-RequireH264ParameterSets"
            )
        }

        Invoke-AgentStep "Moonlight smoke" {
            & "$repoRoot\scripts\moonlight-smoke.ps1" @smokeArgs
        }
    }
}
finally {
    Pop-Location
}
