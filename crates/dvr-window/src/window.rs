//! The window handle and the logical/physical size arithmetic around HiDPI.
//!
//! A swapchain is sized in *physical* pixels while layout is authored in *logical* pixels; the ratio is the
//! scale factor, which changes when a window moves between monitors. All of that conversion lives here as
//! small pure functions (so it can be unit-tested without a display) wrapped by [`WindowContext`], the value
//! an application is handed on every callback.

use dvr_core::{Error, Result, RuntimeConfig, Size};
use std::sync::Arc;
use winit::dpi::LogicalSize;
use winit::event_loop::ActiveEventLoop;
use winit::window::Window;

/// Divide a physical extent by a scale factor to recover logical units.
///
/// A non-positive or non-finite scale (which some platforms report transiently) is treated as 1.0 so the
/// result is never `NaN`/infinite and downstream layout cannot be poisoned by a bad HiDPI reading.
pub(crate) fn physical_to_logical(px: u32, py: u32, scale: f64) -> Size {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    } as f32;
    Size::new(px as f32 / scale, py as f32 / scale)
}

/// The physical pixel dimensions to size a swapchain or glyph atlas by, rounded and floored to at least one.
///
/// Public because a render layer sizing GPU resources from a logical extent and a scale factor should use
/// the same rounding rule as the window rather than reinvent it.
pub fn to_physical(logical: Size, scale: f64) -> (u32, u32) {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    } as f32;
    let w = (logical.width.max(1.0) * scale).round() as u32;
    let h = (logical.height.max(1.0) * scale).round() as u32;
    (w.max(1), h.max(1))
}

/// A view of the live window handed to the application on every event.
///
/// It owns an [`Arc`] of the winit window so it is a plain `'static` value (no borrow tied to the event
/// callback), and it carries the current scale factor so size queries are consistent. [`WindowContext::window`]
/// yields that `Arc<Window>`; `dvr-render` clones it into `wgpu::Instance::create_surface`, which — because
/// `Arc<Window>` satisfies wgpu's `DisplayAndWindowHandle` bound — yields a `Surface<'static>`. This is the
/// one deliberate bridge between the windowing and rendering layers, and why this crate needs no GPU dependency.
pub struct WindowContext {
    window: Arc<Window>,
    scale: f64,
}

impl WindowContext {
    /// Create from a live window, reading its current scale factor.
    pub(crate) fn new(window: Arc<Window>) -> Self {
        let scale = window.scale_factor();
        WindowContext { window, scale }
    }

    /// The shared platform window; clone the `Arc` into `wgpu::Instance::create_surface` for a
    /// `Surface<'static>`.
    pub fn window(&self) -> &Arc<Window> {
        &self.window
    }

    /// The underlying winit window (dereferenced from [`WindowContext::window`]).
    pub fn raw(&self) -> &Window {
        &self.window
    }

    /// Current HiDPI scale factor (1.0 at 100%, 1.5 at 150%, ...).
    pub fn scale_factor(&self) -> f64 {
        self.scale
    }

    /// Client-area size in logical pixels — the space layout is authored in.
    pub fn logical_size(&self) -> Size {
        let p = self.window.inner_size();
        physical_to_logical(p.width, p.height, self.scale)
    }

    /// Client-area size in physical pixels — what the swapchain and render targets are sized to.
    pub fn physical_size(&self) -> (u32, u32) {
        let p = self.window.inner_size();
        (p.width.max(1), p.height.max(1))
    }

    /// `Some((w, h))` in physical pixels when the window is drawable, or `None` when minimised (a zero
    /// extent, on which no swapchain can be built and nothing should be drawn).
    pub fn framebuffer_size(&self) -> Option<(u32, u32)> {
        let p = self.window.inner_size();
        if p.width == 0 || p.height == 0 {
            None
        } else {
            Some((p.width, p.height))
        }
    }

    /// Ask the compositor for another redraw; call this each frame from a draw callback to keep animating.
    pub fn request_redraw(&self) {
        self.window.request_redraw();
    }

    /// Request a new logical size (e.g. to fit content); the OS may adjust it and report back via resize.
    pub fn set_logical_size(&self, size: Size) {
        let _ = self
            .window
            .request_inner_size(LogicalSize::new(size.width as f64, size.height as f64));
    }
}

/// Build a winit window from a validated [`RuntimeConfig`], shared so a `'static` surface can borrow it.
pub(crate) fn build_window(
    event_loop: &ActiveEventLoop,
    config: &RuntimeConfig,
) -> Result<Arc<Window>> {
    config
        .validate()
        .map_err(|e| Error::Window(e.to_string()))?;
    let attributes = Window::default_attributes()
        .with_title(&config.title)
        .with_resizable(config.resizable)
        .with_inner_size(LogicalSize::new(
            config.size.width as f64,
            config.size.height as f64,
        ));
    event_loop
        .create_window(attributes)
        .map(Arc::new)
        .map_err(|e| Error::Window(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_to_logical_divides_by_scale() {
        assert_eq!(
            physical_to_logical(1920, 1080, 1.0),
            Size::new(1920.0, 1080.0)
        );
        assert_eq!(
            physical_to_logical(1920, 1080, 2.0),
            Size::new(960.0, 540.0)
        );
        let s = physical_to_logical(150, 100, 1.5);
        assert!((s.width - 100.0).abs() < 1e-3);
        assert!((s.height - 66.666_664).abs() < 1e-3);
    }

    #[test]
    fn bad_scale_is_treated_as_one() {
        for scale in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let s = physical_to_logical(800, 600, scale);
            assert_eq!(s, Size::new(800.0, 600.0));
            assert!(s.width.is_finite() && s.height.is_finite());
        }
    }

    #[test]
    fn to_physical_rounds_and_never_returns_zero() {
        assert_eq!(to_physical(Size::new(100.0, 50.0), 2.0), (200, 100));
        assert_eq!(to_physical(Size::new(100.0, 50.0), 1.5), (150, 75));
        // A collapsed logical size still yields a drawable 1x1 framebuffer.
        assert_eq!(to_physical(Size::new(0.0, 0.0), 1.0), (1, 1));
    }

    #[test]
    fn round_trip_scale_stable_at_integer_factors() {
        let scale = 2.0;
        let logical = Size::new(1280.0, 720.0);
        let (pw, ph) = to_physical(logical, scale);
        assert_eq!(physical_to_logical(pw, ph, scale), logical);
    }
}
