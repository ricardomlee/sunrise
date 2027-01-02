# Contributor runbook

[Repository](../README.en.md) · [Architecture](internals/architecture.md) · [Benchmarks](internals/benchmarks.md) · [Releases](internals/releasing.md)

## Locate the change

| Area | Files |
| --- | --- |
| Display modes, access units, common timing | `crates/sunrise-types` |
| NVENC, D3D11, WASAPI and driver bridge | `crates/sunrise-media-engine` |
| IddCx callbacks and INF | `drivers/sunrise-vdd` |
| Process selection and serving | `crates/sunrise-web/src/{cli,lib,app}.rs` |
| WebRTC and feedback | `stream.rs`, `stream_rate.rs`, `network.rs` |
| Worker checks and display leases | `vdd/`, `controls/` |
| Viewer controls | `crates/sunrise-viewer/src/{control_state,companion,controls}.rs` |
| Playback measurements | Viewer `performance.rs`, `render.rs` and host `performance.rs` |
| Synthetic tests | `crates/sunrise-bench` and `scripts/web-*.py` |

The default set contains types, media engine, viewer and web.
The host depends on the media library. The host, library and viewer share `sunrise-types`.
Only the harness opts the Web host into benchmark workloads.
Build the player for Wasm separately, even after a native workspace test.
Keep protocol changes paired across the host, viewer and worker.
Avoid cross-crate file includes and unbounded work in media callbacks.

## Local checks

```powershell
cargo fmt --all -- --check
cargo test --workspace --locked
cargo test --workspace --locked --features sunrise-web/desktop-release
cargo check -p sunrise-viewer --target wasm32-unknown-unknown --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
```

The workspace can unify lab features. Verify the actual shipping targets separately.

```powershell
cargo check -p sunrise-media-engine --features driver-allocator --locked
.\scripts\build-web.ps1 -DesktopRelease
.\target\release\sunrise-web.exe --version
```

Use the pinned wasm-bindgen CLI in the [build guide](internals/benchmarks.md).
Do not change the installed driver to test a source-only refactor.

## Performance changes

Build the embedded player and the three local test binaries together.

```powershell
.\scripts\build-web.ps1 -Benchmark
python -B scripts/web-latency.py --chrome $chrome --vdd --fps 120 --rtc-playout immediate --seconds 6
```

Set `$chrome` to the browser executable and install Playwright in a test environment first.
Use a fresh trace folder and a fixed workload.
Compare capture, encode, sender, decode and presentation on matching timestamps.
Keep the diagnostic harness separate from the launcher.
Only a real display test covers IddCx acquisition.
Only a real network test covers that route's congestion and loss.

## Compatibility experiment

`sunrise-daemon` uses its own pairing, RTSP, audio and input protocols.
For changes there, run `cargo test -p sunrise-daemon --locked` and the affected smoke or inspect command in the [compatibility guide](internals/gamestream-experiment.md).
The browser package has no dependency on this binary.

## Before delivery

Check static assets and links in both languages.
Keep the three [packaged](windows-package.md) documents at their original paths.
Inspect manifests and the signing input list before creating a release.
No locally generated key, certificate, token, trace, game clip or config belongs in a public artifact.
