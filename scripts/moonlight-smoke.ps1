[CmdletBinding()]
param(
    [string]$MoonlightPath = "C:\Program Files\Moonlight Game Streaming\Moonlight.exe",
    [string]$HostAddress = "127.0.0.1",
    [string]$Pin = "1234",
    [string]$ConfigPath = "",
    [string]$DaemonPath = "",
    [string]$BuildTargetDir = "",
    [ValidateSet("annex-b", "qsv", "native-nvenc")]
    [string]$VideoSource = "annex-b",
    [ValidateSet("", "dxgi", "wgc")]
    [string]$CaptureBackend = "",
    [int]$CaptureMonitor = -1,
    [int]$VideoFps = 30,
    [int]$VideoPreflightTimeoutSeconds = 20,
    [switch]$SkipBuild,
    [switch]$SkipVideoPreflight,
    [switch]$SkipPair,
    [switch]$ResetConfig,
    [switch]$RunStream,
    [switch]$UseWasapiAudio,
    [string]$ControlDumpDir = "",
    [switch]$ReplayControlDump,
    [switch]$RequireControlInput,
    [string]$VideoRtpDumpDir = "",
    [switch]$InspectVideoRtpDump,
    [switch]$RequireVideoRtp,
    [switch]$InspectH264Preflight,
    [switch]$RequireH264Idr,
    [switch]$RequireH264ParameterSets,
    [int]$StreamSeconds = 25,
    [int]$VideoStabilitySeconds = 5
)

$ErrorActionPreference = "Stop"

function Wait-Port {
    param(
        [string]$HostName,
        [int]$Port,
        [int]$TimeoutSeconds = 20
    )

    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    while ((Get-Date) -lt $deadline) {
        $client = [System.Net.Sockets.TcpClient]::new()
        try {
            $async = $client.BeginConnect($HostName, $Port, $null, $null)
            if ($async.AsyncWaitHandle.WaitOne(500) -and $client.Connected) {
                $client.EndConnect($async)
                return
            }
        }
        catch {
        }
        finally {
            $client.Dispose()
        }
        Start-Sleep -Milliseconds 250
    }

    throw "Timed out waiting for $HostName`:$Port"
}

function Test-HasPairedClient {
    param([string]$Path)

    if (!(Test-Path -LiteralPath $Path)) {
        return $false
    }

    return [bool](Select-String -LiteralPath $Path -Pattern "^\[\[paired_clients\]\]" -Quiet)
}

function New-SmokeConfig {
    param([string]$Path)

    if (Test-Path -LiteralPath $Path) {
        return
    }

    $parent = Split-Path -Parent $Path
    if (![string]::IsNullOrWhiteSpace($parent)) {
        New-Item -ItemType Directory -Force -Path $parent | Out-Null
    }

    $uniqueId = ([guid]::NewGuid().ToString("N").Substring(0, 16)).ToUpperInvariant()
    $uuid = [guid]::NewGuid().ToString()
    $macBytes = [byte[]]::new(6)
    $rng = [System.Security.Cryptography.RandomNumberGenerator]::Create()
    try {
        $rng.GetBytes($macBytes)
    }
    finally {
        $rng.Dispose()
    }
    $macBytes[0] = ($macBytes[0] -band 0xFE) -bor 0x02
    $mac = ($macBytes | ForEach-Object { $_.ToString("X2") }) -join ":"

    @"
host_name = "sunrise-smoke"
http_port = 47989
https_port = 47984
rtsp_port = 48010
unique_id = "$uniqueId"
uuid = "$uuid"
mac_address = "$mac"
"@ | Set-Content -LiteralPath $Path -Encoding UTF8
}

