# D3D11 capture and NVENC benchmark

This standalone executable isolates the time from a new picture to a readable
H.264 access unit. It does not start the host, connect to a client, change
display settings or save a video file. The offline quality command writes
compressed video to a pipe. Full-display capture is opt-in.

## Run on Windows x64

Use a release build and an NVIDIA GPU with a Windows driver supporting the
NVENC 12.1 API. The executable loads nvEncodeAPI64.dll from System32. No CUDA
toolkit, virtual screen, RDP session or NVIDIA SDK installation is needed.

```powershell
cargo build --locked --release -p sunrise-media-engine
$bench = ".\target\release\sunrise-media-engine.exe"
& $bench --source gpu --mode all --warmup 60 --frames 600
& $bench --source window --mode all --warmup 8 --window-ms 3000 --frames 600
& $bench --source gpu --mode async --depth 1
& $bench --source gpu --mode async --depth 4
```

The default is 1920×1080, H.264 P3 ultra-low-latency, 120 fps time base,
24 Mbit/s CBR, one frame of VBV, one-second GOP, no B frames, lookahead or
multipass. Use `--width`, `--height`, `--fps`, `--mbps` for other workloads.
Every run checks NVENC API return values, initial SPS, PPS and IDR,
a first H.264 slice in every access unit, timestamps and completion order.
Failures exit nonzero. Each successful mode prints one JSON line after
draining and flushing. The hardware field in the lock structure is reported
as a histogram in `result.hw_status_counts`. It is independent of the API
return value and is not interpreted as an NVENCSTATUS error code.

For independent validation, optionally pass `--verify-ffmpeg` with an absolute
path to an existing trusted FFmpeg executable supporting `-fps_mode`. The
benchmark keeps the first eight compressed warmup samples in memory, then
pipes them to the local decoder **after** timing. It requires eight decoded
frames and at least two distinct checksums. The checksums and video are
never printed or written to disk. `warmup_decoded` is 8 on success and null
if this check was not requested.

```powershell
$ffmpeg = (Get-Command ffmpeg.exe -CommandType Application).Source
& $bench --source gpu --mode all --verify-ffmpeg $ffmpeg
```

* `gpu` draws moving tiles straight into each encoder input on the first
  NVIDIA DXGI adapter. Unpaced, it measures available throughput and
  submit-to-output time under load. The CPU never reads the raw pixels.
* `window` needs an interactive desktop. A separate D3D11 device presents
  the same pattern in a visible, non-activating test window at vsync. WGC
  captures only that window with the cursor disabled. The callback signals an
  event. The owner drains at most two available surfaces, copies the newest
  one on the GPU and returns both before submitting to NVENC. No captured
  surface is retained by the callback. The display, compositor and WGC can
  limit the observed frame rate. A 120 fps time base does not create 120
  distinct frames per second.
  Setup and teardown milestones go to stderr, outside the measured loop.
  A stalled event wait fails after five seconds. If a graphics call hangs,
  a watchdog checks completion counts every ten seconds and exits this
  benchmark with code 2 on no progress. It never stops other processes.

| Mode | D3D11 registration | Completion | H.264 sink |
| --- | --- | --- | --- |
| serial | Per frame | Blocking | Copy to a fresh Vec |
| pooled | Once | Blocking | Borrow while locked |
| async | Four pre-registered slots | FIFO events, 1–4 in flight, default 2 | Borrow while locked |

The serial control reproduces the registration, wait and copy costs in this
harness. It is not an end-to-end measurement of an older Web build.
Every mode maps the input for NVENC on each submission and unmaps after
completion. No mapped texture is reused by D3D11. The consumer cannot retain
a borrowed packet after unlock. Driver-internal format conversion, copies
and driver allocations are outside the benchmark's accounting.

## Compare three capture sources

**The monitor and DXGI cases capture the entire primary display.** A
borderless, non-activating test pattern covers the primary screen during
each run. Notifications or other overlays may still appear in the captured
image. All processing is local. No frame is saved or sent over the network.
The optional decoder reads only warmup samples through a local pipe.

```powershell
$bench = ".\target\release\sunrise-media-engine.exe"
& $bench --source compare --mode pooled --fps 120 --mbps 24 `
    --present-fps 120 --warmup 8 --window-ms 6000 --frames 1200
