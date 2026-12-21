//! Expands [`SyntheticInput`] into the events an app dispatches.
//!
//! Pointer and wheel input become real `winit::event::WindowEvent`s so they
//! run through the app's ordinary event handler — pacer, hover tracking,
//! overlays, everything a physical mouse triggers. Keyboard input becomes
//! Lumina [`TextInputEvent`]s instead, because winit's `KeyEvent` has
//! private fields and cannot be constructed here; the app dispatches those
//! through `Renderer::dispatch_text_input`, the same path the web text
//! driver uses.

use lumina::api::TextInputEvent;
use lumina::api::events::{KeyEvent, Modifiers};
use lumina::api::shortcuts::Key;
use winit::dpi::PhysicalPosition;
use winit::event::{
    DeviceId, ElementState, MouseButton, MouseScrollDelta, TouchPhase, WindowEvent,
};

use crate::protocol::SyntheticInput;

/// One event ready for the app to dispatch.
#[derive(Debug)]
#[non_exhaustive]
pub enum InjectedInput {
    /// Dispatch through the app's `window_event` handler.
    Window(WindowEvent),
    /// Dispatch through `Renderer::dispatch_text_input`.
    Text(TextInputEvent),
}

/// Expands one synthetic input into dispatch-ready events.
///
/// `scale_factor` converts the logical positions on the wire into the
/// physical pixels winit events carry.
pub fn expand(input: &SyntheticInput, scale_factor: f64) -> Result<Vec<InjectedInput>, String> {
    if !scale_factor.is_finite() || scale_factor <= 0.0 {
        return Err(format!(
            "invalid scale_factor {scale_factor}: must be finite and positive"
        ));
    }
    let mut out = Vec::new();
    match input {
        SyntheticInput::PointerMove { x, y } => out.push(cursor_moved(*x, *y, scale_factor)?),
        SyntheticInput::PointerDown { x, y, button } => {
            out.push(cursor_moved(*x, *y, scale_factor)?);
            out.push(mouse_input(*button, ElementState::Pressed));
        }
        SyntheticInput::PointerUp { x, y, button } => {
            out.push(cursor_moved(*x, *y, scale_factor)?);
            out.push(mouse_input(*button, ElementState::Released));
        }
        SyntheticInput::Click { x, y, button } => {
            out.push(cursor_moved(*x, *y, scale_factor)?);
            out.push(mouse_input(*button, ElementState::Pressed));
            out.push(mouse_input(*button, ElementState::Released));
        }
        SyntheticInput::Scroll {
            x,
            y,
            lines_x,
            lines_y,
        } => {
            if !lines_x.is_finite() || !lines_y.is_finite() {
                return Err(format!("non-finite scroll deltas ({lines_x}, {lines_y})"));
            }
            if let (Some(x), Some(y)) = (x, y) {
                out.push(cursor_moved(*x, *y, scale_factor)?);
            }
            out.push(InjectedInput::Window(WindowEvent::MouseWheel {
                device_id: DeviceId::dummy(),
                delta: MouseScrollDelta::LineDelta(*lines_x, *lines_y),
                phase: TouchPhase::Moved,
            }));
        }
        SyntheticInput::KeyPress { key, modifiers } => out.extend(key_press(key, modifiers)?),
        SyntheticInput::Text { text } => out.extend(text.chars().map(char_event)),
    }
    Ok(out)
}

fn cursor_moved(x: f32, y: f32, scale_factor: f64) -> Result<InjectedInput, String> {
    if !x.is_finite() || !y.is_finite() {
        return Err(format!("non-finite pointer coordinates ({x}, {y})"));
    }
    let px = f64::from(x) * scale_factor;
    let py = f64::from(y) * scale_factor;
    if !px.is_finite() || !py.is_finite() {
        return Err(format!(
            "scaled pointer coordinates overflowed to non-finite ({px}, {py})"
        ));
    }
    Ok(InjectedInput::Window(WindowEvent::CursorMoved {
        device_id: DeviceId::dummy(),
        position: PhysicalPosition::new(px, py),
    }))
}

