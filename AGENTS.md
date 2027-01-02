# Sunrise agent guide

Read the [runbook](docs/agent-runbook.md), [README](README.md) and the module being changed first.

## Product boundaries

- Use Rust 2024 and the workspace dependency graph. Keep Windows driver callbacks in the existing C++ adapter.
- Keep the implementation clean-room. Never copy Sunshine GPL code.
- Default members are `sunrise-types`, `sunrise-media-engine`, `sunrise-viewer` and `sunrise-web`.
- Shared types live in `sunrise-types`. Both hosts use the media engine for Windows capture and sound.
- The Web host embeds the Wasm player. Its CLI, routing and runtime live in `cli.rs`, `app.rs` and `lib.rs`.
- `sunrise-bench` is an unpublished loopback harness. Keep synthetic sources and trace injection behind the opt-in `bench` feature.
- The [GameStream daemon](docs/internals/gamestream-experiment.md), config and protocol crates are separate compatibility work.

## Verification

Run from the repository root using native PowerShell on Windows.

```powershell
cargo test --workspace --locked
cargo check --locked -p sunrise-viewer --target wasm32-unknown-unknown
cargo clippy --workspace --all-targets --locked -- -D warnings
```

Build the [test harness](docs/internals/benchmarks.md) with `.\scripts\build-web.ps1 -Benchmark`.
Use `.\scripts\build-web.ps1 -DesktopRelease` to check the host without lab features.
Build the Windows package only from the product targets.
See the [architecture](docs/internals/architecture.md) and [release checks](docs/internals/releasing.md).

Keep local profiles, credentials, logs, captures and generated artifacts out of version control.
Write temporary test files under `target/`.
Respect the operator's authorization for driver, session, security and deployment changes.
