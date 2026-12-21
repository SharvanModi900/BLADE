//! The interaction-level event model and DOM-style three-phase dispatch.
//!
//! A raw [`InputEvent`] names *what the user did*; dispatch turns it into a stream of *deliveries* along a node
//! route — **capture** from the root down to the target's parent, **target** at the target, then **bubble** back
//! up — handing each to the application's handler and honouring the two controls it returns:
//! [`EventControl::stop_propagation`] and [`EventControl::prevent_default`].
//!
//! Dispatch runs no scene mutation and holds no scene borrow: it walks an already-computed route (from
//! [`crate::hit`] or the focused node's ancestors) and calls a caller-supplied handler. That keeps the engine
//! headless and deterministic, and confines application code to the handler — never inside a low-level scene
//! edit.

use dvr_input::InputEvent;
use dvr_scene::NodeId;

/// Where a delivery sits in the propagation order for its event.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EventPhase {
    /// Rootward leg, root → the target's parent. Ancestors see the event before the target.
    Capture,
    /// The target itself, delivered exactly once.
    Target,
    /// Target-ward leg, the target's parent → root. Ancestors see the event after the target.
    Bubble,
}

/// The application's verdict on one delivery.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct EventControl {
    /// Halt further propagation after this delivery (remaining capture/bubble legs and the rest are skipped).
    pub stop_propagation: bool,
    /// Signal that the default action for this event was consumed (the engine records it; acting on it is the
    /// caller's concern — e.g. suppressing a click so focus is not stolen).
    pub prevent_default: bool,
}

impl EventControl {
    /// Keep propagating, allow the default action.
    pub const PROPAGATE: EventControl = EventControl {
        stop_propagation: false,
        prevent_default: false,
    };
    /// Stop propagation immediately.
    pub const STOP: EventControl = EventControl {
        stop_propagation: true,
        prevent_default: false,
    };
    /// Prevent the default action but keep propagating.
    pub const PREVENT_DEFAULT: EventControl = EventControl {
        stop_propagation: false,
        prevent_default: true,
    };
}

/// One delivery: the source event plus the route context the handler needs.
#[derive(Clone, Copy, Debug)]
pub struct DispatchEvent {
    /// The normalized input event being dispatched.
    pub source: InputEvent,
    /// The deepest node the event was aimed at — stable across every phase.
    pub target: NodeId,
    /// The node this particular delivery is reaching.
    pub current_target: NodeId,
    /// The phase of this delivery.
    pub phase: EventPhase,
}

/// What a full dispatch produced: the ordered deliveries and the aggregate controls.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DispatchOutcome {
    /// Every `(node, phase)` the handler actually received, in delivery order.
    pub visited: Vec<(NodeId, EventPhase)>,
    /// `true` if propagation completed to the root; `false` if a handler stopped it early.
    pub propagated: bool,
    /// `true` if any handler requested `prevent_default`.
    pub default_prevented: bool,
}

/// Dispatch `source` along `route` (ordered root → … → target; the last entry is the target).
///
/// The handler is invoked once per delivery and returns an [`EventControl`]. An empty route delivers nothing.
/// This function borrows neither a scene nor a renderer, so it is trivially testable headless.
pub fn dispatch<F>(source: InputEvent, route: &[NodeId], mut handler: F) -> DispatchOutcome
where
    F: FnMut(&DispatchEvent) -> EventControl,
{
    let mut outcome = DispatchOutcome::default();
    let Some((&target, ancestors)) = route.split_last() else {
        return outcome; // no target: nothing to dispatch to
    };

    // Capture: root down to (but not including) the target.
    for &node in ancestors {
        let control = deliver(
            &mut outcome,
            &mut handler,
            source,
            target,
            node,
            EventPhase::Capture,
        );
        if control.stop_propagation {
            return finish(&mut outcome, false);
        }
    }

    // Target: delivered exactly once.
    let control = deliver(
        &mut outcome,
        &mut handler,
        source,
        target,
        target,
        EventPhase::Target,
    );
    if control.stop_propagation {
        return finish(&mut outcome, false);
    }

    // Bubble: the target's parent back up to the root.
    for &node in ancestors.iter().rev() {
        let control = deliver(
            &mut outcome,
            &mut handler,
            source,
            target,
            node,
            EventPhase::Bubble,
        );
        if control.stop_propagation {
            return finish(&mut outcome, false);
        }
    }

    finish(&mut outcome, true)
}

