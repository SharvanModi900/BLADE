//! Resource kinds and the explicit lifecycle state machine.
//!
//! A resource is described by exactly one [`ResourceState`] value, never by a combination of booleans
//! (`loading && !uploaded && failed_once` is a state machine in denial: it has unrepresentable combinations and
//! no validation). The states, their legal transitions and their meaning for accounting live here, so every
//! question the rest of the engine asks — *can this be drawn yet? does it hold CPU bytes? does it hold a
//! texture? may it be evicted?* — is one match on one value.
//!
//! The transitions implement the Milestone 6 pipeline exactly:
//!
//! ```text
//! Unregistered ──► Loading ──► Decoded ──► UploadPending ──► Ready
//!      │              │        ▲   │  ▲          │   │                    │
//!      │              │        │   │  │          │   └────────┐           ▼
//!      └──────────────┴────────┴───┴──┴──── Failed ◄──────────┘     EvictionPending
//!                        (any state may fail)                             │    │
//!                                          Released ◄────────────────────┘    │
//!                                                     (cancelled) ────────────┘
//! ```
//!
//! `Ready → EvictionPending → Ready` is legal on purpose: an eviction is *selected* by the budget policy and
//! only *executed* once the resource's references drop, and a resource that is used again before that happens
//! is simply kept (selection is a proposal, not a destruction).

use std::fmt;

/// The kind of a logical resource. The registry is one arena for every kind, so a lookup can (and does) check
/// that the addressed entry is the kind the caller expects.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ResourceKind {
    /// A decoded image (PNG/JPEG) held as RGBA pixels.
    Image,
    /// A font held as its source bytes plus the rasteriser state derived from them.
    Font,
    /// A device texture that is not an image realization (atlas pages, render targets).
    Texture,
    /// A device buffer.
    Buffer,
    /// A sampler.
    Sampler,
}

impl ResourceKind {
    /// A short stable name for diagnostics and error messages.
    pub const fn name(self) -> &'static str {
        match self {
            ResourceKind::Image => "image",
            ResourceKind::Font => "font",
            ResourceKind::Texture => "texture",
            ResourceKind::Buffer => "buffer",
            ResourceKind::Sampler => "sampler",
        }
    }
}

impl fmt::Display for ResourceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Where one resource sits in its lifecycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ResourceState {
    /// Registered in the arena, no bytes requested or read yet.
    Unregistered,
    /// An asynchronous decode/load is outstanding (a worker owns the request, or it sits in the bounded queue).
    Loading,
    /// Bytes are decoded, validated and in the CPU asset store; nothing exists on the device.
    Decoded,
    /// An upload has been queued on the render thread and not yet executed against the device.
    UploadPending,
    /// The device realization exists and may be drawn.
    Ready,
    /// The budget policy selected this resource for eviction; its GPU realization still exists until its
    /// references drop.
    EvictionPending,
    /// A step failed (unreadable source, malformed data, refused upload). The handle stays valid and the
    /// resource may be retried.
    Failed,
    /// Gone. The slot is free and its generation has been bumped, so every handle to it is now stale.
    Released,
}

impl ResourceState {
    /// The state a freshly registered resource starts in.
    pub const fn initial() -> ResourceState {
        ResourceState::Unregistered
    }

    /// Whether `self → to` is one of the defined lifecycle moves.
    ///
    /// Every transition is justified: `Unregistered → Decoded` exists because a caller can hand over bytes it
    /// already has (no load needed), `UploadPending → Decoded` because a device can vanish before a queued
    /// upload runs (the CPU asset survives and the upload is retried), `Failed → Decoded` because a retry
    /// from retained bytes must not have to decode again, and `Decoded → Unregistered` because the retention
    /// policy may drop the last CPU copy of a resource whose origin is known: the identity survives, the bytes do
    /// not, and the resource is then exactly what a freshly registered one is — an entry with nothing loaded.
    /// Re-entering the pipeline uses the ordinary `Unregistered → Loading` edge, so no other state needs a load
    /// edge and "loading while drawable" stays unrepresentable.
    pub const fn can_transition(self, to: ResourceState) -> bool {
        use ResourceState as S;
        matches!(
            (self, to),
            (S::Unregistered, S::Loading)
                | (S::Unregistered, S::Decoded)
                | (S::Unregistered, S::Failed)
                | (S::Unregistered, S::Released)
                | (S::Loading, S::Decoded)
                | (S::Loading, S::Failed)
                | (S::Loading, S::Released)
                | (S::Decoded, S::Unregistered)
                | (S::Decoded, S::UploadPending)
                | (S::Decoded, S::Failed)
                | (S::Decoded, S::Released)
                | (S::UploadPending, S::Ready)
                | (S::UploadPending, S::Decoded)
                | (S::UploadPending, S::Failed)
                | (S::UploadPending, S::Released)
                | (S::Ready, S::UploadPending)
                | (S::Ready, S::Decoded)
                | (S::Ready, S::EvictionPending)
                | (S::Ready, S::Released)
                | (S::EvictionPending, S::Ready)
                | (S::EvictionPending, S::Released)
                | (S::Failed, S::Loading)
                | (S::Failed, S::Decoded)
                | (S::Failed, S::Released)
        )
    }

    /// Whether the resource currently holds (or may hold) CPU-side retained asset bytes.
    pub const fn holds_cpu(self) -> bool {
        matches!(
            self,
            ResourceState::Decoded
                | ResourceState::UploadPending
                | ResourceState::Ready
                | ResourceState::EvictionPending
        )
    }

    /// Whether a device realization may exist for the resource, so releasing it must free GPU memory.
    pub const fn may_hold_gpu(self) -> bool {
        matches!(self, ResourceState::Ready | ResourceState::EvictionPending)
    }

