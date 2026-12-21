//! # dvr-core
//!
//! The foundation layer of **DVR** — the Direct Visual Runtime, UAR's native GPU rendering stack that
//! draws a UI straight through wgpu/WGSL instead of HTML, CSS, a DOM or a WebView.
//!
//! This crate is the shared *vocabulary* every other DVR crate speaks: [`geometry`] for where things are,
//! [`color`] for what they look like, [`layout`] for how things declare they should be sized and placed,
//! [`config`] for how a window comes up, and [`error`] for the one
//! failure type they all return. It is deliberately dependency-free — no GPU, no windowing, no
//! allocator — so it compiles and unit-tests anywhere, headless included, and can never drag a heavyweight
//! into the base of the stack.
//!
//! The layers above it are `dvr-window` (winit: window, resize, event loop, surface handle) and
//! `dvr-render` (wgpu: device, pipelines, the rectangle / rounded-rectangle / image / text passes and
//! presentation). This crate holds none of that; it holds the plain data they agree on.

pub mod color;
pub mod config;
pub mod error;
pub mod geometry;
pub mod layout;

pub use color::Color;
pub use config::{PresentMode, RuntimeConfig};
pub use error::{Error, Result};
pub use geometry::{Corners, Rect, Size, Vec2};
// Layout *data* vocabulary (declarative only; the algorithms live in dvr-layout). Re-exported so the scene can
// carry a declared style and the engine can consume it without either depending on the other.
pub use layout::{
    Alignment, Dimension, Display, Edges, FlexItem, GridPlacement, Justification, LayoutDirection,
    LayoutStyle, MainAxis, Overflow, PositionMode, TrackSize,
};
