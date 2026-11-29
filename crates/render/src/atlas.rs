//! Mip-aligned, power-of-two buddy allocation for renderer texture atlases.
//!
//! Each allocation owns a square power-of-two block.  The texture occupies the
//! upper-left content rectangle after a mip-dependent border.  Since both the
//! block origin and border are aligned to the full mip chain, every mip level
//! has integer coordinates and at least a one-texel border.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AtlasAllocation {
    pub page: u32,
    /// Upper-left corner of the content, not the reserved block.
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub padding: u32,
    pub mip_levels: u32,
    /// Upper-left corner and side length of the reserved buddy block.
    block_x: u32,
    block_y: u32,
    block_order: u32,
}

impl AtlasAllocation {
    /// Normalized `(u, v, du, dv)` transform from texture coordinates to page coordinates.
    /// The padding is deliberately excluded: callers fill it with edge texels to prevent
    /// filtering from reaching adjacent allocations.
    pub fn uv_rect(self, page_size: u32) -> [f32; 4] {
        let inv = 1.0 / page_size as f32;
        [self.x as f32 * inv, self.y as f32 * inv, self.width as f32 * inv, self.height as f32 * inv]
    }

    /// Content and border coordinates at `level`, or `None` past this texture's mip chain.
    pub fn mip_rect(self, level: u32) -> Option<AtlasMipRect> {
        if level >= self.mip_levels || level >= 32 {
            return None;
        }
        Some(AtlasMipRect {
            x: self.x >> level,
            y: self.y >> level,
            width: (self.width >> level).max(1),
            height: (self.height >> level).max(1),
            padding: (self.padding >> level).max(1),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AtlasMipRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub padding: u32,
}

struct Page {
    /// `free[order]` contains origins of free blocks of side `1 << order`.
    free: Vec<Vec<(u32, u32)>>,
    /// Live `(x, y, order)` blocks; also makes double-free a harmless failure.
    allocated: Vec<(u32, u32, u32)>,
}

impl Page {
    fn new(max_order: u32) -> Self {
        let mut free = vec![Vec::new(); max_order as usize + 1];
        free[max_order as usize].push((0, 0));
        Self { free, allocated: Vec::new() }
    }

    fn allocate(&mut self, wanted_order: u32, max_order: u32) -> Option<(u32, u32)> {
        let order = (wanted_order..=max_order).find(|&o| !self.free[o as usize].is_empty())?;
        let (x, y) = self.free[order as usize].pop()?;
        let mut current = order;
        while current > wanted_order {
            current -= 1;
            let half = 1u32 << current;
            // Keep the top-left child and return the other three to the free lists.
            self.free[current as usize].push((x + half, y));
            self.free[current as usize].push((x, y + half));
            self.free[current as usize].push((x + half, y + half));
        }
        self.allocated.push((x, y, wanted_order));
        Some((x, y))
    }

    fn free(&mut self, mut x: u32, mut y: u32, mut order: u32, max_order: u32) -> bool {
        let Some(at) = self.allocated.iter().position(|&b| b == (x, y, order)) else {
            return false;
        };
        self.allocated.swap_remove(at);

        while order < max_order {
            let child = 1u32 << order;
            let parent_order = order + 1;
            let parent_size = child << 1;
            let px = x & !(parent_size - 1);
            let py = y & !(parent_size - 1);
            let siblings = [(px, py), (px + child, py), (px, py + child), (px + child, py + child)];
            let mut found = [None; 4];
            let mut complete = true;
            for (i, &(sx, sy)) in siblings.iter().enumerate() {
                if (sx, sy) == (x, y) {
                    continue;
                }
                match self.free[order as usize].iter().position(|&p| p == (sx, sy)) {
                    Some(index) => found[i] = Some(index),
                    None => {
                        complete = false;
                        break;
                    }
                }
            }
            if !complete {
                break;
            }
            // Remove high indices first so earlier positions remain valid.
            let mut indices: Vec<usize> = found.into_iter().flatten().collect();
            indices.sort_unstable_by(|a, b| b.cmp(a));
            for index in indices {
                self.free[order as usize].swap_remove(index);
            }
            x = px;
            y = py;
            order = parent_order;
        }
        self.free[order as usize].push((x, y));
        true
    }
}

/// A multi-page buddy allocator. No GPU API or external crate is required.
///
/// `page_size` must be a power of two. Allocations reserve enough border for the
/// requested mip chain; dimensions need not themselves be powers of two.
pub struct TextureAtlas {
    page_size: u32,
    max_order: u32,
    pages: Vec<Page>,
}

impl TextureAtlas {
    pub fn new(page_size: u32) -> Option<Self> {
        if page_size < 2 || !page_size.is_power_of_two() {
            return None;
        }
        Some(Self { page_size, max_order: page_size.trailing_zeros(), pages: Vec::new() })
    }

    pub fn page_size(&self) -> u32 {
        self.page_size
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// Allocate a texture including a border suitable for all its mip levels.
    /// The border is `2^(mip_levels - 1)` at level zero and at least one texel at
    /// the last supplied mip. Returns `None` for zero dimensions, invalid mip
    /// counts, or a texture too large for one page.
    pub fn allocate(&mut self, width: u32, height: u32, mip_levels: u32) -> Option<AtlasAllocation> {
        if width == 0 || height == 0 || mip_levels == 0 || mip_levels > 32 {
            return None;
        }
        let padding = 1u32.checked_shl(mip_levels - 1)?;
        let outer_w = width.checked_add(padding.checked_mul(2)?)?;
        let outer_h = height.checked_add(padding.checked_mul(2)?)?;
        let outer = outer_w.max(outer_h);
        if outer > self.page_size {
            return None;
        }
        let wanted_order = ceil_log2(outer);
        if wanted_order > self.max_order || wanted_order < mip_levels - 1 {
            return None;
        }

        let mut found = None;
        for (page_index, page) in self.pages.iter_mut().enumerate() {
            if let Some((block_x, block_y)) = page.allocate(wanted_order, self.max_order) {
                found = Some((page_index as u32, block_x, block_y));
                break;
            }
        }
        let (page, block_x, block_y) = match found {
            Some(found) => found,
            None => {
                let mut page = Page::new(self.max_order);
                let (x, y) = page.allocate(wanted_order, self.max_order)?;
                self.pages.push(page);
                (self.pages.len() as u32 - 1, x, y)
            }
        };

        Some(AtlasAllocation {
            page,
            x: block_x + padding,
            y: block_y + padding,
            width,
            height,
            padding,
            mip_levels,
            block_x,
            block_y,
            block_order: wanted_order,
        })
    }

    /// Release an allocation. Returns false for a stale or already-freed allocation.
    pub fn free(&mut self, allocation: AtlasAllocation) -> bool {
        let Some(page) = self.pages.get_mut(allocation.page as usize) else {
            return false;
        };
        page.free(allocation.block_x, allocation.block_y, allocation.block_order, self.max_order)
    }
}

fn ceil_log2(n: u32) -> u32 {
    debug_assert!(n > 0);
    u32::BITS - (n - 1).leading_zeros()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allocations_are_aligned_for_every_mip() {
        let mut atlas = TextureAtlas::new(256).unwrap();
        let a = atlas.allocate(19, 37, 5).unwrap();
        let align = 1 << (a.mip_levels - 1);
        assert_eq!(a.x % align, 0);
        assert_eq!(a.y % align, 0);
        for mip in 0..a.mip_levels {
            let r = a.mip_rect(mip).unwrap();
            assert_eq!(r.x % (1u32.max(align >> mip)), 0);
            assert_eq!(r.y % (1u32.max(align >> mip)), 0);
            assert!(r.padding >= 1);
        }
        assert!(a.mip_rect(a.mip_levels).is_none());
    }

    #[test]
    fn allocations_do_not_overlap() {
        let mut atlas = TextureAtlas::new(256).unwrap();
        let mut allocations = Vec::new();
        for i in 0..40 {
            let w = 8 + (i % 5) * 3;
            let h = 9 + (i % 7) * 2;
            allocations.push(atlas.allocate(w, h, 3).unwrap());
        }
        for (i, a) in allocations.iter().enumerate() {
            let a0 = (a.block_x, a.block_y);
            let a1 = (a.block_x + (1 << a.block_order), a.block_y + (1 << a.block_order));
            for b in &allocations[i + 1..] {
                if a.page != b.page {
                    continue;
                }
                let b0 = (b.block_x, b.block_y);
                let b1 = (b.block_x + (1 << b.block_order), b.block_y + (1 << b.block_order));
                assert!(a1.0 <= b0.0 || b1.0 <= a0.0 || a1.1 <= b0.1 || b1.1 <= a0.1);
            }
        }
    }

    #[test]
    fn freed_blocks_coalesce_and_are_reused() {
        let mut atlas = TextureAtlas::new(64).unwrap();
        let allocations: Vec<_> = (0..4).map(|_| atlas.allocate(16, 16, 1).unwrap()).collect();
        assert_eq!(atlas.page_count(), 1);
        for allocation in allocations {
            assert!(atlas.free(allocation));
            assert!(!atlas.free(allocation));
        }
        let again = atlas.allocate(48, 48, 1).unwrap();
        assert_eq!(again.page, 0);
        assert_eq!((again.block_x, again.block_y, again.block_order), (0, 0, 6));
    }

    #[test]
    fn creates_a_new_page_when_full() {
        let mut atlas = TextureAtlas::new(16).unwrap();
        for _ in 0..5 {
            atlas.allocate(4, 4, 1).unwrap();
        }
        assert_eq!(atlas.page_count(), 2);
    }

    #[test]
    fn rejects_invalid_or_oversized_textures() {
        let mut atlas = TextureAtlas::new(64).unwrap();
        assert!(atlas.allocate(0, 1, 1).is_none());
        assert!(atlas.allocate(1, 1, 0).is_none());
        assert!(atlas.allocate(1, 1, 33).is_none());
        assert!(atlas.allocate(64, 1, 1).is_none());
        assert!(TextureAtlas::new(63).is_none());
    }
}
