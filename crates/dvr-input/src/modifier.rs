//! Keyboard modifier state, as a small hand-rolled bitset.
//!
//! Modifiers ride along on key events and are consulted by activation logic (e.g. `Shift+Tab` for reverse
//! focus traversal). Keeping them as a value bitset — not four `bool`s or an external crate — means they copy
//! cheaply into every event, compare by equality in tests, and stay dependency-free.

use std::ops::{BitOr, BitOrAssign};

/// Which modifier keys were held when an input event was produced.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Modifiers(u8);

impl Modifiers {
    pub const NONE: Modifiers = Modifiers(0);
    pub const SHIFT: Modifiers = Modifiers(1 << 0);
    pub const CTRL: Modifiers = Modifiers(1 << 1);
    pub const ALT: Modifiers = Modifiers(1 << 2);
    /// The "system" key: Windows / Cmd / Super, depending on platform.
    pub const LOGO: Modifiers = Modifiers(1 << 3);

    pub const fn bits(self) -> u8 {
        self.0
    }
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
    pub const fn contains(self, other: Modifiers) -> bool {
        self.0 & other.0 == other.0
    }
    pub const fn union(self, other: Modifiers) -> Modifiers {
        Modifiers(self.0 | other.0)
    }

    // Convenience predicates so callers read `m.shift()` rather than `m.contains(MODIFIERS::SHIFT)`.
    pub const fn shift(self) -> bool {
        self.contains(Self::SHIFT)
    }
    pub const fn ctrl(self) -> bool {
        self.contains(Self::CTRL)
    }
    pub const fn alt(self) -> bool {
        self.contains(Self::ALT)
    }
    pub const fn logo(self) -> bool {
        self.contains(Self::LOGO)
    }
}

impl BitOr for Modifiers {
    type Output = Modifiers;
    fn bitor(self, rhs: Modifiers) -> Modifiers {
        self.union(rhs)
    }
}

impl BitOrAssign for Modifiers {
    fn bitor_assign(&mut self, rhs: Modifiers) {
        self.0 |= rhs.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_empty() {
        let m = Modifiers::default();
        assert!(m.is_empty());
        assert!(!m.shift());
    }

    #[test]
    fn union_and_contains() {
        let m = Modifiers::SHIFT | Modifiers::CTRL;
        assert!(m.shift() && m.ctrl());
        assert!(!m.alt());
        assert!(m.contains(Modifiers::SHIFT));
        assert!(!m.contains(Modifiers::ALT));
    }

    #[test]
    fn assign_accumulates() {
        let mut m = Modifiers::NONE;
        m |= Modifiers::ALT;
        m |= Modifiers::LOGO;
        assert_eq!(m, Modifiers::ALT | Modifiers::LOGO);
    }
}
