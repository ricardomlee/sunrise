# Sunrise Web preview

The Web host runs independently of the GameStream daemon. It needs an
interactive desktop in the intended Windows session. It never switches sessions,
installs a driver, enables a firewall rule, or captures a microphone. The default is silent, view-only streaming.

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
  clipboard sync and gamepads are unavailable.
- Use **Esc** or **释放控制** to release input. Loss of focus, a hidden tab,
  a broken control socket and a video transport switch all release held keys
  and buttons. Re-enable control explicitly after reconnecting. Windows can
  reject input to a higher-integrity application. The host does not elevate.
- In **串流设置**, select a profile and use **应用并重连**. Native NVENC and FFmpeg
  NVENC retain the display dimensions. The choices set target frame rate and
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
The viewer keeps the native video playing, draws from a clone of the same
track with a one-frame queue, and falls back to video if the drawing path is
unavailable, stalls or overloads the main thread. In canvas mode **性能**
counts draws and measures the synchronous draw call. Actual display time
remains unknown. For lower bandwidth, choose **游戏 · 60 fps** and
**应用并重连**. Neither profile changes the desktop refresh rate.

### Confirming a WebRTC trial

Add `--rtc-only` to a `--trial` command when measuring WebRTC. This option
keeps the same access permissions. The host denies HTTP video requests and
the viewer stops with the reason if WebRTC fails. The native video renderer
is still available on the same WebRTC track. Without this option, automatic
recovery stays enabled by default. **性能** shows the current ICE state or
the reason for switching to WebCodecs. A manual WebCodecs choice is labeled
separately.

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
  on `canvas`, native `video` or `webcodecs`. The viewer sends this label on
  its authenticated companion channel even with the panel closed.
- Check `viewer_reason` for the browser's decision and the ICE state it saw
  before closing the peer. If a connection never reaches the host or the
  browser cannot report back, this information may only appear in the viewer.
- For each interval, `fresh_fps` counts newly sampled textures, `encoded_fps`
  includes repeats, and `submitted_fps` counts frames handed to the WebRTC
  writer or HTTP response queue. Browser display rate is measured separately.
  `mean_encode_us` only uses frames with encoder timing. File replay reports
  null for capture and encoding. Counts survive intervals too short to show
  a rate. For a session average, divide total counts by total measured time
  using `duration_us`, including the final interval.
- For WebRTC, `rtp_packets_sent` counts successful RTP datagram sends per
  interval, including retransmissions. `rx` holds the latest **cumulative**
  video receiver counters reported during the interval (packets, packets lost,
  frames received, frames decoded, frames dropped, decoded keyframes, PLI and
  NACK counts). Compare successive reports for the same receiver. Do not sum
  them. Missing feedback is null. The counters travel over the authenticated
  companion socket during a visible trial after playback starts, even with
  the panel closed. A request logged as `refresh_requested` is not proof that
  a new keyframe reached the decoder.
- Rows are written about once a second and when a session ends. Force-killing
  the host can lose the last interval. The report contains no URLs, IP
  addresses, session keys, SDP, input events or media.

