# Streaming tests and measurements

[Architecture](architecture.md) · [Releases](releasing.md) · [Operator guide](../player.en.md)

## Pick the smallest useful test

| Change | First check | Escalate when |
| --- | --- | --- |
| CLI, grants, mode table | Unit tests | The worker or package also changes |
| Browser UI or input | Wasm check and mock devices | Platform input behavior changes |
| Pacing or adaptation | Synthetic loopback | The result depends on a real link |
| NVENC | Offscreen GPU source | GPU load or monitor cadence matters |
| IddCx | Static library and offline driver checks | A controlled hardware test is available |
| Release | Full tests and package inspection | A signed build is ready for install testing |

Keep iteration short.
Use a longer run for release candidates or a suspected periodic regression.
Record the revision, Windows build, GPU driver, screen mode and browser.
Keep logs and fixtures under `target/`.
Do not publish private links, device lists, SDP, user paths or raw desktops.

## Windows prerequisites

Use a recent stable Rust MSVC toolchain, Visual Studio C++ Build Tools and the Windows SDK.
Run from the repository root in x64 PowerShell.
Use an ordinary user session for browser tests.
Run driver builds in the x64 Visual Studio developer shell.
A build requires no driver installation.

```powershell
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.121 --locked
cargo test --workspace --locked
cargo test --workspace --locked --features sunrise-web/desktop-release
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo check -p sunrise-viewer --target wasm32-unknown-unknown --locked
```

The workspace includes the lab and can unify its features.
Check each production target in a separate Cargo invocation too.

```powershell
cargo check --locked -p sunrise-web --features desktop-release --tests
cargo check --locked -p sunrise-media-engine --features driver-allocator
cargo tree --locked -p sunrise-web --features desktop-release -e features
```

The last tree should contain no lab dependency or legacy daemon.
The ordinary media library must build without the `bench` feature.
An ignored hardware test has not run unless explicitly selected.

## Build products

```powershell
.\scripts\build-web.ps1 -DesktopRelease
.\target\release\sunrise-web.exe --version
.\scripts\build-web.ps1 -Benchmark
cargo build --locked --release -p sunrise-media-engine --features bench --bin sunrise-media-engine
```

The first pair checks the packaged host and its exact version output.
The second build produces `sunrise-bench.exe`, `rtc-capacity.exe` and `rtc-backlog.exe`.
Keep those three files together.
The media CLI is a separate target.
Use `.\scripts\build-web.ps1` for the ordinary development host.
The development and desktop builds share the final executable path.
Rebuild the intended variant before testing it.

## Browser environment

Use an isolated Python environment and an installed Chromium browser.
FFmpeg is needed for fixture generation and optional decode checks.

```powershell
python -m venv target/test-env
$py = '.\target\test-env\Scripts\python.exe'
& $py -m pip install 'playwright>=1.48,<2'
$chrome = "${env:ProgramFiles(x86)}\Microsoft\Edge\Application\msedge.exe"
$ffmpeg = (Get-Command ffmpeg.exe).Source
$lab = '.\target\release\sunrise-bench.exe'
$media = '.\target\release\sunrise-media-engine.exe'
```

Use a fresh shell without production `SUNRISE_*` overrides.
Avoid running a second host on the same port.
Synthetic inputs need no live desktop access.

## Browser smoke test

```powershell
& $py -B scripts/web-smoke.py target/release/sunrise-web.exe --chrome $chrome --devices --recovery
```

The script generates an H.264 test clip and checks changing pixels.
It exercises authentication, origin policy, exclusive viewing and stale stop requests.
The viewer tests also cover size selection, fullscreen and reconnect.
`--devices` uses mock WebSocket grants, PCM and input events.
It exercises pointer lock, keyboard capture, touch and a standard gamepad.
Check that switching from external to touch controls is explicit.
Check that a delayed grant cannot reactivate devices after cancellation.
`--recovery` tests closed and silent peers and stop during recovery.
The device test cannot verify real elevated input or a physical controller.

## Short offscreen loopback

Run the same input through NVENC, WebRTC and the real browser.
`--vdd` uses an offscreen composition source.
It does not install or exercise an IddCx monitor.
Each trace directory must be new.

