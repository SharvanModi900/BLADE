//! The winit → `dvr-input` adapter (Milestone 4).
//!
//! [`InputTranslator`] is the single place the platform's [`WindowEvent`] stream is turned into the
//! normalized, winit-free [`dvr_input::InputEvent`] vocabulary the interaction engine consumes. Keeping it a
//! small stateful struct lets us do two things a one-shot mapping cannot:
//!
//! * **Track modifier state.** winit delivers modifiers on mouse events but only announces keyboard modifier
//!   changes through a dedicated `ModifiersChanged` event, so the current mask is stored and stamped onto
//!   every produced event.
//! * **Carry the last cursor position.** `MouseInput` and `KeyboardInput` do not include a position, but the
//!   engine hit-tests pointer presses in logical px — so the most recent `CursorMoved` position is remembered
//!   and attached to press/release/wheel events.
//!
//! Coordinates: winit reports cursor position in **logical pixels** (`f64`), the same frame `dvr-scene` snapshots
//! place nodes in, so conversion is a plain `f64 → f32` cast with **no DPI rescaling** here — the window layer
//! already works logically and the renderer maps logical → physical separately via [`dvr_window::to_physical`].
//! A monotonic microsecond clock (`Instant` since translator construction) stamps each event's `at` for
//! deterministic ordering and double-click timing.

use std::time::Instant;

use dvr_core::Vec2;
use dvr_input::{InputEvent, Key, Modifiers, PointerButton, ScrollDelta};
use winit::event::{ElementState, MouseButton as WButton, MouseScrollDelta, WindowEvent};
use winit::keyboard::{Key as WKey, ModifiersState as WModifiers, NamedKey};

/// Translates winit window events into normalized [`InputEvent`]s, tracking modifier and cursor state.
pub(crate) struct InputTranslator {
    start: Instant,
    mods: Modifiers,
    last_pos: Vec2,
}

impl InputTranslator {
    pub fn new() -> Self {
        InputTranslator {
            start: Instant::now(),
            mods: Modifiers::NONE,
            last_pos: Vec2::ZERO,
        }
    }

    fn at(&self) -> u64 {
        self.start.elapsed().as_micros() as u64
    }

    /// Translate one window event, producing zero or more normalized events. A keyboard press of a printable
    /// key yields both a `KeyDown` (identity) and a `TextInput` (the character), so the return is a `Vec`.
    pub fn translate(&mut self, event: &WindowEvent) -> Vec<InputEvent> {
        match event {
            WindowEvent::ModifiersChanged(m) => {
                self.mods = map_modifiers(m.state());
                Vec::new()
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.last_pos = Vec2::new(position.x as f32, position.y as f32);
                vec![InputEvent::PointerMove {
                    pos: self.last_pos,
                    modifiers: self.mods,
                    at: self.at(),
                }]
            }
            WindowEvent::CursorEntered { .. } => vec![InputEvent::PointerEnter {
                pos: self.last_pos,
                at: self.at(),
            }],
            WindowEvent::CursorLeft { .. } => vec![InputEvent::PointerLeave { at: self.at() }],
            WindowEvent::MouseInput { state, button, .. } => {
                let button = map_button(*button);
                match state {
                    ElementState::Pressed => vec![InputEvent::PointerDown {
                        button,
                        pos: self.last_pos,
                        modifiers: self.mods,
                        at: self.at(),
                    }],
                    ElementState::Released => vec![InputEvent::PointerUp {
                        button,
                        pos: self.last_pos,
                        modifiers: self.mods,
                        at: self.at(),
                    }],
                }
            }
            WindowEvent::MouseWheel { delta, .. } => vec![InputEvent::Wheel {
                delta: map_delta(delta),
                pos: self.last_pos,
                modifiers: self.mods,
                at: self.at(),
            }],
            WindowEvent::KeyboardInput { event: ke, .. } => {
                // Ignore synthetic auto-repeat for text; still forward the logical key transition.
                let key = map_key(&ke.logical_key);
                match ke.state {
                    ElementState::Pressed => {
                        let mut out = vec![InputEvent::KeyDown {
                            key,
                            modifiers: self.mods,
                            at: self.at(),
                        }];
                        if !ke.repeat {
                            if let Some(ch) = printable_char(&ke.logical_key, ke.text.as_deref()) {
                                out.push(InputEvent::TextInput { ch, at: self.at() });
                            }
                        }
                        out
                    }
                    ElementState::Released => vec![InputEvent::KeyUp {
                        key,
                        modifiers: self.mods,
                        at: self.at(),
                    }],
                }
            }
            WindowEvent::Focused(true) => vec![InputEvent::FocusGained { at: self.at() }],
            WindowEvent::Focused(false) => vec![InputEvent::FocusLost { at: self.at() }],
            _ => Vec::new(),
        }
    }
}

