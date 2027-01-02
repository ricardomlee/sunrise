# Sunrise Web host and browser player

Sunrise serves its Rust/WebAssembly player from the Windows host. Run
`sunrise-web` in the interactive session you want to share. It starts silent
and view-only. It never switches sessions, installs a driver, enables a
firewall rule or captures a microphone.

[Local setup](#build-on-windows-x64) · [WebRTC playback](#webrtc-playback) · [Direct IPv6 desktop](#direct-ipv6-desktop-on-windows) · [Game mode](#game-mode) · [Performance](#finding-the-source-of-lag) · [Recovery](#recovering-during-playback)

## Build on Windows x64

For a desktop preview with an existing signed driver package, run `.\scripts\package-web.ps1 -VddPackage $signedDriverDir` with the matching INF, DLL and signed catalog in an ordinary PowerShell 7.4+ session after installing the toolchain below. The [unsigned build](signpath.md) can be inspected without installing a driver. The [Windows guide](windows-package.md) is also the README inside the ZIP. Use the development build for the diagnostic commands in this document.

Use recent stable Rust (tested with 1.95.0) and Visual Studio C++ build tools.
Run from the repository root so Cargo picks up the browser bindings in `.cargo/config.toml`.

```powershell
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.121 --locked
.\scripts\build-web.ps1
.\target\release\sunrise-web.exe
```

The last command runs on loopback. On the host PC, open the full private
URL printed in the terminal in Chrome or Edge. The fragment
is a per-process bearer secret. Keep it private, including in screen recordings
and terminal transcripts. Refreshing a tab needs the full link again. Ctrl+C stops
the host and invalidates the link. Stop this local instance before switching
to the [direct IPv6 desktop](#direct-ipv6-desktop-on-windows) or
[optional Tailscale mode](#optional-tailscale-mode).

The HTTP listener defaults to 127.0.0.1:18091. For a local IPv6 run, pass
`--loopback-v6` to sunrise-web or scripts/web-latency.py. Signaling and
the ICE-lite UDP candidate both use `::1`, including after a port conflict.
The local origin contains brackets around the address. This option cannot
be combined with `--tailscale`. It never binds a wildcard, LAN or public
address. The synthetic packet backlog fixture still uses IPv4.
For immediate game playback between loopback endpoints only, the WebRTC
packetizer targets 1440 bytes to reduce UDP sends per picture. Routed
connections retain the library default. No adapter MTU is changed.

## WebRTC playback

The browser posts an SDP offer to `/offer`. Sunrise uses str0m to send
H.264 over WebRTC/UDP and adjusts the game bitrate using receiver feedback.
If the page loads but the first picture never arrives, check the UDP path
and the ICE status in the [performance panel](#finding-the-source-of-lag).
The direct IPv6 desktop uses TCP 48443 for HTTPS and UDP 48443 for video.

Where available, **Canvas 自绘** switches how the browser draws the same
WebRTC track. You can compare it with native video without reconnecting.
A separate WebSocket carries input, audio and telemetry. After a
[reconnect](#recovering-during-playback), select **启用控制** again.

## Host modes

### Optional Tailscale mode

For a laptop on the same tailnet, run this command on the host and open
the full private URL on the laptop. Ctrl+C also stops the foreground
Tailscale Serve child.

```powershell
.\target\release\sunrise-web.exe --tailscale
```

This mode uses the Tailscale CLI
under Program Files, requires a running tailnet with HTTPS enabled, and reserves
a temporary Serve listener on 8444. It rejects existing 8444 handlers. Never reset
the existing Serve configuration. WebRTC tries UDP 48124 on the selected IP. On an address-in-use error, the OS
chooses a free UDP port on that same IP and the SDP answer advertises it.
The browser needs UDP access to that port. Sunrise configures no relay.
Tailnet routing and access policy remain under Tailscale.

### Direct IPv6 desktop on Windows

This shares the **entire unlocked Windows console**, including visible
notifications. Use one dedicated Sunrise VDD with no other active display.
See [which host and driver combinations have been tested](../README.en.md#windows-host-compatibility).
Pair only devices you trust with desktop control. The listener has no trial timer and runs
until stopped. It does not install a service or start at Windows login.

The default **屏幕采集 · WGC** profile streams at 60 fps. The host requests
borderless capture and a short update interval only when Windows reports
each option is available. Windows 10 2004 retains the system capture
border. Open **设置** to
adjust **虚拟屏分辨率**, **虚拟屏刷新率**, **串流帧率** or **采集方式**. Click
**应用并重连** to apply the pending settings. **信息** shows the estimated
screen size, actual Windows mode and decoded picture. **管理** handles
administrator input and trusted devices. The overlay has its own button.

Auto matches the closest supported screen using CSS screen dimensions,
device pixel ratio and a short median of browser animation intervals.
The browser sends only the selected native mode and stream settings. Zoom
and presentation throttling can change the estimate. Resizing a window
will not interrupt playback. Manual choices override either estimate.
The browser saves the settings after successful playback.

The host checks the unlocked console, driver identity and sole display,
then temporarily changes the Windows mode before opening an encoder.
Unsupported changes keep the current mode when it can still be verified.
A brief blink or window rearrangement is possible. After ten seconds idle,
the worker attempts to restore the original mode if the session and output
still match. Reconnecting during that interval avoids a second modeset.

| Capture | Native mode examples | 60 fps ceiling | 120 fps ceiling |
| --- | --- | ---: | ---: |
| WGC | 1280 × 720, 1280 × 800 | 18 Mbps | 27 Mbps |
| WGC | 1600 × 900, 1600 × 1000 | 28 Mbps | 42 Mbps |
| WGC | 1920 × 1080, 1920 × 1200 | 40 Mbps | 60 Mbps |
| WGC | 2560 × 1440, 2560 × 1600 | 56 Mbps | 84 Mbps |
| WGC | 3840 × 2160, 3840 × 2400 | 72 Mbps | 90 Mbps |
| IddCx preferred | All native sizes | 24 Mbps | 45 Mbps |

Display rates are 60, 75, 90, 120, 144 and 165 Hz. The stream target is
independent. A 60 Hz desktop provides up to 60 distinct pictures per second.
If the display runs faster than the requested stream and the ratio is
non-integral, the host samples the latest WGC texture at the requested rate
even in the IddCx preferred profile. The profile's bitrate ceiling stays
in effect. Matching rates and 120 Hz at 60 fps retain the direct path.
WGC and direct 120 prefer Canvas where available. Direct 60 uses native video.

Use **串流偏好** to change how the desktop stream reacts to network
fluctuations. The browser remembers the choice. Switching during playback
keeps the connection, input and playout settings intact.

| Preference | Starting target | Behavior |
| --- | ---: | --- |
| 稳定优先 | 8 Mbps | Keeps more bandwidth free and steps up slowly. Switching to it brings a high target down to at most 12 Mbps initially. |
| 均衡 (default) | 12 Mbps | Pauses rate increases when the link stays busy after a burst of loss. |
| 画质优先 | 16 Mbps | Restores detail sooner. Repeated drops in bandwidth may cause more stalls. |

All three respect a lower ceiling. Switching to a higher preference still
requires clean feedback before increasing the target.
Leave **视频上限** on **自动** for network adaptation up to the profile
ceiling. For a shared connection, select a lower ceiling at any time.
It applies to the current stream and is saved separately from pending size
changes. Raising it allows gradual recovery. It never forces an immediate
jump. The limit applies to the NVENC target. Individual pictures, audio,
retransmissions and protocol overhead can take the actual link rate higher.

During playback the browser sends
four interval measurements when available over the authenticated companion
connection, even with diagnostics closed. These cover video goodput, loss,
mean jitter buffer time and the fraction of the interval spent assembling
multi-packet frames. The host keeps the latest sample in memory for up to
1.6 seconds of use. Decode time stays local. A busy control socket skips
the feedback. RTCP feedback still works without browser measurements.

The desktop sender checks feedback every 20 ms. It holds back increases near
saturation and reduces the budget on sustained queue growth or loss, down
to 2 Mbps. A burst of retransmission requests can override a recent small
reduction. When a severe cut forces a keyframe, the sender clears the old
retransmission cache and can request one more keyframe after 65 ms to
recover from a lost first keyframe. Recovery needs new clean reports and
encoder demand. A quiet
desktop or a temporary lack of feedback cannot drive the target higher.
The selected size and frame rate remain fixed. **码率调节** explains the
current decision. Compare **接收 / 丢包率** and **接收缓冲 / 解码** with
**编码目标** when diagnosing stalls.

Screen fit preserves the reference picture during ordinary bitrate
changes. It requests a full picture at startup, on decoder refresh and
when recovering from severe loss. This avoids a periodic drop in detail
when a still image previously had to fit into one frame's bitrate budget
every second. If the desktop stops moving, the encoder can refine the
last picture for up to 12 frame intervals. It stops early when the next
update is smaller than 1 KiB, then sends heartbeats about every 250 ms.
The native direct path retains the driver's existing keyframe cadence.

Screen fit signals limited-range BT.709 in the H.264 stream, including
after a rate change. The video uses 4:2:0 chroma sampling. Adjacent single
pixel lines of different colors share color information even on a lossless
network. Check **原始像素** at 1080p to separate scaling from color fringing.

Open two PowerShell terminals in the repository root on the same local
console. In the regular terminal, enter one global unicast IPv6 address
assigned to this PC. This example enables input, a virtual Xbox 360
controller and system playback. Omit `--gamepad` if ViGEmBus is absent.
Omit all three optional flags for silent viewing.

```powershell
$ipv6 = Read-Host 'Host IPv6 address without brackets'
.\target\release\sunrise-web.exe --ipv6-desktop $ipv6 --allow-input --gamepad --audio
```

Within 35 seconds, start the capture worker in the elevated terminal.
Enter the Web PID printed in the first terminal. This worker only opens
the local display device and the local channel to the Web process.

```powershell
$webPid = [int](Read-Host 'Web host PID')
.\target\release\sunrise-web.exe --desktop-worker $webPid
```

For a [named desktop](#https-domain-and-passkeys), set `SUNRISE_DOMAIN`
in the ordinary host process before launch and use its HTTPS hostname.
Otherwise use native IPv6 to open `https://[IPv6-address]:48443/`. Compare the
full SHA-256 fingerprint with the host's local output before submitting
the 48-character code. The certificate and code are new on each start.
The listener uses TCP 48443 for HTTPS and the companion WebSocket, with
WebRTC on UDP 48443 pinned to the same address and HTTPS peer. It does
not change firewall rules or the trust store. Close the host with Ctrl+C
to disconnect and revoke the current code.

- Select **启用控制** to operate the desktop. Touch starts with desktop
  gestures. Select **切到触屏** for the dual-stick overlay or **切到外接**
  to switch back. Connect the controller to the viewing device. Focus the
  picture and press a controller button. **输入** shows whether the browser
  exposes a standard mapping and which controller is active.
  Games requiring an XInput device at startup should be launched after the
  host starts. Other programs can also see the controller.
- Use **锁定鼠标** for relative mouse movement. By default Esc, losing pointer
  lock or switching away pauses input and immediately releases held keys,
  buttons and gamepad state. Click the picture within 60 seconds on the
  same connection to continue. The resume click stays local. Use Shift+Esc
  while controlling or the release button to end control. A new connection
  starts in view-only mode.
- Fullscreen transitions and closing **串流设置** automatically resume input
  if the page kept focus and the pause has not expired. Reacquire mouse
  lock or keyboard capture separately if needed. The host checks the same
  sole display on resume and before non-release input.
- Compare **编码目标** with **视频码率** under **信息**. An idle desktop may use
  much less than its budget. When **显示比例** exceeds 100%, try **原始像素 ·
  避免放大** to center the picture at its native pixel size. Smaller screens
  still fit the complete picture. Scaling and volume changes apply locally.
  Switching the quality profile requires **应用并重连**.
- Select **输入** to send Esc, Win, Alt+Tab and other common shortcuts.
  To forward physical shortcuts in a supporting browser, select **全屏**,
  **启用控制**, then **输入 → 捕获快捷键**. Once granted, Esc goes to the
  host and Shift+Esc releases control. Browser or OS reservations may still
  apply. Leaving fullscreen or losing focus releases the lock.
- The Web process requires ordinary desktop permissions. For elevated apps
  such as Task Manager, use [a separate input worker](#optional-administrator-input)
  or [return to the previous app](#returning-from-an-elevated-window).
  The elevated display worker handles capture only.
- **开启声音** plays the entire default Windows output, including other
  apps and notification sounds. The microphone is never captured.
- The idle desktop can send only a few frames per second. Direct capture
  requests a small repaint if the first picture takes more than 80 ms.
  After a 650 ms empty poll the viewer can continue on the same connection
  using Windows Graphics Capture of the same verified VDD. The viewer shows
  **Sunrise 桌面 · WGC**. Motion retains the 60 or 120 fps target.

### Returning from RDP

An RDP disconnect can leave the signed-in desktop detached from the console.
The HTTPS page can still load while capture is unavailable. The virtual
display provides an output for the active console session.

If you use RDP to maintain the PC, keep that window open and run
[`scripts/return-to-vdd.ps1`](../scripts/return-to-vdd.ps1) in PowerShell 7
from your own RDP desktop. Use `-CheckOnly` to inspect without switching.
The script checks for the same user's desktop, the Sunrise listener on
48443 and a dedicated Sunrise display. It asks Windows to transfer the
current session to the console using [tscon](https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/tscon).
Confirm elevation if prompted. RDP disconnects and the signed-in desktop
becomes visible on the virtual display. Reconnect using your browser.

The tool runs only when launched locally. It does not install a background
task, configure automatic sign-in or add an HTTP method for switching sessions.
If Windows is locked, sign in locally to resume capture.

### HTTPS domain and passkeys

Point a dedicated DNS-only AAAA record at the exact global IPv6 address
assigned to the PC. Keep TCP and UDP 48443 direct. Use a dedicated name
you control. Other ports on this name can share its WebAuthn relying party.
Sunrise accepts the exact HTTPS origin including the port and checks Host
separately. Browser and host both need native IPv6 connectivity. Keep DNS
and the listener in sync when the address changes.

The Windows certificate scripts use PowerShell 7.4 or later and
[Posh-ACME's Cloudflare plugin](https://poshac.me/docs/v4/Plugins/Cloudflare/).
Use a dedicated Cloudflare token restricted to DNS editing in the target
zone. Avoid global keys. The dialog accepts the token locally, checks the
zone and asks the operator to review the current subscriber agreement.
The Windows user running the renewal task must be the user who saved the
token. Other programs running as that user can also access this material.
Keep this profile private. For stronger separation use a separate certificate
manager and publish only the PEM bundle.

```powershell
$domain = 'desk.example.com'  # replace with your hostname
$certs = Join-Path $env:LOCALAPPDATA 'Sunrise\Certificates'
New-Item -ItemType Directory -Force -Path $certs | Out-Null
Save-PSResource Posh-ACME -Version 4.37.1 -Path $certs -Repository PSGallery
.\scripts\configure-certificate.ps1 -Domain $domain
.\scripts\renew-certificate.ps1 -Domain $domain -Staging
.\scripts\renew-certificate.ps1 -Domain $domain
.\scripts\schedule-certificate.ps1 -Domain $domain
```

Run these as separate steps and check each result. Staging never publishes
a certificate. [DNS-01](https://letsencrypt.org/docs/challenge-types/#dns-01-challenge)
uses temporary TXT records and requires no HTTP challenge listener.
The limited interactive task runs daily at 10:15 local time and catches
up after a missed start when the user signs in. Check its last result and
next run with `Get-ScheduledTaskInfo -TaskName "Sunrise TLS - $domain"`.
Renewal checks the private key, hostname, validity and chain before
atomically replacing the file. A changed agreement requires local review.
Rerun the scheduling script after updating the renewal script.

The Web host reads `%LOCALAPPDATA%\Sunrise\<hostname>\tls.pem` containing
the leaf, intermediates and matching unencrypted private key. Protect this
file from other users. Startup requires a usable bundle. Every 15 seconds
Sunrise checks for replacements. A malformed, expired, wrong-name or
mismatched bundle leaves the current in-memory identity intact. Existing
connections continue without restarting the encoder.

```powershell
$env:SUNRISE_DOMAIN = $domain
$ipv6 = Read-Host 'Assigned native IPv6 address'
.\target\release\sunrise-web.exe --ipv6-desktop $ipv6 --allow-input --audio
```

Start the separate worker as in [direct desktop setup](#direct-ipv6-desktop-on-windows).
Only the Web host needs the environment variable. It will print the HTTPS
address without a bearer. Do not bypass a certificate warning. Keep using
the same hostname across renewals. For a new device, run in another
ordinary terminal under the host account:

```powershell
$domain = 'desk.example.com'
.\scripts\pair-device.ps1 -Domain $domain
# The CLI can issue or cancel the one pending invitation and list devices.
.\target\release\sunrise-web.exe --trusted-devices $domain
# .\target\release\sunrise-web.exe --pair-device $domain
# .\target\release\sunrise-web.exe --cancel-pairing $domain
# .\target\release\sunrise-web.exe --revoke-device $domain <device-uuid>
```

1. Generate an invitation locally. Send it privately to the intended device.
   It expires in ten minutes. Generating another one invalidates the previous one.
   Every paired credential grants desktop access and device management.
2. In a current browser with WebAuthn JSON support, open the HTTPS origin.
   Select **配对新设备**, enter a display name and invitation, then confirm
   **创建通行密钥**. Use a discoverable passkey with user verification.
3. On later visits select **使用通行密钥登录**. A login lasts up to twelve
   hours from the original verification. Reloading the same tab restores its
   login and any active stream. Disconnect stops playback. **退出登录**
   also revokes the login. New tabs and host restarts require a new sign-in.
4. Under **设置 → 管理 → 可信设备**, select a credential and verify again to
   revoke it. All copies of a synced passkey share one registration.
   Revocation also ends its active stream on the next session check, normally
   within one second. If you lose access, use the local CLI to revoke the
   lost credential and issue a new invitation. Protect the host's
   `devices.json` against unauthorized changes or rollback.

Reload requires a matching history entry and a separate host-only, Secure,
HttpOnly, SameSite=Strict cookie. The browser sends both to the same-origin
login endpoint. The media bearer stays in page memory. The viewer stores
no passwords in history or Web Storage. A reload cannot extend either
deadline. Sign out on shared devices.

For an isolated test run `python scripts/passkey-smoke.py target/release/sunrise-web.exe --reload`
with Playwright, Chromium, OpenSSL and FFmpeg. The test uses a temporary
profile, virtual CTAP2 authenticators, a reserved test name, IPv6 loopback
and a synthetic clip. It does not need DNS credentials or a Windows display.

### Optional administrator input

This grants keyboard and mouse control over the unlocked desktop, including
administrator apps. Treat it as administrative access to the PC. Keep the
second credential private. Leave this option off for ordinary game streaming.

On a **passkey desktop**, you can set a separate Sunrise password once.
After building the native host, run this on the PC in 64-bit PowerShell 7.3
or later. Confirm elevation locally and type the password twice.

```powershell
.\scripts\set-admin-password.ps1
```

Choose a unique, long password. The dialog accepts at least six characters
after trimming outer whitespace for the length check, up to 96 UTF-8 bytes.
Spaces are significant. This never changes the Windows account password.
The dialog passes the password over stdin and saves only a salted Argon2id
verifier under the administrator-only Sunrise folder in Program Files.
Run it again to reset the password. The worker checks for a change on
the next heartbeat, before resuming and on every new grant. Five incorrect
passwords pause attempts for 30 seconds across viewer reconnects.

1. Start the regular IPv6 desktop host as above, adding `--admin-input`
   alongside `--allow-input`. Start the capture worker as usual.
2. Wait for `Waiting for local input worker`. Within 35 seconds, use a
   third terminal, elevated under the same Windows account on the local
   console. Use the Web PID again and the same build.

   ```powershell
   $webPid = [int](Read-Host 'Web host PID')
   # Use the password set above on a named passkey desktop.
   $verifier = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'Sunrise-DesktopInput\admin.phc'
   .\target\release\sunrise-web.exe --desktop-input-worker $webPid --password-file $verifier
   ```

   Omit `--password-file $verifier` for a fresh 32-character hex code
   printed by this worker. Bare IPv6 desktops require that code mode.
   A missing or invalid password file stops password mode without a fallback.

3. Sign in with a passkey on a named desktop, or verify the fingerprint
   and use the 48-character code on a bare IPv6 desktop.
   Open **设置 → 管理** in the player or in fullscreen. Enter the Sunrise
   password or the worker code and press Enter or select
   **启用**. The control button changes to **释放管理员控制**.
   Use **输入 → Esc** to dismiss a remote menu without releasing control.

If a request fails, check the message below the field. A mismatch comes
from the credential check. Other messages distinguish a busy worker,
protected foreground, unavailable input device and unavailable service.
During a cooldown the button shows the remaining seconds. Repeated clicks
do not extend the interval. The page clears the input on submission and
when leaving the management tab.

On a private device, check **记住本浏览器的管理员授权** before submitting the
Sunrise password. This option starts unchecked. The next time the same
passkey signs in from this browser, click **启用管理员控制**. Select
**取消授权** to drop the current grant and forget this browser. An ordinary
release stops input and keeps the approval. A temporary code cannot be
remembered.

On a password-enabled desktop the authenticated browser receives a random
Secure, HttpOnly, SameSite=Strict profile cookie with a one-year lifetime.
This cookie cannot sign in or enable control on its own. The host binds it
to the site and the current passkey enrollment. Only after an explicit
request and successful password verification does the local worker store
an approval digest beside the verifier in `admin.phc.browsers`. It keeps
up to 64 approvals. Clearing site data loses the browser identifier.
Revocation of a passkey ends its logins and a new pairing gets a new ID.
Resetting the local password invalidates all previous approvals.

The authenticated WebSocket relays the first credential to the local worker.
The viewer clears the field on submission and never stores the password for
reconnect. Both the page and the Web process must be trusted. The worker releases its input device on
pause. A password grant can follow a reload for up to 60 seconds when
the same login identifies its previous media session. Only the paused
worker lease on the same local pipe can transfer. The first click resumes
control locally. A temporary hex code grant cannot transfer to a new
connection. Neither heartbeats nor reloads extend the pause. The worker
rechecks the console, display and foreground before accepting input again.
Explicit release, expiry or a disconnect requires a fresh click. A worker
restart invalidates a temporary code. A configured password survives restarts.

Only the ordinary process listens on the network and owns the virtual
gamepad. The input worker connects to one local pipe pinned to the Web
PID. Both sides check the executable, console, user and privilege level.
The worker only accepts bounded input events on the same dedicated VDD.
It drops stale requests and releases held keys and buttons on pipe loss
or a missed two-second heartbeat deadline. The worker requires an unlocked
Default desktop and rejects system or unidentified foreground owners.
Handle UAC locally. The worker does not change UAC or switch desktops.

### Returning from an elevated window

Windows restricts [SendInput](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-sendinput)
to targets of equal or lower integrity. With ordinary control selected, the
host releases input on detecting an elevated app. If **切回上一窗口** appears,
click it once, check that the expected app is visible, then select
**启用控制**. The switch itself leaves the viewer in view-only mode.

The button appears briefly if a recent ordinary foreground window was
observed during this control session. The authenticated host accepts one
request for up to 15 seconds. It checks the same active console, unlocked
desktop, sole VDD, elevated foreground window and previous ordinary window.
The browser cannot supply a window handle, PID or key sequence. A new
control request or socket invalidates the offer.

Windows can [decline foreground activation](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setforegroundwindow).
A tray menu can keep mouse capture even when the main window is hidden.
On the public desktop the standard host checks right presses, including
touch long presses, over the notification area before forwarding them to
either input path. It skips the NVIDIA icon and unreadable or changing
targets, shows a warning and consumes the matching release. It reads the
icon label locally with a bounded wait. No label goes to the viewer.
This is a precaution for a known popup, not a general permission check.

If a protected menu already owns capture, press Esc on the **host keyboard**
and re-enable control. The browser's normal Esc shortcut pauses control.
Administrator input still cannot control a system-owned menu. If the previous app is unavailable
or the switch fails, return to a normal window on the host. This action
cannot control an elevated app or approve a UAC prompt. The host still
requires the unlocked Default desktop.

### Short direct IPv6 game trial on Windows

Use this opt-in mode only for a dedicated, unlocked Sunrise VDD console
with one 1920×1080 display. Start a game that covers the whole output.
The source is the display, so notifications and overlays can be visible.
This trial defaults to silent, view-only playback. Never send a private link to anyone
who should not see this screen. There is no persistent listener, relay,
Tailscale setup or automatic firewall configuration.

In a regular terminal start the Web process with one specific, assigned
global unicast IPv6 address. Within 35 seconds start the same executable's
local capture worker in an elevated terminal on that console. Supply the
PID printed by the first process and the local game's PID.

```powershell
& $web --ipv6-trial $ipv6
& $web --ipv6-trial-worker $webPid --game-pid $gamePid
```

For manual SuperTuxKart play, start a single-player race without
`--profile-time`. Add `--kart-controls` to the first command only. The
worker passes the locally selected game PID to the regular Web process.
That process checks the SuperTuxKart window, posts only driving keys
directly to it and never grants desktop control. The game must keep
covering the VDD. The public trial still rejects `--allow-input`.

Select **启用驾驶** after connecting or entering fullscreen. Use WASD
or the arrow keys, V to drift, N for nitro, Space to use an item, B to
look back and Backspace to rescue the kart. Touchscreens show a pad
with simultaneous steering and throttle. Press Esc or **退出驾驶** to
release keys. Losing focus or disconnecting also releases input.
Reconnects start in view-only mode.

The first process listens for HTTPS on TCP 48443 for at most 15 minutes.
Its in-memory certificate changes on every launch. Check the full SHA-256
fingerprint from the local console against the certificate presented by
the client before entering the 48-character connection code. Do not
install the certificate as a trusted root. If the identity cannot be
verified, do not submit the code. Use a browser with native IPv6 access.
The URL without the secret is `https://[IPv6-address]:48443/`.

The authenticated WebRTC offer binds UDP 48443 on that same IPv6.
Media is restricted to the actual HTTPS peer IP. Proxying HTTPS alone,
changing IPv6 addresses mid-session or blocking incoming UDP can prevent
WebRTC playback. Check the ICE state and **IPv6 · 直连** in the performance
panel. Neither a local browser test nor the presence of a public address confirms
external reachability through a router or ISP. Stop the host with Ctrl+C
to revoke access early. Any separately authorized firewall exceptions
must have their own cleanup.

### Game controllers and game audio

The local `--bench-iddcx-game` and direct `--ipv6-trial` modes support
three separate grants on the **Web process**. The local capture worker
still takes only the Web PID and game PID. Start the Web process first if
the game enumerates controllers at launch. Once the host prints its PID,
launch the game on the dedicated display and start the worker within
35 seconds.

```powershell
# Loopback example. Use the Web PID and game PID in the worker terminal.
& $web --bench-iddcx-game --loopback-v6 --rtc-immediate --game-controls --gamepad --game-audio
& $web --bench-iddcx-worker $webPid --game-pid $gamePid
```

- `--game-controls` delivers ordinary game keys, absolute pointer movement,
  left/middle/right buttons and scrolling to the selected window. It uses
  window messages. Games requiring raw input or relative mouse look may
  ignore them. Esc releases control. Alt, Tab, Windows keys, function keys
  and lock keys are excluded. This mode and `--kart-controls` are mutually
  exclusive.
- `--gamepad` also requires `--game-controls` and an existing working
  ViGEmBus installation. The host creates one Xbox 360 controller for its
  lifetime. **Other Windows applications can see this device.** Keep only
  the intended game running on this console and share access only with a
  trusted player. Sunrise does not install or update drivers.
- `--game-audio` captures only the pinned game process and its children
  through WASAPI application loopback. It can be granted independently.
  Select **开启声音** and use the local volume slider in settings. Unsupported
  capture or a game with no sound leaves the stream silent. There is no
  fallback to the system mix. Audio uses 10 ms packets of 48 kHz stereo
  PCM16 over the authenticated companion socket, about 1.54 Mbps plus
  transport overhead.

After connecting, select **启用控制**. Connect the physical controller to
the viewing device, select **切到外接** if the touch pad is visible, and
press a button. The first active controller with the browser's standard
mapping gets the slot. **切到触屏** selects a multi-touch layout with two
sticks, D-pad, ABXY, shoulders, triggers, stick clicks and menu buttons.
Physical triggers are analog. Touch triggers are on/off. Guide, vibration
and multiple simultaneous controllers are unsupported.

The viewer sends complete controller snapshots on change and refreshes
held states about every 75 ms. The host resets a non-neutral controller
after 350 ms without a new report. Changing input source, losing focus or
ending a control lease releases the controller. Reconnects require an
explicit **启用控制**. Keyboard and mouse remain available in either mode.

### Optional isolated Edge viewer on Windows

Run `./scripts/Start-SunriseEdge.ps1 -LoopbackV6` from an ordinary
PowerShell 7 terminal for the local IPv6 host. Omit `-LoopbackV6` for
IPv4. For an existing Tailscale host run the script on the viewing PC
with `-TailnetHost` followed by just the host's full `.ts.net` DNS name.
Use `-Trial` for the trial port. Check the destination before pasting
the private link in the viewer. Keep the link out of command arguments.
Do not open a viewer on the same display that is being captured. Use
the [headless game test](native-vdd.md#dedicated-game-benchmark) on a
single-display host.

The script starts Edge with a separate profile in the temporary directory
(`Sunrise-Edge-Viewer`) and requests InPrivate mode. Keep this instance for
Sunrise only. At launch the script requests early Dawn and DirectX
capability queries to avoid a second GPU process during playback.
This applies only when the script starts the viewer. Benchmark mode
follows a running browser whose flags are chosen by the test harness.
Its non-extension renderer children, including spares, receive
High priority for up to 600 seconds by default. Use `-Seconds` to change
the duration or `-WhatIf` to preview the target. The broker, GPU and
other browser instances keep their original scheduling. High priority
can compete with games and other workloads. This is an opt-in experiment.
Leave the terminal running until the timer expires or close the dedicated
viewer. The script restores surviving processes it changed on normal
exit. Force-killing the script skips cleanup. Close the isolated instance
in that case. The dedicated profile directory may remain on disk.

## Opt in on the host

Start with the least access you need. Stop the previous instance before changing
flags. Each launch generates a different private link. Anyone who has that link
and can reach the host can use **all** the capabilities granted on that launch.
The browser controls are convenience switches. Keep the full link private.

| Host command | Capabilities |
| --- | --- |
| `.\target\release\sunrise-web.exe --tailscale` | Video only |
| `.\target\release\sunrise-web.exe --tailscale --audio` | Video and system playback |
| `.\target\release\sunrise-web.exe --tailscale --allow-input` | Video and remote control |
| `.\target\release\sunrise-web.exe --tailscale --audio --allow-input` | Video, system playback and control |

Omit `--tailscale` for loopback. Avoid enabling sound when playing back into
the same Windows audio device being captured. Test-file replay rejects both
device flags. Use only on your own active desktop with a trusted viewer.

- Choose **开启声音** to listen, then use the settings slider for local volume.
  WASAPI captures the default speaker mix, including notifications and other apps.
  The endpoint must use 48 kHz stereo float32 or int16. The stream uses 20 ms
  stereo PCM16 packets (about 1.54 Mbps extra). Output is scheduled by Web Audio
  with a short queue. Audio and video have independent clocks. A failed audio
  device leaves the video running.
- Choose **启用控制** to focus the video. Click, drag, scroll, or use the physical
  keyboard. Tap for left click, hold still for over 550 ms for right click,
  drag with one finger, or move a second finger vertically to scroll. The viewer
  excludes letterboxing. Windows maps the position to the captured monitor.
  Keyboard shortcuts act on the foreground Windows application. Browser and OS
  shortcuts can stay local. The default pointer is absolute. See
  [game mode](#game-mode) for relative motion. IME text injection,
  clipboard sync and gamepads are unavailable on the ordinary loopback
  and Tailscale desktop. The [direct IPv6 desktop](#direct-ipv6-desktop-on-windows)
  offers optional gamepad support.
- Use **Esc** or **释放控制** to release input. Loss of focus, a hidden tab,
  a broken control socket and a video reconnect all release held keys
  and buttons. Re-enable control explicitly after reconnecting. Windows can
  reject input to a higher-integrity application. The host does not elevate.
- In **串流设置**, select a profile and use **应用并重连**. For the dedicated
  [IPv6 desktop](#direct-ipv6-desktop-on-windows) use the separate table above.
  The following profiles retain the display size and set target frame rate and
  average encoder bitrate. Actual throughput depends on content and hardware.
  File replay has a fixed encoded quality. The panel reports encoded video
  throughput, control-socket round-trip time and recovery count. RTT excludes
  video capture, encoding, decoding and presentation time.

| Profile | Frames per second | Target Mbps |
| --- | ---: | ---: |
| 跟随主机 | Host setting | Host setting |
| 省流 | 24 | 6 |
| 均衡 | 30 | 12 |
| 清晰 | 30 | 25 |
| 流畅 | 60 | 32 |
| 游戏 · 60 fps | 60 | 24 |
| 游戏 · 120 fps | 120 | 45 |

## 15-minute game trial

With a current build, run one of these on your own interactive Windows desktop.

```powershell
# Local, view only
.\target\release\sunrise-web.exe --trial
# Or private Tailscale, with keyboard, mouse and touch
.\target\release\sunrise-web.exe --trial --tailscale --allow-input
```

The trial uses loopback TCP 18092, optional private HTTPS 8445, and prefers
UDP 48125 for WebRTC. It refuses a busy HTTPS port, audio, benchmarks and
virtual display management. The host stops after 15 minutes including time
spent waiting for a viewer. Reconnecting or refreshing does not renew it.
Ctrl+C ends the trial early. The countdown is an estimate, enforced by the
host. Opening the link starts video. With the input flag, anyone able to
reach the host with the full link can control the desktop. Keep it private.
Select **启用控制** to play and press **Esc** to release input.

The trial preselects **游戏 · 120 fps** and enables the WebRTC immediate
playout hint. While receiving either game profile over WebRTC, toggle **串流设置 →
Canvas 自绘** to compare renderers without reconnecting. The trial starts
with canvas enabled at 120 fps. Selecting 60 fps starts with native video.
Ordinary launches still use native video by default.
The viewer keeps the native video playing and draws from a cloned track.
The 120 fps VDD canvas requests room for two decoded frames to tolerate a
short main-thread stall. It consumes each frame immediately without waiting
for the queue to fill. Other profiles request one slot. The viewer falls
back to video if the drawing path is unavailable, stalls or overloads
the main thread. In canvas mode **性能**
counts draws and measures the synchronous draw call. Actual display time
remains unknown. For lower bandwidth, choose **游戏 · 60 fps** and
**应用并重连**. Neither profile changes the desktop refresh rate.

### Confirming a WebRTC trial

All trials use WebRTC. Older `--trial` commands can still include
`--rtc-only` with no effect. **性能** shows the ICE state. A successful
handshake alone does not confirm that the player has displayed a frame.

If the screen looks black, press **Esc** to release control. During a live
WebRTC game trial, open **串流设置 → 检查黑屏并请求关键帧**. The button
releases held input and checks a single 32 × 18 sample of the decoded video
locally in the browser. A very dark scene may also look black to this test.
Neither the sample nor the result is saved or transmitted. If the sample
contains colour, compare with **Canvas 自绘** on the same connection. If it
looks black even with a bright desktop, check capture, encode and decode.
An advancing frame counter alone cannot distinguish black pixels from a
visible desktop.

Every trial creates a new `target/sunrise-trials/trial-*.jsonl` under the
host's working directory before opening a private endpoint. The directory
must be writable. Normal launches do not create a report. Keep the report
until you have checked the run. Do not save or forward the host console,
which includes the private link.

- Group records by `stream` within one file. `requested` identifies the selected
  profile and transport. `rtc_connected` records a handshake. Only a non-null
  `renderer` confirms that the connected browser reported frames advancing
  on `canvas` or native `video`. The viewer sends this label on
  its authenticated companion channel even with the panel closed.
- Check `viewer_reason` for the browser's decision and the ICE state it saw
  before closing the peer. If a connection never reaches the host or the
  browser cannot report back, this information may only appear in the viewer.
- For each interval, `fresh_fps` counts newly sampled textures, `encoded_fps`
  includes repeats, and `submitted_fps` counts frames handed to the WebRTC
  writer. Browser display rate is measured separately.
  `mean_encode_us` only uses frames with encoder timing. File replay reports
  null for capture and encoding. Counts survive intervals too short to show
  a rate. For a session average, divide total counts by total measured time
  using `duration_us`, including the final interval.
- For WebRTC, `rtp_packets_sent` and `rtp_bytes_sent` count successful RTP
  sends per interval, including retransmissions and excluding IP/UDP headers.
  `peak_packets_ms` is the largest count in a fixed 1 ms bucket.
  `max_picture_bytes` and `idrs` describe the encoded pictures offered to the
  writer. `target_bps` is the latest requested encoder rate. The passive
  `route` label may be unknown. `rx` holds the latest **cumulative**
  video receiver counters reported during the interval (packets, packets lost,
  frames received, frames decoded, frames dropped, decoded keyframes, PLI and
  NACK counts). Compare successive reports for the same receiver. Do not sum
  them. Missing feedback is null. The counters travel over the authenticated
  companion socket during a visible trial after playback starts, even with
  the panel closed. A request logged as `refresh_requested` is not proof that
  a new keyframe reached the decoder.
- During a public game trial, opening the panel also enables `timings`.
  Each entry pairs the same passive marker's `ws_us`, optional `rtc_us`,
  first arrival at the host (`first`) and the matching frame's `probe_us`.
  `wait_us`, `capture_us`, `encode_us`, `queue_us` and `render_us` describe
  that picture. `ice_us` and `heartbeat_us` are nearby independent readings.
  The browser reports a completed sample on the next panel tick. Compare
  durations within a sample. The journal drops the marker ID.
- Rows are written about once a second and when a session ends. Force-killing
  the host can lose the last interval. The report contains no URLs, IP
  addresses, session keys, SDP, input events or media.

## Game mode

For a dedicated Sunrise display, see [native VDD setup and loopback
tests](native-vdd.md#stream-the-sunrise-display). This mode requires a
local console, uses the IddCx stream directly and limits the viewer to
the two game presets. For a [split-process test](native-vdd.md#local-webrtc-tests)
use `--iddcx --split` in the browser benchmark. Only the dedicated worker
needs access to the display driver. The general desktop paths below are independent.

Build with `scripts/build-web.ps1` and use the same host flags as above.
Start with **串流设置 → 画质 → 游戏 · 60 fps → 应用并重连**. You can
also choose the preset before connecting. Try 120 fps on a high-refresh
display with enough bandwidth. Both are targets at the existing desktop
resolution. The host leaves the display mode and Windows session alone.
The normal quality presets remain available if GPU setup fails.

For a first-person game, start the host with `--allow-input`, click
**启用控制**, then **锁定鼠标** on the picture. Turn the camera without
hitting the edge of the browser. **Esc**, losing pointer lock or focus,
and disconnecting all release control. Re-enable it after reconnecting.
For menus and strategy games, leave the pointer unlocked. Mouse lock needs
browser Pointer Lock support. Windows receives relative SendInput motion,
which is subject to OS settings and the game's input policy. A pinned Parsec
display keeps absolute input so motion cannot cross onto another display.
Selecting game mode never grants input or sound.

- The local native path polls DXGI at the frame deadline on the requested
  monitor (primary by default). An idle initial DXGI timeout or an 8-bit
  format other than BGRA8 selects WGC on that same monitor. The RDP, FFmpeg
  desktop and pinned Parsec paths also use WGC. Each fresh BGRA image is
  copied once on the GPU to keep the capture surface lifetime independent of
  the encoder. HDR and 10-bit DXGI use the existing GPU conversion into BGRA.
  NVENC reads the persistently registered BGRA texture directly. No raw pixel
  readback, FFmpeg subprocess or explicit NV12 pass occurs during live play.
  The WGC device must support NVIDIA hardware encoding. An existing
  `ffmpeg-nvenc` host still validates its configured executable at startup
  for the other presets. A disconnected or minimized RDP session can still
  interrupt capture. The usual Parsec session and binding checks still apply.
- Web SDR capture through WGC or DXGI uses the [quality-tested encoder](media-engine.md#paired-game-quality-test)
  with H.264 P3 at 60 fps or P2 at 120 fps. This includes the default adaptive
  resolution desktop. Direct IddCx capture retains the installed driver's
  encoder settings. The Web SDR path uses ultra-low-latency tuning, CBR, one frame of VBV, no B frames,
  lookahead or multipass. The Web capture worker waits on the current completion
  event before reusing its texture. It has one picture in flight, unlike the
  two-slot throughput experiment. A keyframe request forces a fresh IDR with
  SPS and PPS. The ordinary native profiles keep their P3 path. A busy outgoing video channel skips a capture tick before
  encoding, keeping reference frames intact. Game mode requests a zero
  WebRTC jitter buffer target where supported. The browser determines actual
  buffering.
  The host flag `--rtc-immediate` additionally offers the negotiated
  [RTP playout delay extension](https://webrtc.googlesource.com/src/+/refs/heads/main/docs/native-code/rtp-hdrext/playout-delay/README.md)
  in game mode. When the receiver supports it, each video frame requests
  a 0–0 ms playout range. This asks the receiver to minimize smoothing.
  The browser may still queue pictures, and jitter can cause more drops.
  The switch is off by default and does not affect other profiles, change
  browser settings or grant remote access. An unsupported peer still plays.
  Under load the viewer can skip painting stale decoded images. It still
  decodes the H.264 reference chain and closes each frame.
- During a static scene, live game capture sends a repeat about every
  250 ms or on a refresh request. New textures can be sent at the next
  frame deadline. The WebRTC sender uses RTCP loss, NACK and PLI feedback
  to reduce the NVENC budget from the profile ceiling, down to 2 Mbit/s.
  On congestion the dedicated sender uses absolute per-packet deadlines.
  The [IPv6 desktop](#direct-ipv6-desktop-on-windows) limits the requested
  pacing delay to 6.25 ms at 120 fps or 12.5 ms at 60 fps for four seconds
  after a cut. Other game sessions use the following pacing and recovery
  rules. The pacing budget for a large picture is 6.25 ms at 120 fps and up
  to 24 ms at 60 fps. This bounds requested waits, excluding actual
  socket and scheduling delays. After a second of clean feedback the
  120 fps path shortens the packet spread while preserving the reduced
  encoder target. Renewed loss or stale feedback cancels that change.
  At 120 fps the 45 Mbit/s profile can regain 15% of the current budget
  after at least two seconds of clean reports at most 1.5 seconds apart,
  with RTCP RTT within 6 ms of its best clean sample. Repeated congestion
  within 15 seconds disables that faster recovery for 20 seconds. Other
  increases use the conservative five-second interval. The ceiling and
  congestion reductions stay the same. The sender coalesces repeated
  keyframe requests and retains encoded reference pictures. A missing
  fragment can prevent a whole frame from reaching the decoder even
  when ICE is connected and the packet counter advances.
- Every five seconds the game path logs encoded fps, the rate of frames
  sampled from a new source frame (`fresh_fps`), and mean encoding time
  (`mean_encode_us`). An idle screen can reuse many textures. Neither the
  encode time nor the control RTT measures input-to-display latency.

## Finding the source of lag

During playback, choose **性能** in the header or fullscreen toolbar. Compare
the same moving scene for 15 seconds on native video and then on Canvas
when available. Keep the quality fixed. The panel starts hidden, accepts no pointer input,
and needs no additional permission. It updates about every 750 ms. A dash
means a measurement is unavailable or still warming up.

| Readout | Interpretation |
| --- | --- |
| 新画面 / 主机输出 / 播放 | Fresh desktop samples, encoded frames reaching the transport and browser playback per second. A static desktop may legitimately reuse textures. |
| WGC 新帧等待 / DXGI 新帧等待 | In game mode this spans WGC acquisition or DXGI LastPresentTime to encode start, including pacing. WGC uses the earlier of SystemRelativeTime and observed callback entry. With a missing or unusable timestamp only callback delivery can be timed. A texture reused without a new callback never qualifies. Ordinary DXGI shows acquisition and staging time. |
| 编码均值 / 峰值 | Mean and maximum native encoder call time over the interval. FFmpeg exposes only the combined source call time because it can prefeed several inputs. |
| 主机排队 / 主机跳采 | Time from encoder return to dequeue by the video transport, and game ticks skipped while its one-frame channel was full. |
| 控制 / ICE 往返 | Round trip over the authenticated companion WebSocket and the selected WebRTC candidate pair when available. The two can take different paths. |
| 同次回声 | The same passive marker over WebSocket and an optional WebRTC data channel. The last label identifies the copy that marked the frame on the host. A missing channel or lost echo leaves the other path usable. |
| WebRTC | 收齐 → 提交合成 spans receipt of the last packet through submission for composition, including decode. 提交 → 预计显示 spans submission through estimated display. The jitter and decode rows use separate receiver counters and overlap these intervals. |

**探测往返** sends a marker without injecting input. With control enabled,
**输入后首帧** samples real input instead. Move the pointer or drag a window
to generate samples. The marker follows the input on the same ordered
connection. The host returns the media timestamp of the first fresh sample
after the marker. The browser matches that exact RTP timestamp
and measures elapsed time on its own clock. The endpoint is estimated display
time for native video and draw completion for Canvas. This cannot establish
that an application processed the event or that a physical display lit up.
Unmatched probes expire. FFmpeg cannot reliably associate output with a fresh
input sample, so the probe is unavailable there. Replay tests use file reads.

**主机 / 收发 / 播放** partitions the same matched sample in milliseconds.
The four host durations run from receipt of the marker to a new source
timestamp, from that timestamp to encode start, from encode start to the
completed access unit, then to dequeue for transport. The client duration
starts at receipt of the last RTP packet of that frame.
Subtracting host and client durations from
the total leaves a combined residual including the control uplink, framing,
transport, and scheduling. This is not a one-way network measurement.
When a browser omits the receive time, Canvas can still show **等新帧**
and **其余耗时**. The first is the host wait for a fresh sample. The
second includes everything else in that same round trip, including the
control uplink. Missing or inconsistent host timings hide this breakdown.
Decode and render measurements are contained within client playback and
must not be added again. Each sample is joined by frame key. Absolute clocks,
input and media are excluded from the data-trace attribute.

### Local Web latency test

Build normally. Use Python with Playwright, a local Chromium-based browser
with H.264 support, FFmpeg and exactly 60 raw 1080p I420 game frames.

```powershell
$hostExe = '.\target\release\sunrise-web.exe'
$clip = '.\target\game.i420'
python scripts/web-latency.py $hostExe --chrome $browser --ffmpeg $ffmpeg --gpu $clip
python scripts/web-latency.py $hostExe --chrome $browser --ffmpeg $ffmpeg --window $clip
```

The first command loops preloaded GPU textures. The second briefly shows
a 1080p popup and captures only that popup through WGC. Both use a single
GPU copy to replay each reference frame. A temporary BGRA file is removed
on normal exit. The benchmark flags accept only loopback, game profiles
and read-only playback, using ephemeral ports. Neither mode opens a monitor
capture if the test source fails. The headless browser tests WebRTC
at 60 and 120 fps. For a single case, append `--fps 120`. Each invocation
starts a fresh host and browser, so incomplete cases can be tested separately.

The window fixture returns a local `wgc` summary for its entire lifetime,
including warmup and shutdown. Compare successful presents, busy or occluded
presents, delivered callbacks, and callbacks taken by the encoder. A newer
callback can replace one pending sample. Among taken frames, `after_callback`
counts timestamps between callback entry and the encoder poll,
`invalid_at_poll` counts nonzero timestamps that still cannot be converted
at the poll (including future values), and `missing_stamp` counts absent or
zero values. These three categories use callback time and are disjoint.
Here freshness means delivery of a texture, not evidence of changed pixels.
The first sampled frame can precede a visible response to a game action.
When no probe matches, the ordinary probe test keeps the frame rates and reports failure.

Each `latency_ms` array reports [count, median, nearest-rank p95] in ms for
exactly matched probes after warmup. Separate percentiles do not add up.
Compare matched counts with requests. Compositor coalescing can hide
frames, especially at 120 fps. With instrumented WebRTC Canvas playback,
`play_fps` divides completed draws by the full monotonic observation time,
including freezes. `panel_play_fps` retains the arithmetic mean of the
panel readings. Other modes report the panel mean as `play_fps`.
For a software-only transport check, replace the clip
options with --replay and an inspected local Annex B stream. This uses the
normal local file server on port 18091, without GPU timing.

#### WebRTC playout comparison

Use the same 60 fps clip and the same browser in four fresh processes.
Run the baseline, the immediate mode twice, then the baseline again.

```powershell
foreach ($playout in 'baseline', 'immediate', 'immediate', 'baseline') {
    python scripts/web-latency.py $hostExe --chrome $browser --ffmpeg $ffmpeg --window $clip --fps 60 --seconds 30 --rtc-playout $playout
}
```

Both modes request a zero receiver jitter buffer target where available.
Only `immediate` enables `--rtc-immediate`. The benchmark checks the actual
SDP answer and fails if the requested extension was not negotiated.
The extra JavaScript collector runs only in the isolated benchmark tab.
A playout comparison can still report valid browser samples with zero
matched probes. In that case no probe round trip is available.

- `latency_ms.client` retains the exact marker matches and the original
  [count, median, p95] format. There can be far fewer probes than frames.
- `rtc.ms` uses **[count, mean, median, p95]** per series, in milliseconds.
  `all` measures receive to predicted display on all callbacks with both
  timestamps. `total` uses only frames with a consistent split. On each
  such frame, `total = to_submit + display` and `to_submit = decode + other`.
  `decode` is the browser's processingDuration. `other` can include both
  pre-decode and post-decode waits. `gap` is the spacing between estimated
  display times. A missed callback is distinct from a dropped frame.
- `rtc.inbound` uses differences between two getStats snapshots. Jitter
  buffer residence starts at the **first** packet, while the per-frame
  measurement starts at the **last**. Assembly, jitter buffer residence
  and processing overlap. Never sum their averages or subtract them from
  a matched frame. Missing browser counters remain null.

See [video callback metadata](https://developer.mozilla.org/en-US/docs/Web/API/HTMLVideoElement/requestVideoFrameCallback)
and [inbound WebRTC statistics](https://www.w3.org/TR/webrtc-stats/).

#### Comparing native video and canvas

Use an isolated headless Chromium browser and FFmpeg with libx264. These
commands generate numbered 1080p test patterns, with no external media.

```powershell
foreach ($fps in 60, 120) {
    foreach ($mode in 'video', 'pair', 'swap') {
        python scripts/web-latency.py $hostExe --chrome $browser --ffmpeg $ffmpeg --fps $fps --seconds 12 --rtc-render $mode
        if ($LASTEXITCODE) { throw 'Render comparison failed' }
    }
}
```

The script uses `--bench-replay --rtc-immediate` on ephemeral loopback
ports. This mode requires an inspected Annex B file, refuses desktop
capture, audio, input and Tailscale, and paces the same 256 pictures at
the selected game rate. Normal file replay remains at 30 fps. On a
CPU-limited machine, add `--render-height 360` to every command.

- `video` measures the native element alone. Compare `rtc.render.decoded_fps`,
  `raf_fps` and `rtc.ms.all` across rates. A 120 fps source does not establish
  a 120 Hz display. Use the measured rates to assess overload.
- `pair` adds a MediaStreamTrackProcessor on a clone of the same received
  track. It draws decoded frames immediately on a 2D canvas with a one-frame
  queue. `swap` exchanges the left and right sides. These modes sample the
  composite of just the isolated test tab in memory via Chromium's
  [screencast API](https://chromedevtools.github.io/devtools-protocol/tot/Page/#method-startScreencast).
  Each side has a frame number and an inverted check row. No samples
  are saved. The script rejects a run with fewer than 60 valid pairs or
  less than 90% valid markers.
- `rtc.render.composite` counts newer, tied and older canvas pictures.
  Positive `mean_frames` favors canvas. Deltas wrap at 256 and exclude
  jumps over 12 pictures. These are **relative frame indices** in sampled
  composites. Sampling adds load, and consecutive samples can repeat.
  Do not multiply by a nominal frame period to claim a display latency.
- `start_minus_submit_ms` compares draw start with native submission for
  frames matched by [RTP timestamp](https://developer.mozilla.org/en-US/docs/Web/API/VideoFrame/metadata).
  `draw_ms` measures synchronous API duration. Neither measures scanout.
  A browser can omit RTP metadata or ignore the desynchronized hint.

Run `python scripts/test_rtc_render.py` for marker and rollover checks.

#### Route sampling

With `--tailscale`, a visible panel samples local `tailscale status --json` at
most every ten seconds per stream. The peer comes from the outgoing
WebRTC media destination.
Only the path category reaches the viewer. Missing or inactive peers show
an unknown route. No active pings, desktop pixels, key codes, peer names or
addresses are included in telemetry. Reconnecting clears old browser samples.

### A single long frame about two minutes after opening Edge

On one Windows setup, delayed browser GPU discovery interrupted D3D
decoding for about 90 ms while video packets continued to arrive.
See the [timing comparison](native-vdd.md#investigating-a-pause-near-browser-startup-plus-two-minutes).
If this matches a trace, try a separate Edge process on the receiving PC.
The following PowerShell example opens a blank tab with a distinct profile.
It does not send the private Sunrise link through the command line.

```powershell
$edge = "${env:ProgramFiles(x86)}\Microsoft\Edge\Application\msedge.exe"
$profilePath = Join-Path $env:TEMP ("sunrise-edge-" + [guid]::NewGuid())
& $edge "--user-data-dir=$profilePath" --collect-dawn-info-eagerly --no-delay-for-dx12-vulkan-info-collection about:blank
```

Paste the private link only inside that browser. The flags request early
graphics queries in builds that support them. The site cannot change the
startup flags of an existing browser. Closing this browser ends the
experiment. The profile directory can remain on disk, so keep it private.

## Recovering during playback

**中断后自动恢复** is on by default. The player starts automatic recovery
only after a picture has appeared. A failed initial connection reports the
error and stops. **更换链接** clears the current code from the disconnected
viewer so you can paste a newly generated link.

When automatic recovery is on, after 1.5 seconds without a new displayed frame
on a connected WebRTC peer the viewer releases input and resumes a paused video
element. In a game trial it also requests a keyframe over the companion socket.
The automatic attempt runs once per stall. The host accepts at most one extra
request per two seconds per stream. This does not extend the trial or reset
the watchdog. Enable input again only after the picture recovers.

With automatic recovery enabled, a closed or failed peer or a visible
tab with no new picture for 4.5 seconds triggers a fresh WebRTC connection.
The player keeps the applied quality and starts in view-only mode. Each
manual connection allows at most two automatic attempts, including any
replacement peer that fails to show its first frame. Stopping or changing
the connection cancels a pending attempt. If a VDD canvas stalls while
the native video is still advancing, the viewer can switch to native video
on the same track.

While a retry is available, the VDD viewer watches for a previously
observed companion becoming unavailable.
When both Canvas and native video stop advancing, the viewer can make one
read-only `POST /media-idle` after 75 ms of joint silence. The usual origin
and bearer checks apply. Only a 204 response indicating no active session
and a free media slot allows retry at 100 ms. A busy host responds with 200.
Redirects, transport errors, unsupported hosts and stale replies cannot
shorten the timeout. Without confirmation the viewer can retry at 550 ms
(two 250 ms idle heartbeats plus a margin). The clock starts at the first
observation of the loss. Activity on either sink restarts it and invalidates
an old reply. The normal 4.5 second video timeout still
applies while waiting for that evidence. If a working companion has never
been observed, the missing-companion threshold remains one second.
With the companion still connected, a 1.25 second threshold applies only
when the native video has not advanced at the check and a fresh pair of
host counters shows increasing encoded bytes since playback stalled.
Otherwise the normal 4.5 second threshold applies. A VDD-only 25 ms
timer rechecks startup and suspected stalls. The healthy stream keeps
its normal telemetry interval. Actual recovery also includes detection,
releasing the old lease and waiting for the replacement peer's first frame.

A visible VDD game can keep drawing old pictures even though the host
continues to encode. For Canvas, the viewer reads the picture's RTP
timestamp after slow draws. It looks for at least three successive
50–500 ms intervals spanning at least 650 ms, with the video clock
advancing less than half as fast as the draw clock in each interval.
Only then can the watchdog request extra companion samples at least
150 ms apart. The viewer requires a recent pair of increasing host byte
counts during this slowdown before starting another WebRTC connection.
The same limit of two attempts applies. Missing
timestamps, normal cadence or a visibility change clear the evidence.
An idle desktop can send pictures every 250 ms with matching RTP
progress and stay connected.

The viewer samples playback every 750 ms. Passive VDD probes rotate
through 25 offsets from this timer to sample different parts of the
refresh cycle. Input markers still follow the event immediately. A hidden
tab gets a fresh observation window when it returns to the foreground.

During foreground VDD playback the viewer compares wall time with the
monotonic browser clock. A clock step of at least 250 ms in either
direction and a callback gap of at least 350 ms in the same sample or
within the following 2.2 seconds indicate a possible clock-related pause.
With a retry available, recovery enabled and the game companion
connected, the viewer releases held input and requests a keyframe on
resume. A non-trial VDD game lease accepts at most one such request every
two seconds after streaming starts. The viewer allows 300 ms for playback
to resume before a stall retry. After a pause shorter than 1.2 seconds,
one more gap of at least 350 ms ending within 1.2 seconds can renew this
grace period once. A closed or failed peer bypasses it. The last frame
timestamp and monotonic timeout remain intact.

For a VDD browser on the host itself, the authenticated companion checks
for echo support once. A host clock step of at least 250 ms opens a
2.2-second window for numbered page checks. If a reply remains outstanding
for at least 25 ms, Sunrise temporarily slows new capture requests to one
every 400 ms, with keyframe requests allowed through. A late reply after
350 ms can trigger a fresh keyframe. A prompt reply to a fresh check,
socket teardown or expiry restores normal capture. This keeps the H.264
reference chain intact. Remote viewers have independent clocks and never
use this host-side throttle. See the [paired pause test](native-vdd.md#testing-two-pauses-around-a-clock-correction).

## Reconnecting from a laptop

For browser-only viewing, start the host in your signed-in local Windows desktop.
When the viewer identifies an RDP desktop, keep the RDP window visible.
Minimizing it can leave a black picture even with a steady frame counter.
Keep that desktop active. Closing an RDP client can leave the host in a disconnected
session even while the web page is still reachable. A virtual monitor alone does
not reconnect that session. If you recognize the offline-session message, restore
the same desktop with your Windows account. Return to the original browser tab
and choose **重新连接**. A restart generates a new private link. The viewer
cannot sign in, unlock the PC or switch sessions. Keep physical access to the
active desktop private.

## On-demand Parsec virtual display

Experimental Windows mode for a host with **Parsec VDD 0.45** already installed.
Run it from your own unlocked local console. It works without an RDP client.
It cannot activate a disconnected session, log in, unlock Windows or switch
desktops. The Rust host uses the
[community-documented VDD interface](https://github.com/nomi-san/parsec-vdd/blob/main/docs/PARSEC_VDD_RE.md).
It never installs, resets or updates the driver.

Use this mode only when the adapter is idle. Check for other display managers
such as ParsecVDisplay before starting. Sunrise requires exclusive device access
and checks for existing Parsec screens, including present but inactive monitors.
For an existing extended screen use [the capture-only mode below](#viewing-an-existing-parsec-virtual-display).
Adding or removing a monitor can briefly blank a screen or rearrange windows.
The other screens can stay visible to people nearby. Sunrise leaves monitor
power, primary display selection and app placement to Windows.

Run the preflight first. It checks the console, device and version without
creating a display or capturing video.

```powershell
$web = '.\target\release\sunrise-web.exe'
& $web --check-managed-parsec
```

After it passes, run a single local test when it is safe to change the layout.
This creates one output, samples 20 WGC frames in memory, reports visibility
and timestamp counts, then releases the output and checks removal. Neither
command opens a listener, creates a link, needs FFmpeg or saves images.

```powershell
& $web --probe-managed-parsec
```

For regular viewing, build the full Web host as above. Use a trusted FFmpeg
with H.264 NVENC and leave `SUNRISE_VIDEO_SOURCE` unset or set to
`ffmpeg-nvenc`. Omit `--tailscale` to run on loopback.

```powershell
$env:SUNRISE_FFMPEG = (Get-Command ffmpeg.exe -CommandType Application).Source
& $web --manage-parsec --tailscale
```

The host starts idle. An authenticated video session creates one screen.
Windows must expose it as a single active, unmirrored output within five
seconds of creation. Sunrise pins capture to the returned target and removes
only the slot allocated to this session. A missing or ambiguous output stops
capture without falling back to another screen. The viewer shows **按需虚拟屏**.
Sound and control remain off by default. If granted, they apply to the entire
user session.

To allow mouse, keyboard and touch gestures without audio, start the full
host with the following flags instead. Only share the full link with a
trusted viewer. Anyone who can reach this host and has the link can control
the signed-in desktop.

```powershell
& $web --manage-parsec --allow-input --tailscale
```

Choose **启用控制** once you see **按需虚拟屏**. Click your target app to
focus it before typing. The host checks the captured display again when
enabling control. It maps pointer positions to that display, including
negative desktop coordinates. Windows still sends keys to the foreground
app, which could be on another monitor. Press **Esc** to release control.
After a reconnect, explicitly enable control again.

An explicit stop received for the active session starts cleanup after capture
ends. A quality change or lost video connection allows up to
15 seconds after capture ends to reuse the screen. After that Sunrise removes
the output. Driver operations can take several seconds. Ctrl+C requests cleanup
even during the reconnect interval. If removal cannot be verified, check the
local display state before retrying.

## Viewing an existing Parsec virtual display

Use this mode for a Windows desktop that already has a single active, extended
Parsec VDD screen. Run Sunrise in your signed-in local console session. Once
started there, Sunrise can stream that screen without an RDP client. It leaves
the display layout, power state and Windows sign-in unchanged. Windows and apps
on any other screen stay on that screen. Place the app you want to see on the
virtual screen first.

The two checks below run locally without opening a port or generating a link.
The first checks the session, adapter and display path using metadata alone.
The second opens Windows Graphics Capture (WGC) and samples brightness in
memory for about one second. It reports counts and saves no images. A static
desktop can have one distinct timestamp. If all samples are near black, try a
bright window on the virtual display before repeating the probe.

```powershell
$web = '.\target\release\sunrise-web.exe'
& $web --check-parsec
& $web --probe-parsec
```

After both checks pass, use a trusted local FFmpeg build with H.264 NVENC.
The command below starts a silent, view-only session on the private tailnet.
Omit `--tailscale` to test on loopback.

```powershell
$env:SUNRISE_FFMPEG = (Get-Command ffmpeg.exe -CommandType Application).Source
& $web --parsec --tailscale
```

The display selection limits video capture. If you explicitly enable audio or
control, those permissions still apply to the Windows session as a whole.
The host pins WGC to the verified monitor handle and uses FFmpeg/NVENC. This
mode overrides numeric monitor and capture backend preferences. Leave
`SUNRISE_VIDEO_SOURCE` unset or set it to `ffmpeg-nvenc`. The initial encoder
feed allows up to eight frames by default. The usual quality profiles apply.

The host refuses to start if the adapter is missing or ambiguous, the
selected source is cloned, or the host runs inside RDP. It checks the
binding again when a viewer connects, when capture starts and once per
second during streaming. Losing the selected display stops the stream.
Reconnects require the same binding. If Windows reassigns the display, run
the checks again and restart the host to receive a fresh link. No physical
display fallback is attempted. This mode does not install or activate a
virtual display, hide the physical monitor, unlock Windows or switch sessions.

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

For interactive WGC streaming the encoder samples the newest available raw
desktop image. A newer capture replaces an unread image, so dragging a window
doesn't leave a queue of old positions to play back. Idle capture reuses the
previous pixel buffer. The live FFmpeg NVENC path requests zero output delay
and disables lookahead. Encoded H.264 frames still travel in order.

To compare responsiveness, keep the display resolution, quality profile and
transport fixed. Try dragging a window, then stop abruptly and watch for
continued motion. The viewer's RTT measures a control exchange. It excludes
the time spent acquiring, encoding, decoding and presenting the next image.

## Repeatable tests

For the offline browser test, supply Python Playwright, local Chrome and FFmpeg
with libx264. The script uses only a moving test pattern and keeps artifacts under
target/web-smoke. It checks authorization, a changing image, exclusive viewing,
fullscreen, stop, an immediate reconnect with a delayed stop, a late session id
and simulated disconnected-session replies. Desktop signaling tests use
emulated screens at 100%, 125% and 150% scale. Skip --chrome to use
Playwright's installed browser.

```powershell
cargo test --workspace --locked
python scripts/web-smoke.py target/release/sunrise-web.exe --chrome "$env:ProgramFiles/Google/Chrome/Application/chrome.exe"
$env:SUNRISE_H264_PATH = "$PWD/target/web-smoke/test.h264"
cargo run -p sunrise-daemon -- h264-inspect --input $env:SUNRISE_H264_PATH --require-idr --require-parameter-sets
cargo test --locked -p sunrise-web udp_round_trip -- --ignored --nocapture
```

To check real desktop video in isolation, first build the embedded viewer
and run `cargo test --release --locked -p sunrise-web --features native-nvenc --no-run`.
Use the printed test executable in two terminals with `SUNRISE_DOMAIN`
unset. In the ordinary terminal set `$env:SUNRISE_TEST_DESKTOP_ROLE='viewer'`
and run the executable with `--ignored --exact tests::desktop_video_loopback --nocapture`.
In the device-access terminal set the same variable to the waiting host's
numeric PID and run the same test. It shares the unlocked VDD on IPv6
loopback only, without input or audio. Keep the printed link private.
Check **收到的画面** after changing sizes, switch to both direct profiles,
then back to automatic. Stop the viewer host to release the worker.
Set `SUNRISE_TEST_EMPTY_LEASE=1` only in the test worker to simulate a single
empty IddCx request. Check that the first direct stream shows the WGC notice
and the next connection can still use the same worker.

For the bandwidth test use the same test executable in an ordinary console
with no other loopback test on port 18091. It runs NVENC on synthetic BGRA
frames and never opens a display, an input worker or an audio endpoint.
The Rust fixture binds only to IPv6 loopback. It adds 10 ms each way and
limits the video queue to 48 ms. Over 57 seconds it changes the downstream
rate from 80 to 15 Mbps and back twice. It leaves the host network settings
alone. Supply the test executable path in `$testHost` and a browser executable
path in `$chrome`.

```powershell
rustc --edition 2024 -O scripts/rtc-capacity.rs -o target/rtc-capacity.exe
ffmpeg -f lavfi -i "mandelbrot=size=1920x1080:rate=60" -frames:v 60 -vf "format=gray,drawgrid=w=64:h=64:t=1:c=white@0.4" -pix_fmt bgra -f rawvideo target/capacity.bgra
python scripts/web-capacity.py $testHost target/capacity.bgra --chrome $chrome
python scripts/web-capacity.py $testHost target/capacity.bgra --chrome $chrome --cap 12
python scripts/web-capacity.py $testHost target/capacity.bgra --chrome $chrome --preference stable
python scripts/web-capacity.py $testHost target/capacity.bgra --chrome $chrome --preference quality
python scripts/web-capacity.py $testHost target/capacity.bgra --chrome $chrome --switch
cargo test --locked --release -p sunrise-media-engine --lib web_sdr_ -- --ignored --nocapture --test-threads=1
```

The switch test checks all three choices on a single peer connection.
The hardware tests require NVENC, ffprobe and ffmpeg. They check the color
tags and decoded patch values across bitrate changes, a still reference at
60 and 120 fps, and explicit decoder refresh after a rate cut.

Each output row covers one second. Compare freeze duration (`pause`, in ms),
freeze count, decoded fps, lost packets, the encoder target and received
throughput (`rx`, in Mbps). The longest gap between Canvas draw calls
(`draw_gap_ms`) can reveal short hitches that escape the browser's freeze
counter. It is null when no draw interval ended during the sample, including
on native video. This measures draw scheduling before display scanout.
The synthetic clip and shaped link
are for repeatable comparisons. Verify actual image quality on the client.

For an isolated Chrome loopback test, add `--recovery` to the Python command.
It tests both loss of a real local WebRTC peer and loss of video without a close
notification, the two-attempt limit and cancellation during recovery.
The test launches its own browser instance with loopback ICE enabled and mDNS address hiding disabled.
Use those flags only in the isolated test environment.

Add `--devices` to the script with Playwright 1.48 or later to simulate a
permitted device socket in the browser. It checks decoded stereo samples,
volume, game profile switching, pointer lock and release, simultaneous mouse
buttons, touch mapping, keyboard input, focus loss and narrow layouts.
It also simulates keyboard lock approval and denial, late replies after
focus loss, controller discovery, an elevated menu, and accepted and
denied requests to return to the previous ordinary window. The optional
administrator tests simulate refusal, explicit approval, fullscreen,
focus loss, pause, resume, timeout, Enter submission and clearing both
password and code fields. Desktop checks
also cover native-size pointer mapping and local consumption of a resume click.
These checks never inject input on the host. A Windows
hardware test should also verify WebRTC playback using a separate laptop,
a disposable text editor window and a short sound played through the default
speaker device. Disconnect with a modifier held and verify it is released.
Run a video-only instance separately and verify device controls are absent.

To test without desktop capture, set SUNRISE_VIDEO_SOURCE=file and SUNRISE_H264_PATH
to an inspected 30 fps Annex B stream starting with SPS, PPS and IDR. The client marks
it as a test video. File mode never activates on desktop failure.

## Implementation notes

Rust owns the native host, browser logic and viewer lifecycle. wasm-bindgen provides
JavaScript bindings. Chrome or Edge performs H.264 decoding. SDP offers contain one
receive-only video track. The IPv6 trial and local game benchmark
also accept one optional SCTP section for passive markers. A lossy, unordered
data channel can carry a copy of the numeric marker. The first arrival arms
one measurement. The authenticated WebSocket collects the exact frame ID
even if video beats both echoes. This channel cannot send input, change
settings or request refreshes. The default host uses no ICE server and
listens on loopback.
An optional same-origin WebSocket serves measurements, input and speaker
packets. The first message must present the bearer
and current session ID within three seconds. It allows one socket per video
session. Missing heartbeats close the socket after two seconds during
active pinned game or IPv6 desktop control and five seconds otherwise. Session teardown revokes
it. No keys or audio samples are logged.

The authenticated WebRTC offer returns
HTTP 423 before capture when Windows reports WTSDisconnected for the host's
own session. The stop route remains available. Test video replay skips the check.

The viewer waits up to four seconds for pending signaling cleanup before a new
attempt. A session lease limits playback to one viewer. The capture thread separately
owns an exclusive permit through encoder teardown, with a bounded wait for a
new worker. Start a new host to revoke a link.
