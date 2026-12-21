//! Composition: deciding incremental work and compositing layers to the output surface.
//!
//! * [`scheduler`] turns a [`crate::FrameChange`] into a [`RenderPlan`] - no-op, partial (reconstruct each
//!   damaged region from every contributing node) or full - with no GPU involvement.
//! * [`compositor`] is the GPU half: a persistent intermediate render target so partial frames can be updated
//!   with scissored, load-preserving passes and then composited to the swapchain.

mod compositor;
mod scheduler;

pub use compositor::{Compositor, GpuWork, IncrementalReport, Pixels};
pub use scheduler::{PlanKind, RenderPlan, Scheduler, SchedulerConfig};
