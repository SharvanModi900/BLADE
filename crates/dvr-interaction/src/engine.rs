//! The top-level interaction engine: one object that turns input + scene into application actions.
//!
//! [`InteractionEngine`] owns the transient pieces — a [`PointerTracker`], a [`FocusManager`], and the
//! selection/disable caches — and, given a fresh [`SceneSnapshot`] per event, produces an ordered list of
//! [`Action`]s while keeping an [`InteractionState`] view a renderer can query. It is the seam the spec's
//! pipeline describes:
//!
//! ```text
//! Input Sources -> dvr-input -> [this: hit-test -> dispatch -> lifecycle -> focus -> state] -> Application
//! ```
//!
//! The engine runs **no application code and mutates no scene**: it reads an immutable snapshot and returns
//! data. A handler runs only when the *caller* feeds an [`Action`] (or a dispatch route from [`crate::event`])
//! to its own code, so re-entrancy cannot arise inside `process`. Scene-derived sets (disabled, liveness) are
//! refreshed only when the snapshot `revision` changes, so a stream of pointer-moves against a static frame
//! does no O(n) rebuilds.

use std::collections::HashSet;

use dvr_input::{InputEvent, ScrollDelta};
use dvr_scene::{NodeId, SceneSnapshot};

use crate::focus::{FocusManager, FocusSignal};
use crate::hit::HitTester;
use crate::pointer::{PointerSignal, PointerTracker};
use crate::state::InteractionState;

/// An outcome the application acts on, produced while processing one input event.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Action {
    /// A recognised pointer-lifecycle signal.
    Pointer(PointerSignal),
    /// A focus transition or keyboard activation.
    Focus(FocusSignal),
    /// A wheel/trackpad scroll, aimed at the node under the pointer (the app performs the scroll).
    Wheel {
        node: Option<NodeId>,
        delta: ScrollDelta,
    },
    /// Resolved text, delivered to the focused node (text-input foundation; the app edits its model).
    TextInput { node: Option<NodeId>, ch: char },
}

/// Coordinates hit testing, pointer lifecycle, focus and transient state for one pointer.
pub struct InteractionEngine {
    pointer: PointerTracker,
    focus: FocusManager,
    selected: HashSet<NodeId>,
    disabled: HashSet<NodeId>,
    /// Snapshot revision the scene-derived sets were last rebuilt from; a sentinel forces the first rebuild.
    revision: u64,
}

impl Default for InteractionEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl InteractionEngine {
    pub fn new() -> Self {
        InteractionEngine {
            pointer: PointerTracker::default(),
            focus: FocusManager::new(),
            selected: HashSet::new(),
            disabled: HashSet::new(),
            revision: u64::MAX,
        }
    }

    /// Feed one normalized event against the current scene snapshot; returns the resulting actions in order.
    pub fn process(&mut self, event: InputEvent, snapshot: &SceneSnapshot) -> Vec<Action> {
        let mut out = Vec::new();

        // Refresh scene-derived state only when the frame actually changed.
        if snapshot.revision() != self.revision {
            self.sync_structure(snapshot);
            out.extend(
                self.focus
                    .reconcile(snapshot)
                    .into_iter()
                    .map(Action::Focus),
            );
        }

        let hit = HitTester::new(snapshot);
        match event {
            InputEvent::PointerMove { .. }
            | InputEvent::PointerEnter { .. }
            | InputEvent::PointerDown { .. }
            | InputEvent::PointerUp { .. }
            | InputEvent::PointerLeave { .. }
            | InputEvent::PointerCancel { .. } => {
                for signal in self.pointer.process(event, &hit) {
                    // A completed click hands focus to a focusable target (deterministic, DOM-like).
                    if let PointerSignal::Click { node, .. } = signal {
                        if FocusManager::candidates(snapshot).contains(&node) {
                            out.extend(
                                self.focus
                                    .focus(snapshot, node)
                                    .into_iter()
                                    .map(Action::Focus),
                            );
                        }
                    }
                    out.push(Action::Pointer(signal));
                }
            }
            InputEvent::Wheel { pos, delta, .. } => out.push(Action::Wheel {
                node: hit.hit(pos),
                delta,
            }),
            InputEvent::TextInput { ch, .. } => out.push(Action::TextInput {
                node: self.focus.focused(),
                ch,
            }),
            InputEvent::KeyDown { .. } | InputEvent::KeyUp { .. } => {
                out.extend(
                    self.focus
                        .handle_key(event, snapshot)
                        .into_iter()
                        .map(Action::Focus),
                );
            }
            InputEvent::FocusGained { .. } => {
                // Window regained focus: with nothing focused, take the first candidate deterministically.
                if self.focus.focused().is_none() {
                    out.extend(
                        self.focus
                            .focus_next(snapshot)
                            .into_iter()
                            .map(Action::Focus),
                    );
                }
            }
            InputEvent::FocusLost { .. } => {
                out.extend(self.focus.blur().into_iter().map(Action::Focus));
            }
        }

        out
    }

