//! Declarative runtime configuration.
//!
//! [`RuntimeConfig`] is the plain-data description of how a window should come up: its title, initial
//! size, whether the user may resize it, the colour the frame is cleared to before anything is drawn, and
//! how frames are handed to the display. It is intentionally free of any windowing or GPU type — the
//! `dvr-window` and `dvr-render` crates translate it into their own vocabulary, so an application can
//! describe what it wants without depending on winit or wgpu.

use crate::color::Color;
use crate::geometry::Size;

/// How a presented frame reaches the display.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PresentMode {
    /// Wait for a vertical blank before swapping; no tearing, latency bounded by the refresh rate. The
    /// safe default for a UI.
    #[default]
    Vsync,
    /// Present immediately. Lowest latency, may tear; the fallback when a backend cannot honour vsync.
    Immediate,
    /// Present at most once per refresh, dropping intermediate frames. Better for variable-rate displays.
    Mailbox,
}

/// The settings that bring a DVR window and its first frame into being.
#[derive(Clone, Debug, PartialEq)]
pub struct RuntimeConfig {
    /// Window title shown by the OS.
    pub title: String,
    /// Initial logical size of the client area.
    pub size: Size,
    /// Whether the user may resize the window.
    pub resizable: bool,
    /// Colour every frame is cleared to before anything is drawn.
    pub clear_color: Color,
    /// How frames are presented.
    pub present_mode: PresentMode,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        RuntimeConfig {
            title: "DVR".to_string(),
            // A modest 1:1-ish default that fits any laptop without assuming a specific display.
            size: Size::new(1024.0, 768.0),
            resizable: true,
            clear_color: Color::rgb8(24, 24, 28),
            present_mode: PresentMode::default(),
        }
    }
}

impl RuntimeConfig {
    /// A window with the given title and size, everything else default.
    pub fn new(title: impl Into<String>, size: Size) -> Self {
        RuntimeConfig {
            title: title.into(),
            size,
            ..RuntimeConfig::default()
        }
    }

    pub fn with_resizable(mut self, resizable: bool) -> Self {
        self.resizable = resizable;
        self
    }

    pub fn with_clear_color(mut self, color: Color) -> Self {
        self.clear_color = color;
        self
    }

    pub fn with_present_mode(mut self, present_mode: PresentMode) -> Self {
        self.present_mode = present_mode;
        self
    }

    /// Reject configurations the windowing layer cannot honour: a window must have a positive extent and a
    /// title (even if empty is cosmetically odd, a non-finite size is fatal to a swapchain).
    pub fn validate(&self) -> crate::error::Result<()> {
        if !self.size.width.is_finite() || !self.size.height.is_finite() || self.size.is_empty() {
            return Err(crate::error::Error::Config(format!(
                "window size must be finite and positive, got {}x{}",
                self.size.width, self.size.height
            )));
        }
        if !self.clear_color.a.is_finite() {
            return Err(crate::error::Error::Config(
                "clear colour alpha must be finite".into(),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_a_resizable_1024x768_window() {
        let c = RuntimeConfig::default();
        assert_eq!(c.size, Size::new(1024.0, 768.0));
        assert!(c.resizable);
        assert_eq!(c.present_mode, PresentMode::Vsync);
        assert!(c.validate().is_ok());
    }

    #[test]
    fn builders_chain_onto_defaults() {
        let c = RuntimeConfig::new("Hello", Size::new(800.0, 600.0))
            .with_resizable(false)
            .with_clear_color(Color::BLACK)
            .with_present_mode(PresentMode::Immediate);
        assert_eq!(c.title, "Hello");
        assert!(!c.resizable);
        assert_eq!(c.clear_color, Color::BLACK);
        assert_eq!(c.present_mode, PresentMode::Immediate);
    }

    #[test]
    fn validate_rejects_non_positive_and_non_finite_sizes() {
        assert!(
            RuntimeConfig::new("t", Size::new(0.0, 100.0))
                .validate()
                .is_err()
        );
        assert!(
            RuntimeConfig::new("t", Size::new(-5.0, 100.0))
                .validate()
                .is_err()
        );
        assert!(
            RuntimeConfig::new("t", Size::new(f32::NAN, 100.0))
                .validate()
                .is_err()
        );
        assert!(
            RuntimeConfig::new("t", Size::new(f32::INFINITY, 100.0))
                .validate()
                .is_err()
        );
    }
}