```

The command resolves the primary monitor once and runs these cases in
sequence, with the same native dimensions, pattern, presenter, GPU copy,
encoder settings and one in-flight frame. Each successful case prints a
JSON line. A failed case prints a diagnostic on stderr and the overall
command returns nonzero. There is no silent fallback to another display
or capture API.

| JSON source | Capture target | Update timestamp |
| --- | --- | --- |
| `window` | WGC CreateForWindow on the test window | WGC SystemRelativeTime |
| `monitor` | WGC CreateForMonitor on its display | WGC SystemRelativeTime |
| `dxgi` | DXGI Desktop Duplication on the same output | LastPresentTime in QPC ticks, converted to 100 ns |

The `compare`, `monitor` and `dxgi` sources default to pooled mode,
eight warmup frames, three seconds per sample and a paced presenter at
the requested encoder time base. Supplying width and height together
asserts that they match the display. The stand-alone `window` source
still captures only its own window at the requested dimensions.

The default `--presenter flip` uses FLIP_DISCARD. For a separate control,
`--presenter blt` uses the older windowed DISCARD swap effect, which
copies into a redirection surface. This affects the test producer only.
Keep the same presenter across the three sources in any one comparison.

DXGI requires an unrotated output available on the encoder adapter.
The benchmark keeps the acquired desktop frame until immediately before
the next acquisition and releases the final frame at teardown. Only
fresh desktop updates enter the encoder. In `dxgi`, `acquired` includes
pointer-only and stale acquisitions. `accumulated_extra` counts additional
desktop updates combined by Windows, and `timeouts` counts waits or polls
with no image. None of these counts are additional encoded frames.
`desktop_in_system_memory` is reported by DXGI. No CPU pixel mapping or
cross-adapter transfer is added by the benchmark.

An acquisition at the boundary of a phase is discarded and released
before sampling. `boundary_image` indicates whether that acquisition had
a desktop timestamp. `without_stamp` counts untimed updates with a positive
accumulated frame count. They are excluded from FPS and pointer counts.
On a failed phase stderr includes its elapsed time, completion count,
producer activity and available capture counters. An acquisition timeout
with no valid sample does not yield a frame rate.

`session_display` is the latest Windows session display notification
(0 off, 1 on, 2 dimmed, null if unavailable). It applies to the session,
not a particular connector. The benchmark does not change power policy
or request that the display wake up.

`display_hz` and `remote_session` describe the test environment.
`dwm.frames` and `dwm.refreshes` are changes in session-wide DWM counters
across the timed sample, not a per-monitor scanout measurement. DWM rate
fields are reported ratios, not measured output rates. Unsupported timing
data is null. Compare these counters with `presents`, `wgc_notifications`,
`dxgi.acquired` and `result.frames` to separate stages.

## Time-limited live samples

For an unknown or slow display, `--window-ms` sets a wall-time target per
mode. The benchmark stops accepting pictures once a completion reaches the
target (minimum two completions) or `--frames` is reached. It then drains
accepted work. Startup, warmup, teardown and optional decoding are separate.
Use `elapsed_ms` and `result.frames` for the actual sample size. With fewer
than 100 samples the nearest-rank P99 is the maximum and is not a stable
tail estimate.

Compare successful non-occluded Present calls (`presents`), occlusion status
returns (`occluded`), callback counts (`wgc_notifications`), WGC timestamp
spacing (`result.ms.source_gap`) and completed pictures. Present calls and
callbacks are not proof of physical scanout. These counters use the same
sampling interval but can straddle a frame boundary.

To isolate the test pattern from vertical sync, compare the same encoder
mode with and without a requested presenter rate. This only changes the
producer in this process. The control uses DXGI Present with sync interval
zero and DO_NOT_WAIT. Busy attempts are counted in `present_busy`, and the
producer skips missed deadlines. No display refresh rate is changed.
Always compare the measured counters with the requested rate.

```powershell
& $bench --source window --mode pooled --warmup 8 --window-ms 3000
& $bench --source window --mode pooled --warmup 8 --window-ms 3000 --present-fps 120
```

## Interpret the output

Warmup is drained separately. Queued WGC surfaces are returned at the phase
boundary and new compositor timestamps must advance. Local timings use QPC
and include scheduling. They are not GPU kernel timings. Repeat trials with the same display rate, adapter and machine load.

* `result.completed_fps` counts completion intervals. `over_frame_budget`
  counts source-to-bitstream latencies above the requested frame period.
  Compare P99 and throughput together when choosing the smallest useful depth.
* `result.ms.source_to_bitstream` starts at the capture API timestamp
  or immediately before an offscreen draw. It ends when the bitstream
  is locked. `acquire_to_bitstream` excludes the capture delivery delay.
  If any compositor timestamp is ahead of local acquisition, both
  source-based latency distributions and `over_frame_budget` are null for
  the entire run. Inspect `result.source_ahead_frames` and
  `result.max_source_lead_ms` for the discrepancy. Local latency,
  `acquire_over_frame_budget` and cadence remain valid. The tool never
  substitutes a zero latency for such a timestamp.
* `source_to_acquire`, `draw_or_copy_enqueue`, `register_map_submit`,
  `submit_to_lock` and `consume_release` separate the stages. Queued GPU
  work can finish in a later stage. Percentiles cannot be added together.
* `in_flight_peak`, `wgc_replaced` (newest frame won) and `wgc_skipped`
  (stale or empty wakeups) help identify backlog. `wgc_short_interval`
  reports whether Windows accepted the minimum interval request.
* `registrations_in_run`, `bitstream_copy_bytes` and
  `owner_rust_allocations` count measured work only. Allocation counts cover
  the owner thread's Rust allocator, excluding setup, the presenter, WGC
  callback, system allocations, the driver and JSON reporting.

## CPU control

On any OS, `--replay` compares copying and borrowing compressed access units.
It expects Annex B H.264 with AUDs. Parsing and file I/O are outside the
timed loop. A borrowed slice is passed to an opaque sink without scanning
its payload. The numbers include timer overhead and say nothing about
capture speed, GPU throughput or network latency.

```sh
ffmpeg -f lavfi -i testsrc2=size=1920x1080:rate=120 -frames:v 240 \
  -pix_fmt yuv420p -c:v libx264 -threads 4 -preset ultrafast -tune zerolatency \
  -b:v 24M -maxrate 24M -bufsize 2M \
  -x264-params keyint=120:min-keyint=120:scenecut=0:repeat-headers=1:aud=1 \
  -f h264 -y target/engine-replay.h264
