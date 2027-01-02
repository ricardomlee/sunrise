# Agent Runbook

The primary product is a Windows host and a browser player. Start with the Rust workspace and browser checks. The later Moonlight sections apply only to the optional compatibility daemon.

## Mission

Sunrise streams from its native virtual display through NVENC and WebRTC to the Rust/WASM viewer. Keep the ordinary network process separate from local capture and administrator input. Use the [Web guide](web.md) for current host modes and the [desktop package guide](windows-package.md) for the Windows preview.

Agent-facing priorities:

- Make every protocol stage testable in isolation.
- Prefer artifacts that can be replayed or inspected offline.
- Preserve clear failure boundaries.
- Keep default commands safe and repeatable.

## First Commands

Run these from the repository root:

```powershell
cargo test --workspace --locked
.\scripts\build-web.ps1
cargo test --locked --release -p sunrise-web --features desktop-release
```

For a signed driver use `.\scripts\package-web.ps1 -VddPackage $signedDriverDir`. The separate `-UnsignedPreview -RestoreWdk` path builds the driver from source for review in a VS x64 Developer PowerShell. Exclude signing credentials, standalone certificates, diagnostic tools, fixtures and local configuration. Package checks never install a device. See [signing and verification](signpath.md).

## Optional compatibility daemon

Current note: the default daemon build may emit dead-code warnings for audio types that are only used when `audio-windows` is enabled. Treat those as known noise unless the warning set changes.

For the usual agent health check:

```powershell
.\scripts\agent-check.ps1
```

For Windows capture/QSV work:

```powershell
.\scripts\agent-check.ps1 -CaptureWindows
```

For real Moonlight smoke when Moonlight is installed:

```powershell
.\scripts\agent-check.ps1 -MoonlightSmoke
```

For QSV live video:

```powershell
.\scripts\agent-check.ps1 -CaptureWindows -MoonlightSmoke -VideoSource qsv -CaptureBackend wgc
```

## Artifact Map

All generated test artifacts should stay under `target/`.

- `target\moonlight-smoke\sunrise.toml`: isolated smoke config and persisted pairing state.
- `target\moonlight-smoke\sunrise-daemon.log`: daemon log from the smoke script.
- `target\moonlight-smoke\moonlight-*.log`: Moonlight CLI output.
- `target\moonlight-smoke\testsrc.h264`: generated Annex B test video.
- `target\moonlight-smoke\qsv-preflight.h264`: short QSV preflight encode.
- `target\moonlight-smoke\video-rtp-dump`: raw video RTP packets from live streaming.
- `target\moonlight-smoke\control-dump`: encrypted ENet control packets plus session key metadata.
- `target\capture-smoke`: capture, encode, and screenshot smoke outputs.

Do not commit these artifacts.

## Boundary Checks

Use the smallest failing boundary first.

### 1. Config and Protocol XML

```powershell
cargo test -p sunrise-config
cargo test -p sunrise-protocol
cargo run -p sunrise-daemon
```

Then open:

```text
http://127.0.0.1:47989/serverinfo
```

If this fails, stay in config, identity, HTTP routing, or XML generation.

### 2. Pairing and App List

```powershell
.\scripts\moonlight-smoke.ps1 -ResetConfig
```

Expected result:

```text
Moonlight pairing completed.
Moonlight listed Desktop.
Moonlight smoke passed: Desktop app was listed.
```

If this fails, inspect:

- `target\moonlight-smoke\sunrise-daemon.log`
- `target\moonlight-smoke\moonlight-pair.log`
- `target\moonlight-smoke\moonlight-list.log`

### 3. RTSP and Synthetic/File Video

```powershell
.\scripts\moonlight-smoke.ps1 -ResetConfig -RunStream -InspectVideoRtpDump -RequireVideoRtp
```

Expected result includes:

```text
Moonlight stream smoke reached video decode.
video RTP inspect: packets=... frames=... complete_frames=... sequence_gaps=0 failures=0
```

If Moonlight reaches decode but RTP inspect has zero packets, check whether the video sender stopped in the daemon log.

### 4. H.264 Encoder Output

Inspect any Annex B H.264 output directly:

```powershell
cargo run -p sunrise-daemon -- h264-inspect --input target\moonlight-smoke\qsv-preflight.h264 --require-idr --require-parameter-sets
```

Good output has at least one IDR frame and SPS/PPS available by the first IDR frame.

If this fails, focus on encoder arguments, pixel format conversion, or hardware encoder availability before touching RTSP/RTP.

