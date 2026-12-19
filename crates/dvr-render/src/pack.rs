//! A tiny shelf packer for the glyph atlas.
//!
//! Rasterised glyphs are rectangles of wildly varying width and similar height; a shelf packer (fill a row,
//! start a new one when it overflows, track the tallest glyph per row) is the cheapest layout that keeps
//! them tightly packed without the bookkeeping of a full bin packer. It is pure integer arithmetic, so it is
//! unit-tested here without any GPU — the atlas texture is just a place to copy the result.

/// A reserved rectangle inside an atlas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Row-based atlas allocator. Each `alloc` either carves out the next [`Slot`] or reports the atlas full.
#[derive(Clone, Debug)]
pub struct ShelfPacker {
    width: u32,
    height: u32,
    padding: u32,
    cursor_x: u32,
    cursor_y: u32,
    shelf_height: u32,
}

impl ShelfPacker {
    /// An atlas of `width` x `height` pixels, leaving `padding` transparent pixels between glyphs so bilinear
    /// sampling of one glyph cannot bleed into its neighbour.
    pub fn new(width: u32, height: u32, padding: u32) -> Self {
        ShelfPacker {
            width,
            height,
            padding,
            cursor_x: 0,
            cursor_y: 0,
            shelf_height: 0,
        }
    }

    /// Reserve a `w` x `h` block, returning its slot, or `None` when the atlas cannot fit another row.
    ///
    /// A glyph taller than the atlas width cannot be packed and yields `None` rather than looping forever.
    pub fn alloc(&mut self, w: u32, h: u32) -> Option<Slot> {
        if w == 0 || h == 0 {
            // A blank (space) occupies no pixels; give it a zero slot at the cursor without advancing.
            return Some(Slot {
                x: 0,
                y: 0,
                width: 0,
                height: 0,
            });
        }
        if w > self.width || h > self.height {
            return None;
        }
        let pitch = w + self.padding;
        // Wrap to a new shelf when this glyph no longer fits in the current row.
        if self.cursor_x + pitch > self.width {
            self.cursor_x = 0;
            self.cursor_y += self.shelf_height + self.padding;
            self.shelf_height = 0;
        }
        // The new shelf may still start below the atlas once tall rows accumulate.
        if self.cursor_y + h > self.height {
            return None;
        }
        let slot = Slot {
            x: self.cursor_x,
            y: self.cursor_y,
            width: w,
            height: h,
        };
        self.cursor_x += pitch;
        self.shelf_height = self.shelf_height.max(h);
        Some(slot)
    }

    /// The lowest occupied scanline plus one — how much of the atlas has been used, for debug and growth.
    pub fn used_height(&self) -> u32 {
        self.cursor_y + self.shelf_height
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs_left_to_right_then_wraps() {
        let mut p = ShelfPacker::new(10, 20, 0);
        assert_eq!(
            p.alloc(4, 5),
            Some(Slot {
                x: 0,
                y: 0,
                width: 4,
                height: 5
            })
        );
        assert_eq!(
            p.alloc(4, 5),
            Some(Slot {
                x: 4,
                y: 0,
                width: 4,
                height: 5
            })
        );
        // Third no longer fits in a 10-wide row, so it opens a new shelf at y = 5.
        assert_eq!(
            p.alloc(4, 5),
            Some(Slot {
                x: 0,
                y: 5,
                width: 4,
                height: 5
            })
        );
        assert_eq!(p.used_height(), 10);
    }

    #[test]
    fn padding_separates_glyphs_and_shelves() {
        let mut p = ShelfPacker::new(10, 20, 1);
        p.alloc(4, 5);
        // pitch = 4 + 1, so the next x is 5, leaving a 1px gutter.
        assert_eq!(p.alloc(4, 5).unwrap().x, 5);
    }

    #[test]
    fn reports_full_when_no_row_fits() {
        let mut p = ShelfPacker::new(8, 8, 0);
        assert!(p.alloc(8, 8).is_some());
        // Next shelf would start at y = 8, off the bottom.
        assert_eq!(p.alloc(4, 4), None);
    }

    #[test]
    fn oversized_glyph_never_packs() {
        let mut p = ShelfPacker::new(8, 8, 0);
        assert_eq!(p.alloc(9, 1), None);
        assert_eq!(p.alloc(1, 9), None);
    }

    #[test]
    fn zero_size_glyph_gets_a_dummy_slot_without_advancing() {
        let mut p = ShelfPacker::new(10, 10, 0);
        assert_eq!(
            p.alloc(0, 0),
            Some(Slot {
                x: 0,
                y: 0,
                width: 0,
                height: 0
            })
        );
        // A real glyph after a blank still starts at the origin shelf.
        assert_eq!(
            p.alloc(3, 3),
            Some(Slot {
                x: 0,
                y: 0,
                width: 3,
                height: 3
            })
        );
    }

    #[test]
    fn shelf_grows_by_tallest_glyph() {
        let mut p = ShelfPacker::new(10, 40, 0);
        assert_eq!(p.alloc(3, 4).unwrap().y, 0);
        assert_eq!(p.alloc(3, 9).unwrap().y, 0); // tallest so far = 9
        // 3 + 3 + 6 exceeds the 10-wide row, so this wraps to a new shelf. The row advances by the tallest
        // glyph (9), not the last one (2), which is what keeps a tall glyph from being clipped.
        assert_eq!(p.alloc(6, 2).unwrap().y, 9);
    }
}
