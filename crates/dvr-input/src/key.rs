//! Pointer buttons, logical keys, and scroll deltas — the platform-neutral identities an input event names.
//!
//! These deliberately do *not* mirror a physical keyboard layout. `Key` enumerates the logical keys an
//! interaction engine actually branches on (navigation, activation, editing); anything a text field receives
//! arrives as [`crate::event::InputEvent::TextInput`] with the resolved `char`, so no backend keycode leaks here.

/// Which pointer button an event refers to, collapsed to the roles a UI distinguishes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerButton {
    /// The primary button (usually left).
    Primary,
    /// The secondary button (usually right).
    Secondary,
    Middle,
    Back,
    Forward,
    /// Any other button, carried so a handler can explicitly ignore it rather than mis-map it.
    Other(u16),
}

/// The scroll amount. Backends distinguish a notched wheel (discrete lines) from a trackpad (continuous
/// pixels); preserving that lets a scroller pick its own feel instead of guessing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScrollDelta {
    Line { x: f32, y: f32 },
    Pixel { x: f32, y: f32 },
}

/// A logical key. Character input is handled separately as text; this is for keys whose *identity* matters to
/// interaction (tab, enter, arrows, escape, …). `Other` carries an unmapped named key by label so dispatch can
/// still ignore it explicitly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Tab,
    Enter,
    Space,
    Escape,
    Backspace,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    ArrowDown,
    /// A modifier key itself, so KeyDown of Shift/Ctrl/… is distinguishable from a normal key.
    Shift,
    Ctrl,
    Alt,
    Logo,
    /// A printable key whose identity is a single character (letters, digits, punctuation). Text *entry* still
    /// arrives separately as [`crate::event::InputEvent::TextInput`]; this records the key's identity for handling.
    Char(char),
    /// Any other key, by stable label (e.g. "a", "F1"). Not used for text entry.
    Other(&'static str),
}

impl Key {
    /// Whether this key is one a control activates on (Enter / Space) — used by focus keyboard activation.
    pub fn is_activation(self) -> bool {
        matches!(self, Key::Enter | Key::Space)
    }
    /// Whether this key moves focus (arrow / tab) so traversal can treat it uniformly.
    pub fn is_navigation(self) -> bool {
        matches!(
            self,
            Key::Tab | Key::ArrowLeft | Key::ArrowRight | Key::ArrowUp | Key::ArrowDown
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activation_and_navigation_classify() {
        assert!(Key::Enter.is_activation());
        assert!(Key::Space.is_activation());
        assert!(!Key::Escape.is_activation());
        assert!(Key::Tab.is_navigation());
        assert!(Key::ArrowDown.is_navigation());
        assert!(!Key::Enter.is_navigation());
    }

    #[test]
    fn buttons_and_scroll_are_equality_comparable() {
        assert_eq!(PointerButton::Primary, PointerButton::Primary);
        assert_ne!(PointerButton::Primary, PointerButton::Secondary);
        assert_eq!(
            ScrollDelta::Line { x: 0.0, y: -3.0 },
            ScrollDelta::Line { x: 0.0, y: -3.0 }
        );
    }
}
