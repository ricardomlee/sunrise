![Sunrise](docs/assets/sunrise-banner.png)

# Sunrise · Game streaming in the browser

[简体中文](README.md) · [Host guide](docs/web.md) · [Virtual display](docs/native-vdd.md) · [Latency tests](docs/web.md#local-web-latency-test)

Open your Windows desktop in Chrome or Edge, launch a game and play with a keyboard, mouse, gamepad or touchscreen. The Rust host serves the player and can stream system audio alongside the picture.

Sunrise implements the virtual display driver, capture and encoding pipeline, streaming host and Rust/WebAssembly player. The browser session runs independently of RDP, Moonlight and Sunshine.

## Windows desktop preview

[Code signing policy](docs/code-signing.md) · [Unsigned preview notes](docs/unsigned-preview.md) · [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE)

Sunrise is preparing to apply for free open source signing. An unsigned preview can use an existing compatible VDD. It cannot install a new driver. To build it locally use `.\scripts\package-web.ps1 -UnsignedPreview -RestoreWdk` in an x64 VS Developer PowerShell after installing the build tools below. The command only builds and verifies artifacts.

Version 0.1.0 includes the host, viewer, Sunrise VDD and a local setup utility. Prepare a TLS certificate for your hostname. Check the driver with `.\Install-SunriseVdd.ps1` and use its explicit `-Install` switch from an elevated prompt only when installation is required. A local-test build is for a development PC that already trusts that signature. To package from source, use PowerShell 7.4+ and `.\scripts\package-web.ps1 -VddPackage $signedDriverDir` with a [signed driver build](docs/native-vdd.md#build-the-unsigned-lab-driver). Find the ZIP and its SHA-256 file in `target\packages`. The package includes a [setup guide in Chinese](docs/windows-package.md). Run `.\Start-Sunrise.ps1 -CheckOnly` in the extracted folder, then `.\Start-Sunrise.ps1 -Domain desk.example.com -IPv6 $ip -Audio` with your hostname and local public IPv6 address. Use the development build below for loopback, benchmarks and experiments.

## Start on the host PC

Use an unlocked Windows x64 desktop with an NVENC-capable NVIDIA GPU, stable Rust and the Visual Studio C++ build tools. Run these commands in PowerShell from the repository root.

```powershell
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.121 --locked
.\scripts\build-web.ps1
.\target\release\sunrise-web.exe
```

Open the complete private link printed in the terminal on the same PC. This captures an existing display, listens on loopback and starts silent and view-only. The first test needs no virtual display driver. Press Ctrl+C to stop the host and revoke the link.

| Goal | Guide |
| --- | --- |
| Launch and play games from another device | [Direct IPv6 desktop](docs/web.md#direct-ipv6-desktop-on-windows) on one assigned IPv6 address, TCP and UDP 48443 |
| Use a dedicated 1080p desktop | [Sunrise VDD](docs/native-vdd.md#stream-the-sunrise-display) with a signed driver, a local console and 60 or 120 fps game profiles |
| Investigate lag, stalls or lost frames | [Performance panel](docs/web.md#finding-the-source-of-lag) · [Capture and encoding tests](docs/media-engine.md) · [Recovery](docs/web.md#recovering-during-playback) |

**Direct IPv6 desktop mode shares the entire unlocked Windows session.** It requires the Sunrise display to be the only active output. Run the Web host as a regular user. A separate capture worker accesses the driver.

Connect directly in the browser for everyday use. If you also use Remote Desktop, [return your session to the Sunrise display](docs/web.md#returning-from-rdp) before closing RDP. A disconnected Windows session can leave the virtual display online without a desktop to capture.

For regular use, configure [a DNS name, automatic renewal and passkeys](docs/web.md#https-domain-and-passkeys). Create a one-time invitation locally. Select **配对新设备** within ten minutes and confirm with your device. Passkeys survive host restarts. Use **设置 → 管理 → 可信设备** to revoke a credential and disconnect its sessions. Administrator input requires a separate grant.

Reloading the same tab during a 12-hour login restores an active stream. If you disconnected first, only the login resumes. Click the picture within the original 60-second pause to resume keyboard and mouse control, including administrator input authorized with the local password. A new tab or a host restart requires another passkey sign-in.

Bare IPv6 mode generates a new self-signed certificate and connection code at each launch. Verify the full fingerprint first. Named desktops accept passkey sign-in only. Stop if the browser reports a certificate warning.

## How the picture reaches you

The direct IPv6 desktop automatically matches the client screen and defaults to 60 fps. Set resolution, display refresh, stream fps and capture method independently under **设置** and select **应用并重连**. Windows temporarily switches the sole Sunrise display to the native mode, including 2560 × 1440, 3840 × 2160 and 16:10 sizes. Check **信息** for the actual display and decoded picture. After about ten seconds idle, the host restores the previous mode if the session and display still match.

**串流设置 → 串流偏好** defaults to **均衡** (Balanced), which delays rate increases after congestion. Choose **稳定优先** (Stability) to leave more bandwidth free on a shared network, or **画质优先** (Quality) to restore detail sooner on a reliable link. Switch during playback without reconnecting. The browser remembers your choice.

All three adapt the encoder target while preserving your selected dimensions and target frame rate. **视频上限** defaults to automatic. You can lower it independently during playback. Select **信息** for the adjustment reason, received rate, loss, buffering and decode time. Audio, retransmissions and transport overhead use additional bandwidth.

Windows Graphics Capture reads the verified Sunrise display at native resolution. Direct profiles use the driver's IddCx texture path and can fall back to Windows capture of the same display if pictures stop arriving. Both encode H.264 with NVENC. An idle desktop sends occasional repeats. Game performance, network conditions and the viewing device affect the actual display rate.

Video uses **WebRTC over UDP**. If the page loads but no picture appears, check UDP connectivity to the media port. Native video and Canvas use the same WebRTC track. A separate WebSocket carries input, audio and performance data.

With automatic recovery enabled, the player can reconnect up to twice at the same quality after a picture has appeared. Enable control again after recovery. [Playback and recovery](docs/web.md#recovering-during-playback)

## Playing from another device

Start the IPv6 desktop host with the desired capabilities. Select **启用控制** to take control. Each reconnect starts in view-only mode.

- **Keyboard and mouse** — Select **锁定鼠标** for relative mouse movement in first-person games. Esc normally pauses control, as does switching away. Both release all held keys. Click the picture within 60 seconds on the same connection to resume. The first click stays local. Shift+Esc or the release button ends control.
- **Shortcuts** — Open **输入** to send Esc, Win or Alt+Tab. In a supporting browser, select **全屏 → 启用控制 → 输入 → 捕获快捷键**. Once granted, Esc goes to the host and Shift+Esc releases control.
- **Gamepad** — Connect a controller to the viewing device, press A and check **输入** for detection status. Use one controller with the browser’s standard mapping or choose **切到触屏** for touch controls. The host uses an existing ViGEmBus installation to provide a virtual Xbox 360 controller.
- **Audio** — Select **开启声音** to hear the default Windows playback device, including other apps and notifications. Sunrise leaves the microphone alone.
- **Picture** — Check the display scale, encoder target and actual video rate in **信息**. If text looks soft on a larger display, select **设置 → 原始像素 · 避免放大** to center the image without upscaling. Smaller screens still fit the entire picture. No reconnect is needed.

With ordinary control, an elevated window such as Task Manager returns Sunrise to view-only mode. If **切回上一窗口** appears, use it to request the previous ordinary window. Check the picture before selecting **启用控制** again.

To operate elevated windows, start the optional [local administrator input worker](docs/web.md#optional-administrator-input). Passkey desktops can use a separate Sunrise password set on the PC. Without a password file, the worker prints a 32-character code for its lifetime. In **设置 → 管理**, enter the password or code and press Enter or select **启用**. A failed request shows a reason below the field.

On a personal device, check **记住本浏览器的管理员授权** when entering the Sunrise password. Sign in with the same passkey in the same browser profile next time and click **启用管理员控制**. Select **取消授权** to forget this browser. Resetting the password invalidates all approvals. Both control modes resume after a fullscreen change or closing settings if the page keeps focus. Click to restart control after a 60-second pause, explicit release or disconnect. Handle UAC prompts locally.

## Planned game library

Today you can connect to the desktop and open a game. The planned game library will let you select a game added on the host with a mouse, touch or controller, launch or resume it directly, and return to the library on exit. Desktop access will remain available.

## Code and tests

| Component | Responsibility |
| --- | --- |
| [sunrise-vdd](drivers/sunrise-vdd) | Windows IddCx virtual display driver |
| [sunrise-media-engine](crates/sunrise-media-engine) | GPU texture transfer, NVENC integration and timing |
| [sunrise-web](crates/sunrise-web) | Session management, access control, WebRTC via str0m, input and audio |
| [sunrise-viewer](crates/sunrise-viewer) | Rust/WASM player, browser input, performance panel and recovery |

Run `cargo test --workspace --locked` to check the workspace. The [browser tests](docs/web.md#repeatable-tests) cover WebRTC playback, input and reconnects.

The [GameStream compatibility experiments](docs/gamestream.md) use a separate `sunrise-daemon` executable with their own Moonlight pairing and RTSP endpoints.
