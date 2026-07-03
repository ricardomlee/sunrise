# Windows Keyboard and Mouse Input Design

## Goal

Add the first usable host input path for Moonlight sessions on Windows:

- keyboard key down and key up
- relative mouse movement
- left, middle, right, X1, and X2 mouse button down and up

Absolute mouse movement, scrolling, text input, touch, pen, and controllers remain outside this milestone.

## Protocol Boundary

`control.rs` remains responsible for decrypting GameStream control packets and decoding
the packed Moonlight input wire format. It converts supported packets into a platform-neutral
`InputEvent`:

```rust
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

The parser validates the big-endian packet length, little-endian packet type, and exact
minimum size for each supported packet before reading fields. Keyboard virtual-key codes
are little-endian, while relative mouse deltas are big-endian. The wire length excludes
the four-byte length field itself, so a packet is valid when `declared_size + 4` equals
the received byte count. Unsupported input types continue to be classified and logged
without being injected.

## Input Dispatch

`ControlEvent::InputData(InputDataType)` becomes `ControlEvent::Input(InputEvent)` for
supported input packets. `ControlCryptoState` continues to own the broadcast channel, so
the video sender and the input worker can subscribe independently.

The RTSP video subscriber ignores input events. A new input worker subscribes once during
daemon startup and forwards only `ControlEvent::Input` values to an `InputSink`.

## Windows Backend

`input.rs` defines the platform-neutral event types, the `InputSink` trait, and the worker.
The Windows implementation uses `windows::Win32::UI::Input::KeyboardAndMouse::SendInput`.

Keyboard packets use the Moonlight-provided Win32 virtual-key code. Key-up events add
`KEYEVENTF_KEYUP`. Relative mouse movement uses `MOUSEEVENTF_MOVE`. Mouse buttons map to
the corresponding left, middle, right, X1, and X2 flags and data values.

The first milestone does not synthesize modifier transitions. The `modifiers` field is
preserved in `InputEvent` for diagnostics and later reconciliation, while Moonlight's
individual modifier key packets remain responsible for changing Windows modifier state.

`SendInput` returning fewer events than requested is reported as an error. The worker logs
the error and continues receiving later input so one rejected event cannot terminate the
stream.

## Feature Shape

Add an `input-windows` Cargo feature and include it in the default feature set. It enables
the existing optional `windows` dependency with the Win32 keyboard and mouse API surface.
Non-Windows builds use a logging sink and retain parser coverage without linking User32.

## Testing

Pure unit tests cover:

- keyboard packet field decoding and endianness
- relative mouse movement decoding, including negative deltas
- all supported mouse button mappings
- rejection of truncated and inconsistent packet sizes
- conversion from decrypted control payload to full `ControlEvent::Input`
- worker forwarding with an in-memory sink
- Windows `INPUT` construction without calling `SendInput`

Verification commands:

```powershell
cargo test -p sunrise-daemon
cargo test --workspace
cargo build -p sunrise-daemon
powershell.exe -ExecutionPolicy Bypass -File .\scripts\moonlight-smoke.ps1 `
  -ResetConfig `
  -SkipBuild `
  -BuildTargetDir target\rebuild-capture `
  -VideoSource qsv `
  -CaptureBackend wgc `
  -RunStream `
  -StreamSeconds 35 `
  -VideoStabilitySeconds 8
```

The Moonlight regression confirms that adding the input subscriber does not consume or
interfere with video control events.

