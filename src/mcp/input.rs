//! Cross-platform input simulation using `enigo`.
//!
//! Wraps `enigo` in a dedicated thread since `Enigo` is `!Send`.
//! The MCP server sends commands via a channel, and the input thread
//! executes them on the OS thread that owns the `Enigo` instance.

use std::sync::mpsc;
use std::thread;

use enigo::{Axis, Button, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings};

/// Commands sent to the input thread.
enum InputCommand {
    MoveTo { x: i32, y: i32 },
    Click { x: i32, y: i32 },
    MouseDown,
    MouseUp,
    TypeText { text: String },
    PressKey { key: String },
    Scroll { dx: i32, dy: i32 },
    Shutdown,
}

/// Response from the input thread.
enum InputResponse {
    Ok,
    Err(String),
}

/// Errors from input simulation.
#[derive(Debug)]
pub struct InputError(pub String);

impl std::fmt::Display for InputError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "input error: {}", self.0)
    }
}

impl std::error::Error for InputError {}

/// Handle to the input simulation thread.
///
/// All input methods send a command to the dedicated thread and wait
/// for a response. This is necessary because `Enigo` is `!Send`.
///
/// Uses `Mutex<mpsc::Receiver>` to satisfy `Sync` (required by `ServerHandler`).
pub struct InputDriver {
    cmd_tx: mpsc::Sender<InputCommand>,
    resp_rx: std::sync::Mutex<mpsc::Receiver<InputResponse>>,
    _thread: thread::JoinHandle<()>,
}

// SAFETY: InputDriver is safe to share across threads because all access
// to resp_rx is guarded by a Mutex, and cmd_tx is already Send+Sync.
unsafe impl Sync for InputDriver {}

impl InputDriver {
    /// Creates a new input driver, spawning the background thread.
    pub fn new() -> Result<Self, InputError> {
        let (cmd_tx, cmd_rx) = mpsc::channel::<InputCommand>();
        let (resp_tx, resp_rx) = mpsc::channel::<InputResponse>();

        let handle = thread::Builder::new()
            .name("lumina-mcp-input".into())
            .spawn(move || {
                input_thread_loop(cmd_rx, resp_tx);
            })
            .map_err(|e| InputError(format!("failed to spawn input thread: {e}")))?;

        Ok(Self {
            cmd_tx,
            resp_rx: std::sync::Mutex::new(resp_rx),
            _thread: handle,
        })
    }

    /// Moves the mouse cursor to the given screen coordinates.
    pub fn move_to(&self, x: i32, y: i32) -> Result<(), InputError> {
        self.send(InputCommand::MoveTo { x, y })
    }

    /// Moves the mouse to (x, y) and clicks.
    pub fn click(&self, x: i32, y: i32) -> Result<(), InputError> {
        self.send(InputCommand::Click { x, y })
    }

    /// Presses the left mouse button down.
    pub fn mouse_down(&self) -> Result<(), InputError> {
        self.send(InputCommand::MouseDown)
    }

    /// Releases the left mouse button.
    pub fn mouse_up(&self) -> Result<(), InputError> {
        self.send(InputCommand::MouseUp)
    }

    /// Types a text string.
    pub fn type_text(&self, text: &str) -> Result<(), InputError> {
        self.send(InputCommand::TypeText {
            text: text.to_string(),
        })
    }

    /// Sends a key press (e.g., "enter", "tab", "escape", "a").
    pub fn press_key(&self, key: &str) -> Result<(), InputError> {
        self.send(InputCommand::PressKey {
            key: key.to_string(),
        })
    }

    /// Scrolls by the given amounts.
    pub fn scroll(&self, dx: i32, dy: i32) -> Result<(), InputError> {
        self.send(InputCommand::Scroll { dx, dy })
    }

    fn send(&self, cmd: InputCommand) -> Result<(), InputError> {
        self.cmd_tx
            .send(cmd)
            .map_err(|_| InputError("input thread disconnected".into()))?;
        let rx = self
            .resp_rx
            .lock()
            .map_err(|_| InputError("response mutex poisoned".into()))?;
        match rx.recv() {
            Ok(InputResponse::Ok) => Ok(()),
            Ok(InputResponse::Err(msg)) => Err(InputError(msg)),
            Err(_) => Err(InputError("input thread disconnected".into())),
        }
    }
}

impl Drop for InputDriver {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(InputCommand::Shutdown);
    }
}

