# Browser streaming architecture

[Home](../../README.en.md) · [Player](../player.en.md) · [Measurements](benchmarks.md) · [Releases](releasing.md)

## Process boundaries

A browser connects to one interactive Windows console.
The Windows logon, the display lifetime and the browser login are independent.
A virtual monitor can be present while the interactive session is disconnected.
The host must check both before opening capture.

```text
Browser
  │ HTTPS          WebSocket            WebRTC
  │ page / offer   control / audio      video / probes
  └────────────────────┬───────────────────────────┘
                  sunrise-web                standard user
                       │
         ┌─────────────┴────────────────┐
  desktop worker                 optional input worker
  VDD lease                      local grant and input checks
         │
  Windows driver host
  IddCx → D3D11 → NVENC
```

The launcher starts local workers in the same Windows session.
The capture worker can open the driver device.
The optional input worker can target eligible elevated windows.
Neither worker needs a public socket.
Local UAC confirmation remains part of startup.
The host does not install a Windows service or change display drivers at startup.

## Workspace

| Component | Boundary |
| --- | --- |
| [sunrise-types](../../crates/sunrise-types/src/lib.rs) | Display table, Annex B and frame timing types |
| [sunrise-media-engine](../../crates/sunrise-media-engine/src/lib.rs) | GPU, NVENC, loopback sound, VDD client and driver ABI |
| [sunrise-web](../../crates/sunrise-web/src/lib.rs) | Process dispatch, identity, signaling, WebRTC and input |
| [sunrise-viewer](../../crates/sunrise-viewer/src/lib.rs) | Browser session, media, rendering, controls and measurement |
| [sunrise-bench](../../crates/sunrise-bench/src/main.rs) | Explicit local workloads, synthetic inputs and trace options |
| [SunriseVdd](../../drivers/sunrise-vdd/Driver.cpp) | C++ UMDF and IddCx callbacks linked with the Rust static library |

The default workspace members are types, media engine, viewer and web.
The host and viewer share the mode table through ordinary Cargo dependencies.
The media engine supplies desktop texture capture and system audio to both hosts.
The Web host never imports a daemon source file.
The optional [GameStream experiment](gamestream-experiment.md) has separate protocols and dependencies.

The browser crate is built separately for `wasm32-unknown-unknown`.
Run Cargo from the root to load the Web API configuration.
The build script runs the matching wasm-bindgen CLI and sets `SUNRISE_VIEWER_DIR`.
The host embeds the generated JS and Wasm at compile time.
A source-only check can succeed without an embedded player.
A server with empty assets refuses to start.

## Runtime selection

[cli.rs](../../crates/sunrise-web/src/cli.rs) validates arguments before starting a runtime.
Only a serving command starts Tokio.
The operation determines which component owns each resource.

| Invocation | Effect |
| --- | --- |
| No options | Local capture, loopback signaling, no input or sound grants |
| `--tailscale` | Foreground Tailscale Serve with a validated private origin |
| `--ipv6-desktop ADDRESS` | Dedicated VDD and a specific global IPv6 address |
| `--allow-input` | Permit the viewer to request control |
| `--audio` | Permit the viewer to request system audio |
| `--gamepad` | Prepare an Xbox target for an input-enabled IPv6 desktop |
| `--admin-input` | Permit local broker grants on an input-enabled IPv6 desktop |
| `--ipv6-desktop ADDRESS --tailscale` | Add a second Passkey origin for the same desktop, with tailnet UDP 48443 |
| `--desktop-worker PID` | Serve the named local host's display requests |
| `--desktop-input-worker PID` | Run the local input worker, optionally with `--password-file PATH` |
| `--set-admin-password PATH` | Set the local verifier through the host dialog |
| `--wake-vdd` | Request display-on for the sole validated output |
| `--version`, `--help` | Print information, then exit |

The package launcher enables ordinary input unless `-ViewOnly` is selected.
This differs from invoking the executable without options.
The development build also exposes a local `--native-vdd` source.
Developer switches stay out of the packaged command allowlist.
The separate lab binary only starts loopback workloads.

## Listeners and identity

| Route | Signaling | Media |
| --- | --- | --- |
| Local | HTTP 127.0.0.1 port 18091 | Loopback UDP, preferred 48124 |
| Optional tailnet | HTTPS on a validated .ts.net name at 8444 | Tailnet IPv4 |
| Direct desktop | HTTPS on the selected IPv6 address, TCP 48443 | UDP 48443 on the same address |

