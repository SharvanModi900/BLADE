//! Content-addressed fingerprints for render caching.
//!
//! A cache entry for a node is reusable only if that node's *entire visual dependency set* is unchanged since
//! it was rendered. That set is more than the node's own fields: a child repainting, a sibling reordering
//! (z-order) or a subtree resizing must all invalidate the ancestor, or the cache would hand back stale
//! pixels. So the fingerprint of a node is a hash over its whole subtree — its own resolved geometry, paint
//! payload and opacity, folded together with each child's subtree fingerprint **in draw order** (so sibling
//! permutation changes the value).
//!
//! Hashing alone is never trusted for correctness (spec: *"do not rely on hash equality alone"*). Every
//! cached entry additionally pins the node's generational `NodeId`, its scene `version` and its subtree node
//! count; the scheduler treats an entry as valid only when *all four* agree with the live snapshot, so a
//! hypothetical hash collision cannot resurrect stale content.
//!
//! The whole set is computed in one reverse pass over a snapshot's nodes. Snapshot order is pre-order
//! (parent before children), so iterating it backwards visits every child before its parent, letting a
//! parent's accumulator finish exactly when the parent itself is reached — `O(n)` for the entire tree.

use dvr_scene::SceneSnapshot;

use crate::slots::SlotIndex;

/// A 64-bit content hash over a node's subtree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Fingerprint(pub u64);

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// A streaming FNV-1a accumulator over the bytes of one node's own visual state.
struct Hasher(u64);

impl Hasher {
    fn new() -> Self {
        Hasher(FNV_OFFSET)
    }
    fn byte(&mut self, b: u8) {
        self.0 ^= b as u64;
        self.0 = self.0.wrapping_mul(FNV_PRIME);
    }
    fn word(&mut self, w: u64) {
        for b in w.to_le_bytes() {
            self.byte(b);
        }
    }
    fn f32(&mut self, v: f32) {
        self.word(v.to_bits() as u64);
    }
    fn str(&mut self, s: &str) {
        self.word(s.len() as u64);
        for b in s.bytes() {
            self.byte(b);
        }
    }
    fn finish(self) -> u64 {
        self.0
    }
}

/// Order-sensitive, non-commutative combine of two hashes (a finalised subtree folded into its parent's
/// accumulator). Splitmix-style finalisation keeps sibling order significant and distributes collisions.
fn mix(a: u64, b: u64) -> u64 {
    let mut x = a
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .rotate_left(27)
        .wrapping_mul(0xC2B2_AE3D_27D4_EB4F)
        ^ b;
    x ^= x >> 31;
    x = x.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    x ^= x >> 29;
    x = x.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
    x ^ (x >> 32)
}

/// Hash one node's *own* visual state (not its children): resolved geometry, effective opacity and the paint
/// payload. Two nodes render identically iff their paint is `PartialEq`-equal at the same world rect.
fn self_hash(node: &dvr_scene::SnapshotNode) -> u64 {
    let mut h = Hasher::new();
    // Geometry that can only change through the snapshot's resolved composition.
    h.f32(node.world.x);
    h.f32(node.world.y);
    h.f32(node.world.width);
    h.f32(node.world.height);
    h.f32(node.opacity);
    // Paint: tag then the fields each variant carries.
    use dvr_scene::Paint as P;
    match &node.paint {
        P::None => h.byte(0),
        P::Solid { color } => {
            h.byte(1);
            color_bytes(&mut h, color);
        }
        P::Rounded { color, corners } => {
            h.byte(2);
            color_bytes(&mut h, color);
            corner_bytes(&mut h, corners);
        }
        P::Image { resource } => {
            h.byte(3);
            h.word(*resource);
        }
        P::Text {
            font,
            text,
            size,
            color,
        } => {
            h.byte(4);
            h.word(*font as u64);
            h.str(text);
            h.f32(*size);
            color_bytes(&mut h, color);
        }
        P::Button {
            label,
            font,
            size,
            bg,
            fg,
            corners,
        } => {
            h.byte(5);
            h.str(label);
            h.word(*font as u64);
            h.f32(*size);
            color_bytes(&mut h, bg);
            color_bytes(&mut h, fg);
            corner_bytes(&mut h, corners);
        }
    }
    h.finish()
}

