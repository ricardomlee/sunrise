# Sunrise native virtual display experiment

The lab driver targets a single 1920×1080 SDR display at 120 Hz. Only
`iddcx120` exercises the Windows compositor and an IddCx swap chain.
None of the commands starts a network service. These
experiments leave the Web host and its Parsec display manager unchanged.

| Command | Frame producer | What its output can establish |
| --- | --- | --- |
| `texture120` | Three off-screen D3D11 render targets on an NVIDIA adapter | Direct registration throughput, single-frame latency, pacing and optional local H.264 decode |
| `swapchain120` | Three unattached DXGI composition chains on the worker's device | Borrowed back buffers, the driver-facing Rust ABI, release on reuse and optional decoded frame order |
| `shared120` | A second D3D11 device on the worker's GPU | Direct registration of reopened shared textures, including keyed mutex handoff |
| `copy120` | Same DXGI producer as `swapchain120`, with one explicit GPU copy | Whether a private texture on the worker device works when a back buffer fails registration |
| `pipeline` | Four keyed shared textures on two D3D11 devices | Producer occupancy, deadlines and encode latency up to 1440p240 and 4K144, with optional GPU contention |
| `iddcx120` | A dedicated Sunrise IddCx output on a supported NVIDIA render adapter | Delivery cadence and acquisition-to-encode times for actual indirect-display frames |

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
and use the UMDF 2.33 and IddCx 1.2 headers and stub libraries privately.

```powershell
.\scripts\build-native-vdd.ps1 -RestoreWdk -VerifyInf
# Or use an existing package
.\scripts\build-native-vdd.ps1 -WdkPackage $localWdkArchive
```

The optional `-VerifyInf` runs the pinned WDK's InfVerif with `/w` against
the lab descriptor. It does not install the device.
The build links the Rust static library and the WDK callback translation
unit into `target\native-vdd\SunriseVdd.dll` and checks the UMDF
`FxDriverEntryUm` export. The matching INF is a lab descriptor. No
catalog, signing, registration, driver loading, certificate installation,
power request, system policy change or device creation is performed.
A successfully linked DLL alone does not establish Windows loadability.
Driver packaging, signature validation, runtime performance and removal
are separate hardware lab checks.

## Real indirect display test

Only use a dedicated test host with a separately validated and signed
Sunrise benchmark device already present. The display exists for the
device's lifetime. There is no automatic installation or screen switching.
The driver advertises a single 1080p120 mode. In the absence of a request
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
timings and status cross the device interface. No media, arbitrary paths
or texture handles are exchanged with the controller. An accepted run
has an internal deadline even if the controller disconnects. Changing
the active display topology during a run invalidates the comparison.

## Texture ownership and measurements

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
