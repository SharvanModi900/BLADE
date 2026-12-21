//! The normalized input event — one enum, every backend collapses into it.
//!
//! Coordinates are **logical pixels** (top-left origin), matching the frame `dvr-scene` snapshots place nodes
//! in, so the interaction engine compares pointer positions against resolved geometry directly — no second
//! scaling step. A backend adapter (e.g. `dvr-window` for winit) is responsible for any physical→logical
//! conversion before constructing these; this crate is conversion-free and winit-free.

use dvr_core::Vec2;

use crate::key::{Key, PointerButton, ScrollDelta};
use crate::modifier::Modifiers;

/// A single normalized input event. Every variant carries the interaction payload the dispatch layer needs:
/// position for pointer events, key + modifiers for keyboard events, and a monotonic `at` timestamp (in
/// microseconds) for deterministic ordering and double-click timing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum InputEvent {
    /// The pointer moved to `pos` inside the window.
    PointerMove {
        pos: Vec2,
        modifiers: Modifiers,
        at: u64,
    },
    /// A pointer button was pressed at `pos`.
    PointerDown {
        button: PointerButton,
        pos: Vec2,
        modifiers: Modifiers,
        at: u64,
    },
    /// A pointer button was released at `pos`.
    PointerUp {
        button: PointerButton,
        pos: Vec2,
        modifiers: Modifiers,
        at: u64,
    },
    /// An in-progress interaction was cancelled (system takeover, focus loss mid-drag); no click follows.
    PointerCancel { button: PointerButton, at: u64 },
    /// The pointer entered the window at `pos`.
    PointerEnter { pos: Vec2, at: u64 },
    /// The pointer left the window. Any hover state over the last target ends.
    PointerLeave { at: u64 },
    /// A wheel/trackpad scroll by `delta` at `pos`.
    Wheel {
        delta: ScrollDelta,
        pos: Vec2,
        modifiers: Modifiers,
        at: u64,
    },
    /// A logical key was pressed.
    KeyDown {
        key: Key,
        modifiers: Modifiers,
        at: u64,
    },
    /// A logical key was released.
    KeyUp {
        key: Key,
        modifiers: Modifiers,
        at: u64,
    },
    /// Resolved text was typed (already produced by the IME/layout) — a printable character.
    TextInput { ch: char, at: u64 },
    /// The window gained keyboard focus.
    FocusGained { at: u64 },
    /// The window lost keyboard focus; the engine blurs its internal focus.
    FocusLost { at: u64 },
}

impl InputEvent {
    /// The pointer position for the variants that carry one, or `None` otherwise.
    pub fn position(self) -> Option<Vec2> {
        match self {
            InputEvent::PointerMove { pos, .. }
            | InputEvent::PointerDown { pos, .. }
            | InputEvent::PointerUp { pos, .. }
            | InputEvent::PointerEnter { pos, .. }
            | InputEvent::Wheel { pos, .. } => Some(pos),
            _ => None,
        }
    }

    /// The modifier mask carried by this event (empty for events that do not track it).
    pub fn modifiers(self) -> Modifiers {
        match self {
            InputEvent::PointerMove { modifiers, .. }
            | InputEvent::PointerDown { modifiers, .. }
            | InputEvent::PointerUp { modifiers, .. }
            | InputEvent::Wheel { modifiers, .. }
            | InputEvent::KeyDown { modifiers, .. }
            | InputEvent::KeyUp { modifiers, .. } => modifiers,
            _ => Modifiers::NONE,
        }
    }

    /// The monotonic timestamp (µs) the event was produced at.
    pub fn timestamp(self) -> u64 {
        match self {
            InputEvent::PointerMove { at, .. }
            | InputEvent::PointerDown { at, .. }
            | InputEvent::PointerUp { at, .. }
            | InputEvent::PointerCancel { at, .. }
            | InputEvent::PointerEnter { at, .. }
            | InputEvent::PointerLeave { at }
            | InputEvent::Wheel { at, .. }
            | InputEvent::KeyDown { at, .. }
            | InputEvent::KeyUp { at, .. }
            | InputEvent::TextInput { at, .. }
            | InputEvent::FocusGained { at }
            | InputEvent::FocusLost { at } => at,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn position_accessor_matches_carriers() {
        let mv = InputEvent::PointerMove {
            pos: Vec2::new(3.0, 4.0),
            modifiers: Modifiers::NONE,
            at: 1,
        };
        assert_eq!(mv.position(), Some(Vec2::new(3.0, 4.0)));
        let key = InputEvent::KeyDown {
            key: Key::Tab,
            modifiers: Modifiers::SHIFT,
            at: 2,
        };
        assert_eq!(key.position(), None);
        assert_eq!(key.modifiers(), Modifiers::SHIFT);
    }

    #[test]
    fn timestamp_is_reachable_on_every_variant() {
        let leave = InputEvent::PointerLeave { at: 99 };
        assert_eq!(leave.timestamp(), 99);
        let text = InputEvent::TextInput { ch: 'x', at: 7 };
        assert_eq!(text.timestamp(), 7);
        assert_eq!(text.modifiers(), Modifiers::NONE);
    }
}
