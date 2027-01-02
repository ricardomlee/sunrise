# sunrise agent guide

Sunrise is a Windows-first Rust 2024 game streaming host with a Rust/WebAssembly browser player. The main product uses Sunrise VDD, NVENC and WebRTC. The Moonlight/GameStream daemon is a separate compatibility experiment.

Before changing code, read:

1. `docs/agent-runbook.md`
2. `README.md`
3. The module you are about to edit

Core rules:

- Keep the implementation clean-room. Do not copy Sunshine GPL code.
- Prefer small protocol, capture, encoder, packetizer, and input modules with focused tests.
- Keep generated artifacts under `target/`; do not commit smoke logs, dumps, H.264 files, BMPs, or local configs.
- Use Rust 2024 and the existing workspace/crate layout.
- Prefer PowerShell commands on Windows native unless the task explicitly targets WSL.
- Use the existing smoke and inspect commands before asking a human to manually test Moonlight.

Fast confidence path:

```powershell
cargo test --workspace
```

The browser host build and playback checks are in [the Web guide](docs/web.md#repeatable-tests).

## Optional GameStream compatibility daemon

Local compatibility check:

```powershell
.\scripts\agent-check.ps1
```

Real Moonlight stream check, when Moonlight is installed:

```powershell
.\scripts\agent-check.ps1 -MoonlightSmoke
```

QSV live capture check:

```powershell
.\scripts\agent-check.ps1 -CaptureWindows -MoonlightSmoke -VideoSource qsv -CaptureBackend wgc
```

Useful diagnostics:

```powershell
cargo run -p sunrise-daemon -- h264-inspect --input target\moonlight-smoke\qsv-preflight.h264 --require-idr --require-parameter-sets
cargo run -p sunrise-daemon -- video-rtp-inspect --dump-dir target\moonlight-smoke\video-rtp-dump --require-complete-frame
cargo run -p sunrise-daemon -- control-replay --dump-dir target\moonlight-smoke\control-dump --require-input
```

Common boundaries:

- Discovery/pairing/app list: HTTP/HTTPS, config, identity, pairing, protocol XML.
- Launch/RTSP: HTTPS `/launch`, RTSP request parsing, stream setup.
- Video: capture source, encoder, H.264 Annex B framing, RTP packetizer.
- Audio: WASAPI/Opus packet source, encrypted audio RTP.
- Control/input: ENet, AES-GCM control decrypt, input parser, Windows `SendInput`.

If a stream fails, do not guess from "black screen" alone. Use the inspect tools to identify the failing boundary.