```powershell
& $py -B scripts/web-latency.py --chrome $chrome --vdd --fps 60 --rtc-playout immediate --seconds 6 --trace-dir target/offscreen60
& $py -B scripts/web-latency.py --chrome $chrome --vdd --fps 120 --rtc-playout immediate --seconds 6 --trace-dir target/offscreen120
```

The script defaults to `target/release/sunrise-bench.exe`.
Pass another build as its optional first positional argument.
Add `--loopback-v6` to verify IPv6 loopback.
Compare `--rtc-playout baseline` with `immediate` on a fresh trace.
A playout hint is a request to the receiver.
Verify actual buffer time and callback cadence.

### Files from a traced run

| File | Use |
| --- | --- |
| `sender-0.csv` | Capture, encode and host frame timing |
| `packets-0.csv` | RTP transmission timing |
| `wire-0.csv` | Sender scheduling and wire observations |
| `receiver-0.json` | Browser callbacks and receiver statistics |
| `handoff-0.csv` | Split-worker read and validation costs, when applicable |

Join observations by RTP timestamp within a single connection.
Timestamp arithmetic wraps at 32 bits.
Do not concatenate sessions without a session key.
Do not subtract browser and host wall clocks.

## Isolate each stage

| Input | Includes |
| --- | --- |
| `--replay FILE.h264` | Existing Annex B frames, network and browser |
| `--gpu FILE.yuv` | Offscreen texture and NVENC |
| `--window FILE.yuv` | Visible test window and Windows capture |
| `--vdd` | Offscreen producer and display queue |
| `--iddcx` | Live Sunrise display with a visible pattern |
| `--iddcx --split` | Real device plus a local capture worker |
| `--iddcx --split --game` | Dedicated display and a pinned game process |

The raw video modes take 60 frames of 1920 × 1080 I420.
The script uses FFmpeg to convert the clip to BGRA.
The window mode opens a visible test window.

```powershell
& $ffmpeg -n -f lavfi -i 'testsrc2=size=1920x1080:rate=60' -frames:v 60 -pix_fmt yuv420p -f rawvideo target/lab.yuv
& $py -B scripts/web-latency.py --chrome $chrome --gpu target/lab.yuv --ffmpeg $ffmpeg --seconds 10 --fps 60
& $py -B scripts/web-latency.py --chrome $chrome --window target/lab.yuv --ffmpeg $ffmpeg --seconds 10 --fps 60
```

For a numbered synthetic replay, select a rendering comparison.
Use `--render-height 360` or `1080` and an explicit frame rate.

```powershell
& $py -B scripts/web-latency.py --chrome $chrome --rtc-render pair --ffmpeg $ffmpeg --fps 60 --seconds 10
```

## Bandwidth and preference changes

The capacity test uses a synthetic desktop over IPv6 loopback.
It runs the lab host with `--bench-network` and a local shaping relay.
The relay is a normal Cargo binary built by `-Benchmark`.
Use a separate 60-frame BGRA clip for this test.

```powershell
& $ffmpeg -n -f lavfi -i 'testsrc2=size=1920x1080:rate=60' -frames:v 60 -pix_fmt bgra -f rawvideo target/capacity.bgra
& $py -B scripts/web-capacity.py target/capacity.bgra --chrome $chrome --switch
& $py -B scripts/web-capacity.py target/capacity.bgra --chrome $chrome --cap 12
& $py -B scripts/web-capacity.py target/capacity.bgra --chrome $chrome --preference stable
& $py -B scripts/web-capacity.py target/capacity.bgra --chrome $chrome --preference quality
```

Use `--host` to locate a different lab build.
Live switching should keep the offer and player session intact.
A manual video cap does not include audio, headers or retransmissions.
Inspect drop deltas, receive fps and recovery after the shaped link opens.
Compare preferences using the same clip and link schedule.

## Fault injection

Explicit lab configuration controls these experiments.
The desktop host does not read test environment variables.
Use a new trace directory for every example.

