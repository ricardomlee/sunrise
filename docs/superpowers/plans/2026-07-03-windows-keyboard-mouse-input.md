# Windows Keyboard and Mouse Input Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Decode Moonlight keyboard and relative mouse packets and inject them into the Windows desktop with `SendInput`.

**Architecture:** `control.rs` decodes packed GameStream input into platform-neutral events. A new `input.rs` module owns the event model, subscriber worker, and Windows `SendInput` adapter so protocol parsing and platform side effects remain independently testable.

**Tech Stack:** Rust 2024, Tokio broadcast channels, `windows` crate 0.62, Win32 User32 `SendInput`, Cargo unit tests.

---

### Task 1: Define Input Events and Decode Complete Packets

**Files:**
- Create: `crates/sunrise-daemon/src/input.rs`
- Modify: `crates/sunrise-daemon/src/main.rs`
- Modify: `crates/sunrise-daemon/src/control.rs`

- [ ] **Step 1: Write failing event-decoding tests**

Add tests in `control.rs` that call the wished-for `parse_input_event()` API:

```rust
#[test]
fn parses_keyboard_input_event() {
    let packet = [
        0x00, 0x00, 0x00, 0x0a,
        0x03, 0x00, 0x00, 0x00,
        0x01,
        0x41, 0x00,
        0x03,
        0x00, 0x00,
    ];

    assert_eq!(
        parse_input_event(&packet).unwrap(),
        InputEvent::Keyboard {
            action: KeyAction::Down,
            key_code: 0x41,
            modifiers: 0x03,
            flags: 0x01,
        }
    );
}

#[test]
fn parses_negative_relative_mouse_motion() {
    let packet = [
        0x00, 0x00, 0x00, 0x08,
        0x07, 0x00, 0x00, 0x00,
        0xff, 0xfb,
        0x00, 0x09,
    ];

    assert_eq!(
        parse_input_event(&packet).unwrap(),
        InputEvent::MouseMoveRelative {
            delta_x: -5,
            delta_y: 9,
        }
    );
}
```

- [ ] **Step 2: Run focused tests and verify RED**

Run:

```powershell
cargo test -p sunrise-daemon parses_keyboard_input_event parses_negative_relative_mouse_motion
```

Expected: compilation fails because `InputEvent`, `KeyAction`, and `parse_input_event` do not exist.

- [ ] **Step 3: Add the event model**

Create `input.rs` with:

```rust
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum KeyAction {
    Down,
    Up,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ButtonAction {
    Down,
    Up,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MouseButton {
    Left,
    Middle,
    Right,
    X1,
    X2,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum InputEvent {
    Keyboard {
        action: KeyAction,
        key_code: u16,
        modifiers: u8,
        flags: u8,
    },
    MouseMoveRelative {
        delta_x: i16,
        delta_y: i16,
    },
    MouseButton {
        action: ButtonAction,
        button: MouseButton,
    },
}
```

Declare `mod input;` in `main.rs`.

- [ ] **Step 4: Implement strict packet decoding**

In `control.rs`, replace the header-only parser with:

```rust
fn parse_input_event(data: &[u8]) -> Result<input::InputEvent> {
    let header = parse_input_data_header(data)?;
    if header.message_size.checked_add(4) != Some(data.len()) {
        anyhow::bail!(
            "input payload size mismatch: declared {} plus header, got {}",
            header.message_size,
            data.len()
        );
    }

    match header.input_type {
        InputDataType::KeyDown | InputDataType::KeyUp => parse_keyboard_event(data, header.input_type),
        InputDataType::MouseMoveRel => parse_relative_mouse_event(data),
        InputDataType::MouseButtonDown | InputDataType::MouseButtonUp => {
            parse_mouse_button_event(data, header.input_type)
        }
        kind => anyhow::bail!("unsupported input packet type: {kind:?}"),
    }
}
```

Read keyboard fields from offsets 8 through 13, relative deltas from offsets 8 through 11,
and the mouse button byte from offset 8. Require exact packet lengths of 14, 12, and 9 bytes,
with declared sizes of 10, 8, and 5 respectively.

- [ ] **Step 5: Run focused tests and verify GREEN**

Run:

```powershell
cargo test -p sunrise-daemon parses_keyboard_input_event
cargo test -p sunrise-daemon parses_negative_relative_mouse_motion
```

Expected: both tests pass.

