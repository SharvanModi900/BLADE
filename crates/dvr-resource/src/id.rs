//! Generational logical resource identity.
//!
//! A [`ResourceHandle`] is a `(slot, generation)` pair — never a pointer, never a texture index, never a
//! filename. It names *the asset*, not any device object built for it, which is the property Milestone 6
//! exists to guarantee: the handle a scene node carries today must still mean the same image after its
//! texture is evicted, after the GPU device is lost, and after a renderer is rebuilt.
//!
//! The design deliberately mirrors [`dvr_scene::NodeId`](`crate` docs for the scene's identical arena
//! scheme), for two reasons:
//! * **Stale detection is a generation check.** Removing a resource frees its slot and bumps its generation,
//!   so an id kept from before removal compares unequal and resolves to `None` rather than addressing whoever
//!   inherited the slot. No dangling reference can silently draw someone else's pixels.
//! * **It packs into the scene's existing `ResourceId`.** `dvr-scene` models a resource reference as a plain
//!   `u64` (Milestone 2's API, which the scene must keep so it stays free of any GPU vocabulary), and
//!   [`ResourceHandle::pack`] is a lossless bijection into that `u64`. So a generational handle can be stored
//!   in a scene node, hashed into a Milestone-5 subtree fingerprint, and read back on the render side with no
//!   conversion table, no registry lookup at paint time and no change to the scene API.

use std::fmt;

/// A stable reference to one logical resource: a registry slot plus the generation that slot held when this
/// handle was minted.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ResourceHandle {
    slot: u32,
    generation: u32,
}

impl ResourceHandle {
    /// The slot of a handle that addresses nothing. Registry slots never reach `u32::MAX` in practice (the
    /// arena would need four billion live resources), and [`ResourceHandle::INVALID`] is what lookups return
    /// for a `0` scene id, which no registry ever mints (slot 0 is the first allocation, generation 0).
    pub const INVALID: ResourceHandle = ResourceHandle {
        slot: u32::MAX,
        generation: u32::MAX,
    };

    /// Mint a handle for `slot` at `generation`. Normally only the registry creates these.
    pub const fn new(slot: u32, generation: u32) -> Self {
        ResourceHandle { slot, generation }
    }

    /// The registry slot this handle addresses. Exposed for compact storage keys, never for direct indexing:
    /// the slot may be free or recycled, so only the registry may dereference it.
    pub const fn slot(self) -> u32 {
        self.slot
    }

    /// The generation that disambiguates reuse of [`ResourceHandle::slot`].
    pub const fn generation(self) -> u32 {
        self.generation
    }

    /// Whether this handle is [`ResourceHandle::INVALID`].
    pub const fn is_invalid(self) -> bool {
        self.slot == u32::MAX && self.generation == u32::MAX
    }

    /// Losslessly widen into the scene-side `dvr_scene::ResourceId` (`u64`), which is what a scene node stores
    /// and what a subtree fingerprint hashes. Generation occupies the high half, so a recycled slot changes
    /// the packed value — a stale reference and a fresh resource can never look identical to the renderer.
    pub const fn pack(self) -> u64 {
        ((self.generation as u64) << 32) | (self.slot as u64)
    }

    /// Inverse of [`ResourceHandle::pack`].
    pub const fn unpack(value: u64) -> Self {
        ResourceHandle {
            slot: (value & u32::MAX as u64) as u32,
            generation: (value >> 32) as u32,
        }
    }
}

impl fmt::Debug for ResourceHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Res({}@{})", self.slot, self.generation)
    }
}

impl fmt::Display for ResourceHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.slot, self.generation)
    }
}

/// Something that is a handle to one specific kind of resource.
///
/// The scene refers to an image and a font with the same `u64` shape, and the registry stores both in one
/// arena (one implementation, no duplication). Wrapping the handle in a distinct type per kind is what lets
/// the *API* reject a mistake the raw integer cannot: passing a font where an image belongs is a type error
/// at the call site and, because the registry re-checks [`TypedResource::KIND`] on every lookup, a
/// [`ResourceError::KindMismatch`](crate::ResourceError) at runtime for handles that crossed through a
/// serialized or scene-side path.
pub trait TypedResource: Copy + Clone + fmt::Debug + PartialEq + Eq + core::hash::Hash {
    /// The kind this id type addresses.
    const KIND: crate::ResourceKind;

    /// Wrap a raw handle as this id type. Only the registry should call it, and only after it has checked that
    /// the entry's stored kind matches [`TypedResource::KIND`].
    fn from_handle(handle: ResourceHandle) -> Self;

    /// The underlying generational handle.
    fn handle(self) -> ResourceHandle;

    /// The packed scene-side `ResourceId` for this handle.
    fn pack(self) -> u64 {
        self.handle().pack()
    }
}

