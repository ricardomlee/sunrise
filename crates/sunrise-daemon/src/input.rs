use tokio::sync::broadcast;
use tracing::warn;

use crate::control::ControlEvent;

const MAX_ABSOLUTE_MOUSE_MOVES_PER_INJECTION: usize = 4;

#[cfg(all(target_os = "windows", feature = "input-windows"))]
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, SendInput,
    VIRTUAL_KEY,
};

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
    MouseMoveAbsolute {
        x: i16,
        y: i16,
        width: i16,
        height: i16,
    },
    MouseButton {
        action: ButtonAction,
        button: MouseButton,
    },
}

pub(crate) trait InputSink: Send + Sync + 'static {
    fn inject(&self, event: InputEvent) -> anyhow::Result<()>;
}

pub(crate) async fn run_input_worker<S: InputSink>(
    mut events: broadcast::Receiver<ControlEvent>,
    sink: S,
) {
    let mut injected_events = 0_u64;
    loop {
        match events.recv().await {
            Ok(ControlEvent::Input(event)) => {
                match inject_coalesced_input(&mut events, &sink, event) {
                    Ok(count) => {
                        injected_events = injected_events.saturating_add(count);
                        if injected_events % 120 == 0 {
                            tracing::debug!(injected_events, "Moonlight input events injected");
                        }
                    }
                    Err(err) => {
                        warn!(error = %err, ?event, "failed to inject Moonlight input");
                    }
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

fn inject_coalesced_input<S: InputSink>(
    events: &mut broadcast::Receiver<ControlEvent>,
    sink: &S,
    mut pending: InputEvent,
) -> anyhow::Result<u64> {
    let mut injected = 0_u64;
    loop {
        match pending {
            InputEvent::MouseMoveRelative { delta_x, delta_y } => {
                sink.inject(InputEvent::MouseMoveRelative { delta_x, delta_y })?;
                return Ok(injected + 1);
            }
            InputEvent::MouseMoveAbsolute { .. } => {
                let mut latest = pending;
                let mut merged = 1_usize;
                loop {
                    if merged >= MAX_ABSOLUTE_MOUSE_MOVES_PER_INJECTION {
                        sink.inject(latest)?;
                        return Ok(injected + 1);
                    }
                    match events.try_recv() {
                        Ok(ControlEvent::Input(next @ InputEvent::MouseMoveAbsolute { .. })) => {
                            latest = next;
                            merged += 1;
                        }
                        Ok(ControlEvent::Input(next)) => {
                            sink.inject(latest)?;
                            injected += 1;
                            pending = next;
                            break;
                        }
                        Ok(_) => {}
                        Err(broadcast::error::TryRecvError::Empty) => {
                            sink.inject(latest)?;
                            return Ok(injected + 1);
                        }
                        Err(broadcast::error::TryRecvError::Lagged(skipped)) => {
                            warn!(
                                skipped,
                                "Moonlight input worker lagged while coalescing mouse"
                            );
                            sink.inject(latest)?;
                            return Ok(injected + 1);
                        }
                        Err(broadcast::error::TryRecvError::Closed) => {
                            sink.inject(latest)?;
                            return Ok(injected + 1);
                        }
                    }
                }
            }
            event => {
                sink.inject(event)?;
                return Ok(injected + 1);
            }
        }
    }
}

#[cfg(all(target_os = "windows", feature = "input-windows"))]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct WindowsInputSink;

#[cfg(all(target_os = "windows", feature = "input-windows"))]
impl InputSink for WindowsInputSink {
    fn inject(&self, event: InputEvent) -> anyhow::Result<()> {
        let input = windows_input(event)?;
        let sent = unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) };
        if sent != 1 {
            anyhow::bail!("SendInput inserted {sent} of 1 requested events");
        }
        Ok(())
    }
}

#[cfg(all(target_os = "windows", feature = "input-windows"))]
fn windows_input(event: InputEvent) -> anyhow::Result<INPUT> {
    match event {
        InputEvent::Keyboard {
            action, key_code, ..
        } => {
            let flags = match action {
                KeyAction::Down => KEYBD_EVENT_FLAGS::default(),
                KeyAction::Up => KEYEVENTF_KEYUP,
            };
            Ok(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(key_code),
                        dwFlags: flags,
                        ..Default::default()
                    },
                },
            })
        }
        InputEvent::MouseMoveRelative { delta_x, delta_y } => Ok(INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: i32::from(delta_x),
                    dy: i32::from(delta_y),
                    dwFlags: MOUSEEVENTF_MOVE,
                    ..Default::default()
                },
            },
        }),
        InputEvent::MouseMoveAbsolute {
            x,
            y,
            width,
            height,
        } => {
            let dx = normalize_absolute_mouse_axis(x, width);
            let dy = normalize_absolute_mouse_axis(y, height);
            Ok(INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx,
                        dy,
                        dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                        ..Default::default()
                    },
                },
            })
        }
        InputEvent::MouseButton { action, button } => {
            let (flags, mouse_data) = match (button, action) {
                (MouseButton::Left, ButtonAction::Down) => (MOUSEEVENTF_LEFTDOWN, 0),
                (MouseButton::Left, ButtonAction::Up) => (MOUSEEVENTF_LEFTUP, 0),
                (MouseButton::Middle, ButtonAction::Down) => (MOUSEEVENTF_MIDDLEDOWN, 0),
                (MouseButton::Middle, ButtonAction::Up) => (MOUSEEVENTF_MIDDLEUP, 0),
                (MouseButton::Right, ButtonAction::Down) => (MOUSEEVENTF_RIGHTDOWN, 0),
                (MouseButton::Right, ButtonAction::Up) => (MOUSEEVENTF_RIGHTUP, 0),
                (MouseButton::X1, ButtonAction::Down) => (MOUSEEVENTF_XDOWN, 1),
                (MouseButton::X1, ButtonAction::Up) => (MOUSEEVENTF_XUP, 1),
                (MouseButton::X2, ButtonAction::Down) => (MOUSEEVENTF_XDOWN, 2),
                (MouseButton::X2, ButtonAction::Up) => (MOUSEEVENTF_XUP, 2),
            };
            Ok(INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        mouseData: mouse_data,
                        dwFlags: flags,
                        ..Default::default()
                    },
                },
            })
        }
    }
}