### 5. Video RTP Packetization

Inspect captured video RTP packets:

```powershell
cargo run -p sunrise-daemon -- video-rtp-inspect --dump-dir target\moonlight-smoke\video-rtp-dump --require-complete-frame
```

If `sequence_gaps` is nonzero, focus on packet send ordering or UDP send failure.

If `complete_frames` is zero, focus on `VideoPacketizer`, frame splitting, or dump capture.

### 6. ENet Control and Input

Capture and replay control traffic:

```powershell
.\scripts\moonlight-smoke.ps1 -ResetConfig -RunStream -ReplayControlDump
cargo run -p sunrise-daemon -- control-replay --dump-dir target\moonlight-smoke\control-dump
```

To require observed keyboard/mouse input:

```powershell
.\scripts\moonlight-smoke.ps1 -ResetConfig -RunStream -ReplayControlDump -RequireControlInput
```

If replay decrypts packets but no input appears, focus on control payload parsing.

If input parses but does not affect Windows, focus on `input.rs`, `SendInput`, process integrity, and focus/UIPI.

## Troubleshooting Map

`os error 10048` when binding ports:

- Another process or hidden reservation owns a port.
- Try `SUNRISE_BIND_IP=<LAN IP>` instead of wildcard bind.

Pairing succeeds but app list is empty:

- Check HTTPS `/applist`, persisted paired client, and Moonlight certificate cache.

RTSP handshake spins:

- Check `/launch` response.
- Check RTSP `OPTIONS/DESCRIBE/SETUP/ANNOUNCE/PLAY` in daemon log.
- Run the smoke script without `-RunStream` to isolate direct RTSP probes.

Moonlight reaches decode but screen is black:

- Run `h264-inspect` on the source/preflight H.264.
- Run `video-rtp-inspect` on dumped RTP packets.
- If both pass, inspect Moonlight logs and codec/profile compatibility.

QSV live source times out:

- Re-run with `-InspectH264Preflight -RequireH264Idr -RequireH264ParameterSets`.
- Inspect daemon log for the live FFmpeg stderr tail.
- Try `-CaptureBackend wgc`, then `dxgi`.

DXGI capture fails on headless/virtual display:

- Run `capture-list`.
- Try `SUNRISE_CAPTURE_BACKEND=wgc`.
- Confirm the virtual display is active and has a one-based monitor index.

Audio decrypt errors:

- Confirm `/launch` RI key is stored before audio starts.
- Synthetic Opus silence should work without WASAPI.
- WASAPI currently expects 48 kHz stereo float32 or int16.

## Development Rules

- Add tests around parsers and packet builders before changing protocol bytes.
- Keep feature-gated Windows code buildable with its feature enabled.
- For live video work, verify at least one of:
  - `h264-inspect`
  - `video-rtp-inspect`
  - real Moonlight smoke
- For control/input work, verify at least one of:
  - `control-replay`
  - unit tests for payload parsing
  - real Moonlight smoke with `-RequireControlInput`
- Prefer adding inspect/replay tooling over asking a human for subjective visual confirmation.

## Useful Commands

```powershell
cargo test --workspace
cargo build -p sunrise-daemon --features capture-windows --target-dir target\agent-capture
cargo build -p sunrise-daemon --features native-nvenc --target-dir target\agent-nvenc

cargo run -p sunrise-daemon --features capture-windows -- capture-list
cargo run -p sunrise-daemon --features capture-windows -- qsv-smoke --frames 120 --fps 30 --output target\capture-smoke\qsv.h264
cargo run -p sunrise-daemon -- h264-inspect --input target\capture-smoke\qsv.h264 --require-idr --require-parameter-sets

.\scripts\moonlight-smoke.ps1 -ResetConfig -RunStream -InspectVideoRtpDump -RequireVideoRtp
.\scripts\moonlight-smoke.ps1 -ResetConfig -RunStream -ReplayControlDump -RequireControlInput
```

## What Makes sunrise Agent-Friendly

The goal is not just "works on my machine." The goal is "an agent can locate the broken boundary quickly."

Good future improvements:

- One-command diagnostic bundle with logs, command output, summaries, and environment metadata.
- Machine-readable JSON output for `h264-inspect`, `video-rtp-inspect`, and `control-replay`.
- Stable Moonlight smoke result schema.
- Per-session correlation IDs across HTTP, HTTPS, RTSP, RTP, and ENet logs.
- More preflight checks for Windows display, encoder, audio endpoint, and port availability.
