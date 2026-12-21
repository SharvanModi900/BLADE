//! Pointer lifecycle recognition: hover, press, click / double-click, capture and cancel.
//!
//! [`PointerTracker`] turns a stream of raw pointer [`InputEvent`]s — resolved against the current frame by a
//! [`HitTester`] — into higher-level [`PointerSignal`]s an application reacts to. It owns only *transient*
//! pointer state (what is hovered, what is pressed, the last click, an active capture); it never touches the
//! scene. Two correctness rules the spec demands are encoded directly here:
//!
//! * **A click is earned, not implied.** A [`PointerSignal::Click`] fires only when the release resolves to the
//!   *same* node that took the press — so releasing outside the original target, or over a target that has since
//!   been removed or disabled, produces no click.
//! * **Double-click is deterministic.** Given the monotonic timestamps and positions carried on the events, a
//!   second qualifying click within both a time and distance window emits [`PointerSignal::DoubleClick`]; no
//!   wall-clock or platform heuristic is consulted.

use dvr_core::Vec2;
use dvr_input::{InputEvent, PointerButton};
use dvr_scene::NodeId;

use crate::hit::HitTester;

/// A recognised pointer interaction, ready for dispatch or application handling.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PointerSignal {
    /// The pointer began hovering `node`.
    Enter(NodeId),
    /// The pointer stopped hovering `node`.
    Leave(NodeId),
    /// A button was pressed over `node`.
    Down { node: NodeId, button: PointerButton },
    /// A button was released over `node`.
    Up { node: NodeId, button: PointerButton },
    /// A press and release completed on the same `node`.
    Click { node: NodeId, button: PointerButton },
    /// A second `Click` on the same node/button within the double-click window.
    DoubleClick { node: NodeId, button: PointerButton },
    /// A pressed interaction on `node` was aborted (system cancel / focus loss); never yields a click.
    Cancel { node: NodeId, button: PointerButton },
}

/// Tuning for click recognition. Defaults match a conventional desktop double-click.
#[derive(Clone, Copy, Debug)]
pub struct PointerConfig {
    /// Maximum gap (µs) between two clicks for the second to count as a double-click.
    pub double_click_interval_us: u64,
    /// Maximum pointer travel between the two clicks (in logical px) for a double-click.
    pub double_click_distance: f32,
}

impl Default for PointerConfig {
    fn default() -> Self {
        PointerConfig {
            double_click_interval_us: 400_000, // 400 ms
            double_click_distance: 6.0,
        }
    }
}

/// Transient pointer state and a signal generator. Build one per pointer and feed it every pointer [`InputEvent`].
#[derive(Clone, Debug)]
pub struct PointerTracker {
    config: PointerConfig,
    hovered: Option<NodeId>,
    pressed: Vec<(PointerButton, NodeId)>,
    /// `(node, button, time, position)` of the most recent click, for double-click detection.
    last_click: Option<(NodeId, PointerButton, u64, Vec2)>,
    /// A node that has grabbed the pointer: while set, every pointer event targets it and hover tracking pauses.
    capture: Option<NodeId>,
}

impl Default for PointerTracker {
    fn default() -> Self {
        PointerTracker::new(PointerConfig::default())
    }
}

impl PointerTracker {
    pub fn new(config: PointerConfig) -> Self {
        PointerTracker {
            config,
            hovered: None,
            pressed: Vec::new(),
            last_click: None,
            capture: None,
        }
    }

    /// The node currently hovered, if any.
    pub fn hovered(&self) -> Option<NodeId> {
        self.hovered
    }
    /// The node currently holding pointer capture, if any.
    pub fn capture(&self) -> Option<NodeId> {
        self.capture
    }
    /// Whether some button is currently pressed with `node` as its press target.
    pub fn is_pressed(&self, node: NodeId) -> bool {
        self.pressed.iter().any(|&(_, n)| n == node)
    }
    /// Request (or clear) an explicit pointer capture. Setting capture stops hover tracking until it is cleared.
    pub fn set_capture(&mut self, node: Option<NodeId>) {
        self.capture = node;
    }

    /// Consume one pointer event against the current frame and return the resulting signals, in order.
    pub fn process(&mut self, event: InputEvent, hit: &HitTester) -> Vec<PointerSignal> {
        match event {
            InputEvent::PointerMove { pos, .. } => self.on_move(pos, hit),
            InputEvent::PointerEnter { pos, .. } => self.on_move(pos, hit),
            InputEvent::PointerDown { button, pos, .. } => self.on_down(button, pos, hit),
            InputEvent::PointerUp {
                button, pos, at, ..
            } => self.on_up(button, pos, at, hit),
            InputEvent::PointerLeave { .. } => self.on_leave(),
            InputEvent::PointerCancel { button, .. } => self.on_cancel(button),
            // Keyboard / wheel / focus events are not pointer-lifecycle concerns; the wheel scrolls are routed by
            // the engine directly. Ignore them here.
            _ => Vec::new(),
        }
    }

