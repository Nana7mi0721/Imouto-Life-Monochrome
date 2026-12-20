//! Multi-page RGBA8 atlas for front-ends that can bind one texture per page.
//!
//! Pages are allocated lazily at [`PAGE_SIZE`] x [`PAGE_SIZE`] (4 MiB each) instead of
//! reserving a single 4096x4096 (64 MiB) backing store upfront. Assets larger than
//! [`PAGE_SIZE`] receive a dedicated page sized exactly to the image, up to
//! [`MAX_OVERSIZED_DIM`]. Every mutation and reset strictly advances `next_revision` so a
//! front-end never mistakes new pixels for a stale cached GPU texture.

use std::collections::{HashMap, HashSet};

use crate::assets::{Assets, ImageData};
use crate::atlas::{
    Atlas, AtlasMiss, AtlasMissReason, AtlasPacker, AtlasSlot, ATLAS_HEIGHT_ALIGN, ATLAS_SIZE,
};
use crate::sysgraphic;

/// Edge length of a standard atlas page, in pixels (4 MiB RGBA8).
pub const PAGE_SIZE: u32 = 1024;

/// Maximum number of live pages before the next frame triggers a reset.
pub const MAX_PAGES: usize = 16;

/// Largest dimension allowed for a dedicated oversized page.
pub const MAX_OVERSIZED_DIM: u32 = ATLAS_SIZE;

/// Lazily allocated multi-page atlas backed by [`Atlas`] shelf packers.
pub struct PagedAtlas {
    page_size: u32,
    max_pages: usize,
    max_oversized_dim: u32,
    pages: Vec<Atlas>,
    page_revisions: Vec<u64>,
    page_oversized: Vec<bool>,
    index: HashMap<String, usize>,
    next_revision: u64,
    total_revision: u64,
    reset_pending: bool,
    misses: Vec<AtlasMiss>,
    missed: HashSet<String>,
}

impl Default for PagedAtlas {
    fn default() -> Self {
        Self::new()
    }
}

