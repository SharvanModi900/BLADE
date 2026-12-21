//! # dvr-input
//!
//! The **normalized input vocabulary** — Milestone 4 of [DVR], UAR's native GPU rendering stack. Where
//! `dvr-window` owns a winit window and `dvr-interaction` interprets input, this crate is the shared,
//! **winit-free** event model they agree on: pointer movement, button press/release/cancel, enter/leave, wheel,
//! keyboard down/up, resolved text input, and window focus gain/loss — plus the [`Modifiers`] mask and logical
//! [`Key`] / [`PointerButton`] identities those events name.
//!
//! ## Why a separate crate
//!
//! It keeps the dependency direction honest. `dvr-interaction` (hit testing, dispatch, focus) must not depend
//! on a windowing backend to be built or tested; `dvr-window` must not push winit types upward. This crate is
//! the seam both point at: pure data, depending only on `dvr-core` for [`Vec2`], compiling and testing headless.
//!
//! ## Coordinates
//!
//! All positions are in **logical pixels** (top-left origin), the same frame `dvr-scene` snapshot world rects
//! live in. Any physical→logical conversion (DPI scaling) happens once, in the backend adapter, *before* an
//! event is constructed — so the interaction engine never scales twice.
//!
//! [DVR]: ../../../DVR_MILESTONE_3.md

pub mod event;
pub mod key;
pub mod modifier;

pub use event::InputEvent;
pub use key::{Key, PointerButton, ScrollDelta};
pub use modifier::Modifiers;
