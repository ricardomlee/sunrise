# GameStream compatibility experiment

This optional Moonlight interoperability project has a separate binary,
configuration, protocol and test path. The browser host does not use it.
See [Sunrise](../../README.en.md) and the [browser architecture](architecture.md)
for the product. Run commands from the workspace root.

## Build

```powershell
cargo test --locked -p sunrise-daemon
cargo build --locked -p sunrise-daemon
```

## Run

```powershell
cargo run -p sunrise-daemon
```

On first run, sunrise creates `sunrise.toml` in the current directory. To use another path:

```powershell
cargo run -p sunrise-daemon -- --config path\to\sunrise.toml
```

The daemon uses the following default listeners.

- HTTP: `0.0.0.0:47989`
- HTTPS: `0.0.0.0:47984`
- RTSP: `0.0.0.0:48010`

If Windows reports `os error 10048` on one of the GameStream ports but `netstat` and
`Get-NetTCPConnection` do not show an owner, bind sunrise to the LAN address that
Moonlight will connect to:

```powershell
$env:SUNRISE_BIND_IP = "192.168.2.123"
cargo run -p sunrise-daemon --features native-nvenc
```

This keeps the standard Moonlight ports while avoiding wildcard `0.0.0.0` bind
conflicts from hidden reservations or stale listeners.

## Test Locally

Open:

```text
http://127.0.0.1:47989/serverinfo
```

You should see XML with host identity and GameStream-like fields.

The local `/applist` example below uses `-k` for the daemon’s self-signed certificate on loopback.

```powershell
curl.exe -k https://127.0.0.1:47984/applist
```

The response describes one placeholder app.

- ID: `1`
- AppTitle: `Desktop`
- IsHdrSupported: `0`

## Stream diagnostics