/// Define a typed resource id over [`ResourceHandle`], tagged with one [`ResourceKind`](crate::ResourceKind).
macro_rules! typed_resource_id {
    ($name:ident, $kind:ident, $what:expr) => {
        #[doc = concat!("Typed handle to a ", $what, ".")]
        ///
        /// Constructed only by the registry ([`crate::ResourceRegistry`]) as the result of a registration or a
        /// kind-checked lookup, so an id of this type always addresses the right kind of entry.
        #[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(ResourceHandle);

        impl $name {
            /// The generational handle behind this id.
            pub fn handle(self) -> ResourceHandle {
                self.0
            }

            /// The registry slot this id addresses.
            pub fn slot(self) -> u32 {
                self.0.slot()
            }

            /// The generation distinguishing this id from an earlier occupant of the same slot.
            pub fn generation(self) -> u32 {
                self.0.generation()
            }

            /// The packed scene-side `ResourceId` (`u64`) a scene node stores for this resource.
            pub fn pack(self) -> u64 {
                self.0.pack()
            }

            /// Read back from a packed scene id. The value is trusted to have come from this kind of id;
            /// registry lookups re-check the stored kind regardless.
            pub const fn unpack(value: u64) -> Self {
                $name(ResourceHandle::unpack(value))
            }

            /// The id that addresses nothing.
            pub const INVALID: Self = $name(ResourceHandle::INVALID);
        }

        impl crate::TypedResource for $name {
            const KIND: crate::ResourceKind = crate::ResourceKind::$kind;
            fn from_handle(handle: ResourceHandle) -> Self {
                $name(handle)
            }
            fn handle(self) -> ResourceHandle {
                self.0
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, concat!(stringify!($name), "({:?})"), self.0)
            }
        }
    };
}

typed_resource_id!(ImageId, Image, "decoded image resource");
typed_resource_id!(FontId, Font, "loaded font resource");

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn same_slot_different_generation_are_distinct() {
        let a = ResourceHandle::new(3, 0);
        let b = ResourceHandle::new(3, 1);
        assert_ne!(a, b);
        assert_eq!(a.slot(), 3);
        assert_eq!(b.generation(), 1);
    }

    #[test]
    fn identity_is_by_value_and_hashable() {
        let mut set = HashSet::new();
        set.insert(ResourceHandle::new(1, 0));
        assert!(set.contains(&ResourceHandle::new(1, 0)));
        assert!(!set.contains(&ResourceHandle::new(1, 1)));
        set.insert(ResourceHandle::new(1, 0));
        assert_eq!(set.len(), 1);
    }

    #[test]
    fn packing_is_lossless_and_round_trips() {
        for h in [
            ResourceHandle::new(0, 0),
            ResourceHandle::new(1, 0),
            ResourceHandle::new(7, 42),
            ResourceHandle::new(u32::MAX - 1, u32::MAX - 1),
            ResourceHandle::INVALID,
        ] {
            assert_eq!(ResourceHandle::unpack(h.pack()), h, "{h:?} round trip");
        }
    }

    #[test]
    fn a_generation_bump_changes_the_packed_scene_id() {
        // The load-bearing property for Milestone 5: slot reuse is visible to a hash without any lookup.
        let old = ResourceHandle::new(5, 0).pack();
        let new = ResourceHandle::new(5, 1).pack();
        assert_ne!(old, new);
        assert_eq!(
            ResourceHandle::unpack(old).slot(),
            ResourceHandle::unpack(new).slot()
        );
    }

    #[test]
    fn legacy_small_ids_are_addressable_slots() {
        // `const HERO_IMAGE: ResourceId = 1` (Milestone 2/3 demos) unpacks to slot 1, generation 0 — the shape
        // a registry would mint for the second registration, so hand-authored ids keep working.
        let h = ResourceHandle::unpack(1);
        assert_eq!((h.slot(), h.generation()), (1, 0));
        assert_eq!(ResourceHandle::unpack(0), ResourceHandle::new(0, 0));
    }

    #[test]
    fn typed_ids_remember_their_kind_and_share_the_handle_space() {
        let h = ResourceHandle::new(9, 2);
        let image = ImageId::from_handle(h);
        let font = FontId::from_handle(h);
        assert_eq!(image.handle(), h);
        assert_eq!(<ImageId as TypedResource>::KIND, crate::ResourceKind::Image);
        assert_eq!(<FontId as TypedResource>::KIND, crate::ResourceKind::Font);
        // Same slot and generation, different type: the kinds differ, so the ids never compare equal once
        // compared at all (`ImageId` and `FontId` are distinct types), and a registry lookup rejects the wrong
        // kind explicitly.
        assert_eq!(image.pack(), font.pack());
        assert_eq!(ImageId::unpack(image.pack()).handle(), h);
    }

    #[test]
    fn formatting_is_readable() {
        assert_eq!(format!("{:?}", ResourceHandle::new(4, 2)), "Res(4@2)");
        assert_eq!(format!("{}", ResourceHandle::new(4, 2)), "4:2");
        assert_eq!(
            format!("{:?}", ImageId::from_handle(ResourceHandle::new(4, 2))),
            "ImageId(Res(4@2))"
        );
    }
}