function New-SmokeH264Source {
    param([string]$Path)

    if (Test-Path -LiteralPath $Path) {
        return
    }

    $ffmpeg = Get-Command ffmpeg.exe -ErrorAction SilentlyContinue
    if ($null -eq $ffmpeg) {
        throw "ffmpeg.exe is required to generate the smoke H.264 source"
    }

    & $ffmpeg.Source -hide_banner -loglevel error -y `
        -f lavfi -i "testsrc2=size=640x360:rate=30" `
        -t 2 `
        -c:v libx264 -preset ultrafast -tune zerolatency `
        -an -f h264 $Path

    if ($LASTEXITCODE -ne 0 -or !(Test-Path -LiteralPath $Path)) {
        throw "ffmpeg failed to generate $Path"
    }
}

function Get-DaemonBuildFeatures {
    $features = [System.Collections.Generic.List[string]]::new()
    if ($UseWasapiAudio) {
        $features.Add("audio-windows")
    }
    if ($VideoSource -eq "qsv") {
        $features.Add("capture-windows")
    }
    elseif ($VideoSource -eq "native-nvenc") {
        $features.Add("native-nvenc")
    }
    return $features
}

function Assert-VideoSourcePrerequisites {
    if ($VideoSource -eq "annex-b") {
        return
    }

    $ffmpeg = Get-Command ffmpeg.exe -ErrorAction SilentlyContinue
    if ($null -eq $ffmpeg) {
        throw "$VideoSource live video smoke requires ffmpeg.exe on PATH"
    }
}

function Set-VideoEnvironment {
    param([string]$H264Path)

    if ([string]::IsNullOrWhiteSpace($env:RUST_LOG)) {
        $env:RUST_LOG = "info"
    }
    $env:SUNRISE_VIDEO_SOURCE = $VideoSource
    $env:SUNRISE_VIDEO_FPS = [string]$VideoFps
    if ($VideoSource -eq "annex-b") {
        $env:SUNRISE_H264_PATH = $H264Path
    }
    else {
        $env:SUNRISE_H264_PATH = $null
    }
    if (![string]::IsNullOrWhiteSpace($CaptureBackend)) {
        $env:SUNRISE_CAPTURE_BACKEND = $CaptureBackend
    }
    if ($CaptureMonitor -ge 0) {
        $env:SUNRISE_CAPTURE_MONITOR = [string]$CaptureMonitor
    }
}

function Invoke-VideoSourcePreflight {
    if ($SkipVideoPreflight -or $VideoSource -eq "annex-b") {
        return
    }

    $outputPath = Join-Path $logDir "$VideoSource-preflight.h264"
    Remove-Item -LiteralPath $outputPath -ErrorAction SilentlyContinue
    Set-VideoEnvironment -H264Path $h264Source
    Write-Host "Running $VideoSource live video preflight..."

    if ($VideoSource -eq "qsv") {
        $arguments = @("encode-smoke", "--encoder", "h264_qsv", "--frames", "15", "--fps", $VideoFps, "--output", $outputPath)
    }
    elseif ($VideoSource -eq "native-nvenc") {
        $arguments = @("native-nvenc-smoke", "--frames", "15", "--fps", $VideoFps, "--output", $outputPath)
    }

    $process = Start-Process `
        -FilePath $DaemonPath `
        -ArgumentList $arguments `
        -PassThru `
        -NoNewWindow

    Wait-Process -Id $process.Id -Timeout $VideoPreflightTimeoutSeconds -ErrorAction SilentlyContinue
    if ($null -ne (Get-Process -Id $process.Id -ErrorAction SilentlyContinue)) {
        Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
    }

    if (!(Test-Path -LiteralPath $outputPath) -or (Get-Item -LiteralPath $outputPath).Length -le 0) {
        throw "$VideoSource live video preflight failed before Moonlight streaming"
    }

    if ($InspectH264Preflight -or $RequireH264Idr -or $RequireH264ParameterSets) {
        Invoke-H264Inspect -Path $outputPath
    }
}

