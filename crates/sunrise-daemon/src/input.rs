use tokio::sync::broadcast;
use tracing::warn;

use crate::control::ControlEvent;

#[cfg(all(target_os = "windows", feature = "input-windows"))]
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_XDOWN,
    MOUSEEVENTF_XUP, MOUSEINPUT, SendInput, VIRTUAL_KEY,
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