fn mouse_input(button: u8, state: ElementState) -> InjectedInput {
    let button = match button {
        0 => MouseButton::Left,
        1 => MouseButton::Right,
        2 => MouseButton::Middle,
        3 => MouseButton::Back,
        4 => MouseButton::Forward,
        other => MouseButton::Other(u16::from(other)),
    };
    InjectedInput::Window(WindowEvent::MouseInput {
        device_id: DeviceId::dummy(),
        state,
        button,
    })
}

fn char_event(ch: char) -> InjectedInput {
    char_event_with_modifiers(ch, Modifiers::default())
}

fn char_event_with_modifiers(ch: char, modifiers: Modifiers) -> InjectedInput {
    InjectedInput::Text(TextInputEvent::Key(KeyEvent::char(ch, modifiers)))
}

/// Parses modifier names (`shift`, `ctrl`/`control`, `alt`/`option`,
/// `cmd`/`command`/`meta`/`super`/`win`, `primary`/`accel`) into [`Modifiers`].
pub fn parse_modifiers(names: &[String]) -> Result<Modifiers, String> {
    let mut mods = Modifiers::default();
    for raw in names {
        match raw.to_lowercase().as_str() {
            "shift" => mods.shift = true,
            "ctrl" | "control" => mods.ctrl = true,
            "alt" | "option" | "opt" => mods.alt = true,
            "cmd" | "command" | "meta" | "super" | "win" => mods.meta = true,
            "primary" | "accel" => {
                if cfg!(target_os = "macos") {
                    mods.meta = true;
                } else {
                    mods.ctrl = true;
                }
            }
            _ => return Err(format!("unrecognized modifier \"{raw}\"")),
        }
    }
    Ok(mods)
}

/// A physical keystroke is a key-down, the text it produces (if any), then
/// a key-up — the order winit delivers and `ViewTree::handle_window_event`
/// dispatches for a real press. Shortcut chords (with ctrl, alt, or meta held)
/// omit the character event so they do not also type into a focused text field.
fn key_press(name: &str, modifier_names: &[String]) -> Result<Vec<InjectedInput>, String> {
    let mods = parse_modifiers(modifier_names)?;
    let key = parse_key(name);
    let suppress_text = mods.ctrl || mods.alt || mods.meta;
    let text = if suppress_text {
        None
    } else {
        key_text(name, key, mods.shift)
    };
    if key.is_none() && text.is_none() {
        return Err(format!("unrecognized key \"{name}\""));
    }
    let mut out = Vec::with_capacity(3);
    if let Some(key) = key {
        out.push(InjectedInput::Text(TextInputEvent::Key(KeyEvent::down(
            key, mods,
        ))));
    }
    if let Some(ch) = text {
        out.push(char_event_with_modifiers(ch, mods));
    }
    if let Some(key) = key {
        out.push(InjectedInput::Text(TextInputEvent::Key(KeyEvent::up(
            key, mods,
        ))));
    }
    Ok(out)
}

/// The character a key press produces, mirroring the `text` winit attaches
/// to a `KeyboardInput` for that key.
fn key_text(name: &str, key: Option<Key>, shift: bool) -> Option<char> {
    match key {
        Some(Key::Enter) => Some('\r'),
        Some(Key::Tab) => Some('\t'),
        Some(Key::Space) => Some(' '),
        _ => {
            let mut chars = name.chars();
            match (chars.next(), chars.next()) {
                (Some(ch), None) => {
                    if shift && ch.is_ascii_lowercase() {
                        Some(ch.to_ascii_uppercase())
                    } else {
                        Some(ch)
                    }
                }
                _ => None,
            }
        }
    }
}