Start with an Annex B H.264 file you already have, or generate one with
the [Windows capture commands](#windows-capture-smoke-test). Check that the
stream includes an IDR frame and the required SPS/PPS parameter sets.

```powershell
cargo run --locked -p sunrise-daemon -- h264-inspect --input target\capture-smoke\capture.h264 --require-idr --require-parameter-sets
```

For an optional local [Moonlight test](#test-with-moonlight), run the daemon
in a separate terminal. The following example uses the file above and records
video and control packets. Use a fresh directory for each run. Control dumps
contain session keys and input data. Keep all captures private.

```powershell
$env:SUNRISE_BIND_IP = "127.0.0.1"
$env:SUNRISE_VIDEO_SOURCE = "annex-b"
$env:SUNRISE_H264_PATH = "target\capture-smoke\capture.h264"
$env:SUNRISE_VIDEO_RTP_DUMP_DIR = "target\video-rtp-dumps\run-1"
$env:SUNRISE_CONTROL_DUMP_DIR = "target\control-dumps\run-1"
cargo run --locked -p sunrise-daemon -- --config target\sunrise-test.toml
```

Connect Moonlight to `127.0.0.1`, start Desktop and send a test input.
Stop the daemon and close that terminal to clear the session variables.
Inspect the recorded packets from the repository root.

```powershell
cargo run --locked -p sunrise-daemon -- video-rtp-inspect --dump-dir target\video-rtp-dumps\run-1 --require-complete-frame
cargo run --locked -p sunrise-daemon -- control-replay --dump-dir target\control-dumps\run-1 --require-input
```

## Windows Capture Smoke Test

Choose a non-sensitive desktop. Run capture only in the intended local session.
Use the number from `capture-list` when testing WGC.

```powershell
cargo run --locked -p sunrise-daemon --features capture-windows -- capture-list
cargo run --locked -p sunrise-daemon --features capture-windows -- capture-smoke --output target\capture-smoke\frame.bmp
cargo run --locked -p sunrise-daemon --features capture-windows -- capture-loop --frames 120
```

## Windows Audio Smoke Test

The first live audio path is available behind the `audio-windows` feature. It captures the default Windows render endpoint through WASAPI loopback, encodes 20 ms stereo frames with bundled libopus, then feeds the normal encrypted audio RTP packetizer during RTSP streaming:

```powershell
cargo run -p sunrise-daemon --features audio-windows -- audio-smoke --packets 50
```

For live Moonlight testing:

```powershell
$env:SUNRISE_AUDIO_SOURCE = "wasapi"
cargo run -p sunrise-daemon --features audio-windows
```

The current WASAPI path expects the default render endpoint mix format to be 48 kHz stereo float32 or int16. If the device uses a different sample rate or channel layout, sunrise logs the reason and falls back to synthetic Opus silence in RTSP until resampling/remixing is added.

If native D3D11 NVENC cannot use DXGI duplication on a virtual display, `SUNRISE_VIDEO_SOURCE=native-nvenc` will fall back to an FFmpeg `h264_nvenc` live source instead of falling back to a file source. To force the capture side through Windows Graphics Capture:

```powershell
$env:SUNRISE_VIDEO_SOURCE = "native-nvenc"
$env:SUNRISE_CAPTURE_BACKEND = "wgc"
cargo run -p sunrise-daemon --features native-nvenc
```

On headless systems, run `capture-list` first. If the virtual display is not the primary monitor, set `SUNRISE_CAPTURE_MONITOR` to that one-based monitor index. If the VDD is exposed through a non-NVIDIA adapter, DXGI capture may still work but zero-copy NVENC may need a later cross-adapter copy path.

## Test With Moonlight

1. Keep the daemon running if you started it for [stream diagnostics](#stream-diagnostics) or live capture. Otherwise start it from the repository root.

   ```powershell
   cargo run --locked -p sunrise-daemon
   ```

2. Use `127.0.0.1` for a local test or the Windows host's LAN address for a separate client.
3. In Moonlight, manually add that IP address.
4. Start pairing from Moonlight.
5. When sunrise prints a terminal prompt, type the PIN shown by Moonlight and press Enter.
6. Watch the sunrise logs for `/serverinfo`, `/pair`, and `/applist` requests.

The current pairing implementation is intentionally early-stage. It performs the PIN-derived AES challenge exchange and persists paired client certificates. Client certificate signature verification is still TODO.

## Current Limitations

- Client certificate signature verification is not implemented.
- `/launch` sets up a session for a single placeholder `Desktop` app. Video starts through the RTSP media path.
- RTP video is driven through the media framework. Native builds default to live D3D11 NVENC capture; file-backed H.264 is still available with `SUNRISE_VIDEO_SOURCE=annex-b`.
- Running the file source without `SUNRISE_H264_PATH` uses a tiny fallback placeholder and may show a black screen.
- Windows capture has a DXGI frame source plus smoke/loop tests.
- H.264 encode smoke can produce Annex B output from captured frames through ffmpeg, including `h264_qsv` for Intel hardware validation.
- RTSP video can explicitly use an FFmpeg-backed QSV live source with `SUNRISE_VIDEO_SOURCE=qsv`.
- Native D3D11 NVENC can register captured textures directly with NVENC and uses a GPU BGRA conversion pass for HDR/10-bit desktop frames. It still needs more testing on NVIDIA headless and virtual-display hosts.
- RTP audio is encrypted with the `/launch` RI key. The default source is still synthetic Opus silence unless `SUNRISE_AUDIO_SOURCE=wasapi` is selected with the `audio-windows` feature.
- ENet control accepts connections, stores `/launch` `rikey`/`rikeyid`, decrypts input packets, and injects keyboard events, relative mouse movement, and five mouse buttons through Windows `SendInput`. Absolute mouse movement, scrolling, text, touch, pen, controllers, required control replies, and outbound control encryption are not implemented. Windows UIPI can reject injection into a process running at a higher integrity level.
- Live video capture-to-RTSP exists through native NVENC or FFmpeg-backed hardware encoders, but it is still experimental on headless, virtual-display, and multi-adapter systems. Live audio capture currently requires a 48 kHz stereo default render endpoint and still needs resampling/remixing.
- The XML is plausible and easy to tweak, but may need field/value adjustments after testing against real Moonlight versions.
