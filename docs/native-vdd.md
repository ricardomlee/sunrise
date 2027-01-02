# Sunrise native virtual display

Sunrise VDD 0.3.0.2 exposes one SDR display with 16 sizes and six refresh
rates. 1920×1080 at 120 Hz remains the preferred mode and the reference
for the older fixed-size benchmarks. The [Windows desktop package](windows-package.md)
includes the driver files and a separate offline installer. The public
[v0.1.0-preview.1](https://github.com/ricardomlee/sunrise/releases/tag/v0.1.0-preview.1)
is unsigned. Setup will only stage a driver with a trusted catalog.

## Windows compatibility

The [VDD INF](../drivers/sunrise-vdd/SunriseVdd.inf) and [desktop installer](../scripts/Install-SunriseVdd.ps1)
target Windows 10 2004 x64 (build 19041) or later. The Windows 11 hardware
test used 0.3.0.1. Its original build 22621 minimum still applies to the
published preview. A [local preview on an existing display](../README.en.md#try-it-without-a-virtual-display)
does not install a VDD.

The driver uses [UMDF 2.31](https://learn.microsoft.com/en-us/windows-hardware/drivers/wdf/umdf-version-history)
and [IddCx 1.2](https://learn.microsoft.com/en-us/windows-hardware/drivers/display/iddcx-versions).
On Windows 10, SetupAPI associates the built-in WUDFRd service with the
device. On Windows 11, it uses the [system reflector INF](https://learn.microsoft.com/en-us/windows-hardware/drivers/wdf/adding-the-reflector).
Both paths use the same display DLL, hardware ID, access controls and frame protocol.

Run `cargo test --locked -p sunrise-media-engine --bin sunrise-vdd-setup`
on Windows to ask SetupAPI to select the model for alternate build numbers.
The test checks 19041, 19045, 22000, 22621 and 26100, and rejects 18363
and x86. It does not install a device or execute the driver.

Before claiming Windows 10 hardware support, test a trusted build on an
isolated 19041 x64 system with an NVENC GPU. Verify device start, mode
switches, WGC and direct IddCx capture, browser playback at 60 and 120 fps,
reconnect, return to the previous mode and rollback. Repeat on Windows 11
before replacing the previously tested driver.

## Capture and encoding tests

The following media-engine commands run without a network listener.
The [Web host](#stream-the-sunrise-display) can also consume the driver's
live H.264 output.

| Command | Frame producer | What its output can establish |
| --- | --- | --- |
| `texture120` | Three off-screen D3D11 render targets on an NVIDIA adapter | Direct registration throughput, single-frame latency, pacing and optional local H.264 decode |
| `swapchain120` | Three unattached DXGI composition chains on the worker's device | Borrowed back buffers, the driver-facing Rust ABI, release on reuse and optional decoded frame order |
| `shared120` | A second D3D11 device on the worker's GPU | Direct registration of reopened shared textures, including keyed mutex handoff |
| `copy120` | Same DXGI producer as `swapchain120`, with one explicit GPU copy | Whether a private texture on the worker device works when a back buffer fails registration |
| `pipeline` | Four keyed shared textures on two D3D11 devices | Producer occupancy, deadlines and encode latency up to 1440p240 and 4K144, with optional GPU contention |
| `iddcx120` | A dedicated Sunrise IddCx output on a supported NVIDIA render adapter | Delivery cadence and acquisition-to-encode times for actual indirect-display frames |
| `vdd-status` | Private device interface and active display paths | Checks the assigned swap chain and target geometry without starting an encoder |

## Stream the Sunrise display

For desktop access over native IPv6 see the
[desktop host](web.md#direct-ipv6-desktop-on-windows).
The capture worker sends the adapter LUID and target ID on each desktop lease.
The unprivileged Web process independently resolves the sole active display
at the origin before binding input. The VS04 desktop pipe accepts a bounded
mode index before a capture lease opens. Host, driver and browser share
`crates/sunrise-media-engine/src/modes.rs`. The monitor and target callbacks
each report 96 modes. A compile-time check keeps their sum within 200.

Only the sole active, unmirrored Sunrise output can change mode. The worker
requires a capability reply from the driver, verifies the adapter and source,
tests a Windows-enumerated mode and applies it without writing registry
settings. It waits for the new swap chain before binding. The selected
Windows source and active target signal must have identical dimensions.
If a change is unavailable the host can keep the verified current mode.
After ten seconds without another lease, or on normal pipe closure, the
worker attempts to restore the initial mode and releases its power request.
It leaves a changed layout or disconnected session alone.
The optional [administrator input worker](web.md#optional-administrator-input)
checks the idle device identity at startup and validates that same output
on each control grant. It never starts a second capture or encoder.

For a direct desktop profile the worker opens the driver's H.264 lease.
The OPEN request carries the initial encoder budget so the first keyframe
uses the negotiated cap. The live IOCTL layout is unchanged. After 650 ms
of empty polls, or a device-not-ready read on the same verified desktop,
the worker sends a complete zero header and
keeps serving requests. The host closes that lease and pins the same
adapter and output again before starting WGC at the selected cadence.
An invalid picture, pipe error or failed session or display check stops
delivery. A new connection can try IddCx again.

For WGC (default 60 fps), the worker verifies and pins the dedicated
virtual display. The ordinary host resolves the same
output, opens Windows Graphics Capture on that monitor and rechecks the
unlocked console and sole output before releasing each encoded frame.
The native BGRA texture feeds NVENC. Older 1080p clients retain their
optional 720p and 900p GPU scale path. For display rates above the stream
target with a non-integral ratio, WGC samples the latest texture before
encoding to maintain the requested stream cadence. There is no CPU video
readback, decode/re-encode step or switch to a different display.

### Local host with device access

Use a signed, preinstalled Sunrise VDD with the live interface, an active
unmirrored 1080p120 output on an NVIDIA render device and an unlocked
local console. The lab INF limits device access to administrators and
SYSTEM. Run the host with device access in the interactive session.
Keep the browser unprivileged. The host never installs a driver, changes
the display layout, switches a session or unlocks Windows. It refuses
RDP, capture overrides and inactive or ambiguous targets. No desktop
or file fallback is used if the virtual display fails.

```powershell
.\scripts\build-web.ps1
cargo build --locked --release -p sunrise-media-engine
.\target\release\sunrise-media-engine.exe vdd-status
.\target\release\sunrise-web.exe --native-vdd
```

Open the private link locally. Place the game on the Sunrise screen.
Game 60 is the default. Game 120 is also available. Immediate WebRTC
playout is requested. Control is opt-in with `--allow-input`. Absolute
coordinates are pinned to the verified display. Pointer lock is unavailable.
Keep this experimental host local while validating the driver.

Input validation starts a fresh protocol query for each non-release action
while the control thread checks the active session and display. Both must
succeed, and the console and unlocked input desktop are checked again
before delivery. If the helper cannot start, the same checks run serially.
No capture-side session pin is used for input. To compare validation costs
on an idle VDD, run the following isolated test with device access. It
queries display state and checks the monitor handle without injecting input.

```powershell
cargo test --locked --release -p sunrise-web --features native-nvenc controls::tests::compare_vdd_input_validation -- --exact --ignored --nocapture
```

### Dormant output after leaving RDP

First [return the signed-in desktop to the console](web.md#returning-from-rdp).
Waking the display alone cannot attach a disconnected Windows session.

An active 120 Hz display path can coexist with an asleep console display.
If `vdd-status` reports no swap chain with HRESULT 0, first confirm the
active, unlocked console and the display identity. When Sunrise is the
only active output, run `sunrise-web.exe --wake-vdd` with device access.
This standalone command verifies the private target and topology. It sends
one [display-on request](https://learn.microsoft.com/en-us/windows/win32/menurc/wm-syscommand)
only for a dormant target, waits up to four seconds for the swap chain
and exits. It will not operate on a multiple-output setup. It does not
move windows, grant access, start a network listener or change a power
plan. The ordinary `vdd-status` query remains passive.
If the output has been asleep for a long time, check `vdd-status` again
after a few seconds. On a headless console we observed an initial success
followed by another swap-chain unassignment within one second. A normal
pointer movement in the local game restored the output in that test.
The host does not synthesize input to keep the machine awake.

### Local WebRTC tests

For a quick check after returning to the console, run the following with
device access while the dedicated display is idle and unlocked. It captures
the real VDD and checks five H.264 frames at a loopback WebRTC receiver,
including the parameter sets and IDR. It starts no HTTP listener, registers
no device, injects no input and never writes desktop frames to disk.
The test checks delivery, not the refresh rate of an idle screen.

```powershell
cargo test --locked --release -p sunrise-web --features native-nvenc stream::rtc_smoke::native_console_round_trip -- --exact --ignored --nocapture
```

For a repeatable [browser test](web.md#local-web-latency-test), set
`$browser` to the installed Edge or Chrome executable. The first command
uses an unattached DXGI composition chain and the Rust streaming code
in-process. It runs without a driver. The second covers the Sunrise
output with a moving pattern. Use a private desktop because other windows
can overlap. Start these commands in a regular user terminal.
Both tests bind only to loopback and reject input and audio.

```powershell
$web = '.\target\release\sunrise-web.exe'
python -B scripts/web-latency.py $web --chrome $browser --vdd --fps 120 --rtc-playout immediate --seconds 90 --reconnect
python -B scripts/web-latency.py $web --chrome $browser --iddcx --split --fps 120 --rtc-playout immediate --seconds 300 --reconnect 5
python -B scripts/web-latency.py $web --chrome $browser --iddcx --split --fps 120 --rtc-playout immediate --seconds 10 --interrupt-rtc --reconnect 2
```

In split mode the host prints its PID. Within 35 seconds, use that PID
in a separate terminal with device access on the same console. Run the
same binary. For example, if the printed PID was 12345, run
`.\target\release\sunrise-web.exe --bench-iddcx-worker 12345`.
Only the worker needs device access. It binds no network socket and
uses a [temporary display request](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-setthreadexecutionstate)
on a dedicated Sunrise-only desktop until it exits. Native streaming
uses the same request during its active lease on this layout.
Both ends check the process image and session of the
local named pipe peer. The worker stops on peer closure, idle timeout or
the ten-minute test limit. Its only source is the verified test display.
Without `--split`, `--iddcx` requires the host itself to have device access.

Each reconnect uses a new browser page, peer and device lease while
retaining the host. By default the test disables automatic recovery and
rejects an unexpected source or transport. With `--interrupt-rtc` it also
closes the established peer on each page, with automatic recovery enabled.
It requires a new WebRTC peer, a moving picture on the same renderer and a
second six-second sample. Use `--interrupt-rtc silent` to end just the
test producer on the host without closing the browser peer. Both tests
leave the machine's network interfaces alone. The recovery time includes
the viewer watchdog interval.
Compare receiver deltas and fresh frame counts over the full run.
`connect_to_live_ms` measures the click
to the viewer detecting its first advancing picture. It includes viewer
polling. The reported GPU-to-host queue time includes local IPC. The test
records the completion intervals between visible RTC canvas draws in
`rtc.canvas`. Its `gap_ms` array holds count, mean, median and p95.
Expected display times from the video element can advance differently
when the canvas is active.
The off-screen test excludes DWM delivery, the UMDF worker and device
I/O. The probe ends at browser presentation or a Canvas draw call.
Neither test measures physical input-to-photon latency.

### Dedicated game benchmark

Use an unlocked local console with Sunrise as the sole active display.
Run an offline game on that display, with its 1920×1080 client at (0,0).
The benchmark reads the **whole display** through the live VDD path.
It does not capture a single window. Keep other applications and private
notifications off this screen. Keyboard focus may belong to the shell.
The worker checks the selected process, window geometry, visibility and
nine points across the display on each picture. Smaller overlays can
still be present. The test does not send input or change display modes.

Start the unprivileged host and a private browser using the script.
Choose a new trace directory for every run. For routine checks use
30–60 seconds. Use 2–3 minutes to compare performance, or 5–10 minutes
to catch intermittent stalls. Reserve the longer run for a milestone.
Add `--loopback-v6` to test signaling and media on `::1`.

```powershell
python -B scripts/web-latency.py $web --chrome $browser --iddcx --split --game --fps 120 --rtc-playout immediate --trace-dir target/game-run --seconds 120 --reconnect 1 --interrupt-rtc silent
```

Within 35 seconds run the worker with device access. Substitute the PID
printed by the host and the PID of the actual game renderer. The game
needs to remain visible during initial setup, all interruptions and
reconnects. The worker has a 40 minute ceiling for a pinned game and
a ten minute ceiling for a pattern. A missing host request still ends
an active lease after two seconds.

```powershell
& $web --bench-iddcx-worker $hostProcessId --game-pid $gameProcessId
```

The host and worker must agree on game versus pattern capture. A game
session is labeled `bench-iddcx-game`. Mismatched handshakes fail before
the first lease. The game handshake includes the worker's pinned game PID.
For [manual SuperTuxKart driving](web.md#short-direct-ipv6-game-trial-on-windows)
on loopback, launch the host directly with `--bench-iddcx-game --kart-controls`
and use the same local worker command above. The measurement script keeps
input disabled. The [general game controls and audio](web.md#game-controllers-and-game-audio)
use the same display and worker. The Web process owns the virtual controller,
application audio capture and game window messages.

Add `--software-decode` to the script for an isolated
browser comparison. Check decoder activity separately on the test GPU.
This flag does not change any normal browser profile or the host encoder.

For a short congestion regression, add `--routed-mtu --rate-step` to the
traced 120 fps game test and use `--seconds 18`. The first flag keeps the
normal routed RTP packet size while using loopback. The second substitutes
one 12% loss report at the first sender statistics event after six seconds
of each local peer. It drops no packets. The encoder and pacer follow the
normal feedback path. The test checks the 45 to 22.5 Mbit/s transition
and reports the submission rate at reduced bitrate in `rate_step`.
Compare it with actual Canvas draws and packet timings. A clean local
result does not establish how a remote path handles loss.

For the read-only game test, `echo_ms` includes sample counts, medians
and P95 values. The `echoes_us` rows in the browser trace contain marker
ID, RTC-first flag, WebSocket echo, RTC echo, nearby ICE reading,
WebSocket heartbeat, probe total, wait for a new picture, capture,
encode, host queue, and render duration. Missing measurements are null.
All durations in these rows are microseconds.

For an Edge scheduling comparison, after playback starts, use a separate
non-elevated PowerShell 7 console off the captured screen. Run
`./scripts/Start-SunriseEdge.ps1 -Benchmark -Seconds 100` once.
This follows the existing headless browser and its renderer replacements.
The script verifies the game host, Python harness, Playwright driver and
isolated Edge instance. It never launches a second window in this mode.
Keep the game, driver host scheduling, address family and browser flags
fixed between runs. Record the actual intervention interval. Compare
individual draw gaps as well as one-second frame counts.

For a continuous half hour followed by five page reconnects and six
automatic recoveries, substitute `--seconds 1810 --reconnect 5` and keep
`--interrupt-rtc silent`. Allow at least 34 minutes of uninterrupted
gameplay. Only `--game` accepts a main window up to 2100 seconds.
Runs longer than 420 seconds with tracing print a numeric `rtc_progress`
line each minute. Fields are elapsed sample milliseconds, cumulative
Canvas draws, complete frames, decoded frames, dropped frames, packets
lost and peer count. Counters include setup. Use changes between
samples, or the final report for a window excluding warm-up.
With tracing enabled the browser freezes counters at the end of the
window, then sorts the main sample for percentiles after stopping the
session. This avoids introducing a long task during live video before
an interruption test.

### Diagnosing missed 120 Hz frames

On Windows the native reader, the split device worker and the dedicated
RTC thread register with the existing MMCSS `Games` task on their own
threads. Each registration ends on that thread. The persistent split worker
joins at stream open and leaves at stream close, including on reconnect.
If registration fails, a lower thread priority temporarily rises to
above normal and is restored when the stream ends. Starting with Sunrise VDD
0.2.0.2, the dedicated swap-chain thread also requests the existing
Games task for the live encoder's lifetime. A failed registration there
leaves its priority unchanged. No WDF pool thread is registered.
Sunrise leaves game priority and system scheduling settings alone.

After a fresh 120 Hz picture the device reader estimates the next
completion from acquisition time, capture time, encode time and one
refresh interval. On the original driver, capture plus encode time
above 3 ms invalidates the prediction so a slow frame cannot delay the
next read. Ordinary reads sleep in steps of up to 4 ms without sending
redundant early device requests. A refresh goes straight to the driver. When the
estimate is 0.2 to 1.6 ms away, the reader asks a private thread
to check the session state and client protocol while NVENC can still be
working. These WTS queries can block on Windows services. The device
reader continues polling and frees the single encoded slot before
waiting for the result. There is at most one outstanding request.

With wait support the reader enters the driver immediately. Only the
session helper delays its query, aiming for 1.6 ms before predicted
completion. With recent capture and encode times above 2.1 ms, it
allows up to 200 µs more for timer jitter. After one slow encode it can use the preceding normal
duration with the latest acquisition timestamp. A second slow encode,
a heartbeat or a new lease clears this estimate. It never affects the
driver wait. The same validity checks below apply to both drivers.

The reader consumes this result once. The new frame must have a nonzero
acquisition timestamp strictly earlier than the start of the checks.
Once both the read and query are complete, the checks must be at most
4 ms old. Anything outside these bounds requires a fresh check.
A failed check or a timeout waiting
one second for the helper stops the stream. The helper has no access
to pictures, the device or the network socket.
The device owner always checks the active console binding and input
desktop after receiving the picture. The split game benchmark also
verifies the game window on every picture before writing to the pipe.

For new 120 Hz acquisitions on the timed driver, a full WTS verification
pins the process session for less than 32 ms measured from the start of
the successful query. If a helper is late or misses its prediction
inside this window, the reader can perform synchronous local verification
instead of waiting for RPC. It checks the current process session, the
[local terminal session](https://learn.microsoft.com/en-us/windows/win32/termserv/detecting-the-terminal-services-environment)
from the read-only GlassSessionId DWORD, the remote-session flag,
the physical console ID and the unlocked Default input desktop.
It checks for a late helper failure and checks the deadline again.
This path never renews the pin. An unavailable local check or a
session mismatch stops delivery. The pending request stays outstanding
until consumed. First pictures, heartbeats, expired pins and legacy
reads use full WTS checks. Each lease starts without a pin.

In a split 120 Hz session with wait support the web process has its own
WTS helper. While one picture is in flight, it can start the console
check for the next request. That check must have started after the
preceding acquisition and still be at most 4 ms old when consumed.
Before sending a request the host rechecks the console binding and
desktop on a hit. The same local verification and full WTS rules
apply on a miss. The host also checks
the binding and desktop on delivery. Errors stop the request. The host
and device worker share neither results nor outstanding checks.

On the original driver, from about 650 µs before predicted completion,
empty reads yield up to
twelve times and then request 200 µs sleeps. At 2 ms past the estimate
or without a prediction the reader requests 1 ms sleeps. Actual wake
times depend on Windows scheduling.
The device retains a single encoded picture until it is read. A late
reader can therefore produce a gap in `sender-N.csv` even while IddCx
continues to return surfaces.

To locate periodic gaps, record DXGI Present entry and return on the game
thread, DWM scheduling, display sync, successful indirect-display buffer
metadata and IddCx frame completion on the same QPC clock. Compare their
spacing to frame acquisition, `handoff-N.csv`, packet markers and Canvas
draw intervals. Use RTP timestamps to match the browser to the host.
Check ReadyThread and CSwitch events to distinguish a runnable thread
waiting for CPU time from a thread blocked on a new surface. Check
event loss before interpreting a missing event. DWM scheduling alone
cannot establish that a new game picture was available.

For a scheduling experiment, record game priority separately from the
Sunrise binary version. One test condition used a newly launched offline
game at AboveNormal with only its window thread set to Highest. Verify
the window owner and the thread issuing Present before comparing with
the default condition. The settings expire with that test process.
Changing both the game and the host in a run measures their joint effect.

### Reproducing a queue of stale video

Use a synthetic source for this impairment test. The Python harness compiles
the Rust fixture into its temporary directory, connects the first peer
through a loopback socket and leaves any replacement peer on the direct
loopback path. No private SDP, media or socket address is written to disk.
Run the two cases separately. Use new trace directories each time.

```powershell
python -B scripts/web-latency.py $web --chrome $browser --vdd --fps 120 --rtc-playout immediate --seconds 6 --trace-dir target/observe-queue --backlog observe
python -B scripts/web-latency.py $web --chrome $browser --vdd --fps 120 --rtc-playout immediate --seconds 6 --trace-dir target/recover-queue --backlog recover
```

For the physical IddCx path, replace `--vdd` with `--iddcx --split` and
start the pattern worker as described above. The fixture excludes the
dedicated game mode. Add `--reconnect 3` for three more pages.

After motion is verified, the fixture holds video RTP for 3260 ms.
It keeps feedback and the companion moving. In `observe`, automatic
recovery is off. The six-second window starts about 200 ms before release.
The fixture drains the queue in order, up to twelve packets per arrival.
In `recover`, the viewer must replace the peer once without a click,
return to live playback before release and show a moving picture on
the same renderer. The six seconds then measure
the new peer. Check `backlog.recovered_ms` separately for the interruption.
Zero release and drain times mean the old peer was closed before release.
Count the markers actually queued and inspect packet loss, PLI, complete
frames, jitter buffer output, decoded frames and drops together. A burst
can deliver more complete frames than were captured in the same window.
This experiment cannot establish what preceded a historical counter
snapshot without a synchronized trace.

For a larger burst add `--backlog-burst` to either command. The fixture
then holds video for 3700 ms and releases up to 25 datagrams per arrival.
Try this with and without `--software-decode` in the isolated browser,
keeping NVENC enabled. Repeat both `observe` and `recover` with fresh
trace directories. A decoder that cannot catch up may expose hundreds
of dropped frames without packet loss. No specific count is required.
The fixture reports the actual queue length in RTP markers separately
from the browser's dropped-frame counter. Inspect counters for both
peers, including any PLI sent before the six-second observation.

Use `--backlog-trickle` instead of `--backlog-burst` to let one
queued picture through about every 160 ms during the same 3700 ms hold.
This exercises a receiver that keeps displaying increasingly stale
video without ever timing out for silence. Use 120 fps with Canvas.
Compare `--backlog observe` and `--backlog recover` on fresh traces.
In the recovery case check for a single new peer, motion before release
and six seconds of normal playback after the interruption. The number
of queued markers excludes pictures already trickled through.

### Testing two pauses around a clock correction

Use an isolated Chromium instance and the unattached composition chain.
These three short cases use the same 120 fps NVENC path. Use fresh trace
directories on every invocation.

```powershell
foreach ($case in 'step', 'paint', 'decode') {
    python -B scripts/web-latency.py $web --chrome $browser --vdd --loopback-v6 --fps 120 --rtc-playout immediate --seconds 10 --trace-dir "target/clock-$case" --clock-step $case
}
```

The fixture adds 2964 ms to the host watcher's test sample and the test
page's wall time. It leaves the system clock and all deadlines alone.
The `step` case checks for false positives. The `paint` case additionally
blocks the page for 821 and 823 ms with a short turn between them.
In `decode`, a pass-through encoded stream also ties decoder input to
the blocked page. This requires Chromium support for encoded insertable
streams. The extra stage changes timing, so compare that case only with
the same fixture. These cases simulate pauses and cannot establish what
stopped a real browser or measure hardware clock writes.

In `clock_step`, compare `first_draw_ms` with `fresh_draw_ms`. A marker
sent on resume identifies the first subsequently sampled picture by its
RTP timestamp. The fresh measurement ends at that picture's Canvas draw,
or the first later picture if the original was skipped (`exact=false`).
Check the full receiver counts, elapsed time and sender timestamps too.
Slowing capture during a confirmed pause avoids filling the decoder with
old pictures. Frames still cannot be displayed while the page is blocked.

The offscreen timer can finish a synchronous encode after the next tick.
For a newly filled sender slot it gives the RTC thread a single 100 µs
sleep to take the frame before skipping a tick. The actual wait depends
on scheduling. The real IddCx producer keeps its display-driven cadence.

### Investigating a pause near browser startup plus two minutes

On Windows, Chromium can defer two independent graphics capability
queries for 120 seconds. See the [startup scheduling code](https://github.com/chromium/chromium/blob/main/content/browser/gpu/gpu_data_manager_impl_private.cc#L1051-L1075)
and [graphics switches](https://github.com/chromium/chromium/blob/main/gpu/config/gpu_switches.cc#L73-L80).
On the local test host a 90 ms `gpu_info_collector::CollectDawnInfo` event coincided
with a pause in `D3DVideoDecoder::Decode` while RTP markers kept arriving.
Its timing followed the launch of the browser even with a 15 s wait
before opening the viewer.

Moving Dawn alone can leave a delayed DirectX 12 / DirectML probe.
In a same-machine game test this second GPU process can also contend
with the host GPU. An NVENC call spans submission, waiting for the
completion event and collecting the bitstream. A slow call alone cannot
distinguish time in the GPU queue from time executing or waiting for CPU.

For a paired experiment use a fresh trace folder for each run. Add
`--collect-dawn-info-eagerly --browser-lead-ms 8000 --seconds 120`
to both traced runs and add `--no-delay-for-dx12-vulkan-info-collection`
only to the second. This moves the second query to startup on supported
builds. The optional lead (0–10000 ms, default 0) delays the first
viewer connection, keeping the browser clock separate from the sender.
It runs once, before any connection timer or reconnect. Compare frames
near **browser** age 120 seconds as well as full-window percentiles.
Use `browser_launch_to_ready_ms` for elapsed time from the launch
request to the first trial, including the diagnostic lead. It excludes
page setup and negotiation. For precise correlation use process creation
and graphics events on the same QPC timeline.

`eager_dawn_requested` and `eager_dx12_requested` record requests.
Browser builds can ignore switches. Hardware decoding stays enabled.
The server and page cannot set browser startup flags. This diagnostic
does not change an installed browser, a running session or GPU settings.

### Per-frame timing

Use `--trace-dir` only on a local VDD WebRTC benchmark. Each page creates
one peer and each automatic recovery adds another. For each peer in order
the trace contains the following numeric information.

* `sender-N.csv` records each submitted access unit. Capture and submit
  times are microseconds from the host stream epoch. An acquisition of
  zero is a repeated picture. Queue time includes everything after
  encoding up to submission to the RTC sender. `target_bps` is the requested
  encoder budget at submission. An in-flight picture may still use the
  preceding budget.
* `wire-N.csv` records RTP marker packets after UDP send completion.
  Pair these by RTP timestamp within the peer. The marker can come after
  the next frame submission. Retransmissions can repeat timestamps.
* `packets-N.csv` records a row per matched marker, in microseconds
  except for counts, the RTP timestamp and thread cycles. The first and
  last times are relative to submission. Write time includes metering
  and the RTC writer. Dispatch time measures time to the first requested
  RTC timeout, with `due` set if that timeout could be serviced immediately.
  Max gap measures time from write completion or the previous packet
  send to having another packet ready. Max poll is part of that gap.
  Max send includes the nonblocking attempt and any writable wait.
  Blocked time sums sends that needed a wait. Paced time covers the
  congestion delay path. Do not sum overlapping measurements or convert
  thread cycles into milliseconds. Pending diagnostic metadata is
  limited to 32 access units. Compare coverage with the independent
  sender and marker logs.
* `handoff-N.csv` in split mode follows the device read order. It measures
  the time from encode completion to device read completion, worker checks,
  and pipe delivery in microseconds. `validation_us` only counts checks
  after device read. Split protocol version 3 appends the following
  fields after the original five columns. `wts_us` measures the helper
  query, which can overlap encoding or finish on a later picture. The
  duration is recorded when consumed. `join_us` measures elapsed time
  from pickup through polling or waiting for a result. `session_us` measures the remaining session/desktop
  checks including any synchronous fallback. `window_us` covers the
  game-window check. `max_read_us` is the longest source poll for this
  picture, including empty reads. `empty_reads` is a count. `used_check`
  indicates a valid helper result. `display_us` covers periodic display
  verification and `request_us` the web process's own pre-request check.
  Split protocol version 4 adds five durations from the longest poll
  for each picture. They are zero on the original driver. `dispatch_us`
  runs from the call to callback entry. `lock_us` covers buffer setup
  and first lock acquisition. `wait_us` includes waiting for the next
  picture, scheduling and reacquiring the lock. `driver_us` covers the
  remaining callback work after the first lock. `return_us` runs from
  the last driver sample to the return of DeviceIoControl. These five
  durations exclude the host's validation of the returned bitstream.
  Compare `pickup_us` and acquisition to last packet across versions.
  A read lasting most of a refresh interval is expected with wait support.
  Four more columns follow the driver timings without changing the
  pipe header length. `preflight_us` measures the host helper's query
  when consumed, including any overlap with previous frames.
  `used_preflight` is one if its result passed the freshness checks.
  `device_local` and `host_local` flag fresh synchronous local console
  verification on each side independently. On the pipe the device flag
  uses bit 1 of the existing check word. Bit 0 still identifies a fresh
  WTS helper result. Both processes run the same binary.
  `request_us` includes any remaining wait, recheck or fallback before
  the pipe write. A slow helper can block a request even with a fast
  device. Use the same row's `pickup_us` to see the impact.
  Several of these durations overlap. Never sum all columns.
  Compare acquisition to last packet to see the total effect.
  Check size and encode time before
  aligning a row with the sender. Shutdown may leave an unsubmitted tail.
* `receiver-P.json` contains one timeline per peer on page P. Draw rows
  hold the RTP timestamp, draw start and draw completion in milliseconds
  on the browser performance clock. The counter array starts with sample
  time followed by fields named in `keys`. Browsers can cache stats.
  Sampling every 40 ms does not guarantee 40 ms counter resolution.
  The start and end fields bound each measurement, excluding warm-up.
  In a traced run, `arrivals` records native video callbacks near Canvas
  intervals over 14 ms. Each row contains the RTP timestamp, receive
  time, processing duration, video presentation time and callback time.
  Times and durations use browser milliseconds. Match by RTP timestamp
  only. The native video element can omit frames drawn by Canvas.
  The first timeline also contains `probes` for the main measurement.
  Rows are `[probe_id, rtp_timestamp_or_null, total_ms, host_wait_ms]`.
  To study sampling phase on the sender clock, match that peer's RTP
  key to `sender-N.csv` and subtract the wait in microseconds from
  `acquired_us`. Skip missing keys. Never match by proximity.

Compare intervals on each clock independently. Do not subtract timestamps
across clocks. For each matched probe `total_minus_host_wait` subtracts
the host's wait for a new picture before computing quantiles. This still
includes probe transit to the host. At 120 Hz a 750 ms timer spans 90
frames. Browsers can round even a 751 ms interval back to 750 ms. Passive
VDD probes use short offsets of 4–28 ms from the 750 ms heartbeat, in a
permutation of all 25 millisecond positions over three frame periods.
Timing starts when the marker is sent. Real input and the recovery
watchdog do not wait for this timer. Always report total latency too.
For uniformly timed requests and perfectly periodic frames the expected
95th percentile of the wait alone is 7.92 ms at 120 Hz. Real scheduling
and capture jitter can push it above one frame period.
Trace files contain no media, SDP, private link or absolute timestamps.

### Live frame ownership

The swap-chain worker copies new BGRA surfaces once on the GPU into a
private texture registered with NVENC P2. No raw pixels cross the device
interface. The worker refuses protected content. A versioned buffered
IOCTL returns one complete Annex B picture (at most 256 KiB) and a
32-byte header containing generation, sequence, length and QPC timing.
At 120 Hz the host tries function 0x803 on START. Only an unsupported
function at startup permits retrying with 0x802. No failed READ is
replayed. The original 0x802 interface also serves 60 Hz clients.
Function 0x803 prefixes the same response with five 64-bit QPC ticks
at entry, lock acquisition, wait start, wake and completion. An empty
READ releases the device lock and waits once for publication with a
requested 12 ms timeout. Windows scheduling can extend that interval.
The producer wakes the reader after publishing a complete access unit.
Cancellation also wakes the reader. It rechecks assignment, file owner
and generation before accessing the bridge again.
The single-slot queue retains encoded references during backpressure.
Only pending raw updates coalesce. An idle picture repeats about every
250 ms and a refresh request can trigger an earlier IDR. Disconnect,
file cleanup, unassignment or two seconds without a read end the lease.
Reconnection starts a new generation with parameter sets and an IDR.

## Run the off-screen control

Use Windows x64, Rust MSVC and an NVIDIA driver with the NVENC 12.1 API.
This test does not need a virtual display, WDK, lit monitor or desktop capture.

```powershell
cargo build --locked --release -p sunrise-media-engine
$bench = '.\target\release\sunrise-media-engine.exe'
& $bench texture120
```

If a trusted FFmpeg is available, use this form instead to verify all
eight warmup frames and check that the content changes. Only the warmup
bitstream is copied for local decode, outside the timed sample.

```powershell
$ffmpeg = (Get-Command ffmpeg.exe -CommandType Application).Source
& $bench texture120 --verify-ffmpeg $ffmpeg
```

The control draws a moving pattern and hands an IDXGIResource reference
to the same Rust code used by the worker. The control never calls WGC or
Desktop Duplication. Its high-resolution timer targets 120 submissions
per second and skips missed deadlines. The output always identifies this
case as `texture_control` with `display_hz` null.

## Check DXGI buffers through the worker ABI

Use the same release binary and trusted FFmpeg as above.

```powershell
& $bench swapchain120 --verify-ffmpeg $ffmpeg
```

This process opens the worker by adapter LUID and queries the returned
DXGI device. Three unbound composition swap chains take turns lending
buffer zero to `sunrise_worker_frame`. There is no HWND, visual, Present,
desktop acquisition or driver load. The report identifies the source as
`dxgi_swapchain_control` with `display_hz` null. The submission clock is
synthetic. This test cannot measure DWM delivery, IddCx acquisition,
frame acknowledgement or actual monitor refresh.

* Before timing, check rejection of a synthetic protected flag, a foreign
  D3D11 device and a wrong-sized texture. Start with a null surface, poll
  again, wrap the frame counter and deliberately repeat one frame ID.
  One repeat, zero gaps and one registration per unique frame are required.
* Drop the producer's views after each callback. Halve and restore each
  chain's buffer width once during warmup and once after sampling. These
  six resize round trips check for outstanding back-buffer references
  while the encoder is active and after shutdown. No display mode changes.
* With FFmpeg, draw an eight-bit frame number and its complement as 16
  black or white cells on each of 96 warmup frames. Keep only the encoded
  warmup in memory. Decode and check every cell after timing, failing on
  stale, ambiguous, missing or reordered tags. The measured frames use the
  regular pattern with no tag draws or verification copies. Omitting
  `--verify-ffmpeg` keeps the default eight-frame warmup and skips decoding.
  The driver interface has no option to enable bitstream collection.

### Isolate a registration failure

If NVENC refuses a composition back buffer, record the exact failing
frame, descriptor flags and NVENC status. These diagnostics do not
predict whether a real IddCx surface will work. Run two independent
controls with the same pattern, frame IDs and worker. No command changes
input type after a failure.

```powershell
& $bench shared120 --verify-ffmpeg $ffmpeg
& $bench copy120 --verify-ffmpeg $ffmpeg
```

* `shared120` draws into three BGRA textures on the producer device.
  The encoder device opens each allocation once via an unnamed NT handle.
  Both devices use the same NVIDIA adapter. A keyed mutex transfers
  ownership from producer to worker and back. Timeouts and abandoned
  locks abort the run. The worker receives the reopened texture and
  registers it directly. There is no composition chain or resize here.
* `copy120` explicitly enqueues one D3D11 CopyResource per fresh frame
  from the current composition buffer to a private GPU texture. The
  synchronous worker releases that input before its next reuse.
  This mode is a comparison only. The IddCx worker never selects it.

For these three worker controls, `gpu_copies_per_frame` counts explicit
Sunrise texture copies. The inner `acquire_to_bitstream` starts in the
worker after any mutex wait or copy submission. The outer
`producer_to_return` starts before acquiring the producer's buffer and
includes drawing, synchronization, optional copy, worker processing and
release. It omits the final callback because that also tears down the
encoder and serializes JSON. Its sample count is `frames - 1`.

## Compare blocking and asynchronous NVENC output

Use the same release executable and FFmpeg path as above. Each command
runs one six-second off-screen trial after warmup. For repeated measurements,
rotate the starting mode each round. These profiles set texture dimensions,
encoder settings and submission timing together. They leave the display
mode and the driver descriptor unchanged.

| Profile | Texture | Rate | Target bitrate | Frame budget | Slots |
| --- | --- | ---: | ---: | ---: | ---: |
| `1080p120` | 1920×1080 | 120 fps | 24 Mbit/s | 8.333 ms | 720 |
| `1440p165` | 2560×1440 | 165 fps | 59 Mbit/s | 6.061 ms | 990 |
| `1440p240` | 2560×1440 | 240 fps | 85 Mbit/s | 4.167 ms | 1440 |
| `4k120` | 3840×2160 | 120 fps | 96 Mbit/s | 8.333 ms | 720 |
| `4k144` | 3840×2160 | 144 fps | 115 Mbit/s | 6.944 ms | 864 |

Target bitrate scales with pixels per second, rounded to the nearest
Mbit/s. Actual encoded bytes depend on the moving pattern. The original
`pipeline120` command remains an alias for `pipeline 1080p120`.

```powershell
foreach ($rate in '1440p165', '4k120') {
    foreach ($mode in 'serial', 'async1', 'async2') {
        & $bench pipeline $rate $mode --verify-ffmpeg $ffmpeg
        if ($LASTEXITCODE) { throw "Failed $rate $mode" }
    }
}
```

By default all three use the same producer, four shared GPU textures, four
NVENC output buffers, P3 ultra-low-latency H.264 settings, and per-frame
registration of the reopened BGRA input. No Sunrise texture copy or
readback occurs. Only this
benchmark owns its inputs for the entire session. It does not use the
driver ABI or extend the lifetime of any borrowed IddCx surface.

| Mode | Maximum in flight | How the input becomes reusable |
| --- | ---: | --- |
| `serial` | 1 | The producer waits for the bitstream and releases the input inline |
| `async1` | 1 | The output thread waits for the NVENC event, locks the completed bitstream, then releases the input |
| `async2` | 2 | As above, with one more frame permitted while the previous output is pending |

The output thread processes submissions in order. Each slot retains the
texture and keyed mutex until unlock, unmap and unregister complete.
The ring drains before sampling and before encoder shutdown. A burst of
96 warmup frames exercises overlap. With FFmpeg enabled, all 96 tags
must decode in order at the requested resolution. Three RGB patches
change order on every warmup frame. Decoding checks their dominant
channels as well as the frame tags. This catches missing, stale or
swapped chroma, without scoring visual quality. Only the warmup
bitstream is retained for decoding. No patches are drawn in timed frames.

The measured interval uses an absolute QPC schedule.
`timer_skips` counts elapsed periods missed before admission, including
time spent blocked in serial mode. `busy_skips` counts due inputs
rejected by the in-flight limit. These two counts and `frames` must add
to `slots`. `window_fps` divides accepted and retired frames by six seconds
or the actual time through the last release, whichever is longer.

* `producer_occupied` measures elapsed time in a producer iteration
  through the output handoff or inline completion. It is not CPU time.
* `producer_to_bitstream` and `producer_to_return` start immediately
  before drawing. They end at bitstream lock and keyed mutex release,
  respectively, including time spent waiting on the output thread.
* `service_over_budget` counts frames taking more than one frame period from
  drawing to release. `deadline_misses` includes late starts by measuring
  from the scheduled tick. Both counts apply only to completed frames.
* `on_time_bitstreams` counts frames locked by the scheduled deadline.
  `on_time_frames` also requires the keyed mutex to be released by that
  deadline. Divide each by all scheduled slots to account for dropped
  inputs. `scheduled_to_bitstream` measures time from the tick to lock.
* `overlap_frames` counts measured frames started before their predecessor
  released its input. `warmup_overlap` reports the same for the burst.
  A shorter producer iteration alone does not imply lower video latency.

### Compare presets and encoder input formats

`pipeline` accepts `--preset p1|p2|p3` and `--input bgra|nv12`. Both
options are exclusive to the off-screen benchmark. The default remains
`p3` and `bgra`. Select the same preset for the NVENC configuration query
and initialization. Keep CBR, a one-frame VBV, no B frames, lookahead
off, single pass and the profile's frame rate and bitrate fixed.

Use a matched grid to see whether a change in preset also changes the
benefit of conversion. For example, run one pass as follows.

```powershell
foreach ($rate in '1440p240', '4k144') {
    foreach ($preset in 'p1', 'p2', 'p3') {
        foreach ($format in 'bgra', 'nv12') {
            & $bench pipeline $rate async2 --preset $preset --input $format --sample-gpu --gpu-load compute --verify-ffmpeg $ffmpeg
            if ($LASTEXITCODE) { throw "Failed $rate $preset $format" }
        }
    }
}
```

For three rounds, rotate preset order and alternate the starting format
and resolution. For the lower-rate control, run `1440p165` and `4k120`
with `p3` and `bgra`, once with and once without `--gpu-load compute` in
each round. Compare P99 and `on_time_bitstreams / slots` for both.

* `bgra` hands each reopened shared texture directly to NVENC as ARGB
  in packed word order. Internal GPU activity is opaque.
* `nv12` uses the consumer's D3D11 video processor to convert full-range
  RGB to studio-range BT.709 NV12. Each of the four slots acquires a
  private NV12 texture and two views during warmup. NVENC registers that
  texture directly as NV12. Both textures remain reserved through
  retirement. Unsupported conversion, registration or mapping fails the
  trial. There is no CPU fallback or raw-frame readback.
* `gpu_conversions_per_frame` counts explicit color passes separately from
  `gpu_copies_per_frame`. `ms.conversion_enqueue` times the host blit call
  and excludes subsequent GPU execution. `ms.register_map_submit` starts
  after that call. Only `ms.scheduled_to_bitstream` includes the entire
  scheduled path to bitstream lock. Differences between the two paths
  include GPU scheduling, memory traffic and fences, so this comparison
  cannot isolate the cost of a hidden conversion inside the driver.

### Measure competing GPU work

Use matched pairs on an otherwise idle machine. Run both with the same
profile, mode and sampling flags. Reverse pair order on alternate trials.
This example uses the two-frame limit. Repeat with `serial` and `async1` to
separate the effect of the output thread from that of the extra credit.

```powershell
foreach ($preset in '1440p240', '4k144') {
    & $bench pipeline $preset async2 --sample-gpu --verify-ffmpeg $ffmpeg
    if ($LASTEXITCODE) { throw "Baseline failed for $preset" }
    & $bench pipeline $preset async2 --sample-gpu --gpu-load compute --verify-ffmpeg $ffmpeg
    if ($LASTEXITCODE) { throw "Compute trial failed for $preset" }
}
```

`--gpu-load compute` adds a third D3D11 device on the producer's adapter
after the 96 warmup frames. It runs a fixed arithmetic shader on a private
512×512 texture, independently of the video source. A D3D11 fence limits
the queue to two dispatches. A one-second fence timeout or a missing
second of progress fails the trial. The worker exits after drain or at
the seven-second cutoff, even if the video thread stalls. Compare the
six CPU-observed fence counts in `background.dispatches_by_second` and
their sum in `background.dispatches`. These counts show progress only.
The workload does not emulate the rendering or bandwidth demands of a
specific game. The FFmpeg check still covers only the unloaded warmup.

`--sample-gpu` runs a separate read-only NVML sampler on hosts with one
NVML device. Both monitored trials allow 250 ms for startup. Ten reads
are scheduled 500 ms apart from 1.25 through 5.75 seconds inside the
timed window. `background.nvml` holds GPU and video encoder activity
samples and their arithmetic means (`gpu_pct` and `encoder_pct`). The
counters cover the entire device. Underlying sampling windows may overlap.
Unavailable counters have no mean. A missing NVML library or ambiguous
device count leaves `available` false, without invalidating frame timing.

Compare `ms.start_lag`, `draw_and_handoff`, `register_map_submit` and
`submit_to_lock` to locate queueing. They measure elapsed host time and
include waits. Percentiles from different stages do not add up to the
end-to-end percentile. `completion_gap` measures the time between
successive input releases. Count skipped submissions in the denominator
when calculating the fraction of on-time bitstreams, even at full FPS.

## Build the unsigned lab driver

Use an x64 VS 2022 Developer PowerShell with Windows SDK 10.0.26100.0.
Review the script and the Microsoft WDK package terms for your environment.
The script accepts an existing Microsoft.Windows.WDK.x64 10.0.26100.6584
NuGet archive. The optional restore downloads that exact package from
NuGet into the project build directory. Both paths check the pinned SHA-256
and use the UMDF 2.31 and IddCx 1.2 headers and stub libraries privately.

```powershell
.\scripts\build-native-vdd.ps1 -RestoreWdk -VerifyInf -Catalog
# Or use an existing package
.\scripts\build-native-vdd.ps1 -WdkPackage $localWdkArchive -VerifyInf -Catalog
```

The optional `-VerifyInf` runs the pinned WDK's InfVerif with `/w` against
the lab descriptor. It does not install the device.
The build links the Rust static library and the WDK callback translation
unit into `target\native-vdd\SunriseVdd.dll` and checks the UMDF
`FxDriverEntryUm` export. `-Catalog` runs Inf2Cat for Windows 10 VB and
Windows 11 CO, NI and GE x64 in an isolated directory containing only
the matching DLL and INF. This build does not sign or
install files. If you sign the DLL separately, regenerate the catalog
against the signed DLL before signing the catalog.

Collect the final signed package in `target\signed-vdd` or pass its path
to `.\scripts\package-web.ps1 -VddPackage $signedDriverDir` in an ordinary
PowerShell 7.4+ window. The packager checks INF equality, catalog trust
and membership of the DLL and INF with the Windows SDK. Only these three
driver files and the local setup executable enter the driver folder. A
self-signed catalog marks the ZIP as `local-test`. Use a distributor-signed
driver accepted by the destination systems for a public package. The ZIP
never includes a private key or a stand-alone certificate to import.

Run `.\Install-SunriseVdd.ps1` from an extracted package to inspect it.
Only `-Install` requests installation. Windows stages the package before
the offline Rust helper creates a missing root instance or updates the
existing hardware ID. It never forces a downgrade or automatically restarts
Windows. Keep the previous signed package available for rollback.

## Real indirect display test

Only use a dedicated test host with a separately validated and signed
Sunrise benchmark device already present. The display exists for the
device's lifetime. Benchmarks do not install or switch displays.
Select 1080p120 before the fixed geometry benchmark. In the absence of a request
it drains the swap chain and releases each frame without encoding it.

```powershell
.\target\release\sunrise-media-engine.exe iddcx120
```

The controller opens the unique private device interface and matches the
adapter LUID and target ID returned by IddCx to one active, unmirrored
display path. It rejects changed geometry, incorrect refresh rates,
ambiguous targets and stale reports. It covers that display with an opaque
non-activating pattern. Other windows or notifications can still overlap
it. Use a private test desktop. The driver processes the entire virtual
output locally and refuses hardware-protected frames. Only aggregate
timings and status cross the benchmark interface for `iddcx120`. The live
IOCTL is separate and mutually exclusive. An accepted benchmark run
has an internal deadline even if the controller disconnects. Changing
the active display topology during a run invalidates the comparison.

## Direct registration benchmark ownership and measurements

The WDK layer creates the adapter and monitor, dispatches the IOCTLs,
and owns the swap chain. Its worker uses the render LUID supplied by
Windows. The Rust layer selects that NVIDIA adapter, creates the D3D11
device and binds NVENC to it. Each unique borrowed surface follows this
order.

1. Check device identity and the texture descriptor. Only 1920×1080
   BGRA8, default usage, single sample, single mip and slice are accepted.
2. Register that exact ID3D11Texture2D with NVENC, map it and submit one
   low-latency H.264 picture at 24 Mbit/s without lookahead or B frames.
3. Wait for the bitstream, check the output timestamp and H.264 structure,
   consume it while locked, then unlock, unmap and unregister.
4. Drop the acquired COM reference and call IddCxSwapChainFinishedProcessingFrame
   before attempting another acquisition. Duplicate presentation numbers
   are acknowledged without being counted as fresh frames.

No Sunrise raw-frame CPU mapping, staging texture, format conversion pass,
CopyResource or cross-adapter fallback is used on the direct path. Internal
driver copies, color conversion, memory traffic and independent display
scanout are outside this measurement. A single input is in flight. The
design pays registration on each image rather than retaining the OS's
swap-chain resources across acquisitions.

All cases sample about six seconds after warmup. The following fields
describe the synchronous worker and texture controls. See above for
the separate fixed-window measurements in `pipeline`.
The 120 Hz budget is 8.333 ms per frame. The timer uses one local QPC clock.
`acquire_to_bitstream` ends at successful NVENC bitstream lock.
`acquire_to_retire` includes bitstream checks and resource cleanup, before
the final IddCx acknowledgement. `acquire_gap` measures arrival spacing.
`completed_fps` uses the interval between first and last retirement.
The off-screen controls report timer slots skipped between the first
and last measured submissions in `skipped_deadlines`. The inclusive
counter also covers startup, warmup and any buffer replacements there.
`owner_rust_allocations` counts allocations on the Rust worker thread
during sampling. It excludes native driver and other thread allocations.
The interval excludes waiting for a new frame, display presentation before
acquisition, transport and browser decoding. In the off-screen control the
GPU draw can still be executing at hand-off.

## References

* [Microsoft indirect display model](https://learn.microsoft.com/windows-hardware/drivers/display/indirect-display-driver-model-overview)
* [IddCx buffer handoff](https://learn.microsoft.com/windows-hardware/drivers/ddi/iddcx/nf-iddcx-iddcxswapchainreleaseandacquirebuffer)
* [IddCx completion callback](https://learn.microsoft.com/windows-hardware/drivers/ddi/iddcx/nf-iddcx-iddcxswapchainfinishedprocessingframe)
* [DXGI composition swap chains](https://learn.microsoft.com/windows/win32/api/dxgi1_2/nf-dxgi1_2-idxgifactory2-createswapchainforcomposition)
* [DXGI back-buffer lifetime](https://learn.microsoft.com/windows/win32/api/dxgi/nf-dxgi-idxgiswapchain-resizebuffers)
* [Shared DXGI resources](https://learn.microsoft.com/windows/win32/api/dxgi1_2/nf-dxgi1_2-idxgiresource1-createsharedhandle)
* [Keyed mutex acquisition results](https://learn.microsoft.com/windows/win32/api/dxgi/nf-dxgi-idxgikeyedmutex-acquiresync)
* [D3D11 completion events](https://learn.microsoft.com/windows/win32/api/d3d11_3/nf-d3d11_3-id3d11fence-seteventoncompletion)
* [D3D11 video processor blit](https://learn.microsoft.com/windows/win32/api/d3d11/nf-d3d11-id3d11videocontext-videoprocessorblt)
* [NVML device counters](https://docs.nvidia.com/deploy/nvml-api/620/api/group__nvmlDeviceQueries.html)
* [NVIDIA external input resources](https://docs.nvidia.com/video-technologies/video-codec-sdk/13.0/nvenc-video-encoder-api-prog-guide/index.html)
