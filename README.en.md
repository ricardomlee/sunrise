![Sunrise](docs/assets/sunrise-banner.png)

# Sunrise · Game streaming in the browser

[简体中文](README.md) · [Windows preview (unsigned)](https://github.com/ricardomlee/sunrise/releases/tag/v0.1.0-preview.1) · [Desktop setup](docs/player.en.md#start-the-packaged-host) · [Player guide](docs/player.en.md)

Open your PC’s desktop in Chrome or Edge on another device. Launch a game, hear its audio and play with a keyboard, mouse, controller or touchscreen. Sunrise runs without RDP or a separate client app.

The Windows host encodes H.264 video with NVIDIA NVENC and sends it directly to the Rust/WebAssembly player over WebRTC. The remote desktop supports direct IPv6 connections, passkey sign-in and trusted device management.

## Choose a starting point

> **The public v0.1.0-preview.1 ZIP is unsigned.** Its Sunrise virtual display driver (VDD) 0.3.0.1 and setup utility still require Windows 11 22H2 x64 (build 22621) or newer. Setup refuses to install unsigned drivers. The Windows 10 changes are in the new source and are absent from that ZIP.

| Use | Requirements |
| --- | --- |
| Browser client | Chrome or Edge with WebRTC and H.264 decoding. The client needs neither Windows 11 nor an NVIDIA GPU. |
| Virtual desktop host | An NVIDIA GPU with H.264 NVENC, PowerShell 7.4+ x64 and an installed compatible Sunrise VDD. See the Windows matrix below. |
| Local preview | A Windows x64 development environment, an existing display and an NVENC-capable NVIDIA GPU. Tested on Windows 11. No VDD, domain or public port required. |

### Windows host compatibility

| Evidence | Coverage |
| --- | --- |
| Tested on hardware | Windows 11 x64 (build 26340), RTX 4060 Ti and the installed VDD 0.3.0.1. Capture, NVENC, browser playback and reconnects have been exercised together. |
| Compatibility target | The updated host and **VDD 0.3.0.2** target **Windows 10 2004 x64 (build 19041)** and later. Build and offline setup checks passed. Windows 10 installation and streaming still need a hardware test. The new VDD has not yet run on a live system. |

Windows Graphics Capture keeps the system's default border when the OS lacks border control. [Driver compatibility and test procedure](docs/native-vdd.md#windows-compatibility)

### Try it without a virtual display

On the unlocked host, install Git, stable Rust via rustup and the Visual Studio C++ build tools. Run these commands in PowerShell. If you already have `main` checked out, start at the third line in the repository root.

```powershell
git clone https://github.com/ricardomlee/sunrise.git
Set-Location sunrise
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.121 --locked
.\scripts\build-web.ps1
.\target\release\sunrise-web.exe
```

Open the full link printed in the terminal on the same PC. The development host listens on loopback and starts silent and view-only. The link contains a temporary credential. Keep it private. Press Ctrl+C to stop the host.

### Connect to a host that already has Sunrise VDD

Check the ZIP’s SHA-256 against the release page, then run `.\Start-Sunrise.ps1 -CheckOnly` in an ordinary PowerShell session inside the extracted folder. Keep the installed driver. Follow the [host guide](docs/web.md#https-domain-and-passkeys) to set up a hostname, HTTPS and direct IPv6 connectivity over TCP and UDP 48443. [Start the packaged host](docs/player.en.md#start-the-packaged-host), create a one-time pairing code and register a passkey on the client.

**The entire unlocked Windows session is visible, including notifications.** Sunrise VDD must be the only active display at startup. Pair only trusted devices. Elevated windows require [separate permission](docs/web.md#optional-administrator-input). Confirm UAC prompts on the host.

## Tune the stream

- **Start at 60 fps with Balanced quality.** The virtual display matches the client automatically. You can also choose 1080p, 1440p, 4K or a 16:10 mode and set the display refresh rate independently of the 60 or 120 fps stream target.
- **When bandwidth changes**, choose Stability on a busy link or Quality on a reliable one. All three modes adapt the bitrate. Switch during playback without reconnecting.
- **To investigate a stall**, open **信息** for decoded dimensions, received bitrate, loss and latency. The [player guide](docs/player.en.md) covers audio, gamepads, mouse capture and reconnection.

## Source and signing

Development happens on `main`. Follow a frame from the [virtual display](drivers/sunrise-vdd) through [capture and NVENC](crates/sunrise-media-engine) and the [WebRTC host](crates/sunrise-web) to the [browser player](crates/sunrise-viewer). The [GameStream experiments](docs/gamestream.md) are separate. Browser streaming requires neither Moonlight nor Sunshine.

Download `desktop-preview` from a [Windows build](https://github.com/ricardomlee/sunrise/actions/workflows/desktop-preview.yml) for the unsigned ZIP and its SHA-256 file. The workflow publishes a prerelease only after a new `vX.Y.Z-preview.N` tag passes all checks.

[Build and test](docs/web.md#repeatable-tests) · [Latency tests](docs/web.md#local-web-latency-test) · [Packaging and releases](docs/signpath.md) · [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE)

**[Code signing policy](docs/code-signing.md)** · Sunrise has applied to [SignPath Foundation](https://signpath.org/) for free open source signing through [SignPath.io](https://signpath.io/). The application is pending. The public preview is unsigned.