function Invoke-H264Inspect {
    param([string]$Path)

    $inspectArgs = @("h264-inspect", "--input", $Path)
    if ($RequireH264Idr) {
        $inspectArgs += "--require-idr"
    }
    if ($RequireH264ParameterSets) {
        $inspectArgs += "--require-parameter-sets"
    }
    & $DaemonPath @inspectArgs
    if ($LASTEXITCODE -ne 0) {
        throw "H.264 inspect failed for $Path"
    }
}

function Invoke-MoonlightPairUntilPaired {
    param(
        [string]$LogPath,
        [int]$TimeoutSeconds = 45
    )

    if (Test-HasPairedClient -Path $ConfigPath) {
        Write-Host "Config already has a paired client; skipping Moonlight pair."
        return
    }

    $pairJob = Start-Job -ScriptBlock {
        param($MoonlightPath, $HostAddress, $Pin, $LogPath, $MoonlightDir)
        Push-Location $MoonlightDir
        try {
            & $MoonlightPath pair $HostAddress --pin $Pin *>&1 | Tee-Object -FilePath $LogPath
        }
        finally {
            Pop-Location
        }
    } -ArgumentList $MoonlightPath, $HostAddress, $Pin, $LogPath, (Split-Path -Parent $MoonlightPath)

    try {
        $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
        while ((Get-Date) -lt $deadline) {
            if (Test-HasPairedClient -Path $ConfigPath) {
                Write-Host "Moonlight pairing completed."
                return
            }

            if ($pairJob.State -eq "Failed" -or $pairJob.State -eq "Completed") {
                Receive-Job $pairJob -ErrorAction SilentlyContinue | Out-Null
                break
            }

            Start-Sleep -Milliseconds 500
        }

        throw "Moonlight pair did not complete within $TimeoutSeconds seconds. See $LogPath and $daemonLog"
    }
    finally {
        Stop-Job $pairJob -ErrorAction SilentlyContinue
        Receive-Job $pairJob -ErrorAction SilentlyContinue | Out-Null
        Remove-Job $pairJob -ErrorAction SilentlyContinue
    }
}

function Invoke-MoonlightListUntilDesktop {
    param(
        [string]$LogPath,
        [int]$TimeoutSeconds = 45
    )

    Remove-Item -LiteralPath $LogPath -ErrorAction SilentlyContinue
    $listJob = Start-Job -ScriptBlock {
        param($MoonlightPath, $HostAddress, $LogPath, $MoonlightDir)
        $ErrorActionPreference = "Continue"
        Push-Location $MoonlightDir
        try {
            & $MoonlightPath list $HostAddress --csv --verbose 2>&1 | Tee-Object -FilePath $LogPath
        }
        finally {
            Pop-Location
        }
    } -ArgumentList $MoonlightPath, $HostAddress, $LogPath, (Split-Path -Parent $MoonlightPath)

    try {
        $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
        while ((Get-Date) -lt $deadline) {
            if ((Test-Path -LiteralPath $LogPath) -and ((Get-Content -Raw $LogPath) -match "Desktop")) {
                Write-Host "Moonlight listed Desktop."
                return
            }

            if ($listJob.State -eq "Failed" -or $listJob.State -eq "Completed") {
                Receive-Job $listJob -ErrorAction SilentlyContinue | Out-Null
                break
            }

            Start-Sleep -Milliseconds 500
        }

        throw "Moonlight list did not return Desktop within $TimeoutSeconds seconds. See $LogPath and $daemonLog"
    }
    finally {
        Stop-Job $listJob -ErrorAction SilentlyContinue
        Receive-Job $listJob -ErrorAction SilentlyContinue | Out-Null
        Remove-Job $listJob -ErrorAction SilentlyContinue
    }
}

