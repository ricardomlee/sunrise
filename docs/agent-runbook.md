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

Run the compatibility checks directly with Cargo. Build the optional capture
features only when working on those paths.

```powershell
cargo test --locked -p sunrise-daemon
cargo build --locked -p sunrise-daemon
cargo build --locked -p sunrise-daemon --features capture-windows
cargo build --locked -p sunrise-daemon --features native-nvenc
```

Keep configuration, captures and packet dumps in `target/`. Control dumps
include session keys and input data. Never commit or share them. The
[GameStream guide](gamestream.md#stream-diagnostics) shows how to record
a local session and inspect it with the Rust CLI.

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

For [a Moonlight client](gamestream.md#test-with-moonlight), check the daemon
log for `/serverinfo`, `/pair` and `/applist`. Confirm that the client lists
the Desktop app before trying to start a stream.

### 3. RTSP and File Video

Use a [known H.264 file](gamestream.md#stream-diagnostics) to separate
encoder failures from transport issues. Check the daemon log for the
launch request, RTSP handshake and first UDP ping. Confirm video decode
on the client and inspect the recorded RTP packets if playback stalls.

### 4. H.264 Encoder Output

Inspect the output of [encode-smoke](gamestream.md#windows-capture-smoke-test).

```powershell
cargo run --locked -p sunrise-daemon -- h264-inspect --input target\capture-smoke\capture.h264 --require-idr --require-parameter-sets
```

Good output has at least one IDR frame and SPS/PPS available by the first IDR frame.

If this fails, focus on encoder arguments, pixel format conversion, or hardware encoder availability before touching RTSP/RTP.

### 5. Video RTP Packetization

Inspect the video dump from the local session.

```powershell
cargo run --locked -p sunrise-daemon -- video-rtp-inspect --dump-dir target\video-rtp-dumps\run-1 --require-complete-frame
```

If `sequence_gaps` is nonzero, focus on packet send ordering or UDP send failure.

If `complete_frames` is zero, focus on `VideoPacketizer`, frame splitting, or dump capture.

### 6. ENet Control and Input

Check the control dump for keyboard or mouse input.

```powershell
cargo run --locked -p sunrise-daemon -- control-replay --dump-dir target\control-dumps\run-1 --require-input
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
- Compare with a file source to isolate live capture and encoding.

Moonlight reaches decode but screen is black:

- Run `h264-inspect` on the source/preflight H.264.
- Run `video-rtp-inspect` on dumped RTP packets.
- If both pass, inspect Moonlight logs and codec/profile compatibility.

QSV live source times out:

- Check the output of `qsv-smoke` with `h264-inspect`.
- Inspect the daemon log for the live FFmpeg stderr tail.
- Try `SUNRISE_CAPTURE_BACKEND=wgc`, then `dxgi`.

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
  - a live Moonlight session
- For control/input work, verify at least one of:
  - `control-replay`
  - unit tests for payload parsing
  - a live Moonlight capture followed by `control-replay --require-input`
- Prefer adding inspect/replay tooling over asking a human for subjective visual confirmation.

See [Windows capture checks](gamestream.md#windows-capture-smoke-test) for
`capture-list`, `qsv-smoke` and `native-nvenc-smoke` commands.

## What Makes sunrise Agent-Friendly

The goal is not just "works on my machine." The goal is "an agent can locate the broken boundary quickly."

Good future improvements:

- One-command diagnostic bundle with logs, command output, summaries, and environment metadata.
- Machine-readable JSON output for `h264-inspect`, `video-rtp-inspect`, and `control-replay`.
- Per-session correlation IDs across HTTP, HTTPS, RTSP, RTP, and ENet logs.
- More preflight checks for Windows display, encoder, audio endpoint, and port availability.