## Game mode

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
- Both game profiles use the [quality-tested encoder](media-engine.md#paired-game-quality-test)
  with H.264 P2, ultra-low-latency tuning, CBR, one frame of VBV, no B frames,
  lookahead or multipass. The Web capture worker waits on the current completion
  event before reusing its texture. It has one picture in flight, unlike the
  two-slot throughput experiment. A keyframe request forces a fresh IDR with
  SPS and PPS. The ordinary native profiles keep their P3 path. A busy outgoing video channel skips a capture tick before
  encoding, keeping reference frames intact. Game mode requests a zero
  WebRTC jitter buffer target where supported. The browser determines actual
  buffering. Automatic WebCodecs fallback keeps the same game preset.
  The host flag `--rtc-immediate` additionally offers the negotiated
  [RTP playout delay extension](https://webrtc.googlesource.com/src/+/refs/heads/main/docs/native-code/rtp-hdrext/playout-delay/README.md)
  in game mode. When the receiver supports it, each video frame requests
  a 0–0 ms playout range. This asks the receiver to minimize smoothing.
  The browser may still queue pictures, and jitter can cause more drops.
  The switch is off by default and does not affect other profiles, change
  browser settings or grant remote access. An unsupported peer still plays.
  Under load the viewer can skip painting stale decoded images. It still
  decodes the H.264 reference chain and closes each frame.
- Every five seconds the game path logs encoded fps, the rate of frames
  sampled from a new source frame (`fresh_fps`), and mean encoding time
  (`mean_encode_us`). An idle screen can reuse many textures. Neither the
  encode time nor the control RTT measures input-to-display latency.

## Finding the source of lag

During playback, choose **性能** in the header or fullscreen toolbar. Compare
the same moving scene for 15 seconds on WebRTC and then on WebCodecs with
the same quality preset. The panel starts hidden, accepts no pointer input,
and needs no additional permission. It updates about every 750 ms. A dash
means a measurement is unavailable or still warming up.

| Readout | Interpretation |
| --- | --- |
| 新画面 / 主机输出 / 播放 | Fresh desktop samples, encoded frames reaching the transport and browser playback per second. A static desktop may legitimately reuse textures. |
| WGC 新帧等待 / DXGI 新帧等待 | In game mode this spans WGC acquisition or DXGI LastPresentTime to encode start, including pacing. WGC uses the earlier of SystemRelativeTime and observed callback entry. With a missing or unusable timestamp only callback delivery can be timed. A texture reused without a new callback never qualifies. Ordinary DXGI shows acquisition and staging time. |
| 编码均值 / 峰值 | Mean and maximum native encoder call time over the interval. FFmpeg exposes only the combined source call time because it can prefeed several inputs. |
| 主机排队 / 主机跳采 | Time from encoder return to dequeue by the video transport, and game ticks skipped while its one-frame channel was full. |
| 控制 / ICE 往返 | Round trip over the authenticated companion WebSocket and the selected WebRTC candidate pair when available. The two can take different paths. |
| WebRTC | 收齐 → 提交合成 spans receipt of the last packet through submission for composition, including decode. 提交 → 预计显示 spans submission through estimated display. The jitter and decode rows use separate receiver counters and overlap these intervals. |
| WebCodecs | Peak decoder queue at submission, time from submission to output callback, synchronous canvas draw time and skipped paints. |

**探测往返** sends a marker without injecting input. With control enabled,
**输入后首帧** samples real input instead. Move the pointer or drag a window
to generate samples. The marker follows the input on the same ordered
connection. The host returns the media timestamp of the first fresh sample
after the marker. The browser matches that exact RTP or WebCodecs timestamp
and measures elapsed time on its own clock. The endpoint is estimated display
time for WebRTC and draw completion for WebCodecs. This cannot establish
that an application processed the event or that a physical display lit up.
Unmatched probes expire. FFmpeg cannot reliably associate output with a fresh
input sample, so the probe is unavailable there. Replay tests use file reads.

**主机 / 收发 / 播放** partitions the same matched sample in milliseconds.
The four host durations run from receipt of the marker to a new source
timestamp, from that timestamp to encode start, from encode start to the
completed access unit, then to dequeue for transport. The client duration
starts at receipt of the last RTP packet or delivery of a complete HTTP
packet to the viewer parser. Subtracting host and client durations from
the total leaves a combined residual including the control uplink, framing,
transport, and scheduling. This is not a one-way network measurement.
Missing browser timestamps or negative residuals leave the split unavailable.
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
capture if the test source fails. The headless browser tries each transport
at 60 and 120 fps. A fallback fails the trial rather than changing labels.
For a single case, append e.g. `--fps 120 --route WebRTC`. Each invocation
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
Compare matched counts against requests: compositor coalescing can hide
frames, especially at 120 fps. Read play_fps as the browser playback counter,
not panel refresh. For a software-only transport check, replace the clip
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
SDP answer and fails on unnegotiated hints or a fallback to WebCodecs.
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
most every ten seconds per stream. The peer comes from the outgoing media
destination for WebRTC or Serve's single forwarded address for WebCodecs.
Only the path category reaches the viewer. Missing or inactive peers show
an unknown route. No active pings, desktop pixels, key codes, peer names or
addresses are included in telemetry. Reconnection and transport changes
discard old browser samples.

## Recovering during playback

The settings panel can disable automatic recovery after a picture has appeared.
Initial connection can still try the fallback. **更换链接** clears the current
code from the disconnected viewer so you can paste a newly generated link.

When automatic recovery is on, after 1.5 seconds without a new displayed frame
on a connected WebRTC peer the viewer releases input and resumes a paused video
element. In a game trial it also requests a keyframe over the companion socket.
The automatic attempt runs once per stall. The host accepts at most one extra
request per two seconds per stream. This does not extend the trial or reset
the watchdog. Enable input again only after the picture recovers.

In normal mode a live WebRTC stream switches to the same-origin WebCodecs path
if the peer closes or fails, or if the visible tab stops presenting new frames
for 4.5 seconds. A WebRTC-only trial stops instead.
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
ends. A transport switch, quality change or lost video connection allows up to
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

Add `--devices` to the script with Playwright 1.48 or later to simulate a
permitted device socket in the browser. It checks decoded stereo samples,
volume, game profile switching, pointer lock and release, simultaneous mouse
buttons, touch mapping, keyboard input, focus loss and narrow layouts.
These checks never inject input on the host. A Windows
hardware test should also verify both transports using a separate laptop,
a disposable text editor window and a short sound played through the default
speaker device. Disconnect with a modifier held and verify it is released.
Run a video-only instance separately and verify device controls are absent.

To test without desktop capture, set SUNRISE_VIDEO_SOURCE=file and SUNRISE_H264_PATH
to an inspected 30 fps Annex B stream starting with SPS, PPS and IDR. The client marks
it as a test video. File mode never activates on desktop failure.

## Implementation notes

Rust owns the native host, browser logic and viewer lifecycle. wasm-bindgen provides
JavaScript bindings. Chrome or Edge performs H.264 decoding. SDP offers contain one
receive-only video track. No ICE server or public listener is configured.
An optional same-origin WebSocket serves measurements, input and speaker
packets for both video transports. The first message must present the bearer
and current session ID within three seconds. It allows one socket per video
session. A five-second missing heartbeat closes the socket. Session teardown
revokes it. No keys or audio samples are logged.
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
