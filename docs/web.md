# Sunrise Web preview

The read-only Web host runs independently of the GameStream daemon. It needs an
interactive desktop in the intended Windows session. It never switches sessions,
installs a driver, enables a firewall rule, or opens keyboard or microphone input.

## Build on Windows x64

Use recent stable Rust (tested with 1.92.0) and Visual Studio C++ build tools.
Run from the repo root so Cargo picks up the WebCodecs bindings in .cargo/config.toml.

```powershell
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.105 --locked
.\scripts\build-web.ps1
.\target\release\sunrise-web.exe
```

The last command runs on loopback. For a laptop on the same tailnet, stop the
local instance first, then run the following command on the host.

```powershell
.\target\release\sunrise-web.exe --tailscale
```

Open the full private URL printed on the host in Chrome or Edge. The fragment
is a per-process bearer secret. Keep it private, including in screen recordings
and terminal transcripts. Refreshing a tab needs the full link again. Ctrl+C stops
the host, invalidates the link and closes its foreground Tailscale Serve child.

The HTTP listener stays on 127.0.0.1:18091. Remote mode uses the Tailscale CLI
under Program Files, requires a running tailnet with HTTPS enabled, and reserves
a temporary Serve listener on 8444. It rejects existing 8444 handlers. Never reset
the existing Serve configuration. WebRTC tries UDP 48124 on the selected IP. On an address-in-use error, the OS
chooses a free UDP port on that same IP and the SDP answer advertises it.
If ICE fails or the browser cannot render a first frame, the viewer switches to
same-origin HTTP streaming and a native WebCodecs decoder. Neither path uses a relay
configured by this app. Tailnet routing and access policy remain under Tailscale.

## Recovering during playback

A live WebRTC stream switches to the same-origin WebCodecs path if the peer closes
or fails, or if the visible tab stops presenting new frames for 4.5 seconds.
The viewer samples playback every 750 ms. A hidden tab gets a fresh observation
window when it returns to the foreground.

Once a picture has appeared, a broken HTTP stream can retry twice during the
same viewing session, after delays of 1 and 2.5 seconds. A stalled live HTTP
reader is aborted after eight seconds without progress. A manual stop, leaving
the page, a rejected connection code or a disconnected Windows desktop ends
automatic recovery. No tokens are persisted.

For a direct comparison, disconnect using the page, enable **直接使用网页通道（WebCodecs）**
and reconnect. This skips the WebRTC offer. The setting only applies to the
current page. The footer reports the transport actually displaying the picture.

## Reconnecting from a laptop

For browser-only viewing, start the host in your signed-in local Windows desktop.
Keep that desktop active. Closing an RDP client can leave the host in a disconnected
session even while the web page is still reachable. A virtual monitor alone does
not reconnect that session. If you recognize the offline-session message, restore
the same desktop with your Windows account. Return to the original browser tab
and choose **重新连接**. A restart generates a new private link. The viewer
cannot sign in, unlock the PC or switch sessions. Keep physical access to the
active desktop private.

## Capture

The default Windows release uses DXGI and native D3D11 NVENC. The default rate is
30 fps. The first DXGI frame gets 750 ms. If the monitor is idle, one WGC frame
from the same monitor can initialize the NVENC texture. Following frames use
DXGI with a short wait, reusing the previous texture on timeout. This can
produce 30 encoded frames per second even if the screen contents are static. Optional variables include SUNRISE_CAPTURE_MONITOR (one-based) and
SUNRISE_VIDEO_FPS. An RDP session can expose a different desktop. If DXGI cannot
capture your selected display, stop the host and use the optional WGC path with
an existing trusted FFmpeg build that supports h264_nvenc.

```powershell
$env:SUNRISE_VIDEO_SOURCE = 'ffmpeg-nvenc'
$env:SUNRISE_CAPTURE_BACKEND = 'wgc'
$env:SUNRISE_FFMPEG = (Get-Command ffmpeg.exe -CommandType Application).Source
.\target\release\sunrise-web.exe --tailscale
```

## Repeatable tests

For the offline browser test, supply Python Playwright, local Chrome and FFmpeg
with libx264. The script uses only a moving test pattern and keeps artifacts under
target/web-smoke. It checks authorization, a changing image, exclusive viewing,
fullscreen, stop, an immediate reconnect with a delayed stop, a late session id
and simulated disconnected-session replies. Skip --chrome to use Playwright's installed browser.

```powershell
cargo test --workspace --locked
python scripts/web-smoke.py target/release/sunrise-web.exe --chrome "$env:ProgramFiles/Google/Chrome/Application/chrome.exe"
$env:SUNRISE_H264_PATH = "$PWD/target/web-smoke/test.h264"
cargo run -p sunrise-daemon -- h264-inspect --input $env:SUNRISE_H264_PATH --require-idr --require-parameter-sets
cargo test --locked -p sunrise-web udp_round_trip -- --ignored --nocapture
```

For an isolated Chrome loopback test, add `--recovery` to the Python command.
It tests both loss of a real local WebRTC peer and loss of video without a close
notification, then interrupts the fallback HTTP stream. The test launches its
own browser instance with loopback ICE enabled and mDNS address hiding disabled.
Use those flags only in the isolated test environment.

To test without desktop capture, set SUNRISE_VIDEO_SOURCE=file and SUNRISE_H264_PATH
to an inspected 30 fps Annex B stream starting with SPS, PPS and IDR. The client marks
it as a test video. File mode never activates on desktop failure.

## Implementation notes

Rust owns the native host, browser logic and viewer lifecycle. wasm-bindgen provides
JavaScript bindings. Chrome or Edge performs H.264 decoding. SDP offers contain one
receive-only video track. There is no audio, input, ICE server or public listener.
The HTTP fallback sends a length-prefixed Annex B stream and draws decoded frames
on a canvas. Its 16-byte header is defined in crates/sunrise-web/src/frames.rs.
A zero-length record ends the HTTP stream with a one-byte error category.
Detailed error messages stay on the host. Both authenticated transports return
HTTP 423 before capture when Windows reports WTSDisconnected for the host's
own session. The stop route remains available. Test video replay skips the check.

The viewer waits up to four seconds for pending signaling cleanup before a new
attempt. Both transports share a session lease. The capture thread separately
owns an exclusive permit through encoder teardown, with a bounded wait for a
new worker. Start a new host to revoke a link.
