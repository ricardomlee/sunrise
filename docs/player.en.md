# Sunrise player guide

[Home](../README.en.md) · [简体中文](player.md) · [Host reference](internals/architecture.md) · [Performance](#troubleshooting)

## Host setup

The host and setup tools require the [Microsoft Visual C++ v14 x64 runtime](https://learn.microsoft.com/en-us/cpp/windows/latest-supported-vc-redist).

The [public preview](https://github.com/ricardomlee/sunrise/releases/tag/v0.1.0-preview.1) includes an unsigned Sunrise VDD 0.3.0.1. Setup blocks its installation. If you have no compatible display driver, [try the local build](../README.en.md).

For the original preview ZIP, use Windows 11 22H2 or later on x64 (build 22621+), H.264 NVENC and PowerShell 7.4+ x64. New builds with VDD 0.3.0.6 target Windows 10 2004 x64. See [what has been tested](../README.en.md#status-and-compatibility). Check the ZIP’s SHA-256 against the release page before extracting it. Run the following read-only checks from the extracted folder in an ordinary PowerShell window.

```powershell
.\Start-Sunrise.ps1 -CheckOnly
.\Install-SunriseVdd.ps1
```

Continue only with an existing compatible driver. Keep it installed. Use your own hostname, an AAAA record pointing to the PC’s public IPv6 address and a [valid TLS bundle](#certificate-and-pairing). The host and client need direct IPv6 connectivity over TCP and UDP 48443.

**Direct IPv6 desktop mode shares the entire unlocked Windows session.** It requires the Sunrise display to be the only active output. Run the Web host as a regular user. A separate capture worker accesses the driver.

```powershell
$domain = 'desk.example.com'  # Replace with your hostname.
$ip = Read-Host 'Public IPv6 address of the host'
.\Start-Sunrise.ps1 -Domain $domain -IPv6 $ip -Audio
```

Confirm the local capture worker’s UAC prompt on the host. In a second ordinary PowerShell window in the extracted folder, run `.\scripts\pair-device.ps1 -Domain desk.example.com` with your own hostname. Open `https://desk.example.com:48443/` using that hostname on the client. Press Ctrl+C in the first window to stop the host.

## Certificate and pairing

Use a DNS-only AAAA record. Store the matching PEM certificate chain and unencrypted private key in
`%LOCALAPPDATA%\Sunrise\<domain>\tls.pem`. Restrict access to your Windows user.
For optional Cloudflare DNS validation and scheduled renewal, run these commands one at a time before starting the host.
Use a zone-specific DNS edit token in the local dialog. The final command registers a task for your user.

```powershell
$domain = 'desk.example.com'
$certs = Join-Path $env:LOCALAPPDATA 'Sunrise\Certificates'
New-Item -ItemType Directory -Force -Path $certs | Out-Null
Save-PSResource Posh-ACME -Version 4.37.1 -Path $certs -Repository PSGallery
.\scripts\configure-certificate.ps1 -Domain $domain
.\scripts\renew-certificate.ps1 -Domain $domain -Staging
.\scripts\renew-certificate.ps1 -Domain $domain
.\scripts\schedule-certificate.ps1 -Domain $domain
```

## Connect from the browser

Connect directly in the browser for everyday use. If you also use Remote Desktop, [return your session to the Sunrise display](../scripts/return-to-vdd.ps1) before closing RDP. A disconnected Windows session can leave the virtual display online without a desktop to capture.

For regular use, configure [a DNS name, automatic renewal and passkeys](#certificate-and-pairing). Create a one-time invitation locally. Select **配对新设备** within ten minutes and confirm with your device. Passkeys survive host restarts. Use **设置 → 管理 → 可信设备** to revoke a credential and disconnect its sessions. Administrator input requires a separate grant.

Reloading the same tab during a 12-hour login restores an active stream. If you disconnected first, only the login resumes. Click the picture within the original 60-second pause to resume keyboard and mouse control, including administrator input authorized with the local password. A new tab or a host restart requires another passkey sign-in.

Bare IPv6 mode generates a new self-signed certificate and connection code at each launch. Verify the full fingerprint first. Named desktops accept passkey sign-in only. Stop if the browser reports a certificate warning.

## How the picture reaches you

Desktop streaming defaults to automatic screen matching. **设置** offers resolution and fps. Sunrise chooses the closest supported size and estimates browser cadence. It selects 120 fps for a detected rate of 120 Hz or higher and 60 fps otherwise, including when measurement is unavailable. Manual 60 and 120 fps choices set the virtual display to 60 and 120 Hz respectively. Use **应用并重连** to apply changes. After about ten seconds idle, the host attempts to restore the previous mode if the session and display still match.

**串流设置 → 串流偏好** defaults to **均衡** (Balanced), which delays rate increases after congestion. Choose **稳定优先** (Stability) to leave more bandwidth free on a shared network, or **画质优先** (Quality) to restore detail sooner on a reliable link. Switch during playback without reconnecting. The browser remembers your choice.

All three adapt the encoder target while preserving your selected dimensions and target frame rate. **视频上限** defaults to automatic. You can lower it independently during playback. Select **信息** for the adjustment reason, received rate, loss, buffering and decode time. Audio, retransmissions and transport overhead use additional bandwidth.

Desktop builds use IddCx direct output. If pictures stop arriving, the host verifies the console and reopens the same virtual display on the current connection. The display refresh rate limits the number of distinct frames. For example, a 75 Hz display can supply up to 75 new frames per second even with a 120 fps stream target. For 144 Hz or 165 Hz displays, VDD 0.3.0.4 and later can select frames before encoding. VDD 0.3.0.6 temporarily raises GPU scheduling priority after repeated severe encode delays. This can affect game frame rates. VDD 0.3.0.5 reduces the pause when a game changes display modes on the same GPU. Exit games before installing a display driver update. VDD 0.3.0.3 adds direct AV1 and HEVC. Older drivers fall back to direct H.264. An idle desktop sends occasional repeats. Game performance, network conditions and the viewing device affect the actual display rate.

When a fullscreen game changes the mode, capture adapts on the same connection. The picture can pause briefly. Check **信息** for the actual display mode and decoded size. Applying a resolution in the browser temporarily switches the display and reconnects the stream. If a fullscreen game immediately reasserts its mode, Sunrise follows the actual display. To reduce pauses, use a borderless window or match the game resolution to the virtual display.

Auto at 60 fps prefers AV1, then HEVC, when the browser offers that WebRTC format and reports smooth, power-efficient decoding. Auto at 120 fps keeps H.264. You can also select a codec manually. The host needs NVENC support for that codec. At 1080p60 the automatic AV1 limits for Stable, Balanced and Quality are 12, 16 and 24 Mbps. HEVC uses 20, 24 and 24 Mbps after applying the driver ceiling. Direct output has a hard limit of 24 Mbps at 60 fps or 45 Mbps at 120 fps. A manual cap overrides the automatic limit. Congestion feedback still applies. A failed negotiation or missing first frame after connecting can trigger one H.264 retry. **信息** shows the negotiated format and capture path.

Video uses **WebRTC over UDP**. If the page loads but no picture appears, check UDP connectivity to the media port. Native video and Canvas use the same WebRTC track. A separate WebSocket carries input, audio and performance data.

With automatic recovery enabled, the player can reconnect up to twice at the same quality after a picture has appeared. Enable control again after recovery.

## Playing from another device

Start the IPv6 desktop host with the desired capabilities. Select **启用控制** to take control. Each reconnect starts in view-only mode.

- **Keyboard and mouse** — Select **锁定鼠标** for relative mouse movement in first-person games. Esc normally pauses control, as does switching away. Both release all held keys. Click the picture within 60 seconds on the same connection to resume. The first click stays local. Shift+Esc or the release button ends control.
- **Shortcuts** — Open **输入** to send Esc, Win or Alt+Tab. In a supporting browser, select **全屏 → 启用控制 → 输入 → 捕获快捷键**. Once granted, Esc goes to the host and Shift+Esc releases control.
- **Gamepad** — Connect a controller to the viewing device, press A and check **输入** for detection status. Use one controller with the browser’s standard mapping or choose **切到触屏** for touch controls. The host uses an existing ViGEmBus installation to provide a virtual Xbox 360 controller.
- **Audio** — Select **开启声音** to hear the default Windows playback device, including other apps and notifications. Sunrise leaves the microphone alone.
- **Picture** — Check the display scale, encoder target and actual video rate in **信息**. If text looks soft on a larger display, select **设置 → 原始像素 · 避免放大** to center the image without upscaling. Smaller screens still fit the entire picture. No reconnect is needed.

With ordinary control, an elevated window such as Task Manager returns Sunrise to view-only mode. If **切回上一窗口** appears, use it to request the previous ordinary window. Check the picture before selecting **启用控制** again.

**Notification menus** can capture the mouse even with administrator input enabled. If this happens, press Esc on the host keyboard and resume control.

## Administrator input

Run `.\scripts\set-admin-password.ps1` on the host and add `-AdminInput` when launching the package. Confirm local UAC prompts at the PC.

To operate elevated windows, start the optional [local administrator input worker](#administrator-input). Passkey desktops can use a separate Sunrise password set on the PC. Without a password file, the worker prints a 32-character code for its lifetime. In **设置 → 管理**, enter the password or code and press Enter or select **启用**. A failed request shows a reason below the field.

On a personal device, check **记住本浏览器的管理员授权** when entering the Sunrise password. Sign in with the same passkey in the same browser profile next time and click **启用管理员控制**. Select **取消授权** to forget this browser. Resetting the password invalidates all approvals. Both control modes resume after a fullscreen change or closing settings if the page keeps focus. Click the picture within 60 seconds to resume a pause. After a longer pause, explicit release or disconnect, select **启用控制** again. Handle UAC prompts locally.

## Troubleshooting

- Verify the received size and fps in **信息**. Try 60 fps first on a 60 Hz screen.
- If sharpness drops with the target bitrate and packet loss rises, try the stability profile or a lower cap.
- If the game is smooth but the GPU is saturated, encode time rises and there is no packet loss, cap the game near the stream frame rate. Verify the cap takes effect. Lower shadows or reflections if necessary to leave GPU capacity for streaming.
- If decode or rendering time rises while capture stays steady, bring the tab to the foreground and reduce the resolution.
- After two failed recovery attempts, check that the Windows console is unlocked before reconnecting.