    /// Resolve the effective target for a position, honouring an active capture. A capture whose node has
    /// vanished from the frame is dropped, and the position is hit-tested normally.
    fn resolve(&mut self, pos: Vec2, hit: &HitTester) -> Option<NodeId> {
        if let Some(cap) = self.capture {
            if hit.contains(cap) {
                return Some(cap);
            }
            self.capture = None; // stale capture target was removed
        }
        hit.hit(pos)
    }

    fn on_move(&mut self, pos: Vec2, hit: &HitTester) -> Vec<PointerSignal> {
        // While captured, hover is frozen on the capture node — no enter/leave until release.
        if self.capture.is_some() {
            return Vec::new();
        }
        let next = hit.hit(pos);
        self.set_hover(next)
    }

    /// Transition hover from the current node to `next`, emitting leave-then-enter signals.
    fn set_hover(&mut self, next: Option<NodeId>) -> Vec<PointerSignal> {
        if self.hovered == next {
            return Vec::new();
        }
        let mut out = Vec::new();
        if let Some(prev) = self.hovered.take() {
            out.push(PointerSignal::Leave(prev));
        }
        if let Some(node) = next {
            out.push(PointerSignal::Enter(node));
        }
        self.hovered = next;
        out
    }

    fn on_down(&mut self, button: PointerButton, pos: Vec2, hit: &HitTester) -> Vec<PointerSignal> {
        let Some(node) = self.resolve(pos, hit) else {
            return Vec::new();
        };
        self.pressed.push((button, node));
        vec![PointerSignal::Down { node, button }]
    }

    fn on_up(
        &mut self,
        button: PointerButton,
        pos: Vec2,
        at: u64,
        hit: &HitTester,
    ) -> Vec<PointerSignal> {
        let down_node = self
            .pressed
            .iter()
            .position(|&(b, _)| b == button)
            .map(|i| {
                let (_, n) = self.pressed.remove(i);
                n
            });
        let up_node = self.resolve(pos, hit);
        let mut out = Vec::new();
        if let Some(node) = up_node {
            out.push(PointerSignal::Up { node, button });
        }
        // A click needs press and release on the same, still-present node.
        if let (Some(down), Some(up)) = (down_node, up_node) {
            if down == up {
                out.push(PointerSignal::Click { node: up, button });
                if self.record_click(up, button, at, pos) {
                    out.push(PointerSignal::DoubleClick { node: up, button });
                }
            } else {
                // Released on a different node: the prior click chain is broken.
                self.last_click = None;
            }
        }
        out
    }

    /// Track the click for double detection; return `true` if this click completed a double. A completed double
    /// clears the chain so the next click starts fresh (click, double, click, double, ... as in DOM).
    fn record_click(&mut self, node: NodeId, button: PointerButton, at: u64, pos: Vec2) -> bool {
        let max_d_sq = self.config.double_click_distance * self.config.double_click_distance;
        let is_double = match self.last_click {
            Some((ln, lb, ltime, lpos))
                if ln == node
                    && lb == button
                    && at >= ltime
                    && at - ltime <= self.config.double_click_interval_us =>
            {
                let d = pos - lpos;
                d.dot(d) <= max_d_sq
            }
            _ => false,
        };
        if is_double {
            self.last_click = None;
        } else {
            self.last_click = Some((node, button, at, pos));
        }
        is_double
    }

    fn on_leave(&mut self) -> Vec<PointerSignal> {
        // The cursor left the window: hover ends and any held capture is released (the pointer is gone).
        let mut out = Vec::new();
        if self.capture.is_some() {
            self.capture = None;
        }
        out.extend(self.set_hover(None));
        out
    }