fn color_bytes(h: &mut Hasher, c: &dvr_core::Color) {
    h.f32(c.r);
    h.f32(c.g);
    h.f32(c.b);
    h.f32(c.a);
}

fn corner_bytes(h: &mut Hasher, c: &dvr_core::Corners) {
    h.f32(c.top_left);
    h.f32(c.top_right);
    h.f32(c.bottom_left);
    h.f32(c.bottom_right);
}

/// Every node's subtree fingerprint and subtree size, returned as vectors parallel to `snapshot.nodes()`.
///
/// Node `i`'s fingerprint folds its own visual state with each child's fingerprint in draw order, so a change
/// anywhere in the subtree — content, geometry, opacity, resource or child ordering — changes the ancestor's
/// value. The parallel `sizes` give each node's subtree node count, used as a collision guard in the cache.
pub fn subtree_fingerprints(snapshot: &SceneSnapshot) -> (Vec<Fingerprint>, Vec<u32>) {
    let nodes = snapshot.nodes();
    let n = nodes.len();
    // Map each node's id to its position so a child can locate its parent's accumulator.
    let pos_of = SlotIndex::new(nodes);

    let mut selfh = Vec::with_capacity(n);
    let mut child_acc = vec![0u64; n]; // order-folded children, built up before each parent is finalised
    let mut sizes = vec![1u32; n];
    let mut fps = vec![Fingerprint(0); n];

    for node in nodes {
        selfh.push(self_hash(node));
    }

    // Reverse pre-order: a node's descendants are all processed before the node, so its accumulator is final.
    for i in (0..n).rev() {
        let fp = mix(selfh[i], child_acc[i]);
        fps[i] = Fingerprint(fp);
        if let Some(parent) = nodes[i].parent.and_then(|p| pos_of.get(p)) {
            // Prepend so that, as reverse iteration meets later siblings first, the accumulator ends in draw
            // order (earliest child first) once the parent is reached.
            child_acc[parent] = mix(fp, child_acc[parent]);
            sizes[parent] += sizes[i];
        }
    }

    (fps, sizes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dvr_core::{Color, Corners, Size, Vec2};
    use dvr_scene::{NodeId, NodeKind, Paint, Scene, VisualState};

    const RED: Color = Color::rgb8(255, 0, 0);
    const BLUE: Color = Color::rgb8(0, 0, 255);

    fn state(x: f32, y: f32, w: f32, h: f32) -> VisualState {
        VisualState::at(Vec2::new(x, y), Size::new(w, h))
    }

    fn fp_of(snapshot: &SceneSnapshot, id: NodeId) -> Fingerprint {
        let (fps, _) = subtree_fingerprints(snapshot);
        let idx = snapshot.nodes().iter().position(|n| n.id == id).unwrap();
        fps[idx]
    }

    #[test]
    fn same_content_fingerprints_identically() {
        let mut scene = Scene::new();
        scene
            .add(
                NodeKind::Rectangle { color: RED },
                state(0.0, 0.0, 10.0, 10.0),
            )
            .unwrap();
        let a = scene.snapshot();
        let b = scene.snapshot();
        assert_eq!(subtree_fingerprints(&a).0, subtree_fingerprints(&b).0);
    }

    #[test]
    fn child_change_propagates_to_the_parent_fingerprint() {
        // The load-bearing guarantee: "do not ignore child changes."
        let mut scene = Scene::new();
        let group = scene
            .create_node(
                scene.root(),
                NodeKind::Container,
                state(0.0, 0.0, 50.0, 50.0),
            )
            .unwrap();
        let kid = scene
            .create_node(
                group,
                NodeKind::Rectangle { color: RED },
                state(0.0, 0.0, 10.0, 10.0),
            )
            .unwrap();
        let before = scene.snapshot();
        let group_before = fp_of(&before, group);
        scene.update_appearance(kid, BLUE).unwrap();
        let after = scene.snapshot();
        assert_ne!(
            fp_of(&before, kid),
            fp_of(&after, kid),
            "the child itself changed"
        );
        // The load-bearing guarantee: a child repaint must change the ancestor's subtree fingerprint.
        assert_ne!(
            group_before,
            fp_of(&after, group),
            "a child repaint must change the ancestor's subtree fingerprint"
        );
    }

    #[test]
    fn sibling_order_changes_the_parent_fingerprint() {
        // Two differently-coloured kids swapped → same set, different draw order → different ancestor hash.
        let mut scene = Scene::new();
        let group = scene
            .create_node(
                scene.root(),
                NodeKind::Container,
                state(0.0, 0.0, 50.0, 50.0),
            )
            .unwrap();
        let a = scene
            .create_node(
                group,
                NodeKind::Rectangle { color: RED },
                state(0.0, 0.0, 10.0, 10.0),
            )
            .unwrap();
        let b = scene
            .create_node(
                group,
                NodeKind::Rectangle { color: BLUE },
                state(20.0, 0.0, 10.0, 10.0),
            )
            .unwrap();
        let before = scene.snapshot();
        let group_before = fp_of(&before, group);
        // Reorder: put `b` first within the group.
        scene.set_parent(b, group, Some(0)).unwrap();
        scene.set_parent(a, group, Some(1)).unwrap();
        let after = scene.snapshot();
        assert_ne!(
            group_before,
            fp_of(&after, group),
            "z-order is in the fingerprint"
        );
    }

    #[test]
    fn geometry_change_alters_only_ancestors_not_unrelated() {
        let mut scene = Scene::new();
        let root = scene.root();
        let x = scene
            .add(
                NodeKind::Rectangle { color: RED },
                state(0.0, 0.0, 5.0, 5.0),
            )
            .unwrap();
        let y = scene
            .add(
                NodeKind::Rectangle { color: BLUE },
                state(100.0, 100.0, 5.0, 5.0),
            )
            .unwrap();
        let before = scene.snapshot();
        scene.update_position(x, Vec2::new(10.0, 10.0)).unwrap();
        let after = scene.snapshot();
        assert_ne!(fp_of(&before, x), fp_of(&after, x), "moved node changed");
        assert_eq!(
            fp_of(&before, y),
            fp_of(&after, y),
            "unrelated node unchanged"
        );
        assert_ne!(
            fp_of(&before, root),
            fp_of(&after, root),
            "ancestor changed"
        );
    }

    #[test]
    fn paint_variants_are_distinguished() {
        let mut scene = Scene::new();
        let r = scene
            .add(
                NodeKind::Rectangle { color: RED },
                state(0.0, 0.0, 10.0, 10.0),
            )
            .unwrap();
        let s1 = scene.snapshot();
        // Replace with a rounded rect at the identical rect and colour — different paint tag → different fp.
        scene.remove_node(r).unwrap();
        scene
            .add(
                NodeKind::RoundedRectangle {
                    color: RED,
                    corners: Corners::uniform(4.0),
                },
                state(0.0, 0.0, 10.0, 10.0),
            )
            .unwrap();
        let s2 = scene.snapshot();
        let f1 = subtree_fingerprints(&s1).0;
        let f2 = subtree_fingerprints(&s2).0;
        // Different number of nodes or content ⇒ the per-position vectors can't be all-equal.
        assert!(
            !(f1.len() == f2.len() && f1.iter().zip(&f2).all(|(a, b)| a == b)),
            "rectangle and rounded rectangle at the same box must not collide"
        );
        let _ = Paint::None;
    }
}
