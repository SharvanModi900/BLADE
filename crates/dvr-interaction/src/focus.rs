//! Keyboard focus: ownership, deterministic traversal, stale reconciliation and activation.
//!
//! Focus lives here (rather than in a separate crate) because it is small and inseparable from hit testing and
//! dispatch — a documented deviation from the three-crate sketch. The manager stores exactly one thing, the
//! focused [`NodeId`]; the *ordered candidate set* is derived on demand from a [`SceneSnapshot`] so it always
//! reflects the current revision and can never outlive the nodes it names.
//!
//! Determinism: candidates are the snapshot's `focusable`, non-`disabled` nodes, ordered by
//! `(focus_order, scene pre-order)`. Because the snapshot is a stable pre-order, equal `focus_order` values
//! (the default `0`) fall back to scene order, and a stable sort keeps that guarantee.
//!
//! Safety: a focused node that disappears, or is disabled / made unfocusable, is blurred on the next
//! [`FocusManager::reconcile`] — a stale id can never remain focused. Activation uses a down/up latch so
//! holding a key (auto-repeat `KeyDown`s) fires [`FocusSignal::Activate`] once per press.

use dvr_input::{InputEvent, Key};
use dvr_scene::{NodeId, SceneSnapshot};

/// A focus transition the engine can dispatch to the application.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FocusSignal {
    /// `node` gained keyboard focus.
    FocusGained(NodeId),
    /// `node` lost keyboard focus.
    FocusLost(NodeId),
    /// The focused node was activated from the keyboard (Enter / Space, released).
    Activate(NodeId),
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FocusManager {
    focused: Option<NodeId>,
    /// An activation key (Enter/Space) is currently held — the other half of the down/up latch.
    activation_armed: bool,
}