Local media can fall back to an OS-selected UDP port on the same interface.
The direct host requires its advertised port.
The public peer is pinned to the signaling address.
A signaling success alone cannot establish UDP reachability.
Print a private link only on the operator console.
Keep URL fragments, tokens, SDP and credentials out of logs.

### HTTPS domain and passkeys

The packaged desktop uses `SUNRISE_DOMAIN` and an operator-supplied TLS identity.
An AAAA record must resolve directly to the host.
The certificate chain and key share the per-domain `tls.pem` bundle.
See [host setup](../player.en.md#host-setup) for provisioning.
DNS validation is independent of the media path.
The local controls for passkeys are available without opening a listener.

| Command | Responsibility |
| --- | --- |
| `--pair-device DOMAIN` | Create a one-time invitation valid for ten minutes |
| `--cancel-pairing DOMAIN` | Invalidate the outstanding invitation |
| `--trusted-devices DOMAIN` | Inspect registered credentials locally |
| `--revoke-device DOMAIN ID` | Revoke a credential and invalidate its sessions |

A credential and a live login have different lifetimes.
A same-tab reload can reuse a live login within its validity window.
The host rechecks revocation while a stream is active.
Dropping a revoked session stops media and companion work.
Administrator input has a separate grant and lifetime.

## HTTP and session ownership

[app.rs](../../crates/sunrise-web/src/app.rs) builds the router.
It owns the active session and the single-viewer semaphore.
The page, scripts and Wasm come from the same build.
Response headers restrict framing, caching, referrers, camera and microphone access.

| Endpoint | Responsibility |
| --- | --- |
| GET `/` | Browser application with route-specific capabilities |
| POST `/auth` | Passkey ceremony and authorized device operations |
| POST `/offer` | Validate SDP, negotiate source and reserve the session |
| GET `/companion` | Bind control, audio and statistics to the session |
| POST `/stop` | Stop the caller's current display lease |
| POST `/media-idle` | Check whether media is idle |

Authenticate before reserving the display.
A stop request must match the active session and its owner.
A stale tab cannot end a replacement stream.
Use one companion per session.
Release input if its channel goes away, even while video is still flowing.
A live media lease can outlast the control socket.

## Display negotiation

The source of truth is [modes.rs](../../crates/sunrise-types/src/modes.rs).
The viewer, setup and worker cannot derive independent mode indices.
Six rates per resolution produce 96 display modes.
The rates are 60, 75, 90, 120, 144 and 165 Hz.
IddCx receives both monitor and target lists.
Keep their combined size within the 200-entry limit.
Retain the compile-time check whenever the table changes.

Automatic selection considers physical pixel dimensions and observed frame cadence.
Browser zoom, power saving and background throttling can affect estimates.
The default selects 120 fps when the nearest measured display tier is at
least 120 Hz and 60 fps otherwise, including when measurement is unavailable.
Store automatic choices separately from the resolved offer. Resolve the fps
before codec selection. The requested display Hz always equals stream fps.
If the game replaces the swap chain, follow the actual mode on that same
output and keep the encoder target. A display switch may pause delivery.
For an explicit selection, use a temporary fullscreen display change. Verify
the same source, target, mode and swap chain generation twice. If an exclusive
game immediately selects a different mode, follow that verified output after
a second assignment, or after a grace period for coalesced changes. Do not
restore over a third mode selected by the game. After SELECT or CLOSE, poll
the idle worker pipe at 1 ms for up to 100 ms, then resume its 25 ms idle
interval. Frame delivery keeps its own deadline and pacing.
During DXGI_ERROR_ACCESS_LOST, poll status on the same device handle for
up to 320 ms. Only a complete response for the original target can resume
normal topology and session validation. VDD 0.3.0.5 keeps one DXGI device
reference for up to 750 ms between assignments on the same render adapter.
It releases that reference on replacement, timeout or teardown. Each new
chain gets a fresh device, bridge and encoder.

VDD 0.3.0.6 tracks copy-dependent NVENC completion time on the pump.
If three of four new pictures take at least two frame periods each, the
dedicated UMDF process requests the Windows Realtime GPU scheduling class.
Refresh requests and heartbeats do not count. CPU priority, game processes,
encoder depth and global GPU settings stay unchanged. Only one picture can
be in flight. The driver samples node-zero running time twice per second
while boosted. Two consecutive low or invalid samples, 250 ms without a new
encoded picture, a failed rescue or teardown release the boost. Node zero
is the 3D engine on the tested RTX adapter. Other mappings can shorten
the boost. Repeated misses or a denied request impose a five-second cooldown.
Use the isolated ignored scheduling test with the driver-allocator feature
to exercise GPU class restoration. Never run it alongside unrelated tests.

Both stream rates negotiate the timed read on START. A 60 fps frame can
span two 12 ms device waits. Schedule the session check from the original
acquisition time and join it before delivery. The short console pin remains
exclusive to 120 fps. Legacy drivers retain nonblocking reads.

A stream at 60 fps can sample a display running at 120 Hz.
A 144 Hz display feeding 120 fps has no integer sampling ratio.
With VDD 0.3.0.4 or later the producer uses the nearest display arrival to each
QPC deadline. Only the raw texture is replaceable. NVENC keeps the requested
60 or 120 fps profile and the host can keep its device read posted. Publish the
last change even if composition goes idle. Advance the deadline on admission
only and rebase after a long gap or a requested keyframe.
With earlier drivers the host paces consumption of the single encoded slot for
these ratios. A 60 fps stream uses the 120 fps device profile to avoid the fixed
60 fps admission gate. Scale the NVENC target for the same bits per delivered
picture, subject to the 45 Mbps ceiling. Slower displays supply real arrivals.
Matched modes and 120 Hz to 60 fps retain the native fast path.

| Offer header | Meaning |
| --- | --- |
| `x-sunrise-quality` | Profile and stream rate |
| `x-sunrise-resolution` | Requested native size |
| `x-sunrise-hz` | Display rate derived from the profile, retained for wire compatibility |

A desktop offer must include a complete valid display tuple.
The direct profiles are `game60` and `game120`.
Older clients can send detail60 and detail120 as aliases for the corresponding direct rate.
Validate size and refresh against the supported tuples. Normalize a valid legacy
refresh preference to the profile fps and reject duplicate or malformed headers.
Return the actual display mode to the viewer.
Store preferences after successful playback.

## Display ownership

The public desktop requires one active output belonging to Sunrise.
The worker checks its identity, origin and session.
The current desktop can be retained if a requested change fails safely.
Never silently capture another output.
A physical monitor appearing mid-stream invalidates the original assumptions.

The split worker pins the peer process and validates its executable.
Commands select a mode, pin a display, open a source, read or close it.
Read requests have bounded payloads and deadlines.
The IPC header carries frame size, timestamps and stage timings.
Both peers must agree on the header layout before interpreting a frame.

A mode change on the same sole target and source can reopen capture inside the current RTC session.
Recheck the device, session and display path before publishing the new geometry and requesting an IDR.
Do not reapply the client's initial preference over an exclusive fullscreen game.
The launcher supervises the capture process with bounded backoff. A replacement must pass a fresh pipe handshake.
Discard incomplete replies and clear the picture event before reusing the pipe.
The web host, its device logins and the optional input worker keep independent lifetimes.

An ordinary disconnect starts a short grace period.
Reconnect within about ten seconds to keep the selected mode.
After that the worker attempts to restore the previous mode.
Recheck session, identity and layout first.
Skip restoration if another owner changed the environment.

## Capture and encoding

### Driver path

The C++ callbacks register the adapter and advertise the Rust mode table.
The swap-chain worker drains the compositor even when no viewer is attached.
The driver owns the acquired surface only until the IddCx release boundary.
The live producer copies to a private D3D11 texture on the selected adapter.
Protected content and invalid targets fail closed.
A versioned device interface returns bounded results.
No caller-provided texture pointer crosses the device interface.

### Capture recovery

An empty picture response closes the lease. A missing reply invalidates the pipe.
A watchdog in the dedicated capture worker checks active commands every 250 ms.
It exits that worker if a read remains blocked for 1.5 seconds, allowing the launcher
to replace it. Idle time has no deadline. OPEN and display selection allow 8 and
13 seconds respectively.
Clear the input mapping before recovery and require a fresh peer handshake after worker exit.
Retry with bounded backoff for up to seven seconds without progress.
Keep codec, feedback and display ownership across retries. Never reuse the previous picture.
The separate local monitor test uses the opt-in capture library. The desktop package
excludes that dependency and has no monitor fallback.

On the viewer, a canvas can stop drawing while the covered video element
counts new frames as dropped. After 900 ms without a draw, four more video
frames with the same last draw trigger a switch to the native element.
Only actual presentation resets the stall timer. If both sinks stop, the
existing recovery deadline still applies. Neither codec nor peer changes
when this local renderer switch succeeds.

### NVENC

The browser path uses D3D11 BGRA input and NVIDIA's encode API.
Web SDR uses H.264, AV1 or HEVC without B-frames or lookahead.
A read-only device query advertises tagged stream support to the local worker.
VS06 advertises direct codecs plus pre-encode sampling, VS05 advertises direct
codecs only, and VH05 signals H.264 only. The device answers the read-only
pacing query with the same bounded status record. On supported fractional
ratios the client places the validated display Hz in bits 8–31 of the request
flags. Zero keeps the legacy layout. Bind the rate to the lease at START.
The desktop OPEN word carries fps, kilobits per second and codec in
bits 0–7, 8–23 and 24–31 respectively. Live IOCTL flags retain refresh
in bit zero and store the codec ID in bits 1–7. H.264 uses ID 0, AV1 uses 1
and HEVC uses 2. READ and STOP must match the original codec.
The reply's first DWORD is 2 with the codec ID in the high word, including
empty replies. This preserves legacy H.264 clients. Validate the tag and
complete access unit before delivery. Reopening preserves the codec.
A transport retry or unchanged tab resume sends `x-sunrise-display: follow`
to pin the current sole display without undoing an in-game mode switch.
It never requests a mode switch. Reopen always respects the current mode.
Web SDR uses P3 on a 60 fps device profile and P2 on a 120 fps device profile.
The direct producer tags the output with Web SDR color metadata.
VBV capacity is the bitrate divided by the target frame rate.
Reuse the session, surface registration and event across frames.
An explicit refresh requests an IDR with parameter sets.
A bitrate adjustment alone should preserve the prediction reference.
Replace stale raw work before encoding.
Do not selectively discard encoded predictive pictures.

## WebRTC and rate control

[stream.rs](../../crates/sunrise-web/src/stream.rs) drives the str0m event loop.
The viewer offers one receive-only video transceiver.
A paired probe may add the supported marker channel.
The media thread drains pending output before accepting more input.
It services due deadlines immediately after a write.
Socket backpressure yields instead of spinning.
Use the same 90 kHz RTP timestamp for delivery and frame diagnostics.

The adaptive desktop consumes recent transport and browser feedback.
The three preferences change how much headroom the sender keeps.
AV1 starts at two thirds of the policy's H.264 rate and HEVC at four fifths.
The same feedback controller runs for each format. Automatic AV1 ceilings
use 30%, 40% and 60% of the mode budget for Stable, Balanced and Quality.
HEVC uses 50%, 60% and 80%. Round down to whole Mbps. A manual limit
overrides this automatic ceiling within the original display budget.
An explicit user cap further bounds the encoder target.
Neither action changes the selected display tuple.
Video payload, packet overhead, retransmissions and audio have different costs.
Measure receive rate separately from the encoder target.

## Input and sound

[ControlState](../../crates/sunrise-viewer/src/control_state.rs) owns each input transition.

| State | Allowed action |
| --- | --- |
| Idle | Request ordinary or administrator control |
| Requesting | Wait for the matching grant or cancel |
| Active | Send absolute pointer, keyboard and controller events |
| Locked | Send relative motion while pointer lock lasts |
| Paused | Hold intent without forwarding input |
| Resuming | Wait for acknowledgement and remember any new pause |

Focus loss takes precedence over closing settings.
A delayed resume can arrive after a second blur.
The viewer sends pause again without briefly reactivating devices.
The click that resumes control is consumed locally.
A full release discards the grant and pending input.
A browser keyboard lock is independent of pointer lock.

Local input checks the current foreground and desktop.
A privileged menu may still capture the mouse.
If the worker cannot dismiss it, use Esc locally.
The input process never accepts UAC secure desktop input.
The optional Xbox target uses an existing ViGEmBus installation.
The audio source is the Windows default playback endpoint.
WASAPI loopback supplies PCM over the companion channel.

## Recovery and measurements

The player distinguishes lost signaling, a failed peer and silent video.
After playback starts, automatic recovery allows at most two retries.
An explicit stop cancels pending recovery.
Recovered video must not silently restore a released input grant.
A same-tab pause may be resumed only within its original window.

Compare the probe, control channel and ICE round trips separately.
A frame probe includes waiting for a new picture.
Match host and browser observations using the frame's RTP timestamp.
Browser presentation callbacks are a software observation.
The [benchmark guide](benchmarks.md) describes repeatable comparisons.