/// Maps a key name (case-insensitive) to a Lumina [`Key`].
///
/// Single characters map to their letter, digit, or punctuation key when
/// Lumina has one; anything else yields `None` and is replayed as text only.
pub fn parse_key(name: &str) -> Option<Key> {
    let lower = name.to_lowercase();
    let named = match lower.as_str() {
        "enter" | "return" => Some(Key::Enter),
        "tab" => Some(Key::Tab),
        "escape" | "esc" => Some(Key::Escape),
        "backspace" => Some(Key::Backspace),
        "delete" | "del" => Some(Key::Delete),
        "space" => Some(Key::Space),
        "up" => Some(Key::Up),
        "down" => Some(Key::Down),
        "left" => Some(Key::Left),
        "right" => Some(Key::Right),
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
        _ => None,
    };
    if named.is_some() {
        return named;
    }
    let mut chars = lower.chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) => key_for_char(ch),
        _ => None,
    }
}

fn key_for_char(ch: char) -> Option<Key> {
    Some(match ch {
        'a' => Key::A,
        'b' => Key::B,
        'c' => Key::C,
        'd' => Key::D,
        'e' => Key::E,
        'f' => Key::F,
        'g' => Key::G,
        'h' => Key::H,
        'i' => Key::I,
        'j' => Key::J,
        'k' => Key::K,
        'l' => Key::L,
        'm' => Key::M,
        'n' => Key::N,
        'o' => Key::O,
        'p' => Key::P,
        'q' => Key::Q,
        'r' => Key::R,
        's' => Key::S,
        't' => Key::T,
        'u' => Key::U,
        'v' => Key::V,
        'w' => Key::W,
        'x' => Key::X,
        'y' => Key::Y,
        'z' => Key::Z,
        '0' => Key::Num0,
        '1' => Key::Num1,
        '2' => Key::Num2,
        '3' => Key::Num3,
        '4' => Key::Num4,
        '5' => Key::Num5,
        '6' => Key::Num6,
        '7' => Key::Num7,
        '8' => Key::Num8,
        '9' => Key::Num9,
        ' ' => Key::Space,
        '+' => Key::Plus,
        '-' => Key::Minus,
        ',' => Key::Comma,
        '.' => Key::Period,
        '/' => Key::Slash,
        '\\' => Key::Backslash,
        ';' => Key::Semicolon,
        '\'' => Key::Quote,
        '`' => Key::Backtick,
        '[' => Key::BracketLeft,
        ']' => Key::BracketRight,
        '=' => Key::Equal,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(input: &InjectedInput) -> &WindowEvent {
        match input {
            InjectedInput::Window(ev) => ev,
            InjectedInput::Text(ev) => panic!("expected a window event, got {ev:?}"),
        }
    }

    fn key_event(input: &InjectedInput) -> &KeyEvent {
        match input {
            InjectedInput::Text(TextInputEvent::Key(ev)) => ev,
            other => panic!("expected a key event, got {other:?}"),
        }
    }

    #[test]
    fn click_is_move_press_release_in_physical_pixels() {
        let events = expand(
            &SyntheticInput::Click {
                x: 10.0,
                y: 20.0,
                button: 0,
            },
            2.0,
        )
        .unwrap();
        assert_eq!(events.len(), 3);
        match window(&events[0]) {
            WindowEvent::CursorMoved { position, .. } => {
                assert_eq!((position.x, position.y), (20.0, 40.0));
            }
            other => panic!("expected CursorMoved, got {other:?}"),
        }
        assert!(matches!(
            window(&events[1]),
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            }
        ));
        assert!(matches!(
            window(&events[2]),
            WindowEvent::MouseInput {
                state: ElementState::Released,
                button: MouseButton::Left,
                ..
            }
        ));
    }

    #[test]
    fn pointer_down_and_up_each_seat_the_cursor_first() {
        let down = expand(
            &SyntheticInput::PointerDown {
                x: 1.0,
                y: 1.0,
                button: 1,
            },
            1.0,
        )
        .unwrap();
        assert_eq!(down.len(), 2);
        assert!(matches!(window(&down[0]), WindowEvent::CursorMoved { .. }));
        assert!(matches!(
            window(&down[1]),
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Right,
                ..
            }
        ));

        let up = expand(
            &SyntheticInput::PointerUp {
                x: 1.0,
                y: 1.0,
                button: 2,
            },
            1.0,
        )
        .unwrap();
        assert!(matches!(
            window(&up[1]),
            WindowEvent::MouseInput {
                state: ElementState::Released,
                button: MouseButton::Middle,
                ..
            }
        ));
    }

    #[test]
    fn scroll_without_position_leaves_the_pointer_alone() {
        let events = expand(
            &SyntheticInput::Scroll {
                x: None,
                y: None,
                lines_x: 0.0,
                lines_y: -2.0,
            },
            1.0,
        )
        .unwrap();
        assert_eq!(events.len(), 1);
        match window(&events[0]) {
            WindowEvent::MouseWheel {
                delta: MouseScrollDelta::LineDelta(x, y),
                phase: TouchPhase::Moved,
                ..
            } => assert_eq!((*x, *y), (0.0, -2.0)),
            other => panic!("expected MouseWheel, got {other:?}"),
        }
    }

    #[test]
    fn scroll_with_position_moves_first() {
        let events = expand(
            &SyntheticInput::Scroll {
                x: Some(5.0),
                y: Some(6.0),
                lines_x: 1.0,
                lines_y: 0.0,
            },
            1.0,
        )
        .unwrap();
        assert_eq!(events.len(), 2);
        assert!(matches!(
            window(&events[0]),
            WindowEvent::CursorMoved { .. }
        ));
        assert!(matches!(window(&events[1]), WindowEvent::MouseWheel { .. }));
    }

    #[test]
    fn key_press_is_down_text_up() {
        let events = expand(
            &SyntheticInput::KeyPress {
                key: "Enter".into(),
                modifiers: Vec::new(),
            },
            1.0,
        )
        .unwrap();
        assert_eq!(events.len(), 3);
        assert_eq!(key_event(&events[0]).key(), Some(Key::Enter));
        assert_eq!(key_event(&events[1]).key(), None);
        assert_eq!(key_event(&events[2]).key(), Some(Key::Enter));
    }

    #[test]
    fn single_character_key_maps_to_key_and_text() {
        let events = expand(
            &SyntheticInput::KeyPress {
                key: "a".into(),
                modifiers: Vec::new(),
            },
            1.0,
        )
        .unwrap();
        assert_eq!(events.len(), 3);
        assert_eq!(key_event(&events[0]).key(), Some(Key::A));
        assert_eq!(key_event(&events[2]).key(), Some(Key::A));
    }

    #[test]
    fn shortcut_chord_carries_modifiers_and_omits_text() {
        let events = expand(
            &SyntheticInput::KeyPress {
                key: "z".into(),
                modifiers: vec!["cmd".into(), "shift".into()],
            },
            1.0,
        )
        .unwrap();
        assert_eq!(events.len(), 2, "shortcut chord emits down + up only");
        let down = key_event(&events[0]);
        assert_eq!(down.key(), Some(Key::Z));
        assert_eq!(
            down.modifiers(),
            Modifiers {
                shift: true,
                meta: true,
                ..Default::default()
            }
        );
        let up = key_event(&events[1]);
        assert_eq!(up.key(), Some(Key::Z));
        assert_eq!(up.modifiers(), down.modifiers());
    }

    #[test]
    fn shift_character_emits_uppercase_char_with_shift() {
        let events = expand(
            &SyntheticInput::KeyPress {
                key: "a".into(),
                modifiers: vec!["shift".into()],
            },
            1.0,
        )
        .unwrap();
        assert_eq!(events.len(), 3);
        assert!(matches!(
            key_event(&events[1]),
            KeyEvent::Char {
                ch: 'A',
                modifiers: Modifiers { shift: true, .. }
            }
        ));
    }

    #[test]
    fn primary_modifier_matches_platform_convention() {
        let mods = parse_modifiers(&["primary".into()]).unwrap();
        if cfg!(target_os = "macos") {
            assert!(mods.meta && !mods.ctrl);
        } else {
            assert!(mods.ctrl && !mods.meta);
        }
    }

    #[test]
    fn unknown_modifier_is_rejected() {
        let err = expand(
            &SyntheticInput::KeyPress {
                key: "z".into(),
                modifiers: vec!["hyper".into()],
            },
            1.0,
        )
        .unwrap_err();
        assert!(err.contains("hyper"));
    }

    #[test]
    fn character_without_a_key_is_text_only() {
        let events = expand(
            &SyntheticInput::KeyPress {
                key: "é".into(),
                modifiers: Vec::new(),
            },
            1.0,
        )
        .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(key_event(&events[0]).key(), None);
    }

    #[test]
    fn navigation_keys_produce_no_text() {
        for name in ["escape", "up", "f5", "backspace", "delete", "home"] {
            let events = expand(
                &SyntheticInput::KeyPress {
                    key: name.into(),
                    modifiers: Vec::new(),
                },
                1.0,
            )
            .unwrap();
            assert_eq!(events.len(), 2, "{name} should be down + up only");
        }
    }

    #[test]
    fn unknown_key_is_rejected() {
        let err = expand(
            &SyntheticInput::KeyPress {
                key: "hyperspace".into(),
                modifiers: Vec::new(),
            },
            1.0,
        )
        .unwrap_err();
        assert!(err.contains("hyperspace"));
    }

    #[test]
    fn text_is_one_char_event_per_character() {
        let events = expand(&SyntheticInput::Text { text: "hi!".into() }, 1.0).unwrap();
        assert_eq!(events.len(), 3);
        for ev in &events {
            assert_eq!(key_event(ev).key(), None);
        }
    }

    #[test]
    fn parse_key_names_and_aliases() {
        assert_eq!(parse_key("ENTER"), Some(Key::Enter));
        assert_eq!(parse_key("return"), Some(Key::Enter));
        assert_eq!(parse_key("esc"), Some(Key::Escape));
        assert_eq!(parse_key("pagedown"), Some(Key::PageDown));
        assert_eq!(parse_key("F12"), Some(Key::F12));
        assert_eq!(parse_key("Z"), Some(Key::Z));
        assert_eq!(parse_key("7"), Some(Key::Num7));
        assert_eq!(parse_key("/"), Some(Key::Slash));
        assert_eq!(parse_key("ctrl"), None);
        assert_eq!(parse_key(""), None);
        assert_eq!(parse_key("ab"), None);
    }

    #[cfg(not(target_arch = "wasm32"))]
    mod proptests {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn expand_rejects_non_finite_coords_and_never_panics(
                x in prop_oneof![any::<f32>(), Just(f32::NAN), Just(f32::INFINITY), Just(f32::NEG_INFINITY), Just(f32::MAX)],
                y in prop_oneof![any::<f32>(), Just(f32::NAN), Just(f32::INFINITY), Just(f32::NEG_INFINITY), Just(f32::MIN)],
                scale in prop_oneof![0.25f64..8.0, Just(0.0), Just(-1.0), Just(f64::NAN), Just(f64::INFINITY)],
                button in any::<u8>(),
            ) {
                let click = SyntheticInput::Click { x, y, button };
                let res = expand(&click, scale);
                if !x.is_finite() || !y.is_finite() || !scale.is_finite() || scale <= 0.0 {
                    prop_assert!(res.is_err(), "expected non-finite input ({x}, {y}, scale={scale}) to return Err");
                }
                let scroll = SyntheticInput::Scroll {
                    x: Some(x),
                    y: Some(y),
                    lines_x: x,
                    lines_y: y,
                };
                let sres = expand(&scroll, scale);
                if !x.is_finite() || !y.is_finite() || !scale.is_finite() || scale <= 0.0 {
                    prop_assert!(sres.is_err());
                }
            }
        }
    }
}