    /// The composed interaction state for `node` — hover/press/focus/selection plus authored disable.
    pub fn state_of(&self, node: NodeId) -> InteractionState {
        let mut s = InteractionState::NONE;
        if self.pointer.hovered() == Some(node) {
            s |= InteractionState::HOVERED;
        }
        if self.pointer.is_pressed(node) {
            s |= InteractionState::PRESSED;
        }
        if self.focus.focused() == Some(node) {
            s |= InteractionState::FOCUSED;
        }
        if self.selected.contains(&node) {
            s |= InteractionState::SELECTED;
        }
        if self.disabled.contains(&node) {
            s |= InteractionState::DISABLED;
        }
        s
    }

    pub fn focused(&self) -> Option<NodeId> {
        self.focus.focused()
    }
    pub fn hovered(&self) -> Option<NodeId> {
        self.pointer.hovered()
    }

    /// Toggle an application-managed selection flag (surfaced through [`InteractionState::SELECTED`]).
    pub fn set_selected(&mut self, node: NodeId, selected: bool) {
        if selected {
            self.selected.insert(node);
        } else {
            self.selected.remove(&node);
        }
    }
    pub fn is_selected(&self, node: NodeId) -> bool {
        self.selected.contains(&node)
    }

    /// Grab or release pointer capture for a node (drags that must keep receiving events off-target).
    pub fn set_capture(&mut self, node: Option<NodeId>) {
        self.pointer.set_capture(node);
    }
    pub fn capture(&self) -> Option<NodeId> {
        self.pointer.capture()
    }