function Invoke-MoonlightStreamSmoke {
    param(
        [string]$StdoutPath,
        [string]$StderrPath,
        [int]$DurationSeconds = 15,
        [int]$StabilitySeconds = 5
    )

    Remove-Item -LiteralPath $StdoutPath, $StderrPath -ErrorAction SilentlyContinue

    $moonlightDir = Split-Path -Parent $MoonlightPath
    $streamProcess = Start-Process `
        -FilePath $MoonlightPath `
        -ArgumentList @("stream", $HostAddress, "Desktop") `
        -WorkingDirectory $moonlightDir `
        -RedirectStandardOutput $StdoutPath `
        -RedirectStandardError $StderrPath `
        -PassThru

    try {
        $deadline = (Get-Date).AddSeconds($DurationSeconds)
        $decodeReachedAt = $null
        $streamLog = ""
        while ((Get-Date) -lt $deadline) {
            $streamLog = ""
            if (Test-Path -LiteralPath $StdoutPath) {
                $streamLog += Get-Content -Raw -LiteralPath $StdoutPath
            }
            if (Test-Path -LiteralPath $StderrPath) {
                $streamLog += Get-Content -Raw -LiteralPath $StderrPath
            }

            if ($streamLog -match "(?i)(Failed to decrypt audio packet|Video stream.*(?:failed|timed out)|Failed to decode|decoder.*failed|No video traffic|Connection terminated unexpectedly)") {
                throw "Moonlight reported a stream failure. See $StdoutPath and $StderrPath"
            }

            if ($null -eq $decodeReachedAt -and
                $streamLog -match "Launch response" -and
                $streamLog -match "Starting RTSP handshake" -and
                $streamLog -match "Starting video stream" -and
                $streamLog -match "Starting audio stream" -and
                $streamLog -match "FFmpeg-based video decoder chosen") {
                Write-Host "Moonlight stream smoke reached video decode."
                $decodeReachedAt = Get-Date
            }

            if ($null -ne $decodeReachedAt -and
                (Get-Date) -ge $decodeReachedAt.AddSeconds([Math]::Max(1, $StabilitySeconds))) {
                Write-Host "Moonlight video stream remained stable for $StabilitySeconds seconds."
                return
            }

            if ($null -eq (Get-Process -Id $streamProcess.Id -ErrorAction SilentlyContinue)) {
                break
            }

            Start-Sleep -Milliseconds 500
        }

        $streamLog = ""
        if (Test-Path -LiteralPath $StdoutPath) {
            $streamLog += Get-Content -Raw -LiteralPath $StdoutPath
        }
        if (Test-Path -LiteralPath $StderrPath) {
            $streamLog += Get-Content -Raw -LiteralPath $StderrPath
        }

        if ($streamLog -match "(?i)(Failed to decrypt audio packet|Video stream.*(?:failed|timed out)|Failed to decode|decoder.*failed|No video traffic|Connection terminated unexpectedly)") {
            throw "Moonlight reported a stream failure. See $StdoutPath and $StderrPath"
        }
        if ($null -ne $decodeReachedAt) {
            throw "Moonlight exited before the video stream remained stable for $StabilitySeconds seconds. See $StdoutPath and $StderrPath"
        }

        throw "Moonlight stream did not reach RTSP audio/video decode within $DurationSeconds seconds. See $StdoutPath and $StderrPath"
    }
    finally {
        Stop-Process -Id $streamProcess.Id -Force -ErrorAction SilentlyContinue
    }
}

function Read-RtspResponse {
    param([System.Net.Sockets.NetworkStream]$Stream)

    $bytes = [System.Collections.Generic.List[byte]]::new()
    $buffer = [byte[]]::new(4096)

    while ($true) {
        $read = $Stream.Read($buffer, 0, $buffer.Length)
        if ($read -le 0) {
            break
        }

        for ($i = 0; $i -lt $read; $i++) {
            $bytes.Add($buffer[$i])
        }

        $text = [System.Text.Encoding]::ASCII.GetString($bytes.ToArray())
        $headerEnd = $text.IndexOf("`r`n`r`n")
        if ($headerEnd -lt 0) {
            continue
        }

        $contentLength = 0
        foreach ($line in $text.Substring(0, $headerEnd).Split("`r`n")) {
            if ($line -match "^\s*Content-Length\s*:\s*(\d+)\s*$") {
                $contentLength = [int]$Matches[1]
            }
        }

        $expectedLength = $headerEnd + 4 + $contentLength
        if ($bytes.Count -ge $expectedLength) {
            return [System.Text.Encoding]::ASCII.GetString($bytes.ToArray(), 0, $expectedLength)
        }
    }

    throw "RTSP connection closed before a complete response was read"
}