fn input_thread_loop(cmd_rx: mpsc::Receiver<InputCommand>, resp_tx: mpsc::Sender<InputResponse>) {
    let mut enigo = match Enigo::new(&Settings::default()) {
        Ok(e) => e,
        Err(e) => {
            // Can't create Enigo — respond with error to every command
            while let Ok(_cmd) = cmd_rx.recv() {
                let _ = resp_tx.send(InputResponse::Err(format!(
                    "Failed to initialize input: {e}"
                )));
            }
            return;
        }
    };

    while let Ok(cmd) = cmd_rx.recv() {
        let result = match cmd {
            InputCommand::MoveTo { x, y } => match enigo.move_mouse(x, y, Coordinate::Abs) {
                Ok(()) => InputResponse::Ok,
                Err(e) => InputResponse::Err(format!("move_mouse failed: {e}")),
            },
            InputCommand::Click { x, y } => {
                let r1 = enigo.move_mouse(x, y, Coordinate::Abs);
                if let Err(e) = r1 {
                    InputResponse::Err(format!("move_mouse failed: {e}"))
                } else {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    match enigo.button(Button::Left, Direction::Click) {
                        Ok(()) => InputResponse::Ok,
                        Err(e) => InputResponse::Err(format!("click failed: {e}")),
                    }
                }
            }
            InputCommand::MouseDown => match enigo.button(Button::Left, Direction::Press) {
                Ok(()) => InputResponse::Ok,
                Err(e) => InputResponse::Err(format!("mouse_down failed: {e}")),
            },
            InputCommand::MouseUp => match enigo.button(Button::Left, Direction::Release) {
                Ok(()) => InputResponse::Ok,
                Err(e) => InputResponse::Err(format!("mouse_up failed: {e}")),
            },
            InputCommand::TypeText { text } => match enigo.text(&text) {
                Ok(()) => InputResponse::Ok,
                Err(e) => InputResponse::Err(format!("text failed: {e}")),
            },
            InputCommand::PressKey { key } => match parse_key(&key) {
                Some(k) => match enigo.key(k, Direction::Click) {
                    Ok(()) => InputResponse::Ok,
                    Err(e) => InputResponse::Err(format!("key failed: {e}")),
                },
                None => InputResponse::Err(format!("unrecognized key: {key}")),
            },
            InputCommand::Scroll { dx, dy } => {
                let mut err = None;
                if dy != 0
                    && let Err(e) = enigo.scroll(dy, Axis::Vertical)
                {
                    err = Some(format!("scroll_y failed: {e}"));
                }
                if err.is_none()
                    && dx != 0
                    && let Err(e) = enigo.scroll(dx, Axis::Horizontal)
                {
                    err = Some(format!("scroll_x failed: {e}"));
                }
                match err {
                    Some(e) => InputResponse::Err(e),
                    None => InputResponse::Ok,
                }
            }
            InputCommand::Shutdown => break,
        };
        let _ = resp_tx.send(result);
    }
}

/// Maps a key name string to an `enigo::Key`.
fn parse_key(name: &str) -> Option<Key> {
    match name.to_lowercase().as_str() {
        "enter" | "return" => Some(Key::Return),
        "tab" => Some(Key::Tab),
        "escape" | "esc" => Some(Key::Escape),
        "backspace" => Some(Key::Backspace),
        "space" => Some(Key::Space),
        "up" => Some(Key::UpArrow),
        "down" => Some(Key::DownArrow),
        "left" => Some(Key::LeftArrow),
        "right" => Some(Key::RightArrow),
        "home" => Some(Key::Home),
        "end" => Some(Key::End),
        "pageup" => Some(Key::PageUp),
        "pagedown" => Some(Key::PageDown),
        "f1" => Some(Key::F1),
        "f2" => Some(Key::F2),
        "f3" => Some(Key::F3),
        "f4" => Some(Key::F4),
        "f5" => Some(Key::F5),
        "f6" => Some(Key::F6),
        "f7" => Some(Key::F7),
        "f8" => Some(Key::F8),
        "f9" => Some(Key::F9),
        "f10" => Some(Key::F10),
        "f11" => Some(Key::F11),
        "f12" => Some(Key::F12),
        "shift" => Some(Key::Shift),
        "control" | "ctrl" => Some(Key::Control),
        "alt" | "option" => Some(Key::Alt),
        "meta" | "command" | "cmd" | "super" => Some(Key::Meta),
        "capslock" => Some(Key::CapsLock),
        "delete" => Some(Key::Backspace),
        s if s.len() == 1 => {
            let ch = s.chars().next().unwrap();
            Some(Key::Unicode(ch))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_key_common_names() {
        assert!(matches!(parse_key("enter"), Some(Key::Return)));
        assert!(matches!(parse_key("Return"), Some(Key::Return)));
        assert!(matches!(parse_key("tab"), Some(Key::Tab)));
        assert!(matches!(parse_key("Escape"), Some(Key::Escape)));
        assert!(matches!(parse_key("space"), Some(Key::Space)));
        assert!(matches!(parse_key("up"), Some(Key::UpArrow)));
        assert!(matches!(parse_key("f1"), Some(Key::F1)));
        assert!(matches!(parse_key("F12"), Some(Key::F12)));
    }

    #[test]
    fn parse_key_single_char() {
        assert!(matches!(parse_key("a"), Some(Key::Unicode('a'))));
        // Single char lowercase conversion happens via to_lowercase
        assert!(matches!(parse_key("Z"), Some(Key::Unicode('z'))));
    }

    #[test]
    fn parse_key_unknown() {
        assert!(parse_key("nonexistent").is_none());
        assert!(parse_key("").is_none());
    }
}