    /// Rebuild the disabled set and prune stale selection against a fresh snapshot.
    fn sync_structure(&mut self, snapshot: &SceneSnapshot) {
        let mut disabled = HashSet::new();
        let mut live = HashSet::new();
        for n in snapshot.nodes() {
            live.insert(n.id);
            if n.interaction.disabled {
                disabled.insert(n.id);
            }
        }
        self.disabled = disabled;
        self.selected.retain(|n| live.contains(n));
        self.revision = snapshot.revision();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dvr_core::{Color, Size, Vec2};
    use dvr_input::{Key, Modifiers, PointerButton};
    use dvr_scene::NodeKind;
    use dvr_scene::node::VisualState;

    fn button(s: &mut dvr_scene::Scene, x: f32, focusable: bool) -> NodeId {
        let r = s
            .add(
                NodeKind::Rectangle {
                    color: Color::rgb8(9, 9, 9),
                },
                VisualState::at(Vec2::new(x, 0.0), Size::new(50.0, 50.0)),
            )
            .unwrap();
        if focusable {
            s.set_focusable(r, true).unwrap();
        }
        r
    }

    fn down(at: u64, x: f32, y: f32) -> InputEvent {
        InputEvent::PointerDown {
            button: PointerButton::Primary,
            pos: Vec2::new(x, y),
            modifiers: Modifiers::NONE,
            at,
        }
    }
    fn up(at: u64, x: f32, y: f32) -> InputEvent {
        InputEvent::PointerUp {
            button: PointerButton::Primary,
            pos: Vec2::new(x, y),
            modifiers: Modifiers::NONE,
            at,
        }
    }
    fn move_(at: u64, x: f32, y: f32) -> InputEvent {
        InputEvent::PointerMove {
            pos: Vec2::new(x, y),
            modifiers: Modifiers::NONE,
            at,
        }
    }

    #[test]
    fn click_focuses_a_focusable_button_and_marks_state() {
        let mut scene = dvr_scene::Scene::new();
        let b = button(&mut scene, 0.0, true);
        let snap = scene.snapshot();
        let mut eng = InteractionEngine::new();

        let _ = eng.process(down(10, 10.0, 10.0), &snap);
        let up_actions = eng.process(up(20, 10.0, 10.0), &snap);

        assert!(up_actions.iter().any(
            |a| matches!(a, Action::Pointer(PointerSignal::Click { node, .. }) if *node == b)
        ));
        assert!(
            up_actions
                .iter()
                .any(|a| matches!(a, Action::Focus(FocusSignal::FocusGained(n)) if *n == b))
        );
        assert_eq!(eng.focused(), Some(b));
        assert!(eng.state_of(b).focused());
    }

    #[test]
    fn hover_updates_state() {
        let mut scene = dvr_scene::Scene::new();
        let b = button(&mut scene, 0.0, false);
        let snap = scene.snapshot();
        let mut eng = InteractionEngine::new();

        let enter = eng.process(move_(1, 10.0, 10.0), &snap);
        assert!(enter.contains(&Action::Pointer(PointerSignal::Enter(b))));
        assert!(eng.state_of(b).hovered());

        let leave = eng.process(move_(2, 500.0, 500.0), &snap);
        assert!(leave.contains(&Action::Pointer(PointerSignal::Leave(b))));
        assert!(!eng.state_of(b).hovered());
    }

    #[test]
    fn disabled_button_is_not_hit_and_surfaces_disabled_state() {
        let mut scene = dvr_scene::Scene::new();
        let b = button(&mut scene, 0.0, true);
        scene.set_disabled(b, true).unwrap();
        let snap = scene.snapshot();
        let mut eng = InteractionEngine::new();

        eng.process(down(1, 10.0, 10.0), &snap);
        let up = eng.process(up(2, 10.0, 10.0), &snap);
        // Not a click target while disabled.
        assert!(
            !up.iter()
                .any(|a| matches!(a, Action::Pointer(PointerSignal::Click { .. })))
        );
        assert!(eng.state_of(b).disabled());
    }

    #[test]
    fn wheel_and_text_route_to_targets() {
        let mut scene = dvr_scene::Scene::new();
        let b = button(&mut scene, 0.0, true);
        let snap = scene.snapshot();
        let mut eng = InteractionEngine::new();

        let wheel = eng.process(
            InputEvent::Wheel {
                delta: ScrollDelta::Line { x: 0.0, y: -1.0 },
                pos: Vec2::new(10.0, 10.0),
                modifiers: Modifiers::NONE,
                at: 1,
            },
            &snap,
        );
        assert!(matches!(
            wheel.first(),
            Some(Action::Wheel { node: Some(n), .. }) if *n == b
        ));

        eng.process(down(2, 10.0, 10.0), &snap);
        eng.process(up(3, 10.0, 10.0), &snap); // focuses b
        let text = eng.process(InputEvent::TextInput { ch: 'q', at: 4 }, &snap);
        assert!(matches!(
            text.first(),
            Some(Action::TextInput { node: Some(n), ch: 'q' }) if *n == b
        ));
    }

    #[test]
    fn tab_navigates_between_focusable_buttons() {
        let mut scene = dvr_scene::Scene::new();
        let a = button(&mut scene, 0.0, true);
        let b = button(&mut scene, 60.0, true);
        let snap = scene.snapshot();
        let mut eng = InteractionEngine::new();

        // Start on the first, then Tab to the second.
        eng.process(down(1, 10.0, 10.0), &snap);
        eng.process(up(2, 10.0, 10.0), &snap);
        assert_eq!(eng.focused(), Some(a));
        let tab = eng.process(
            InputEvent::KeyDown {
                key: Key::Tab,
                modifiers: Modifiers::NONE,
                at: 3,
            },
            &snap,
        );
        assert!(tab.contains(&Action::Focus(FocusSignal::FocusGained(b))));
        assert_eq!(eng.focused(), Some(b));
    }

    #[test]
    fn window_focus_lost_blurs() {
        let mut scene = dvr_scene::Scene::new();
        let b = button(&mut scene, 0.0, true);
        let snap = scene.snapshot();
        let mut eng = InteractionEngine::new();
        eng.process(down(1, 10.0, 10.0), &snap);
        eng.process(up(2, 10.0, 10.0), &snap);
        assert_eq!(eng.focused(), Some(b));
        let lost = eng.process(InputEvent::FocusLost { at: 3 }, &snap);
        assert!(lost.contains(&Action::Focus(FocusSignal::FocusLost(b))));
        assert_eq!(eng.focused(), None);
    }

    #[test]
    fn selection_flag_is_independent() {
        let mut scene = dvr_scene::Scene::new();
        let b = button(&mut scene, 0.0, false);
        let mut eng = InteractionEngine::new();
        let _ = scene.snapshot();
        assert!(!eng.state_of(b).selected());
        eng.set_selected(b, true);
        assert!(eng.state_of(b).selected());
        assert_eq!(eng.state_of(b), InteractionState::SELECTED);
    }
}
