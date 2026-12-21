//! The transient interaction-state model — orthogonal, multi-label flags a renderer reads for feedback.
//!
//! Hover, press, focus, selection and disable are **not mutually exclusive**: a node can be simultaneously
//! `HOVERED | FOCUSED | DISABLED`. They are also **transient** — this type is a value the engine computes from
//! pointer/focus/selection state plus the authored `disabled` flag, and it never writes back into the scene's
//! authored [`VisualState`](dvr_scene::VisualState). Keeping the two apart is what lets a hover-highlight change
//! visuals without corrupting the authored style the layout engine reads.

use std::ops::{BitOr, BitOrAssign};

/// A set of interaction-state flags applicable to one node.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct InteractionState(u8);

impl InteractionState {
    /// No interaction state applies (the idle node).
    pub const NONE: InteractionState = InteractionState(0);
    /// The pointer is over the node.
    pub const HOVERED: InteractionState = InteractionState(1 << 0);
    /// A pointer button is held with the node as its press target.
    pub const PRESSED: InteractionState = InteractionState(1 << 1);
    /// The node holds keyboard focus.
    pub const FOCUSED: InteractionState = InteractionState(1 << 2);
    /// The node is selected (an application-managed label).
    pub const SELECTED: InteractionState = InteractionState(1 << 3);
    /// The node is disabled (mirrors the authored `interaction.disabled`, surfaced here for one-stop queries).
    pub const DISABLED: InteractionState = InteractionState(1 << 4);

    pub const fn bits(self) -> u8 {
        self.0
    }
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
    /// Whether every flag in `other` is set here.
    pub const fn contains(self, other: InteractionState) -> bool {
        self.0 & other.0 == other.0
    }
    pub const fn union(self, other: InteractionState) -> InteractionState {
        InteractionState(self.0 | other.0)
    }

    // Predicates so callers read `s.hovered()` rather than `s.contains(InteractionState::HOVERED)`.
    pub const fn hovered(self) -> bool {
        self.contains(Self::HOVERED)
    }
    pub const fn pressed(self) -> bool {
        self.contains(Self::PRESSED)
    }
    pub const fn focused(self) -> bool {
        self.contains(Self::FOCUSED)
    }
    pub const fn selected(self) -> bool {
        self.contains(Self::SELECTED)
    }
    pub const fn disabled(self) -> bool {
        self.contains(Self::DISABLED)
    }
}

impl BitOr for InteractionState {
    type Output = InteractionState;
    fn bitor(self, rhs: InteractionState) -> InteractionState {
        self.union(rhs)
    }
}

impl BitOrAssign for InteractionState {
    fn bitor_assign(&mut self, rhs: InteractionState) {
        self.0 |= rhs.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_compose_rather_than_replace() {
        let s = InteractionState::HOVERED | InteractionState::FOCUSED | InteractionState::DISABLED;
        assert!(s.hovered() && s.focused() && s.disabled());
        assert!(!s.pressed());
        assert!(!s.selected());
    }

    #[test]
    fn default_is_idle() {
        let s = InteractionState::default();
        assert!(s.is_empty());
        assert_eq!(s, InteractionState::NONE);
    }

    #[test]
    fn assign_accumulates() {
        let mut s = InteractionState::NONE;
        s |= InteractionState::PRESSED;
        s |= InteractionState::SELECTED;
        assert_eq!(s, InteractionState::PRESSED | InteractionState::SELECTED);
    }
}
