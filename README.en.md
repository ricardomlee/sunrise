# Sunrise · Game streaming in your browser

[中文](README.md) · [Windows preview](https://github.com/ricardomlee/sunrise/releases/tag/v0.1.0-preview.1) · [Host setup](docs/player.en.md#host-setup) · [Player guide](docs/player.en.md)

<!-- TODO: Replace with a 60fps live demo MP4 hosted on GitHub user-attachments -->
![Sunrise](docs/assets/sunrise-banner.png)

Open your Windows desktop on a tablet, laptop or another PC and play with a keyboard, mouse, touch or controller, with system audio.
The browser needs no client installation, and the virtual display lets your PC run without a physical monitor while keeping its console session.

## Why Sunrise

**Match the screen you play on.**
The Sunrise IddCx virtual display offers 16 resolutions and six refresh rates from 60 to 165 Hz.
Choose automatic matching or set the display mode yourself, including 16:10 sizes.
Select 60 or 120 fps independently of the display. Starting with VDD 0.3.0.4, fractional ratios such as 144 Hz to 120 fps use frame selection before encoding.
For example, try 3840 × 2160 at 60 fps on a TV or 2560 × 1440 at 120 fps on a high-refresh laptop.
The packaged host uses direct Sunrise VDD output only. After a display change or a capture failure, it reopens the same virtual display and requests a keyframe on the current connection.
About ten seconds after disconnect, the worker attempts to restore the previous mode if the display still matches.

**Keep the video queue short.**
The host and player use Rust 2024 with a small C++ interface for the Windows display driver.
The host uses NVIDIA’s `nvEncodeAPI64.dll` with a one-frame VBV and no B-frames. Direct output supports H.264, AV1 and HEVC. Direct AV1 and HEVC require VDD 0.3.0.3 or later, a compatible GPU and a browser that offers the format over WebRTC. Select **跟随游戏 · 不切屏** to keep an exclusive fullscreen game’s current display mode.
`str0m` sends video over WebRTC to the Rust/WebAssembly player bundled with the page.
Playback needs neither FFmpeg nor the CUDA SDK.

**Connect directly to your PC.**
Public desktops use IPv6, HTTPS and passkeys with individual device revocation.
The network process runs as a standard user.
Separate local processes handle capture and optional input to elevated windows.
The launcher leaves UAC and firewall settings intact and installs no persistent system service.

**See where a frame spent its time.**
Open **信息** to see bitrate, packet loss, decode time and rendering.
On connections with frame probes, RTP timestamps link host measurements to the matching browser frame.
Compare the wait for a fresh frame, encoding, send queueing and browser presentation.
The network segment is an estimate. Software timestamps cannot measure light from your display.

## Quick start

### A · Build the local monitor test from source

Use an NVIDIA GPU with H.264 NVENC, stable Rust, Visual Studio C++ Build Tools and the Windows SDK.
Download and extract the [main source tree](https://github.com/ricardomlee/sunrise/archive/refs/heads/main.zip).
Open PowerShell in the repository root. Allow time for the first build.

```powershell
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.121 --locked
.\scripts\build-web.ps1
.\target\release\sunrise-web.exe --version
.\target\release\sunrise-web.exe
```

Keep the desktop unlocked and open the private console link in Chrome or Edge on the host.
The local test runs view-only without a virtual display. The desktop package uses VDD only. Press Ctrl+C to stop.

### B · Use a headless desktop over public IPv6

Follow [host setup](docs/player.en.md#host-setup) to prepare a compatible Sunrise display, domain certificate and reachable IPv6 address.
In the extracted desktop package, check the driver, start the host and run the third command in a second window.
Substitute your domain throughout.

```powershell
.\Install-SunriseVdd.ps1
.\Start-Sunrise.ps1 -Domain desk.example.com -IPv6 (Read-Host 'Host IPv6') -Audio
.\scripts\pair-device.ps1 -Domain desk.example.com
```

The first command only checks the driver. Installation requires a trusted signed driver and an explicit `-Install`.
Open `https://desk.example.com:48443/` on your client and choose **配对新设备** within ten minutes.
Start with the default 60 fps balanced profile. Change the quality preference during playback.

## Status and compatibility

| Scope | Evidence |
| --- | --- |
| Hardware tested | Desktop streaming on Windows 11 x64 with an RTX 4060 Ti and Sunrise VDD 0.3.0.1, 0.3.0.3 and 0.3.0.4. On 0.3.0.3 we verified direct AV1 in Edge and decoded direct HEVC with a standalone WebRTC receiver. |
| Current source | Host and VDD 0.3.0.4 target Windows 10 2004 x64 (19041) and later. Build and offline checks passed. Windows 10 hardware testing is pending. |
| Public preview | v0.1.0-preview.1 includes VDD 0.3.0.1. Its installer requires Windows 11 22H2 or later. |
| Client | Chrome or Edge with WebRTC H.264. Actual frame rate depends on host load, network, decoder and refresh rate. |

**The public preview is unsigned.** The installer refuses unsigned drivers. Existing compatible installations can continue to stream.
The SignPath Foundation application and catalog eligibility await confirmation. See the [signing policy](docs/code-signing.md).

Public desktop mode requires the virtual display to be the only active output.
Controller mapping requires a compatible ViGEmBus installation. Confirm UAC secure desktop prompts locally.

[Architecture](docs/internals/architecture.md) · [Benchmarks](docs/internals/benchmarks.md) · [Releases](docs/internals/releasing.md)

Licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE).