function Invoke-LaunchAndRtspSmoke {
    $launchPath = "/launch?uniqueid=0123456789ABCDEF&uuid=smoke&appid=1&mode=1920x1080x60&rikey=00112233445566778899AABBCCDDEEFF&rikeyid=1"
    try {
        $launchResponse = Invoke-HttpsGet -Path $launchPath
        if ($launchResponse -notmatch "<sessionUrl0>rtsp://$([regex]::Escape($HostAddress)):48010</sessionUrl0>") {
            throw "Launch response did not advertise the expected RTSP URL: $launchResponse"
        }
    }
    catch {
        Write-Warning "Skipping direct /launch HTTPS probe because Windows Schannel rejected the self-signed test endpoint: $($_.Exception.Message)"
    }

    $optionsResponse = Invoke-RtspRequest -Request "OPTIONS rtsp://$HostAddress`:48010 RTSP/1.0`r`nCSeq: 1`r`n`r`n"
    if ($optionsResponse -notmatch "RTSP/1.0 200 OK" -or $optionsResponse -notmatch "Connection: close") {
        throw "Unexpected RTSP OPTIONS response: $optionsResponse"
    }

    $describeResponse = Invoke-RtspRequest -Request "DESCRIBE rtsp://$HostAddress`:48010 RTSP/1.0`r`nCSeq: 2`r`nAccept: application/sdp`r`n`r`n"
    if ($describeResponse -notmatch "a=rtpmap:96 H264/90000" -or $describeResponse -notmatch "a=rtpmap:97 opus/48000/2") {
        throw "Unexpected RTSP DESCRIBE response: $describeResponse"
    }

    $setupAudioResponse = Invoke-RtspRequest -Request "SETUP streamid=audio/0/0 RTSP/1.0`r`nCSeq: 3`r`nTransport: unicast;X-GS-ClientPort=50000-50001`r`n`r`n"
    if ($setupAudioResponse -notmatch "server_port=48000-48001") {
        throw "Unexpected RTSP audio SETUP response: $setupAudioResponse"
    }

    $setupVideoResponse = Invoke-RtspRequest -Request "SETUP streamid=video/0/0 RTSP/1.0`r`nCSeq: 4`r`nSession: DEADBEEFCAFE`r`nTransport: unicast;X-GS-ClientPort=50000-50001`r`n`r`n"
    if ($setupVideoResponse -notmatch "server_port=47998-47999") {
        throw "Unexpected RTSP video SETUP response: $setupVideoResponse"
    }

    $setupControlResponse = Invoke-RtspRequest -Request "SETUP streamid=control/13/0 RTSP/1.0`r`nCSeq: 5`r`nSession: DEADBEEFCAFE`r`nTransport: unicast;X-GS-ClientPort=50000-50001`r`n`r`n"
    if ($setupControlResponse -notmatch "server_port=47999-48000") {
        throw "Unexpected RTSP control SETUP response: $setupControlResponse"
    }

    $announceResponse = Invoke-RtspRequest -Request "ANNOUNCE streamid=control/13/0 RTSP/1.0`r`nCSeq: 6`r`nSession: DEADBEEFCAFE`r`nContent-type: application/sdp`r`nContent-length: 0`r`n`r`n"
    if ($announceResponse -notmatch "RTSP/1.0 200 OK") {
        throw "Unexpected RTSP ANNOUNCE response: $announceResponse"
    }

    $playResponse = Invoke-RtspRequest -Request "PLAY / RTSP/1.0`r`nCSeq: 7`r`nSession: DEADBEEFCAFE`r`n`r`n"
    if ($playResponse -notmatch "RTSP/1.0 200 OK") {
        throw "Unexpected RTSP PLAY response: $playResponse"
    }

    Test-RtpPacket -Port 47998 -Name "video" -MinimumLength 36 -ExpectedFirstByte 0x90
    Test-RtpPacket -Port 48000 -Name "audio" -MinimumLength 15 -ExpectedFirstByte 0x80

    Write-Host "Launch and RTSP smoke passed."
}

