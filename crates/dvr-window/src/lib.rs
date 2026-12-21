//! # dvr-window
//!
//! The windowing layer of **DVR**, UAR's native GPU rendering stack. It owns a [winit] window and its event
//! loop and translates the platform's stream of events into a small, application-facing vocabulary:
//! resize, HiDPI scale change, redraw and mouse input, all expressed in DVR's own logical-pixel geometry.
//!
//! It deliberately depends on no GPU crate. The one bridge to rendering is [`WindowContext::raw`], which
//! hands out the platform window so `dvr-render` can create a surface from it. That keeps the painting
//! backend swappable (and the windowing layer independently testable) while a single composition root — an
//! example or the UAR app shell — wires the two together.
//!
//! ## Driving a window
//!
//! Implement [`WindowDelegate`] and hand it to [`run`]. The loop creates the window, calls
//! [`WindowDelegate::on_ready`] once so the app can build its GPU resources, then dispatches [`InputEvent`]s,
//! resize/scale notifications and [`WindowDelegate::on_draw`] ticks until the window closes. Returning an
//! `Err` from any callback exits the loop and surfaces through [`run`]'s `Result`.
//!
//! [winit]: https://docs.rs/winit

mod input;
mod normalized;
mod window;

pub use input::{InputEvent, MouseButton, ScrollDelta};
pub use window::{WindowContext, to_physical};

use dvr_core::{Error, Result, RuntimeConfig};
use normalized::InputTranslator;
use std::sync::Arc;
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::{Window, WindowId};

/// The application's hook into the window lifecycle. Every method has a default no-op except
/// [`WindowDelegate::on_draw`], which must produce a frame.
#[allow(unused_variables)]
pub trait WindowDelegate {
    /// Called once, after the window exists, before the first draw. Build the renderer/surface here.
    fn on_ready(&mut self, ctx: &WindowContext) -> Result<()> {
        Ok(())
    }

    /// The window's size changed (user drag, maximize). Reconfigure the swapchain and mark dirty.
    fn on_resize(&mut self, ctx: &WindowContext) -> Result<()> {
        Ok(())
    }

    /// The HiDPI scale factor changed (moved between displays). Physical size and glyph DPI shift.
    fn on_scale_factor(&mut self, ctx: &WindowContext) -> Result<()> {
        Ok(())
    }

    /// A mouse/scroll event, already translated into DVR's logical coordinates.
    fn on_input(&mut self, ctx: &WindowContext, event: InputEvent) -> Result<()> {
        Ok(())
    }

    /// A normalized, winit-free [`dvr_input::InputEvent`] (Milestone 4). Delivered alongside [`WindowDelegate::on_input`]
    /// for the same window event, covering pointer, keyboard, modifiers, focus and cursor enter/leave — the
    /// vocabulary the interaction engine speaks. Defaults to a no-op so pointer-only apps are unaffected.
    fn on_normalized(&mut self, ctx: &WindowContext, event: dvr_input::InputEvent) -> Result<()> {
        Ok(())
    }

    /// Draw one frame. Call [`WindowContext::request_redraw`] to be scheduled again.
    fn on_draw(&mut self, ctx: &WindowContext) -> Result<()>;

    /// The window is closing; release GPU resources that must be dropped before the window.
    fn on_close(&mut self, ctx: &WindowContext) {}
}

/// Internal bridge from winit's [`ApplicationHandler`] callbacks to a borrowed [`WindowDelegate`]. It owns
/// the window and the loop state, so the delegate can be a plain `&mut dyn` borrow rather than `'static`.
struct Loop<'a> {
    config: RuntimeConfig,
    window: Option<Arc<Window>>,
    ready: bool,
    delegate: &'a mut dyn WindowDelegate,
    /// Adapts the winit event stream into `dvr-input`'s normalized vocabulary (tracks modifiers + last cursor).
    translator: InputTranslator,
    /// A delegate or window-creation error, surfaced from [`run`] after the loop terminates.
    failure: Option<Error>,
}

impl ApplicationHandler for Loop<'_> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.failure.is_some() {
            return;
        }
        // Build the window the first time the event loop is ready to hand us an ActiveEventLoop.
        if self.window.is_none() {
            match window::build_window(event_loop, &self.config) {
                Ok(w) => self.window = Some(w),
                Err(e) => {
                    self.failure = Some(e);
                    event_loop.exit();
                    return;
                }
            }
        }
        // Hand the app its one setup opportunity, then request the first frame.
        let ctx = WindowContext::new(self.window.clone().expect("window set above"));
        if !self.ready {
            self.ready = true;
            if let Err(e) = self.delegate.on_ready(&ctx) {
                self.failure = Some(e);
                event_loop.exit();
                return;
            }
        }
        ctx.request_redraw();
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if self.failure.is_some() {
            return;
        }
        let Some(win) = self.window.clone() else {
            return;
        };
        if win.id() != id {
            return;
        }
        let ctx = WindowContext::new(win);
        // Milestone-4 path first: deliver the normalized vocabulary (pointer/keyboard/focus/modifiers).
        for nev in self.translator.translate(&event) {
            if let Err(e) = self.delegate.on_normalized(&ctx, nev) {
                self.failure = Some(e);
                event_loop.exit();
                return;
            }
        }
        let outcome = match &event {
            WindowEvent::Resized(_) => self.delegate.on_resize(&ctx),
            WindowEvent::ScaleFactorChanged { .. } => self.delegate.on_scale_factor(&ctx),
            WindowEvent::RedrawRequested => match self.delegate.on_draw(&ctx) {
                // Re-arm the next frame; a UI animates by asking to be redrawn after drawing.
                Ok(()) => {
                    ctx.request_redraw();
                    Ok(())
                }
                Err(e) => Err(e),
            },
            WindowEvent::CloseRequested => {
                self.delegate.on_close(&ctx);
                event_loop.exit();
                Ok(())
            }
            other => match InputEvent::from_window_event(other) {
                Some(ie) => self.delegate.on_input(&ctx, ie),
                None => Ok(()),
            },
        };
        if let Err(e) = outcome {
            self.failure = Some(e);
            event_loop.exit();
        }
    }
}

/// Create a window from `config` and run its event loop, routing events to `delegate`, until the window is
/// closed or a callback returns an error. Blocks for the lifetime of the window.
pub fn run(config: RuntimeConfig, delegate: &mut dyn WindowDelegate) -> Result<()> {
    let event_loop = EventLoop::new().map_err(|e| Error::Window(e.to_string()))?;
    // Redraw only when asked: on_draw re-requests, so animation stays smooth and idle costs nothing.
    event_loop.set_control_flow(ControlFlow::Wait);

    let mut app = Loop {
        config,
        window: None,
        ready: false,
        delegate,
        translator: InputTranslator::new(),
        failure: None,
    };
    event_loop
        .run_app(&mut app)
        .map_err(|e| Error::Window(e.to_string()))?;

    match app.failure {
        Some(e) => Err(e),
        None => Ok(()),
    }
}