### Task 2: Validate Buttons and Malformed Packets

**Files:**
- Modify: `crates/sunrise-daemon/src/control.rs`

- [ ] **Step 1: Write failing button and validation tests**

Add table-driven tests for button IDs 1 through 5 and tests that reject:

```rust
#[test]
fn rejects_keyboard_packet_with_wrong_declared_size() {
    let packet = [
        0x00, 0x00, 0x00, 0x09,
        0x03, 0x00, 0x00, 0x00,
        0x00, 0x41, 0x00, 0x00, 0x00, 0x00,
    ];
    assert!(parse_input_event(&packet).is_err());
}

#[test]
fn rejects_unknown_mouse_button() {
    let packet = [
        0x00, 0x00, 0x00, 0x05,
        0x08, 0x00, 0x00, 0x00,
        0x06,
    ];
    assert!(parse_input_event(&packet).is_err());
}
```

- [ ] **Step 2: Run tests and verify RED**

Run:

```powershell
cargo test -p sunrise-daemon rejects_keyboard_packet_with_wrong_declared_size
cargo test -p sunrise-daemon rejects_unknown_mouse_button
```

Expected: at least one test fails because exact-size or button validation is incomplete.

- [ ] **Step 3: Implement button mapping and exact length checks**

Map button IDs:

```rust
match value {
    1 => MouseButton::Left,
    2 => MouseButton::Middle,
    3 => MouseButton::Right,
    4 => MouseButton::X1,
    5 => MouseButton::X2,
    _ => anyhow::bail!("unsupported mouse button {value}"),
}
```

Reject any supported packet whose length differs from its packed wire size.

- [ ] **Step 4: Run all control tests**

Run:

```powershell
cargo test -p sunrise-daemon control::tests
```

Expected: all control tests pass.

### Task 3: Publish Full Input Events

**Files:**
- Modify: `crates/sunrise-daemon/src/control.rs`
- Modify: `crates/sunrise-daemon/src/rtsp.rs`

- [ ] **Step 1: Write a failing control-event test**

Build a decrypted `INPUT_DATA` control payload containing a keyboard packet and assert:

```rust
assert_eq!(
    control_event_from_payload(&payload),
    Some(ControlEvent::Input(InputEvent::Keyboard {
        action: KeyAction::Down,
        key_code: 0x41,
        modifiers: 0,
        flags: 0,
    }))
);
```

- [ ] **Step 2: Run the test and verify RED**

Run:

```powershell
cargo test -p sunrise-daemon publishes_complete_keyboard_input_event
```

Expected: compilation fails because `ControlEvent::Input` is not defined.

- [ ] **Step 3: Replace header-only input events**

Change:

```rust
InputData(InputDataType)
```

to:

```rust
Input(input::InputEvent)
```

Use `parse_input_event(payload.body)` in `control_event_from_payload()`. Update diagnostic
logging to include the parsed event and update RTSP's non-video event tracing match.

- [ ] **Step 4: Run control and RTSP tests**

Run:

```powershell
cargo test -p sunrise-daemon control::tests
cargo test -p sunrise-daemon rtsp::tests
```

Expected: all tests pass.

### Task 4: Add the Input Worker and Test Sink

**Files:**
- Modify: `crates/sunrise-daemon/src/input.rs`
- Modify: `crates/sunrise-daemon/src/rtsp.rs`
- Modify: `crates/sunrise-daemon/src/main.rs`

- [ ] **Step 1: Write a failing worker forwarding test**

Define a test sink backed by `Arc<Mutex<Vec<InputEvent>>>`, publish one input event and one
non-input control event, close the channel, and assert only the input event reached the sink.

- [ ] **Step 2: Run the worker test and verify RED**

Run:

```powershell
cargo test -p sunrise-daemon input::tests::worker_forwards_only_input_events
```

Expected: compilation fails because `InputSink` and `run_input_worker` do not exist.

- [ ] **Step 3: Implement the sink abstraction and worker**

Add:

```rust
pub(crate) trait InputSink: Send + Sync + 'static {
    fn inject(&self, event: InputEvent) -> anyhow::Result<()>;
}

pub(crate) async fn run_input_worker<S: InputSink>(
    mut events: broadcast::Receiver<ControlEvent>,
    sink: S,
) {
    loop {
        match events.recv().await {
            Ok(ControlEvent::Input(event)) => {
                if let Err(err) = sink.inject(event) {
                    warn!(error = %err, ?event, "failed to inject Moonlight input");
                }
            }
            Ok(_) => {}
            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                warn!(skipped, "Moonlight input worker lagged");
            }
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
}
```