#[cfg(all(target_os = "windows", feature = "input-windows"))]
fn normalize_absolute_mouse_axis(position: i16, maximum: i16) -> i32 {
    let maximum = i32::from(maximum).max(1);
    let position = i32::from(position).clamp(0, maximum);
    position * 65_535 / maximum
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[derive(Clone, Default)]
    struct RecordingSink {
        events: Arc<Mutex<Vec<InputEvent>>>,
    }

    impl InputSink for RecordingSink {
        fn inject(&self, event: InputEvent) -> anyhow::Result<()> {
            self.events.lock().unwrap().push(event);
            Ok(())
        }
    }

    #[tokio::test]
    async fn worker_forwards_only_input_events() {
        let (tx, rx) = broadcast::channel(8);
        let sink = RecordingSink::default();
        let recorded = Arc::clone(&sink.events);
        let input = InputEvent::MouseMoveRelative {
            delta_x: 4,
            delta_y: -3,
        };

        tx.send(ControlEvent::StartA).unwrap();
        tx.send(ControlEvent::Input(input)).unwrap();
        drop(tx);

        run_input_worker(rx, sink).await;

        assert_eq!(*recorded.lock().unwrap(), vec![input]);
    }

    #[tokio::test]
    async fn worker_injects_relative_mouse_moves_before_click() {
        let (tx, rx) = broadcast::channel(8);
        let sink = RecordingSink::default();
        let recorded = Arc::clone(&sink.events);

        tx.send(ControlEvent::Input(InputEvent::MouseMoveRelative {
            delta_x: 4,
            delta_y: -3,
        }))
        .unwrap();
        tx.send(ControlEvent::Input(InputEvent::MouseMoveRelative {
            delta_x: 6,
            delta_y: 5,
        }))
        .unwrap();
        tx.send(ControlEvent::Input(InputEvent::MouseButton {
            action: ButtonAction::Down,
            button: MouseButton::Left,
        }))
        .unwrap();
        drop(tx);

        run_input_worker(rx, sink).await;

        assert_eq!(
            *recorded.lock().unwrap(),
            vec![
                InputEvent::MouseMoveRelative {
                    delta_x: 4,
                    delta_y: -3,
                },
                InputEvent::MouseMoveRelative {
                    delta_x: 6,
                    delta_y: 5,
                },
                InputEvent::MouseButton {
                    action: ButtonAction::Down,
                    button: MouseButton::Left,
                },
            ]
        );
    }

    #[tokio::test]
    async fn worker_coalesces_absolute_mouse_moves_to_latest_position() {
        let (tx, rx) = broadcast::channel(8);
        let sink = RecordingSink::default();
        let recorded = Arc::clone(&sink.events);

        tx.send(ControlEvent::Input(InputEvent::MouseMoveAbsolute {
            x: 100,
            y: 200,
            width: 1279,
            height: 719,
        }))
        .unwrap();
        tx.send(ControlEvent::Input(InputEvent::MouseMoveAbsolute {
            x: 300,
            y: 400,
            width: 1279,
            height: 719,
        }))
        .unwrap();
        drop(tx);

        run_input_worker(rx, sink).await;

        assert_eq!(
            *recorded.lock().unwrap(),
            vec![InputEvent::MouseMoveAbsolute {
                x: 300,
                y: 400,
                width: 1279,
                height: 719,
            }]
        );
    }

    #[cfg(all(target_os = "windows", feature = "input-windows"))]
    #[test]
    fn builds_relative_mouse_windows_input() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{INPUT_MOUSE, MOUSEEVENTF_MOVE};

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
    }

    #[cfg(all(target_os = "windows", feature = "input-windows"))]
    #[test]
    fn builds_absolute_mouse_windows_input() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            INPUT_MOUSE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_MOVE, MOUSEEVENTF_VIRTUALDESK,
        };

        let input = windows_input(InputEvent::MouseMoveAbsolute {
            x: 1279,
            y: 719,
            width: 1279,
            height: 719,
        })
        .unwrap();

        assert_eq!(input.r#type, INPUT_MOUSE);
        let mouse = unsafe { input.Anonymous.mi };
        assert_eq!(mouse.dx, 65_535);
        assert_eq!(mouse.dy, 65_535);
        assert!(mouse.dwFlags.contains(MOUSEEVENTF_MOVE));
        assert!(mouse.dwFlags.contains(MOUSEEVENTF_ABSOLUTE));
        assert!(mouse.dwFlags.contains(MOUSEEVENTF_VIRTUALDESK));
    }

    #[cfg(all(target_os = "windows", feature = "input-windows"))]
    #[test]
    fn builds_keyboard_windows_inputs() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{INPUT_KEYBOARD, KEYEVENTF_KEYUP};

        let down = windows_input(InputEvent::Keyboard {
            action: KeyAction::Down,
            key_code: 0x41,
            modifiers: 0,
            flags: 0,
        })
        .unwrap();
        let up = windows_input(InputEvent::Keyboard {
            action: KeyAction::Up,
            key_code: 0x41,
            modifiers: 0,
            flags: 0,
        })
        .unwrap();

        assert_eq!(down.r#type, INPUT_KEYBOARD);
        assert_eq!(unsafe { down.Anonymous.ki }.wVk.0, 0x41);
        assert!(
            !unsafe { down.Anonymous.ki }
                .dwFlags
                .contains(KEYEVENTF_KEYUP)
        );
        assert!(unsafe { up.Anonymous.ki }.dwFlags.contains(KEYEVENTF_KEYUP));
    }

    #[cfg(all(target_os = "windows", feature = "input-windows"))]
    #[test]
    fn builds_mouse_button_windows_inputs() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
            MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP,
        };

        let cases = [
            (
                MouseButton::Left,
                MOUSEEVENTF_LEFTDOWN,
                MOUSEEVENTF_LEFTUP,
                0,
            ),
            (
                MouseButton::Middle,
                MOUSEEVENTF_MIDDLEDOWN,
                MOUSEEVENTF_MIDDLEUP,
                0,
            ),
            (
                MouseButton::Right,
                MOUSEEVENTF_RIGHTDOWN,
                MOUSEEVENTF_RIGHTUP,
                0,
            ),
            (MouseButton::X1, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 1),
            (MouseButton::X2, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 2),
        ];

        for (button, down_flag, up_flag, mouse_data) in cases {
            for (action, expected_flag) in
                [(ButtonAction::Down, down_flag), (ButtonAction::Up, up_flag)]
            {
                let input = windows_input(InputEvent::MouseButton { action, button }).unwrap();
                let mouse = unsafe { input.Anonymous.mi };

                assert!(mouse.dwFlags.contains(expected_flag));
                assert_eq!(mouse.mouseData, mouse_data);
            }
        }
    }
}
