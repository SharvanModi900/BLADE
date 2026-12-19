//! A platform-neutral input vocabulary.
//!
//! Higher layers (hit-testing, widgets, the eventual DVR-IR) must not have to name winit types. This module
//! translates the subset of window events a UI cares about into [`InputEvent`]s expressed in DVR's own
//! vocabulary ([`Vec2`] in logical pixels, [`MouseButton`], [`ScrollDelta`]). Keeping the translation here
//! means the mapping is one place, testable, and replaceable if the backend windowing layer ever changes.

use dvr_core::Vec2;
use winit::event::{ElementState, MouseScrollDelta, WindowEvent};

/// Which physical mouse button an event refers to, collapsed to what a UI distinguishes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    /// Any button beyond the primary three; carried so a handler can still ignore it explicitly.
    Back,
    Forward,
    Other(u16),
}

/// A scroll amount. winit distinguishes discrete "lines" (a notched wheel) from continuous "pixels" (a
/// trackpad); preserving that lets a scroller pick its own feel rather than guess.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScrollDelta {
    Line { x: f32, y: f32 },
    Pixel { x: f32, y: f32 },
}

/// The window-level input events a DVR application receives, in logical coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum InputEvent {
    CursorMoved { pos: Vec2 },
    MousePress { button: MouseButton },
    MouseRelease { button: MouseButton },
    MouseWheel { delta: ScrollDelta },
}

impl InputEvent {
    /// Translate one winit [`WindowEvent`] into a DVR [`InputEvent`], or `None` if it is a non-input event
    /// (resize, redraw, close) handled elsewhere, or an input kind not yet modelled.
    pub(crate) fn from_window_event(event: &WindowEvent) -> Option<InputEvent> {
        match event {
            WindowEvent::CursorMoved { position, .. } => Some(InputEvent::CursorMoved {
                pos: logical_to_vec2(position.x, position.y),
            }),
            WindowEvent::MouseInput { state, button, .. } => {
                let button = from_winit_button(*button);
                Some(match state {
                    ElementState::Pressed => InputEvent::MousePress { button },
                    ElementState::Released => InputEvent::MouseRelease { button },
                })
            }
            WindowEvent::MouseWheel { delta, .. } => Some(InputEvent::MouseWheel {
                delta: from_winit_delta(delta),
            }),
            _ => None,
        }
    }
}

/// winit reports cursor position in logical pixels as `f64`; the runtime works in `f32`.
fn logical_to_vec2(x: f64, y: f64) -> Vec2 {
    Vec2::new(x as f32, y as f32)
}

fn from_winit_delta(delta: &MouseScrollDelta) -> ScrollDelta {
    match delta {
        MouseScrollDelta::LineDelta(x, y) => ScrollDelta::Line { x: *x, y: *y },
        MouseScrollDelta::PixelDelta(p) => ScrollDelta::Pixel {
            x: p.x as f32,
            y: p.y as f32,
        },
    }
}

fn from_winit_button(button: winit::event::MouseButton) -> MouseButton {
    use winit::event::MouseButton as W;
    match button {
        W::Left => MouseButton::Left,
        W::Right => MouseButton::Right,
        W::Middle => MouseButton::Middle,
        W::Back => MouseButton::Back,
        W::Forward => MouseButton::Forward,
        W::Other(n) => MouseButton::Other(n),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::dpi::PhysicalPosition;
    use winit::event::MouseButton as W;

    #[test]
    fn logical_cursor_maps_to_f32_vec2() {
        assert_eq!(logical_to_vec2(12.5, 34.25), Vec2::new(12.5, 34.25));
        // f64 -> f32 keeps the values a window position actually uses.
        assert_eq!(logical_to_vec2(0.0, 1920.0), Vec2::new(0.0, 1920.0));
    }

    #[test]
    fn button_mapping_covers_the_physical_buttons() {
        assert_eq!(from_winit_button(W::Left), MouseButton::Left);
        assert_eq!(from_winit_button(W::Right), MouseButton::Right);
        assert_eq!(from_winit_button(W::Middle), MouseButton::Middle);
        assert_eq!(from_winit_button(W::Back), MouseButton::Back);
        assert_eq!(from_winit_button(W::Forward), MouseButton::Forward);
        assert_eq!(from_winit_button(W::Other(5)), MouseButton::Other(5));
    }

    #[test]
    fn wheel_preserves_line_versus_pixel() {
        assert_eq!(
            from_winit_delta(&MouseScrollDelta::LineDelta(0.0, -3.0)),
            ScrollDelta::Line { x: 0.0, y: -3.0 }
        );
        assert_eq!(
            from_winit_delta(&MouseScrollDelta::PixelDelta(PhysicalPosition {
                x: 1.0,
                y: 2.0
            })),
            ScrollDelta::Pixel { x: 1.0, y: 2.0 }
        );
    }
}