Expose `RtspState::subscribe_control_events()` and spawn the worker before starting the HTTP,
HTTPS, and RTSP futures.

- [ ] **Step 4: Run the worker test and verify GREEN**

Run:

```powershell
cargo test -p sunrise-daemon input::tests::worker_forwards_only_input_events
```

Expected: the test passes.

### Task 5: Build Windows `INPUT` Values and Call `SendInput`

**Files:**
- Modify: `crates/sunrise-daemon/Cargo.toml`
- Modify: `crates/sunrise-daemon/src/input.rs`

- [ ] **Step 1: Write failing Windows mapping tests**

Under `#[cfg(all(test, target_os = "windows", feature = "input-windows"))]`, verify:

```rust
let input = windows_input(InputEvent::MouseMoveRelative {
    delta_x: -12,
    delta_y: 7,
})
.unwrap();

assert_eq!(input.r#type, INPUT_MOUSE);
let mouse = unsafe { input.Anonymous.mi };
assert_eq!(mouse.dx, -12);
assert_eq!(mouse.dy, 7);
assert!(mouse.dwFlags.contains(MOUSEEVENTF_MOVE));
```

Add equivalent tests for key down, key up, and all five button mappings.

- [ ] **Step 2: Run Windows mapping tests and verify RED**

Run:

```powershell
cargo test -p sunrise-daemon --features input-windows input::tests
```

Expected: compilation fails because the feature and `windows_input()` do not exist.

- [ ] **Step 3: Enable the Windows API surface**

In `Cargo.toml`, add `input-windows` to defaults and add
`Win32_UI_Input_KeyboardAndMouse` to the existing `windows` dependency features:

```toml
[features]
default = ["input-windows"]
input-windows = ["dep:windows"]
```

- [ ] **Step 4: Implement Windows mapping and injection**

Build one `INPUT` with `KEYBDINPUT` or `MOUSEINPUT`. Use `KEYEVENTF_KEYUP` for key release,
`MOUSEEVENTF_MOVE` for relative motion, and the matching button flags. Use `XBUTTON1` or
`XBUTTON2` in `mouseData` for X buttons.

Call:

```rust
let sent = unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
if sent != 1 {
    anyhow::bail!("SendInput inserted {sent} of 1 requested events");
}
```

- [ ] **Step 5: Run Windows mapping tests and verify GREEN**

Run:

```powershell
cargo test -p sunrise-daemon input::tests
```

Expected: all input tests pass without injecting real input.

### Task 6: Documentation and End-to-End Verification

**Files:**
- Modify: `README.md`

- [ ] **Step 1: Update current limitations**

Document that keyboard, relative mouse motion, and five mouse buttons are injected on Windows,
while absolute motion, scrolling, text, touch, pen, controllers, and required outbound control
messages remain outside the current implementation.

- [ ] **Step 2: Run formatting and full tests**

Run:

```powershell
cargo fmt --all -- --check
cargo test --workspace --target-dir target\rebuild-test
cargo build -p sunrise-daemon --target-dir target\rebuild-input
```

Expected: formatting succeeds, all non-ignored tests pass, and the default Windows daemon builds.

- [ ] **Step 3: Run real Moonlight video regression**

Run:

```powershell
powershell.exe -ExecutionPolicy Bypass -File .\scripts\moonlight-smoke.ps1 `
  -ResetConfig `
  -SkipBuild `
  -DaemonPath target\rebuild-input\debug\sunrise-daemon.exe `
  -VideoSource qsv `
  -CaptureBackend wgc `
  -RunStream `
  -StreamSeconds 35 `
  -VideoStabilitySeconds 8
```

Expected: pairing completes, Desktop is listed, Moonlight reaches video decode, and the stream
remains stable for eight seconds.

- [ ] **Step 4: Commit and push**

Run:

```powershell
git add crates/sunrise-daemon/Cargo.toml crates/sunrise-daemon/src/control.rs crates/sunrise-daemon/src/input.rs crates/sunrise-daemon/src/main.rs crates/sunrise-daemon/src/rtsp.rs README.md docs/superpowers
git commit -m "Add Windows keyboard and mouse input"
git push origin main
```