/// The character a key press represents for text entry, if it is a single printable char and no non-shift
/// modifier is held (Ctrl/Cmd/Alt chords are commands, not text).
fn printable_char(logical: &WKey, text: Option<&str>) -> Option<char> {
    if let WKey::Character(s) = logical {
        let mut chars = s.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            if c.is_control() {
                return None;
            }
            return Some(c);
        }
    }
    // Fall back to winit's resolved `text` (which accounts for layout) for a single printable character.
    let t = text?;
    let mut chars = t.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if !c.is_control() => Some(c),
        _ => None,
    }
}

fn map_button(button: WButton) -> PointerButton {
    match button {
        WButton::Left => PointerButton::Primary,
        WButton::Right => PointerButton::Secondary,
        WButton::Middle => PointerButton::Middle,
        WButton::Back => PointerButton::Back,
        WButton::Forward => PointerButton::Forward,
        WButton::Other(n) => PointerButton::Other(n),
    }
}

fn map_delta(delta: &MouseScrollDelta) -> ScrollDelta {
    match delta {
        MouseScrollDelta::LineDelta(x, y) => ScrollDelta::Line { x: *x, y: *y },
        MouseScrollDelta::PixelDelta(p) => ScrollDelta::Pixel {
            x: p.x as f32,
            y: p.y as f32,
        },
    }
}

fn map_modifiers(m: WModifiers) -> Modifiers {
    let mut out = Modifiers::NONE;
    if m.shift_key() {
        out |= Modifiers::SHIFT;
    }
    if m.control_key() {
        out |= Modifiers::CTRL;
    }
    if m.alt_key() {
        out |= Modifiers::ALT;
    }
    if m.super_key() {
        out |= Modifiers::LOGO;
    }
    out
}

/// Map a winit logical key to the interaction engine's key identity. Printable keys become [`Key::Char`]; the
/// navigation / activation keys the engine branches on are named; everything else is `Other`.
fn map_key(logical: &WKey) -> Key {
    match logical {
        WKey::Character(s) => s
            .chars()
            .next()
            .map(Key::Char)
            .unwrap_or(Key::Other("char")),
        WKey::Named(named) => map_named(*named),
        // `Key` is non-exhaustive (Unidentified / Dead): keep a stable label so dispatch can ignore it.
        _ => Key::Other("unmapped"),
    }
}

fn map_named(named: NamedKey) -> Key {
    match named {
        NamedKey::Tab => Key::Tab,
        NamedKey::Enter => Key::Enter,
        NamedKey::Space => Key::Space,
        NamedKey::Escape => Key::Escape,
        NamedKey::Backspace => Key::Backspace,
        NamedKey::Delete => Key::Delete,
        NamedKey::Insert => Key::Insert,
        NamedKey::Home => Key::Home,
        NamedKey::End => Key::End,
        NamedKey::PageUp => Key::PageUp,
        NamedKey::PageDown => Key::PageDown,
        NamedKey::ArrowLeft => Key::ArrowLeft,
        NamedKey::ArrowRight => Key::ArrowRight,
        NamedKey::ArrowUp => Key::ArrowUp,
        NamedKey::ArrowDown => Key::ArrowDown,
        NamedKey::Shift => Key::Shift,
        NamedKey::Control => Key::Ctrl,
        NamedKey::Alt => Key::Alt,
        NamedKey::Super => Key::Logo,
        // NamedKey is `#[non_exhaustive]`; anything unmodelled keeps a stable label so dispatch can ignore it.
        _ => Key::Other("other"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buttons_map_to_roles() {
        assert_eq!(map_button(WButton::Left), PointerButton::Primary);
        assert_eq!(map_button(WButton::Right), PointerButton::Secondary);
        assert_eq!(map_button(WButton::Other(7)), PointerButton::Other(7));
    }

    #[test]
    fn wheel_preserves_line_versus_pixel() {
        assert_eq!(
            map_delta(&MouseScrollDelta::LineDelta(0.0, -2.0)),
            ScrollDelta::Line { x: 0.0, y: -2.0 }
        );
    }

    #[test]
    fn modifiers_fold_to_the_mask() {
        let m = WModifiers::SHIFT | WModifiers::ALT;
        let mapped = map_modifiers(m);
        assert!(mapped.shift() && mapped.alt());
        assert!(!mapped.ctrl());
    }

    #[test]
    fn named_and_character_keys_map() {
        assert_eq!(map_key(&WKey::Named(NamedKey::Tab)), Key::Tab);
        assert_eq!(map_key(&WKey::Named(NamedKey::Space)), Key::Space);
        assert_eq!(
            map_key(&WKey::Character("x".parse().unwrap())),
            Key::Char('x')
        );
    }

    #[test]
    fn printable_char_rejects_controls_and_multi() {
        assert_eq!(
            printable_char(&WKey::Character("a".parse().unwrap()), None),
            Some('a')
        );
        assert_eq!(
            printable_char(&WKey::Named(NamedKey::Enter), Some("\r")),
            None
        );
        assert_eq!(
            printable_char(&WKey::Character("ab".parse().unwrap()), None),
            None
        );
    }
}