impl FocusManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn focused(&self) -> Option<NodeId> {
        self.focused
    }

    /// The ordered, eligible focus candidates in `snapshot`.
    pub fn candidates(snapshot: &SceneSnapshot) -> Vec<NodeId> {
        let mut with_order: Vec<(i32, usize, NodeId)> = snapshot
            .nodes()
            .iter()
            .enumerate()
            .filter(|(_, n)| n.interaction.focusable && !n.interaction.disabled)
            .map(|(i, n)| (n.interaction.focus_order, i, n.id))
            .collect();
        // Stable sort by focus_order: equal weights keep their (scene pre-order) index order.
        with_order.sort_by_key(|&(order, _, _)| order);
        with_order.into_iter().map(|(_, _, id)| id).collect()
    }

    /// Re-check the current focus against a fresh snapshot; blur it if it is no longer a valid candidate.
    pub fn reconcile(&mut self, snapshot: &SceneSnapshot) -> Vec<FocusSignal> {
        match self.focused {
            Some(f) if Self::candidates(snapshot).contains(&f) => Vec::new(),
            Some(f) => self.blur_inner(f),
            None => Vec::new(),
        }
    }

    /// Move focus to `node` if it is an eligible candidate. Re-focusing the current node is a no-op.
    pub fn focus(&mut self, snapshot: &SceneSnapshot, node: NodeId) -> Vec<FocusSignal> {
        if !Self::candidates(snapshot).contains(&node) {
            return Vec::new();
        }
        if self.focused == Some(node) {
            return Vec::new();
        }
        let mut out = Vec::new();
        if let Some(prev) = self.focused {
            out.push(FocusSignal::FocusLost(prev));
        }
        self.focused = Some(node);
        self.activation_armed = false;
        out.push(FocusSignal::FocusGained(node));
        out
    }

    /// Clear focus (e.g. the window lost focus, or `Escape`).
    pub fn blur(&mut self) -> Vec<FocusSignal> {
        match self.focused {
            Some(f) => self.blur_inner(f),
            None => Vec::new(),
        }
    }

    fn blur_inner(&mut self, f: NodeId) -> Vec<FocusSignal> {
        self.focused = None;
        self.activation_armed = false;
        vec![FocusSignal::FocusLost(f)]
    }

    /// Advance focus to the next candidate, wrapping. `Tab`.
    pub fn focus_next(&mut self, snapshot: &SceneSnapshot) -> Vec<FocusSignal> {
        self.traverse(snapshot, 1)
    }

    /// Move focus to the previous candidate, wrapping. `Shift+Tab`.
    pub fn focus_previous(&mut self, snapshot: &SceneSnapshot) -> Vec<FocusSignal> {
        self.traverse(snapshot, -1)
    }

    fn traverse(&mut self, snapshot: &SceneSnapshot, step: i32) -> Vec<FocusSignal> {
        let cand = Self::candidates(snapshot);
        if cand.is_empty() {
            return Vec::new();
        }
        let len = cand.len() as i32;
        let base = self
            .focused
            .and_then(|f| cand.iter().position(|&c| c == f))
            .map(|p| p as i32);
        // No current focus (or it left the candidate set): +1 lands on the first, -1 on the last.
        let idx = match base {
            Some(p) => (p + step).rem_euclid(len),
            None => {
                if step >= 0 {
                    0
                } else {
                    len - 1
                }
            }
        };
        let node = cand[idx as usize];
        self.focus(snapshot, node)
    }

    /// Interpret a keyboard event: `Tab`/`Shift+Tab` traverse; Enter/Space activate on release.
    pub fn handle_key(&mut self, event: InputEvent, snapshot: &SceneSnapshot) -> Vec<FocusSignal> {
        match event {
            InputEvent::KeyDown {
                key: Key::Tab,
                modifiers,
                ..
            } => {
                if modifiers.shift() {
                    self.focus_previous(snapshot)
                } else {
                    self.focus_next(snapshot)
                }
            }
            InputEvent::KeyDown { key, .. } if key.is_activation() => {
                // Latch: the first down arms activation; auto-repeat downs are ignored.
                self.activation_armed = true;
                Vec::new()
            }
            InputEvent::KeyUp { key, .. } if key.is_activation() => {
                if self.activation_armed {
                    self.activation_armed = false;
                    self.activate(snapshot)
                } else {
                    Vec::new()
                }
            }
            InputEvent::KeyDown {
                key: Key::Escape, ..
            } => self.blur(),
            _ => Vec::new(),
        }
    }

    /// Emit an activation for the current focus, if one exists and is still eligible.
    pub fn activate(&mut self, snapshot: &SceneSnapshot) -> Vec<FocusSignal> {
        match self.focused {
            Some(f) if Self::candidates(snapshot).contains(&f) => vec![FocusSignal::Activate(f)],
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dvr_core::{Color, Size, Vec2};
    use dvr_scene::node::VisualState;
    use dvr_scene::{NodeKind, Scene};

    /// A scene with three focusable buttons (a, b, c) in that scene order.
    fn focus_scene() -> (Scene, [NodeId; 3]) {
        let mut s = Scene::new();
        let mut ids = [s.root(); 3];
        for (i, slot) in ids.iter_mut().enumerate() {
            let r = s
                .add(
                    NodeKind::Rectangle {
                        color: Color::rgb8(i as u8, 0, 0),
                    },
                    VisualState::at(Vec2::new(i as f32 * 20.0, 0.0), Size::new(10.0, 10.0)),
                )
                .unwrap();
            s.set_focusable(r, true).unwrap();
            *slot = r;
        }
        (s, ids)
    }

    fn tab(shift: bool) -> InputEvent {
        InputEvent::KeyDown {
            key: Key::Tab,
            modifiers: if shift {
                dvr_input::Modifiers::SHIFT
            } else {
                dvr_input::Modifiers::NONE
            },
            at: 0,
        }
    }

    #[test]
    fn candidates_follow_scene_order() {
        let (scene, ids) = focus_scene();
        let snap = scene.snapshot();
        assert_eq!(FocusManager::candidates(&snap), ids.to_vec());
    }

    #[test]
    fn focus_next_wraps_and_emits_transitions() {
        let (scene, ids) = focus_scene();
        let snap = scene.snapshot();
        let mut fm = FocusManager::new();
        assert_eq!(fm.focus_next(&snap), vec![FocusSignal::FocusGained(ids[0])]);
        assert_eq!(
            fm.focus_next(&snap),
            vec![
                FocusSignal::FocusLost(ids[0]),
                FocusSignal::FocusGained(ids[1])
            ]
        );
        fm.focus_next(&snap); // -> ids[2]
        assert_eq!(fm.focused(), Some(ids[2]));
        // wrap back to first
        assert_eq!(
            fm.focus_next(&snap),
            vec![
                FocusSignal::FocusLost(ids[2]),
                FocusSignal::FocusGained(ids[0])
            ]
        );
    }

    #[test]
    fn shift_tab_traverses_backwards() {
        let (scene, ids) = focus_scene();
        let snap = scene.snapshot();
        let mut fm = FocusManager::new();
        // No focus yet: previous lands on last.
        assert_eq!(
            fm.focus_previous(&snap),
            vec![FocusSignal::FocusGained(ids[2])]
        );
        assert_eq!(
            fm.handle_key(tab(true), &snap).first(),
            Some(&FocusSignal::FocusLost(ids[2]))
        );
        assert_eq!(fm.focused(), Some(ids[1]));
    }

    #[test]
    fn focus_order_overrides_scene_order() {
        let (mut scene, ids) = focus_scene();
        // Pull the last button to the front via a negative focus order.
        scene.set_focus_order(ids[2], -1).unwrap();
        let snap = scene.snapshot();
        let cand = FocusManager::candidates(&snap);
        assert_eq!(cand[0], ids[2]);
        assert_eq!(&cand[1..], &ids[0..2]);
    }

    #[test]
    fn disabled_or_unfocusable_node_is_skipped_and_blurred() {
        let (mut scene, ids) = focus_scene();
        let mut snap = scene.snapshot();
        let mut fm = FocusManager::new();
        fm.focus(&snap, ids[1]);
        // Disabling the focused node removes it from candidates and reconciliation blurs it.
        scene.set_disabled(ids[1], true).unwrap();
        snap = scene.snapshot();
        assert!(!FocusManager::candidates(&snap).contains(&ids[1]));
        assert_eq!(fm.reconcile(&snap), vec![FocusSignal::FocusLost(ids[1])]);
        assert_eq!(fm.focused(), None);
    }

    #[test]
    fn removed_focused_node_blurs_on_reconcile() {
        let (mut scene, ids) = focus_scene();
        let mut snap = scene.snapshot();
        let mut fm = FocusManager::new();
        fm.focus(&snap, ids[0]);
        scene.remove_node(ids[0]).unwrap();
        snap = scene.snapshot();
        assert_eq!(fm.reconcile(&snap), vec![FocusSignal::FocusLost(ids[0])]);
        assert_eq!(fm.focused(), None);
    }

    #[test]
    fn focusing_a_non_candidate_is_ignored() {
        let (scene, ids) = focus_scene();
        let snap = scene.snapshot();
        let mut fm = FocusManager::new();
        // The root is not focusable.
        assert!(fm.focus(&snap, scene.root()).is_empty());
        assert_eq!(fm.focused(), None);
        let _ = ids;
    }

    #[test]
    fn activation_latches_on_down_up_once() {
        let (scene, ids) = focus_scene();
        let snap = scene.snapshot();
        let mut fm = FocusManager::new();
        fm.focus(&snap, ids[0]);
        let down = InputEvent::KeyDown {
            key: Key::Space,
            modifiers: dvr_input::Modifiers::NONE,
            at: 1,
        };
        let up = InputEvent::KeyUp {
            key: Key::Space,
            modifiers: dvr_input::Modifiers::NONE,
            at: 2,
        };
        assert!(fm.handle_key(down, &snap).is_empty());
        // A repeat KeyDown while held does not re-arm anything harmful.
        assert!(fm.handle_key(down, &snap).is_empty());
        assert_eq!(
            fm.handle_key(up, &snap),
            vec![FocusSignal::Activate(ids[0])]
        );
        // A stray KeyUp with no preceding (armed) KeyDown does not activate.
        assert!(fm.handle_key(up, &snap).is_empty());
    }
}
