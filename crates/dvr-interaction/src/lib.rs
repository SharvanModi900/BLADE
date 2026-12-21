//! # dvr-interaction
//!
//! The **native interaction engine** — Milestone 4 of [DVR]. It turns normalized [`dvr-input`] events and
//! immutable [`dvr-scene`] snapshots into structured interaction results: hit testing, capture/target/bubble
//! event dispatch, pointer lifecycle (enter/leave/down/up/click/double-click/capture), focus traversal, and the
//! transient interaction states (hover/pressed/focused/disabled/selected) a renderer reads to give feedback.
//!
//! It is **GPU- and window-independent**: it names no `wgpu` or `winit` type, so the whole engine is built and
//! tested headless. A backend adapter feeds it events; a renderer observes its state.
//!
//! [DVR]: ../../../DVR_MILESTONE_4.md

// Subsystems, each independently testable:
//   hit      - pointer -> topmost node, over a snapshot
//   event    - capture/target/bubble dispatch + propagation control
//   pointer  - hover / press / click / double-click / capture / cancel lifecycle
//   focus    - focus ownership, traversal, stale reconciliation, keyboard activation
//   state    - transient, multi-label interaction-state flags
//   engine   - the top-level object wiring them into application actions

pub mod engine;
pub mod event;
pub mod focus;
pub mod hit;
pub mod pointer;
pub mod state;

pub use engine::{Action, InteractionEngine};
pub use event::{DispatchEvent, DispatchOutcome, EventControl, EventPhase, dispatch};
pub use focus::{FocusManager, FocusSignal};
pub use hit::{HitTester, hit_test};
pub use pointer::{PointerConfig, PointerSignal, PointerTracker};
pub use state::InteractionState;