    fn on_cancel(&mut self, button: PointerButton) -> Vec<PointerSignal> {
        let idx = self.pressed.iter().position(|&(b, _)| b == button);
        match idx {
            Some(i) => {
                let (_, node) = self.pressed.remove(i);
                self.last_click = None;
                vec![PointerSignal::Cancel { node, button }]
            }
            None => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dvr_core::{Color, Size};
    use dvr_scene::node::VisualState;
    use dvr_scene::{NodeKind, Scene};

    fn at(_t: u64, pos: [f32; 2]) -> Vec2 {
        Vec2::new(pos[0], pos[1])
    }

    fn button_scene() -> (Scene, NodeId) {
        let mut s = Scene::new();
        let b = s
            .add(
                NodeKind::Rectangle {
                    color: Color::rgb8(1, 2, 3),
                },
                VisualState::at(Vec2::new(0.0, 0.0), Size::new(50.0, 50.0)),
            )
            .unwrap();
        (s, b)
    }

    fn move_to(t: u64, x: f32, y: f32) -> InputEvent {
        InputEvent::PointerMove {
            pos: Vec2::new(x, y),
            modifiers: Default::default(),
            at: t,
        }
    }

    #[test]
    fn hover_emits_enter_and_leave() {
        let (scene, b) = button_scene();
        let snap = scene.snapshot();
        let hit = HitTester::new(&snap);
        let mut tr = PointerTracker::default();

        assert_eq!(
            tr.process(move_to(1, 10.0, 10.0), &hit),
            vec![PointerSignal::Enter(b)]
        );
        // Moving inside the same node emits nothing.
        assert!(tr.process(move_to(2, 20.0, 20.0), &hit).is_empty());
        // Leaving to empty space emits Leave only (no Enter).
        assert_eq!(
            tr.process(move_to(3, 100.0, 100.0), &hit),
            vec![PointerSignal::Leave(b)]
        );
    }

    #[test]
    fn click_requires_same_target_down_and_up() {
        let (scene, b) = button_scene();
        let snap = scene.snapshot();
        let hit = HitTester::new(&snap);
        let mut tr = PointerTracker::default();
        let down = InputEvent::PointerDown {
            button: PointerButton::Primary,
            pos: at(0, [10.0, 10.0]),
            modifiers: Default::default(),
            at: 10,
        };
        let up_same = InputEvent::PointerUp {
            button: PointerButton::Primary,
            pos: at(0, [12.0, 12.0]),
            modifiers: Default::default(),
            at: 20,
        };
        let signals = tr
            .process(down, &hit)
            .into_iter()
            .chain(tr.process(up_same, &hit))
            .collect::<Vec<_>>();
        assert!(signals.contains(&PointerSignal::Down {
            node: b,
            button: PointerButton::Primary
        }));
        assert!(signals.contains(&PointerSignal::Click {
            node: b,
            button: PointerButton::Primary
        }));
    }

    #[test]
    fn release_outside_target_yields_no_click() {
        let (scene, b) = button_scene();
        let snap = scene.snapshot();
        let hit = HitTester::new(&snap);
        let mut tr = PointerTracker::default();
        let down = InputEvent::PointerDown {
            button: PointerButton::Primary,
            pos: at(0, [10.0, 10.0]),
            modifiers: Default::default(),
            at: 10,
        };
        // Release far away resolves to no node -> Up not emitted, no Click.
        let up_outside = InputEvent::PointerUp {
            button: PointerButton::Primary,
            pos: at(0, [500.0, 500.0]),
            modifiers: Default::default(),
            at: 20,
        };
        tr.process(down, &hit);
        let up_signals = tr.process(up_outside, &hit);
        assert!(
            !up_signals
                .iter()
                .any(|s| matches!(s, PointerSignal::Click { .. }))
        );
        assert_eq!(tr.hovered(), None);
        let _ = b;
    }

    #[test]
    fn double_click_within_window() {
        let (scene, b) = button_scene();
        let snap = scene.snapshot();
        let hit = HitTester::new(&snap);
        let mut tr = PointerTracker::new(PointerConfig {
            double_click_interval_us: 1000,
            double_click_distance: 5.0,
        });
        let click_pair = |t0: u64, t1: u64, tr: &mut PointerTracker| {
            let d = InputEvent::PointerDown {
                button: PointerButton::Primary,
                pos: at(0, [10.0, 10.0]),
                modifiers: Default::default(),
                at: t0,
            };
            let u = InputEvent::PointerUp {
                button: PointerButton::Primary,
                pos: at(0, [11.0, 10.0]),
                modifiers: Default::default(),
                at: t1,
            };
            tr.process(d, &hit);
            tr.process(u, &hit)
        };
        let first = click_pair(10, 20, &mut tr);
        assert!(first.contains(&PointerSignal::Click {
            node: b,
            button: PointerButton::Primary
        }));
        assert!(
            !first
                .iter()
                .any(|s| matches!(s, PointerSignal::DoubleClick { .. }))
        );
        let second = click_pair(30, 40, &mut tr);
        assert!(second.contains(&PointerSignal::DoubleClick {
            node: b,
            button: PointerButton::Primary
        }));
    }

    #[test]
    fn capture_pins_target_and_freezes_hover() {
        let (scene, b) = button_scene();
        let snap = scene.snapshot();
        let hit = HitTester::new(&snap);
        let mut tr = PointerTracker::default();
        tr.set_capture(Some(b));
        // Even a move to empty space (no hit) targets the capture node and emits no hover change.
        let down = InputEvent::PointerDown {
            button: PointerButton::Secondary,
            pos: at(0, [999.0, 999.0]),
            modifiers: Default::default(),
            at: 5,
        };
        let signals = tr.process(down, &hit);
        assert_eq!(
            signals,
            vec![PointerSignal::Down {
                node: b,
                button: PointerButton::Secondary
            }]
        );
        assert_eq!(tr.capture(), Some(b));
    }

    #[test]
    fn cancel_clears_press_and_emits_cancel() {
        let (scene, b) = button_scene();
        let snap = scene.snapshot();
        let hit = HitTester::new(&snap);
        let mut tr = PointerTracker::default();
        let down = InputEvent::PointerDown {
            button: PointerButton::Primary,
            pos: at(0, [10.0, 10.0]),
            modifiers: Default::default(),
            at: 10,
        };
        tr.process(down, &hit);
        let cancel = InputEvent::PointerCancel {
            button: PointerButton::Primary,
            at: 15,
        };
        assert_eq!(
            tr.process(cancel, &hit),
            vec![PointerSignal::Cancel {
                node: b,
                button: PointerButton::Primary
            }]
        );
    }
}