    /// Whether work is in flight that could still produce a state change (a worker decoding, or an upload
    /// queued): such a resource must not be destroyed underneath the operation, only marked for it.
    pub const fn is_in_flight(self) -> bool {
        matches!(self, ResourceState::Loading | ResourceState::UploadPending)
    }

    /// Whether the resource may be drawn right now.
    pub const fn is_drawable(self) -> bool {
        matches!(self, ResourceState::Ready)
    }

    /// Whether no further transition is possible: a `Released` entry's slot has been recycled or left free, so
    /// the handle is stale by construction.
    pub const fn is_terminal(self) -> bool {
        matches!(self, ResourceState::Released)
    }
}

impl fmt::Display for ResourceState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            ResourceState::Unregistered => "unregistered",
            ResourceState::Loading => "loading",
            ResourceState::Decoded => "decoded",
            ResourceState::UploadPending => "upload-pending",
            ResourceState::Ready => "ready",
            ResourceState::EvictionPending => "eviction-pending",
            ResourceState::Failed => "failed",
            ResourceState::Released => "released",
        };
        f.write_str(name)
    }
}

#[cfg(test)]
mod tests {
    use super::ResourceState as S;

    const ALL: [S; 8] = [
        S::Unregistered,
        S::Loading,
        S::Decoded,
        S::UploadPending,
        S::Ready,
        S::EvictionPending,
        S::Failed,
        S::Released,
    ];

    #[test]
    fn the_happy_path_is_legal_end_to_end() {
        let path = [
            S::Unregistered,
            S::Loading,
            S::Decoded,
            S::UploadPending,
            S::Ready,
        ];
        for pair in path.windows(2) {
            assert!(pair[0].can_transition(pair[1]), "{} → {}", pair[0], pair[1]);
        }
    }

    #[test]
    fn failure_and_recovery_paths_are_legal() {
        // A load that fails can be retried; a retry that succeeds can skip re-decoding from retained bytes.
        assert!(S::Loading.can_transition(S::Failed));
        assert!(S::Failed.can_transition(S::Loading));
        assert!(S::Failed.can_transition(S::Decoded));
        // A device that disappears before a queued upload leaves the CPU asset intact.
        assert!(S::UploadPending.can_transition(S::Decoded));
        assert!(S::UploadPending.can_transition(S::Failed));
        // Eviction is a proposal that can be withdrawn, and a released resource can be explicitly removed.
        assert!(S::Ready.can_transition(S::EvictionPending));
        assert!(S::EvictionPending.can_transition(S::Ready));
        assert!(S::EvictionPending.can_transition(S::Released));
        // Content replacement: drop the stale realization, re-queue from new bytes.
        assert!(S::Ready.can_transition(S::Decoded));
        assert!(S::Ready.can_transition(S::UploadPending));
    }

    #[test]
    fn impossible_moves_are_rejected() {
        // The combinations a boolean-flag design would have happily allowed.
        assert!(!S::Released.can_transition(S::Ready));
        assert!(!S::Released.can_transition(S::Loading));
        assert!(!S::Unregistered.can_transition(S::Ready));
        assert!(!S::Loading.can_transition(S::Ready));
        assert!(!S::Decoded.can_transition(S::Ready));
        assert!(!S::Ready.can_transition(S::Loading));
        assert!(!S::EvictionPending.can_transition(S::Decoded));
        for s in ALL {
            assert!(
                !s.can_transition(s),
                "a self-transition is a no-op bug, not a move"
            );
        }
    }

    /// Unregistered means "no bytes requested or read yet", which is also true after the retention policy has
    /// dropped the last copy, so the state that holds content without a device realization can return to it.
    #[test]
    fn only_a_content_state_can_be_emptied() {
        assert!(S::Decoded.can_transition(S::Unregistered));
        // Nothing else reaches the initial state; an empty resource is created there, not moved there.
        for s in ALL {
            assert_eq!(s.can_transition(S::Unregistered), s == S::Decoded, "{s}");
        }
        // And emptying is not a way to start a load while still drawing: `Ready` must give up its realization
        // first (`Ready → Decoded`), and `Loading` is already loading.
        assert!(!S::Ready.can_transition(S::Unregistered));
        assert!(!S::Loading.can_transition(S::Unregistered));
    }

    #[test]
    fn released_is_the_only_terminal_state() {
        for s in ALL {
            assert_eq!(s.is_terminal(), s == S::Released, "{s}");
        }
    }

    #[test]
    fn accounting_classes_are_consistent() {
        assert!(!S::Loading.holds_cpu() && !S::Loading.may_hold_gpu());
        assert!(S::Decoded.holds_cpu() && !S::Decoded.may_hold_gpu());
        assert!(S::UploadPending.holds_cpu() && !S::UploadPending.may_hold_gpu());
        assert!(S::Ready.holds_cpu() && S::Ready.may_hold_gpu());
        assert!(S::EvictionPending.may_hold_gpu());
        assert!(!S::Failed.may_hold_gpu());
        assert!(!S::Released.holds_cpu() && !S::Released.may_hold_gpu());
        // In flight: loading and uploading can still change state on their own.
        assert!(S::Loading.is_in_flight() && S::UploadPending.is_in_flight());
        assert!(!S::Ready.is_in_flight());
        // Only Ready is drawable.
        for s in ALL {
            assert_eq!(s.is_drawable(), s == S::Ready, "{s}");
        }
    }

    #[test]
    fn names_are_stable_and_lowercase() {
        assert_eq!(S::UploadPending.to_string(), "upload-pending");
        assert_eq!(S::EvictionPending.to_string(), "eviction-pending");
        assert_eq!(
            crate::ResourceKind::Image.to_string(),
            "image",
            "kinds print for diagnostics"
        );
    }
}