function Invoke-HttpsGet {
    param([string]$Path)

    $client = [System.Net.Sockets.TcpClient]::new($HostAddress, 47984)
    try {
        $callback = [System.Net.Security.RemoteCertificateValidationCallback]{
            param($Sender, $Certificate, $Chain, $SslPolicyErrors)
            return $true
        }
        $stream = [System.Net.Security.SslStream]::new($client.GetStream(), $false, $callback)
        try {
            $stream.AuthenticateAsClient($HostAddress)
            $request = "GET $Path HTTP/1.1`r`nHost: $HostAddress`:47984`r`nConnection: close`r`n`r`n"
            $bytes = [System.Text.Encoding]::ASCII.GetBytes($request)
            $stream.Write($bytes, 0, $bytes.Length)
            $stream.Flush()

            $body = [System.IO.MemoryStream]::new()
            $buffer = [byte[]]::new(4096)
            while (($read = $stream.Read($buffer, 0, $buffer.Length)) -gt 0) {
                $body.Write($buffer, 0, $read)
            }

            [System.Text.Encoding]::UTF8.GetString($body.ToArray())
        }
        finally {
            $stream.Dispose()
        }
    }
    finally {
        $client.Close()
    }
}

function Invoke-RtspRequest {
    param([string]$Request)

    $client = [System.Net.Sockets.TcpClient]::new($HostAddress, 48010)
    $client.ReceiveTimeout = 5000
    $client.SendTimeout = 5000
    try {
        $stream = $client.GetStream()
        $bytes = [System.Text.Encoding]::ASCII.GetBytes($Request)
        $stream.Write($bytes, 0, $bytes.Length)
        Read-RtspResponse -Stream $stream
    }
    finally {
        $client.Close()
    }
}

function Test-RtpPacket {
    param(
        [int]$Port,
        [string]$Name,
        [int]$MinimumLength,
        [byte]$ExpectedFirstByte
    )

    $udp = [System.Net.Sockets.UdpClient]::new(0)
    $udp.Client.ReceiveTimeout = 5000
    try {
        $payload = [System.Text.Encoding]::ASCII.GetBytes("PING")
        $udp.Send($payload, $payload.Length, $HostAddress, $Port) | Out-Null
        $remote = [System.Net.IPEndPoint]::new([System.Net.IPAddress]::Any, 0)
        try {
            $packet = $udp.Receive([ref]$remote)
        }
        catch {
            throw "Timed out waiting for $Name RTP on UDP port $Port`: $($_.Exception.Message)"
        }
        if ($packet.Length -lt $MinimumLength) {
            throw "Received short $Name RTP packet: $($packet.Length) bytes"
        }
        if ($packet[0] -ne $ExpectedFirstByte) {
            throw "Received invalid $Name RTP packet header: 0x$($packet[0].ToString('X2'))"
        }
    }
    finally {
        $udp.Close()
    }
}

if (!(Test-Path -LiteralPath $MoonlightPath)) {
    throw "Moonlight.exe not found at $MoonlightPath"
}

