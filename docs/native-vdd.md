# Sunrise native virtual display experiment

This branch tests a single 1920×1080 SDR display at 120 Hz. It has two
independent entry points. Only the second exercises the Windows compositor
and an IddCx swap chain. Neither command starts a network service. These
experiments leave the Web host and its Parsec display manager unchanged.

| Command | Frame producer | What its output can establish |
| --- | --- | --- |
| `texture120` | Three off-screen D3D11 render targets on an NVIDIA adapter | Direct registration throughput, single-frame latency, pacing and optional local H.264 decode |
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

Both cases warm up with eight frames and then sample about six seconds.
The 120 Hz budget is 8.333 ms per frame. The timer uses one local QPC clock.
`acquire_to_bitstream` ends at successful NVENC bitstream lock.
`acquire_to_retire` includes bitstream checks and resource cleanup, before
the final IddCx acknowledgement. `acquire_gap` measures arrival spacing.
`completed_fps` uses the interval between first and last retirement.
`owner_rust_allocations` counts allocations on the Rust worker thread
during sampling. It excludes native driver and other thread allocations.
The interval excludes waiting for a new frame, display presentation before
acquisition, transport and browser decoding. In the off-screen control the
GPU draw can still be executing at hand-off.

## References

* [Microsoft indirect display model](https://learn.microsoft.com/windows-hardware/drivers/display/indirect-display-driver-model-overview)
* [IddCx buffer handoff](https://learn.microsoft.com/windows-hardware/drivers/ddi/iddcx/nf-iddcx-iddcxswapchainreleaseandacquirebuffer)
* [IddCx completion callback](https://learn.microsoft.com/windows-hardware/drivers/ddi/iddcx/nf-iddcx-iddcxswapchainfinishedprocessingframe)
* [NVIDIA external input resources](https://docs.nvidia.com/video-technologies/video-codec-sdk/13.0/nvenc-video-encoder-api-prog-guide/index.html)