impl PagedAtlas {
    /// Empty paged atlas with zero backing pages allocated.
    #[must_use]
    pub fn new() -> Self {
        Self::with_limits(PAGE_SIZE, MAX_PAGES, MAX_OVERSIZED_DIM)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn with_limits(page_size: u32, max_pages: usize, max_oversized_dim: u32) -> Self {
        Self {
            page_size,
            max_pages,
            max_oversized_dim,
            pages: Vec::new(),
            page_revisions: Vec::new(),
            page_oversized: Vec::new(),
            index: HashMap::new(),
            next_revision: 1,
            total_revision: 1,
            reset_pending: false,
            misses: Vec::new(),
            missed: HashSet::new(),
        }
    }

    /// Drops all pages when the previous frame exhausted [`MAX_PAGES`].
    pub fn begin_frame(&mut self) {
        if !self.reset_pending {
            return;
        }
        self.clear_preserving_revision();
    }

    /// Frees every backing page and clears entries while strictly advancing revisions.
    ///
    /// Monotonic revision numbers prevent a front-end from reusing a stale GPU texture
    /// after background memory trimming or page overflow.
    pub fn clear_preserving_revision(&mut self) {
        self.pages.clear();
        self.page_revisions.clear();
        self.page_oversized.clear();
        self.index.clear();
        self.misses.clear();
        self.missed.clear();
        self.reset_pending = false;
        let _ = self.bump_revision();
    }

    /// Number of currently allocated pages.
    #[must_use]
    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// Monotonic revision for `page`, or `0` when `page` is out of range.
    #[must_use]
    pub fn page_revision(&self, page: usize) -> u64 {
        self.page_revisions.get(page).copied().unwrap_or(0)
    }

    /// Monotonic revision bumped on every mutation, clear, or reset.
    #[must_use]
    pub fn total_revision(&self) -> u64 {
        self.total_revision
    }

    /// Aligned top-left upload size for `page`, or `[0, 0]` when empty or out of range.
    #[must_use]
    pub fn page_content_size(&self, page: usize) -> [u32; 2] {
        self.pages
            .get(page)
            .map_or([0, 0], |p| p.content_size_aligned(ATLAS_HEIGHT_ALIGN))
    }

    /// Copies the top-left `target[0] x target[1]` RGBA8 rows of `page` into `out`.
    pub fn copy_page_content_pixels(&self, page: usize, target: [u32; 2], out: &mut [u8]) -> bool {
        self.pages
            .get(page)
            .is_some_and(|p| p.copy_content_pixels_size(target, out))
    }

    /// Number of distinct packed entries across all pages.
    #[must_use]
    pub fn len(&self) -> usize {
        self.index.len()
    }

    /// True when nothing is packed across any page.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    /// Looks up an already-packed entry by cache key.
    #[must_use]
    pub fn entry(&self, name: &str) -> Option<AtlasSlot> {
        let &page_idx = self.index.get(name)?;
        let page = self.pages.get(page_idx)?;
        let rect = page.entry(name)?;
        Some(AtlasSlot {
            page: page_idx as u32,
            page_size: page.size(),
            rect,
        })
    }

    /// Native size of an already-packed entry.
    #[must_use]
    pub fn source_size(&self, name: &str) -> Option<[u32; 2]> {
        let &page_idx = self.index.get(name)?;
        self.pages.get(page_idx)?.source_size(name)
    }

    /// Packs `image` under `name`, returning its page and rectangle.
    ///
    /// Re-adding an existing key returns its original slot without bumping any revision.
    /// Assets exceeding [`PAGE_SIZE`] receive a dedicated exact-size page (up to
    /// [`MAX_OVERSIZED_DIM`]) so standard pages remain compact.
    pub fn add(&mut self, name: &str, image: &ImageData) -> Option<AtlasSlot> {
        if let Some(slot) = self.entry(name) {
            return Some(slot);
        }
        let (w, h) = (image.width, image.height);
        if w == 0 || h == 0 {
            self.miss(name, [w, h], AtlasMissReason::Empty);
            return None;
        }
        if w > self.max_oversized_dim || h > self.max_oversized_dim {
            self.miss(name, [w, h], AtlasMissReason::TooLarge);
            return None;
        }

        let oversized = w > self.page_size || h > self.page_size;
        if !oversized {
            for (page_idx, page) in self.pages.iter_mut().enumerate() {
                if self.page_oversized[page_idx] {
                    continue;
                }
                if let Some(rect) = page.add_if_fits(name, image) {
                    let page_size = page.size();
                    self.index.insert(name.to_owned(), page_idx);
                    let rev = self.bump_revision();
                    self.page_revisions[page_idx] = rev;
                    return Some(AtlasSlot {
                        page: page_idx as u32,
                        page_size,
                        rect,
                    });
                }
            }
        }

        if self.pages.len() >= self.max_pages {
            if !self.index.is_empty() {
                self.reset_pending = true;
            }
            self.miss(name, [w, h], AtlasMissReason::Full);
            return None;
        }

        let (pw, ph) = if oversized {
            (w, h)
        } else {
            (self.page_size, self.page_size)
        };
        let mut page = Atlas::with_size(pw, ph);
        let Some(rect) = page.add_if_fits(name, image) else {
            self.miss(name, [w, h], AtlasMissReason::TooLarge);
            return None;
        };
        let page_idx = self.pages.len();
        let page_size = page.size();
        self.pages.push(page);
        self.page_oversized.push(oversized);
        let rev = self.bump_revision();
        self.page_revisions.push(rev);
        self.index.insert(name.to_owned(), page_idx);
        Some(AtlasSlot {
            page: page_idx as u32,
            page_size,
            rect,
        })
    }

    /// Loads an asset by WOLF name and packs it, caching by that name.
    pub fn add_asset(&mut self, assets: &mut Assets, name: &str) -> Option<AtlasSlot> {
        if let Some(slot) = self.entry(name) {
            return Some(slot);
        }
        let image = match assets.load(name) {
            Ok(image) => image,
            Err(_) => {
                self.miss(name, [0, 0], AtlasMissReason::LoadFailed);
                return None;
            }
        };
        self.add(name, &image)
    }

    /// Packs one `[x, y, w, h]` cell of a named image, caching by `name#x,y,w,h`.
    pub fn add_asset_region(
        &mut self,
        assets: &mut Assets,
        name: &str,
        src: [u32; 4],
    ) -> Option<AtlasSlot> {
        let key = format!("{name}#{},{},{},{}", src[0], src[1], src[2], src[3]);
        if let Some(slot) = self.entry(&key) {
            return Some(slot);
        }
        let image = match assets.load(name) {
            Ok(image) => image,
            Err(_) => {
                self.miss(&key, [0, 0], AtlasMissReason::LoadFailed);
                return None;
            }
        };
        let cell = match image.crop(src) {
            Some(cell) => cell,
            None => {
                self.miss(&key, [src[2], src[3]], AtlasMissReason::CropFailed);
                return None;
            }
        };
        self.add(&key, &cell)
    }

    /// Renders a built-in `<...>` shape at `w x h` and packs it under its sysgraphic key.
    pub fn add_sysgraphic(
        &mut self,
        shape: sysgraphic::Shape,
        w: u32,
        h: u32,
    ) -> Option<AtlasSlot> {
        let key = sysgraphic::atlas_key(shape, w, h);
        if let Some(slot) = self.entry(&key) {
            return Some(slot);
        }
        let image = match sysgraphic::render(shape, w, h) {
            Some(image) => image,
            None => {
                self.miss(&key, [w, h], AtlasMissReason::Empty);
                return None;
            }
        };
        self.add(&key, &image)
    }

    /// Every refused pack request, in first-seen order.
    #[must_use]
    pub fn misses(&self) -> &[AtlasMiss] {
        &self.misses
    }

    /// Takes the refused list so the next frame reports fresh misses.
    pub fn take_misses(&mut self) -> Vec<AtlasMiss> {
        self.missed.clear();
        std::mem::take(&mut self.misses)
    }

    /// Same as [`PagedAtlas::take_misses`], pre-formatted as `atlas <reason>: <key>`.
    pub fn take_warnings(&mut self) -> Vec<String> {
        self.take_misses()
            .into_iter()
            .map(|miss| format!("atlas {}: {}", miss.reason.as_str(), miss.key))
            .collect()
    }

    fn bump_revision(&mut self) -> u64 {
        self.next_revision = self.next_revision.wrapping_add(1).max(1);
        self.total_revision = self.total_revision.wrapping_add(1).max(1);
        self.next_revision
    }

    fn miss(&mut self, key: &str, size: [u32; 2], reason: AtlasMissReason) {
        if !self.missed.insert(key.to_owned()) {
            return;
        }
        self.misses.push(AtlasMiss {
            key: key.to_owned(),
            size,
            reason,
        });
    }
}

impl AtlasPacker for PagedAtlas {
    fn add_asset_slot(&mut self, assets: &mut Assets, name: &str) -> Option<AtlasSlot> {
        self.add_asset(assets, name)
    }