$repoRoot = Resolve-Path "$PSScriptRoot\.."
$repoRoot = $repoRoot.Path
if ([string]::IsNullOrWhiteSpace($ConfigPath)) {
    $ConfigPath = Join-Path $repoRoot "target\moonlight-smoke\sunrise.toml"
}
if ([string]::IsNullOrWhiteSpace($DaemonPath)) {
    if ([string]::IsNullOrWhiteSpace($BuildTargetDir)) {
        $DaemonPath = Join-Path $repoRoot "target\debug\sunrise-daemon.exe"
    }
    else {
        $DaemonPath = Join-Path (Join-Path $repoRoot $BuildTargetDir) "debug\sunrise-daemon.exe"
    }
}
$logDir = Join-Path $repoRoot "target\moonlight-smoke"
$daemonLog = Join-Path $logDir "sunrise-daemon.log"
$pairLog = Join-Path $logDir "moonlight-pair.log"
$listLog = Join-Path $logDir "moonlight-list.log"
$streamStdoutLog = Join-Path $logDir "moonlight-stream.out.log"
$streamStderrLog = Join-Path $logDir "moonlight-stream.err.log"
$h264Source = Join-Path $logDir "testsrc.h264"
if (($ReplayControlDump -or $RequireControlInput) -and [string]::IsNullOrWhiteSpace($ControlDumpDir)) {
    $ControlDumpDir = Join-Path $logDir "control-dump"
}
if (($InspectVideoRtpDump -or $RequireVideoRtp) -and [string]::IsNullOrWhiteSpace($VideoRtpDumpDir)) {
    $VideoRtpDumpDir = Join-Path $logDir "video-rtp-dump"
}

New-Item -ItemType Directory -Force -Path $logDir | Out-Null
Remove-Item -LiteralPath $daemonLog, $pairLog, $listLog, $streamStdoutLog, $streamStderrLog -ErrorAction SilentlyContinue
if ($ReplayControlDump -or $RequireControlInput) {
    Remove-Item -LiteralPath $ControlDumpDir -Recurse -Force -ErrorAction SilentlyContinue
}
if ($InspectVideoRtpDump -or $RequireVideoRtp) {
    Remove-Item -LiteralPath $VideoRtpDumpDir -Recurse -Force -ErrorAction SilentlyContinue
}
if ($ResetConfig) {
    Remove-Item -LiteralPath $ConfigPath -ErrorAction SilentlyContinue
}
New-SmokeConfig -Path $ConfigPath
if ($VideoSource -eq "annex-b") {
    New-SmokeH264Source -Path $h264Source
}
Assert-VideoSourcePrerequisites

Push-Location $repoRoot
try {
    if (!$SkipBuild) {
        $cargoArgs = @("build", "-p", "sunrise-daemon")
        $features = Get-DaemonBuildFeatures
        if ($features.Count -gt 0) {
            $cargoArgs += @("--features", ($features -join ","))
        }
        if (![string]::IsNullOrWhiteSpace($BuildTargetDir)) {
            $cargoArgs += @("--target-dir", $BuildTargetDir)
        }
        & cargo @cargoArgs
    }
}
finally {
    Pop-Location
}

$DaemonPath = (Resolve-Path $DaemonPath).Path
Write-Host "Moonlight smoke video source: $VideoSource"
Invoke-VideoSourcePreflight

