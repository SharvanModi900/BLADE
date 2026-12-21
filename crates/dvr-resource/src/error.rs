//! The resource engine's error surface.
//!
//! Resource failures are about *identity, lifecycle and budgets* — a stale handle, an illegal state
//! transition, a malformed asset, a queue or memory budget that is full. Those are distinct concerns from the
//! runtime's GPU/windowing [`dvr_core::Error`], so (exactly as `dvr-scene` does for the scene) this crate owns
//! its own error type instead of widening the shared one with cases the GPU layers never hit.
//! [`ResourceError::into_core`] maps back to the runtime error at the `dvr-render` boundary.

use std::fmt;

use crate::id::ResourceHandle;
use crate::state::{ResourceKind, ResourceState};

/// Why a resource operation was refused before it took effect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResourceError {
    /// The handle addresses no live entry: the slot is free (removed and never re-registered) or the
    /// generation no longer matches — i.e. a **stale reference**, which is always reported, never silently
    /// resolved to whoever inherited the slot.
    Stale(ResourceHandle),
    /// The entry is live but not the kind the operation needs (a font where an image was addressed).
    KindMismatch {
        id: ResourceHandle,
        wanted: ResourceKind,
        actual: ResourceKind,
    },
    /// The entry is live but not in a state that permits the operation (uploading a `Loading` resource,
    /// reading pixels out of a `Failed` one).
    InvalidState {
        id: ResourceHandle,
        from: ResourceState,
        wanted: &'static str,
    },
    /// The requested state change is not one of the legal transitions.
    IllegalTransition {
        id: ResourceHandle,
        from: ResourceState,
        to: ResourceState,
    },
    /// The bounded load queue is full: the caller must wait for a completion or cancel work rather than grow
    /// the queue.
    QueueFull { capacity: usize },
    /// The loader has been shut down (or its workers exited), so no request will ever be accepted again.
    Closed,
    /// The asset was refused because it exceeds a configured size limit (dimensions, pixel count, bytes).
    TooLarge {
        what: &'static str,
        value: u64,
        max: u64,
    },
    /// The bytes are not a decodable/valid asset of the addressed kind (corrupt, truncated, wrong magic).
    Malformed { kind: ResourceKind, reason: String },
    /// A budget (CPU retained bytes, GPU estimated bytes) cannot admit this asset, even after eviction.
    OverBudget {
        budget: &'static str,
        need: u64,
        available: u64,
    },
    /// The caller asked for a reference/release pairing that cannot be satisfied (releasing a resource that
    /// has no reference held).
    UnbalancedReference(ResourceHandle),
    /// Reading the asset source failed (file missing, unreadable, empty).
    Source(String),
    /// A generic invalid argument (a zero dimension, an arithmetic overflow, an out-of-range index).
    Invalid(String),
}

impl ResourceError {
    /// Whether a caller holding this error can recover by retrying *later* — a full queue or a closed loader
    /// clears itself, whereas a kind mismatch or a malformed asset is a caller or data bug that never does.
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            ResourceError::QueueFull { .. } | ResourceError::OverBudget { .. }
        )
    }

    /// Whether the error means the handle itself is no longer valid (stale, or the entry was removed).
    pub fn is_stale(&self) -> bool {
        matches!(self, ResourceError::Stale(_))
    }

    /// Map into the runtime's shared error at a GPU/windowing boundary, keeping a readable message.
    pub fn into_core(self) -> dvr_core::Error {
        match self {
            ResourceError::Source(path) => {
                dvr_core::Error::io(path, std::io::Error::other("asset read failed"))
            }
            ResourceError::Malformed { kind, reason } => {
                dvr_core::Error::Config(format!("malformed {kind} resource: {reason}"))
            }
            ResourceError::TooLarge { what, value, max } => {
                dvr_core::Error::Config(format!("{what} is {value}, limit {max}"))
            }
            // A budget refusal *is* an allocation failure as far as the runtime is concerned; the detailed
            // message stays available through `Display` before the conversion.
            ResourceError::OverBudget { .. } => dvr_core::Error::OutOfMemory,
            ResourceError::InvalidState { .. }
            | ResourceError::KindMismatch { .. }
            | ResourceError::IllegalTransition { .. }
            | ResourceError::Stale(_)
            | ResourceError::UnbalancedReference(_) => dvr_core::Error::Config(self.to_string()),
            ResourceError::QueueFull { capacity } => dvr_core::Error::Config(format!(
                "resource load queue is full ({capacity} requests outstanding)"
            )),
            ResourceError::Closed => dvr_core::Error::Config("resource loader is shut down".into()),
            ResourceError::Invalid(msg) => dvr_core::Error::Config(msg),
        }
    }
}