```powershell
$base = @('--chrome',$chrome,'--vdd','--fps','120','--rtc-playout','immediate')
& $py -B scripts/web-latency.py @base --seconds 12 --rate-step --trace-dir target/loss
& $py -B scripts/web-latency.py @base --seconds 10 --clock-step step --trace-dir target/clock
& $py -B scripts/web-latency.py @base --seconds 6 --backlog recover --trace-dir target/backlog
& $py -B scripts/web-latency.py @base --seconds 10 --interrupt-rtc silent --reconnect 2
```

The clock step shifts one diagnostic sample in the offscreen fixture.
It never changes Windows time.
Use `paint` or `decode` to add a browser-side delay.
A rate step supplies a synthetic loss observation.
The IPv4 backlog relay holds old pictures.
Try `--backlog-burst` and `--backlog-trickle` in separate runs.
Check the first fresh decoded picture after recovery.
An open socket alone is insufficient.

## Encoder controls

Use the media CLI to remove signaling and browser effects.

```powershell
& $media --source gpu --mode async --width 1920 --height 1080 --fps 120 --frames 600
& $media texture120
& $media pipeline 1080p120 async1 --preset p2 --input bgra --verify-ffmpeg $ffmpeg
& $media pipeline 1080p120 async2 --preset p2 --input bgra --gpu-load compute
& $media --replay target/web-smoke/test.h264 --frames 600
```

The replay command measures CPU packet work.
The GPU source can run faster than its configured time base.
A pipeline stress preset need not correspond to a selectable desktop mode.
Record the queue depth, preset and input pixel format.
Judge throughput alongside tail latency and verified output.
Never treat a synthetic GPU workload as a game result.

## Live display

A real-device run requires a suitable installed Sunrise VDD.
Keep Windows on the unlocked console and stop competing capture leases.
A live pattern covers the selected display.
The operator must be able to recover the desktop locally.

```powershell
& $media vdd-status
& $py -B scripts/web-latency.py --chrome $chrome --iddcx --split --fps 120 --rtc-playout immediate --seconds 10
```

Start a worker from the same binary when the lab prints its PID.
Use a separate local shell with device access.
Use the actual PID from this run.

```powershell
$hostProcessId = Read-Host 'Lab host PID'
& $lab --bench-iddcx-worker $hostProcessId
```

For a real game, add `--game` to the split test.
Start the renderer first on the dedicated 1080p display.
Pin the renderer process, not a game launcher.
Keep the game visible and unobstructed.

```powershell
$gameProcessId = Read-Host 'Renderer PID'
& $lab --bench-iddcx-worker $hostProcessId --game-pid $gameProcessId
```

The in-driver `iddcx120` measurement is a different experiment.
It requires the explicit driver benchmark build.
`.\scripts\build-native-vdd.ps1 -Benchmark -RestoreWdk -VerifyInf` writes under `target/bench-vdd`.
The ordinary build and package exclude its measurement command.
Building either DLL leaves the installed driver unchanged.

## Interpreting a run

A 60 fps target allows about 16.67 ms per frame.
At 120 fps the budget is about 8.33 ms.
Report median, P95, P99 and maximum together with sample count.
Count late frames and consecutive losses separately.
Preserve the order of long gaps when looking for periodic behavior.

| Observation | Next comparison |
| --- | --- |
| Large acquisition interval | Game Present, desktop composition, worker and device wait |
| Stable acquisition with long encode | GPU load, submission and completion timing |
| Long host queue after encode | Worker handoff, thread wake and packet scheduling |
| High receiver delay with stable sends | Loss, retransmissions and jitter buffer |
| Decoded frames rise while draws stop | Visibility, rendering thread and refresh rate |
| No fresh picture after reconnect | Session ownership, new keyframe and decoder startup |

A frame probe includes the wait for the next frame.
ICE RTT and control RTT measure different paths and schedules.
Neither alone is an input-to-photon result.
Use a camera and a visible stimulus for a physical end-to-end measurement.

## Acceptance

Repeat a short baseline before and after each change.
For a release, include a sustained game run and repeated reconnects.
Verify display restoration after the grace period.
Verify that stopping releases keys and leaves the game running.
Separate hardware results from simulated device and loopback results.
Record unsupported or skipped cases alongside the evidence.