    fn add_asset_region_slot(
        &mut self,
        assets: &mut Assets,
        name: &str,
        src: [u32; 4],
    ) -> Option<AtlasSlot> {
        self.add_asset_region(assets, name, src)
    }

    fn add_sysgraphic_slot(
        &mut self,
        shape: sysgraphic::Shape,
        w: u32,
        h: u32,
    ) -> Option<AtlasSlot> {
        self.add_sysgraphic(shape, w, h)
    }

    fn source_size_slot(&self, name: &str) -> Option<[u32; 2]> {
        self.source_size(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid_image(w: u32, h: u32, fill: u8) -> ImageData {
        ImageData::new(w, h, vec![fill; (w * h * 4) as usize]).expect("image")
    }

    #[test]
    fn starts_empty_with_zero_pages_allocated() {
        let atlas = PagedAtlas::new();
        assert_eq!(atlas.page_count(), 0);
        assert!(atlas.is_empty());
        assert_eq!(atlas.len(), 0);
        assert_eq!(atlas.page_revision(0), 0);
        assert_eq!(atlas.page_content_size(0), [0, 0]);
        assert!(atlas.total_revision() >= 1);
    }

    #[test]
    fn small_entries_share_page_zero_and_only_bump_page_zero() {
        let mut atlas = PagedAtlas::with_limits(512, 4, 2048);
        let a = atlas.add("a", &solid_image(128, 64, 0x11)).expect("a");
        assert_eq!(a.page, 0);
        assert_eq!(a.page_size, [512, 512]);
        let rev_after_a = atlas.page_revision(0);
        let total_after_a = atlas.total_revision();

        let b = atlas.add("b", &solid_image(128, 64, 0x22)).expect("b");
        assert_eq!(b.page, 0);
        assert_eq!(atlas.page_count(), 1);
        assert!(atlas.page_revision(0) > rev_after_a);
        assert!(atlas.total_revision() > total_after_a);
    }

    #[test]
    fn filling_page_zero_opens_page_one_without_bumping_page_zero_revision() {
        let mut atlas = PagedAtlas::with_limits(256, 4, 1024);
        let first = atlas
            .add("first", &solid_image(256, 256, 0x11))
            .expect("first");
        assert_eq!(first.page, 0);
        let page0_rev = atlas.page_revision(0);

        let second = atlas
            .add("second", &solid_image(256, 256, 0x22))
            .expect("second");
        assert_eq!(second.page, 1);
        assert_eq!(atlas.page_count(), 2);
        assert_eq!(
            atlas.page_revision(0),
            page0_rev,
            "spilling onto page 1 must not invalidate page 0"
        );
        assert!(atlas.page_revision(1) > page0_rev);
    }

    #[test]
    fn oversized_image_gets_exact_dedicated_page() {
        let mut atlas = PagedAtlas::new();
        let slot = atlas
            .add("wide_cg", &solid_image(1280, 720, 0x55))
            .expect("dedicated oversized page");
        assert_eq!(slot.page, 0);
        assert_eq!(slot.page_size, [1280, 720]);
        assert_eq!(atlas.page_content_size(0), [1280, 720]);

        // Small entries must not be packed into the dedicated oversized page.
        let small = atlas.add("icon", &solid_image(32, 32, 0x77)).expect("icon");
        assert_eq!(small.page, 1);
        assert_eq!(small.page_size, [PAGE_SIZE, PAGE_SIZE]);
    }

    #[test]
    fn overflowing_max_pages_resets_next_frame_with_monotonic_revision() {
        let mut atlas = PagedAtlas::with_limits(64, 2, 256);
        assert!(atlas.add("p0", &solid_image(64, 64, 0x01)).is_some());
        assert!(atlas.add("p1", &solid_image(64, 64, 0x02)).is_some());
        let rev_before = atlas.total_revision();
        let max_page_rev = atlas.page_revision(1);

        assert!(atlas.add("p2", &solid_image(64, 64, 0x03)).is_none());
        assert_eq!(atlas.misses()[0].reason, AtlasMissReason::Full);
        assert_eq!(atlas.page_count(), 2, "reset happens on begin_frame");

        atlas.begin_frame();
        assert_eq!(atlas.page_count(), 0);
        assert!(atlas.is_empty());
        assert!(atlas.total_revision() > rev_before);

        let after = atlas
            .add("p2", &solid_image(64, 64, 0x03))
            .expect("fits after reset");
        assert_eq!(after.page, 0);
        assert!(atlas.page_revision(0) > max_page_rev);
    }

    #[test]
    fn re_adding_existing_key_is_a_noop_without_revision_bump() {
        let mut atlas = PagedAtlas::with_limits(256, 4, 1024);
        let first = atlas.add("dup", &solid_image(64, 64, 0xAA)).expect("first");
        let p_rev = atlas.page_revision(0);
        let t_rev = atlas.total_revision();

        let second = atlas
            .add("dup", &solid_image(64, 64, 0xBB))
            .expect("second");
        assert_eq!(first, second);
        assert_eq!(atlas.page_revision(0), p_rev);
        assert_eq!(atlas.total_revision(), t_rev);
    }

    #[test]
    fn copy_page_content_pixels_matches_aligned_size() {
        let mut atlas = PagedAtlas::with_limits(1024, 2, 2048);
        let px = [200u8, 100, 50, 255].repeat(30 * 20);
        let img = ImageData::new(30, 20, px).expect("img");
        atlas.add("small", &img).expect("small");

        let target = atlas.page_content_size(0);
        assert_eq!(target, [256, 256]);
        let mut out = vec![0u8; (target[0] * target[1] * 4) as usize];
        assert!(atlas.copy_page_content_pixels(0, target, &mut out));
        assert_eq!(&out[..4], &[200, 100, 50, 255]);
        let far = ((255 * 256) + 255) * 4;
        assert_eq!(&out[far..far + 4], &[0, 0, 0, 0]);
        assert!(!atlas.copy_page_content_pixels(0, target, &mut out[..16]));
        assert!(!atlas.copy_page_content_pixels(9, target, &mut out));
    }

    #[test]
    fn clear_preserving_revision_drops_pages_and_advances_revisions() {
        let mut atlas = PagedAtlas::with_limits(256, 4, 1024);
        atlas.add("a", &solid_image(64, 64, 0x10)).expect("a");
        let p_rev = atlas.page_revision(0);
        let t_rev = atlas.total_revision();

        atlas.clear_preserving_revision();
        assert_eq!(atlas.page_count(), 0);
        assert!(atlas.is_empty());
        assert!(atlas.total_revision() > t_rev);

        atlas.add("b", &solid_image(64, 64, 0x20)).expect("b");
        assert_eq!(atlas.page_count(), 1);
        assert!(atlas.page_revision(0) > p_rev);
    }

    #[test]
    fn too_large_and_empty_images_are_rejected_without_arming_reset() {
        let mut atlas = PagedAtlas::with_limits(128, 2, 256);
        atlas.add("ok", &solid_image(32, 32, 0x01)).expect("ok");
        assert!(atlas.add("empty", &solid_image(0, 0, 0)).is_none());
        assert!(atlas.add("huge", &solid_image(300, 10, 0)).is_none());
        atlas.begin_frame();
        assert_eq!(atlas.len(), 1);
        assert_eq!(atlas.misses().len(), 2);
        assert_eq!(atlas.misses()[0].reason, AtlasMissReason::Empty);
        assert_eq!(atlas.misses()[1].reason, AtlasMissReason::TooLarge);
    }
}