impl fmt::Display for ResourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ResourceError::Stale(id) => {
                write!(f, "resource {id} is stale (slot freed or reused)")
            }
            ResourceError::KindMismatch { id, wanted, actual } => {
                write!(f, "resource {id} is a {actual}, not a {wanted}")
            }
            ResourceError::InvalidState { id, from, wanted } => {
                write!(f, "resource {id} is {from}, but this needs {wanted}")
            }
            ResourceError::IllegalTransition { id, from, to } => {
                write!(f, "resource {id}: {from} → {to} is not a legal transition")
            }
            ResourceError::QueueFull { capacity } => {
                write!(f, "load queue is full ({capacity} requests outstanding)")
            }
            ResourceError::Closed => write!(f, "asset loader is shut down"),
            ResourceError::TooLarge { what, value, max } => {
                write!(f, "{what} is {value} bytes, limit is {max}")
            }
            ResourceError::Malformed { kind, reason } => {
                write!(f, "{kind} asset is not valid: {reason}")
            }
            ResourceError::OverBudget {
                budget,
                need,
                available,
            } => write!(
                f,
                "{budget} budget exhausted: needs {need} bytes, {available} free"
            ),
            ResourceError::UnbalancedReference(id) => {
                write!(f, "resource {id} has no outstanding reference to release")
            }
            ResourceError::Source(path) => write!(f, "could not read asset source: {path}"),
            ResourceError::Invalid(msg) => write!(f, "invalid resource argument: {msg}"),
        }
    }
}

impl std::error::Error for ResourceError {}

/// The result alias used across the resource engine.
pub type ResourceResult<T> = Result<T, ResourceError>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::ResourceHandle;

    #[test]
    fn retryable_and_stale_classification() {
        assert!(ResourceError::QueueFull { capacity: 8 }.is_retryable());
        assert!(!ResourceError::Closed.is_retryable());
        assert!(ResourceError::Stale(ResourceHandle::new(1, 0)).is_stale());
        assert!(!ResourceError::Invalid("x".into()).is_stale());
    }

    #[test]
    fn display_names_the_handle_and_reason() {
        let e = ResourceError::Stale(ResourceHandle::new(7, 2));
        assert_eq!(
            e.to_string(),
            "resource 7:2 is stale (slot freed or reused)"
        );
        let m = ResourceError::KindMismatch {
            id: ResourceHandle::new(1, 0),
            wanted: ResourceKind::Image,
            actual: ResourceKind::Font,
        };
        let text = m.to_string();
        assert!(text.contains("font") && text.contains("image"), "{text}");
    }

    #[test]
    fn into_core_keeps_every_failure_reportable() {
        // No variant may lose its message on the way into the runtime error type.
        let e = ResourceError::TooLarge {
            what: "decoded image",
            value: 9,
            max: 4,
        };
        let core = e.clone().into_core();
        assert!(core.to_string().contains("limit 4"), "{}", core.to_string());
        assert!(
            matches!(
                ResourceError::OverBudget {
                    budget: "cpu",
                    need: 1,
                    available: 0
                }
                .into_core(),
                dvr_core::Error::OutOfMemory
            ),
            "a budget refusal reads as an allocation failure"
        );
    }
}