/// Record a delivery, invoke the handler, and fold `prevent_default` into the running outcome.
fn deliver<F>(
    outcome: &mut DispatchOutcome,
    handler: &mut F,
    source: InputEvent,
    target: NodeId,
    current_target: NodeId,
    phase: EventPhase,
) -> EventControl
where
    F: FnMut(&DispatchEvent) -> EventControl,
{
    outcome.visited.push((current_target, phase));
    let control = handler(&DispatchEvent {
        source,
        target,
        current_target,
        phase,
    });
    outcome.default_prevented |= control.prevent_default;
    control
}

fn finish(outcome: &mut DispatchOutcome, propagated: bool) -> DispatchOutcome {
    outcome.propagated = propagated;
    std::mem::take(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dvr_core::Vec2;
    use dvr_input::Modifiers;

    fn id(i: u32) -> NodeId {
        NodeId::new(i, 0)
    }

    fn move_event() -> InputEvent {
        InputEvent::PointerMove {
            pos: Vec2::new(5.0, 5.0),
            modifiers: Modifiers::NONE,
            at: 1,
        }
    }

    #[test]
    fn empty_route_delivers_nothing() {
        let out = dispatch(move_event(), &[], |_| EventControl::PROPAGATE);
        assert!(out.visited.is_empty());
        assert!(!out.propagated);
    }

    #[test]
    fn three_phase_order_capture_target_bubble() {
        // route root -> container -> button
        let route = [id(0), id(1), id(2)];
        let mut order = Vec::new();
        let out = dispatch(move_event(), &route, |e| {
            order.push((e.current_target, e.phase));
            assert_eq!(e.target, id(2)); // target stable across phases
            EventControl::PROPAGATE
        });
        assert_eq!(
            order,
            vec![
                (id(0), EventPhase::Capture),
                (id(1), EventPhase::Capture),
                (id(2), EventPhase::Target),
                (id(1), EventPhase::Bubble),
                (id(0), EventPhase::Bubble),
            ]
        );
        assert!(out.propagated);
        assert!(!out.default_prevented);
    }

    #[test]
    fn stop_in_capture_prevents_target_and_bubble() {
        let route = [id(0), id(1), id(2)];
        let out = dispatch(move_event(), &route, |e| {
            if e.phase == EventPhase::Capture && e.current_target == id(1) {
                EventControl::STOP
            } else {
                EventControl::PROPAGATE
            }
        });
        // Only root-capture and container-capture delivered; target + bubble skipped.
        assert_eq!(
            out.visited,
            vec![(id(0), EventPhase::Capture), (id(1), EventPhase::Capture)]
        );
        assert!(!out.propagated);
    }

    #[test]
    fn stop_at_target_skips_bubble_only() {
        let route = [id(0), id(1), id(2)];
        let out = dispatch(move_event(), &route, |e| {
            if e.phase == EventPhase::Target {
                EventControl::STOP
            } else {
                EventControl::PROPAGATE
            }
        });
        assert_eq!(
            out.visited,
            vec![
                (id(0), EventPhase::Capture),
                (id(1), EventPhase::Capture),
                (id(2), EventPhase::Target),
            ]
        );
        assert!(!out.propagated);
    }

    #[test]
    fn prevent_default_is_recorded_without_stopping() {
        let route = [id(0), id(1)];
        let out = dispatch(move_event(), &route, |e| {
            if e.phase == EventPhase::Target {
                EventControl::PREVENT_DEFAULT
            } else {
                EventControl::PROPAGATE
            }
        });
        assert!(out.default_prevented);
        assert!(out.propagated);
    }

    #[test]
    fn single_node_route_is_target_only() {
        let route = [id(7)];
        let out = dispatch(move_event(), &route, |_| EventControl::PROPAGATE);
        assert_eq!(out.visited, vec![(id(7), EventPhase::Target)]);
        assert!(out.propagated);
    }
}
