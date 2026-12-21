//! The intrinsic-content seam.
//!
//! Layout needs a leaf's natural size when its style says `Auto`. For most nodes that is simply the authored
//! box; for text or an image it would ideally be the measured glyph run or decoded pixel dimensions - neither
//! of which `dvr-layout` may depend on (a font rasteriser lives in `dvr-render`). So intrinsic sizing is a
//! trait the *caller* implements: the engine offers the authored box and the space available, the caller
//! answers with a [`dvr_core::Size`].
//!
//! [`AuthoredMeasurer`] (the default) returns the authored size, which keeps Milestone-3 layout free of any GPU
//! or text dependency while leaving a clean extension point. A later milestone can plug in a measurer that
//! carries per-kind content (it is constructed by the caller, who has the scene) without this crate naming one.

use dvr_core::Size;

/// Supplies the intrinsic content size of a leaf node.
pub trait Measurer {
    /// A leaf's natural size given its `authored` box and the `available` space from its parent. Containers
    /// derive their own size from children and are not measured through this hook.
    fn measure(&self, authored: Size, available: Size) -> Size;
}

/// The default: a leaf's intrinsic size *is* its authored size. No content measurement, no extra dependency.
pub struct AuthoredMeasurer;

impl Measurer for AuthoredMeasurer {
    fn measure(&self, authored: Size, _available: Size) -> Size {
        authored
    }
}