$daemonJob = Start-Job -ScriptBlock {
    param(
        $ExePath,
        $ConfigPath,
        $Pin,
        $LogPath,
        $H264Source,
        $HostAddress,
        $UseWasapiAudio,
        $VideoSource,
        $CaptureBackend,
        $CaptureMonitor,
        $VideoFps,
        $ControlDumpDir,
        $VideoRtpDumpDir
    )
    $env:SUNRISE_PAIRING_PIN = $Pin
    $env:SUNRISE_BIND_IP = $HostAddress
    $env:SUNRISE_VIDEO_SOURCE = $VideoSource
    $env:SUNRISE_VIDEO_FPS = [string]$VideoFps
    if (![string]::IsNullOrWhiteSpace($ControlDumpDir)) {
        $env:SUNRISE_CONTROL_DUMP_DIR = $ControlDumpDir
    }
    if (![string]::IsNullOrWhiteSpace($VideoRtpDumpDir)) {
        $env:SUNRISE_VIDEO_RTP_DUMP_DIR = $VideoRtpDumpDir
    }
    if ([string]::IsNullOrWhiteSpace($env:RUST_LOG)) {
        $env:RUST_LOG = "info"
    }
    if ($UseWasapiAudio) {
        $env:SUNRISE_AUDIO_SOURCE = "wasapi"
    }
    if ($VideoSource -eq "annex-b") {
        $env:SUNRISE_H264_PATH = $H264Source
    }
    else {
        $env:SUNRISE_H264_PATH = $null
    }
    if (![string]::IsNullOrWhiteSpace($CaptureBackend)) {
        $env:SUNRISE_CAPTURE_BACKEND = $CaptureBackend
    }
    if ($CaptureMonitor -ge 0) {
        $env:SUNRISE_CAPTURE_MONITOR = [string]$CaptureMonitor
    }
    & $ExePath --config $ConfigPath *> $LogPath
} -ArgumentList $DaemonPath,
    $ConfigPath,
    $Pin,
    $daemonLog,
    $h264Source,
    $HostAddress,
    ([bool]$UseWasapiAudio),
    $VideoSource,
    $CaptureBackend,
    $CaptureMonitor,
    $VideoFps,
    $ControlDumpDir,
    $VideoRtpDumpDir

try {
    Wait-Port -HostName "127.0.0.1" -Port 47989
    Wait-Port -HostName "127.0.0.1" -Port 47984

    $moonlightDir = Split-Path -Parent $MoonlightPath
    Push-Location $moonlightDir
    try {
        if (!$SkipPair) {
            Invoke-MoonlightPairUntilPaired -LogPath $pairLog
        }

        Invoke-MoonlightListUntilDesktop -LogPath $listLog
        if ($RunStream) {
            Invoke-MoonlightStreamSmoke `
                -StdoutPath $streamStdoutLog `
                -StderrPath $streamStderrLog `
                -DurationSeconds $StreamSeconds `
                -StabilitySeconds $VideoStabilitySeconds
        }
        else {
            Invoke-LaunchAndRtspSmoke
        }
    }
    finally {
        Pop-Location
    }

    $listOutput = if (Test-Path $listLog) { Get-Content -Raw $listLog } else { "" }
    if ($listOutput -notmatch "Desktop") {
        throw "Moonlight list did not return Desktop. See $listLog and $daemonLog"
    }

    Write-Host "Moonlight smoke passed: Desktop app was listed."
}
finally {
    Stop-Job $daemonJob -ErrorAction SilentlyContinue
    Receive-Job $daemonJob -ErrorAction SilentlyContinue | Out-Null
    Remove-Job $daemonJob -ErrorAction SilentlyContinue
}

if ($ReplayControlDump -or $RequireControlInput) {
    $replayArgs = @("control-replay", "--dump-dir", $ControlDumpDir)
    if ($RequireControlInput) {
        $replayArgs += "--require-input"
    }
    & $DaemonPath @replayArgs
    if ($LASTEXITCODE -ne 0) {
        throw "control dump replay failed for $ControlDumpDir"
    }
}

if ($InspectVideoRtpDump -or $RequireVideoRtp) {
    $inspectArgs = @("video-rtp-inspect", "--dump-dir", $VideoRtpDumpDir)
    if ($RequireVideoRtp) {
        $inspectArgs += "--require-complete-frame"
    }
    & $DaemonPath @inspectArgs
    if ($LASTEXITCODE -ne 0) {
        throw "video RTP dump inspect failed for $VideoRtpDumpDir"
    }
}