cargo run --locked --release -p sunrise-media-engine -- \
  --replay target/engine-replay.h264 --frames 120000 --warmup 1200
```

## Paired game quality test

Use a local 1920×1080 raw 8-bit I420 reference containing 60–120 complete
frames. Remove Y4M headers first. No clip is included or retrieved by the
test. With Python 3.10+ and a trusted FFmpeg build, run

```powershell
cargo build --locked --release -p sunrise-media-engine
python scripts/game-quality.py .\target\game.yuv --ffmpeg C:\Tools\ffmpeg.exe --vmaf
```

For a BT.709 source use `--web --match` to test the Web SDR configuration.
It also reports the median and P95 encode time in microseconds after the
first IDR. Timing includes completion on the GPU, excluding pipe I/O, network
and decoding. The two presets are compared at the closest measured sizes.

Omit `--vmaf` when libvmaf is unavailable. The script pipes the same frames
through both H.264 presets with one-frame VBV and a one-second GOP, and
decodes both streams locally. It uses limited-range BT.601 to produce full
BGRA for the encoder's default RGB conversion. The reference remains the
original I420, so the scores include that common conversion. The CLI's raw
BGRA upload is only for reference material. Each preset uses one persistently
registered D3D11 texture, one outstanding picture and a completion event.

Check the color conversion before comparing absolute scores across systems.
For example, if the GPU converts BGRA to limited-range BT.709, scoring
against the original BT.601 planes also measures the matrix difference.
To isolate compression, feed the identical BGRA frames to both presets
and create a second I420 reference from those frames with the measured
matrix and range. Record which reference was used with each result.

Each JSON pair includes the input digest, actual Mbps, Y PSNR from mean
squared error, mean and fifth-percentile SSIM and optionally VMAF. Check
actual byte counts before attributing a difference to the preset. The script
flags an absolute byte difference above 2% relative to P3. The 60/24 and
120/45 settings match the Web game targets in fps and Mbps. A 60 Hz source
plays twice as fast for the 120 Hz test. There is no motion interpolation or
frame duplication. The 60/8 test stresses rate control. These are offline
compression scores, independent of render throughput, transport and display.

For an equal-output-rate control add `--match`. P2 stays at the nominal rate.
The script tries at most five additional P3 rates within ±25% of the target,
stops when the size error is within 0.3% of P2 and scores only the closest
candidate. Selection never uses picture scores. Check actual rates even
when matching is enabled, as rate control can plateau or undershoot.
