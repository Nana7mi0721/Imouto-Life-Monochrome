//! Multi-page RGBA8 atlas for front-ends that can bind one texture per page.
//!
//! Pages are allocated lazily at [`PAGE_SIZE`] x [`PAGE_SIZE`] (4 MiB each) instead of
//! reserving a single 4096x4096 (64 MiB) backing store upfront. Small HUD/UI assets up
//! to [`PINNED_MAX_DIM`] pack into a small pinned tier that LRU eviction never drops,
//! while assets larger than [`PAGE_SIZE`] receive a dedicated read-only page sized
//! exactly to the image, up to [`MAX_OVERSIZED_DIM`]. When all configured page slots
//! (initially [`MAX_PAGES`]) are occupied, the oldest non-pinned page from an earlier
//! frame is evicted in place; every mutation and reset strictly advances `next_revision`
//! so a front-end never mistakes new pixels for a stale cached GPU texture.

use std::collections::{HashMap, HashSet};

use crate::assets::{Assets, ImageData};
use crate::atlas::{
    Atlas, AtlasMiss, AtlasMissReason, AtlasPacker, AtlasRect, AtlasSlot, ATLAS_HEIGHT_ALIGN,
    ATLAS_SIZE,
};
use crate::sysgraphic;

/// Edge length of a standard atlas page, in pixels (4 MiB RGBA8).
pub const PAGE_SIZE: u32 = 1024;

/// Maximum number of live pages before LRU eviction or a next-frame reset.
pub const MAX_PAGES: usize = 16;

/// Largest dimension allowed for a dedicated oversized page.
pub const MAX_OVERSIZED_DIM: u32 = ATLAS_SIZE;

/// Maximum width and height of an asset eligible for the pinned HUD/UI tier.
pub const PINNED_MAX_DIM: u32 = 256;

struct PageSlot {
    atlas: Atlas,
    revision: u64,
    oversized: bool,
    pinned: bool,
    sealed: bool,
    last_used_frame: u64,
    full_keys: Vec<String>,
    region_keys: Vec<(String, [u32; 4])>,
}

enum PackRequest<'a> {
    Full {
        name: &'a str,
        image: &'a ImageData,
    },
    Region {
        name: &'a str,
        atlas_key: &'a str,
        image: &'a ImageData,
        src: [u32; 4],
    },
}

impl PackRequest<'_> {
    fn dims(&self) -> (u32, u32) {
        match *self {
            Self::Full { image, .. } => (image.width, image.height),
            Self::Region { src, .. } => (src[2], src[3]),
        }
    }

    fn miss_key(&self) -> &str {
        match *self {
            Self::Full { name, .. } => name,
            Self::Region { atlas_key, .. } => atlas_key,
        }
    }

    fn pack_into(&self, atlas: &mut Atlas) -> Option<AtlasRect> {
        match *self {
            Self::Full { name, image } => atlas.add_if_fits(name, image),
            Self::Region {
                atlas_key,
                image,
                src,
                ..
            } => atlas.add_region_if_fits(atlas_key, image, src),
        }
    }
}

fn format_region_key(name: &str, src: [u32; 4]) -> String {
    format!("{name}#{},{},{},{}", src[0], src[1], src[2], src[3])
}

fn parse_region_key(key: &str) -> Option<(&str, [u32; 4])> {
    let (name, rest) = key.rsplit_once('#')?;
    let mut parts = rest.split(',');
    let x = parts.next()?.parse::<u32>().ok()?;
    let y = parts.next()?.parse::<u32>().ok()?;
    let w = parts.next()?.parse::<u32>().ok()?;
    let h = parts.next()?.parse::<u32>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((name, [x, y, w, h]))
}

/// Lazily allocated multi-page atlas backed by [`Atlas`] shelf packers.
pub struct PagedAtlas {
    page_size: u32,
    max_pages: usize,
    max_oversized_dim: u32,
    pages: Vec<PageSlot>,
    full_index: HashMap<String, (usize, AtlasRect, [u32; 2])>,
    region_index: HashMap<String, Vec<([u32; 4], usize, AtlasRect)>>,
    region_count: usize,
    frame_counter: u64,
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
            full_index: HashMap::new(),
            region_index: HashMap::new(),
            region_count: 0,
            frame_counter: 1,
            next_revision: 1,
            total_revision: 1,
            reset_pending: false,
            misses: Vec::new(),
            missed: HashSet::new(),
        }
    }

    /// Updates the resident page limit, clamping it to at least 4.
    ///
    /// Growing is lazy and leaves resident pages untouched. Shrinking below the
    /// current page count clears them while advancing revisions so the front-end
    /// re-uploads only what the next frame needs.
    pub fn set_max_pages(&mut self, max_pages: usize) {
        let max_pages = max_pages.max(4);
        if self.max_pages == max_pages {
            return;
        }
        self.max_pages = max_pages;
        if self.pages.len() > self.max_pages {
            self.clear_preserving_revision();
        }
    }

    /// Advances the frame clock and drops all pages if the previous frame could not
    /// evict any non-pinned page (all non-pinned pages were active in the same frame).
    pub fn begin_frame(&mut self) {
        self.frame_counter = self.frame_counter.saturating_add(1);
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
        self.full_index.clear();
        self.region_index.clear();
        self.region_count = 0;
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
        self.pages.get(page).map_or(0, |slot| slot.revision)
    }

    /// Monotonic revision bumped on every mutation, clear, or reset.
    #[must_use]
    pub fn total_revision(&self) -> u64 {
        self.total_revision
    }

    /// Aligned top-left upload size for `page`, or `[0, 0]` when empty or out of range.
    #[must_use]
    pub fn page_content_size(&self, page: usize) -> [u32; 2] {
        self.pages.get(page).map_or([0, 0], |slot| {
            slot.atlas.content_size_aligned(ATLAS_HEIGHT_ALIGN)
        })
    }

    /// Copies the top-left `target[0] x target[1]` RGBA8 rows of `page` into `out`.
    pub fn copy_page_content_pixels(&self, page: usize, target: [u32; 2], out: &mut [u8]) -> bool {
        self.pages
            .get(page)
            .is_some_and(|slot| slot.atlas.copy_content_pixels_size(target, out))
    }

    /// True when `page` is a dedicated oversized page.
    #[must_use]
    pub fn page_is_oversized(&self, page: usize) -> bool {
        self.pages.get(page).is_some_and(|slot| slot.oversized)
    }

    /// True when `page` no longer accepts new entries (oversized or nearly full).
    #[must_use]
    pub fn page_is_sealed(&self, page: usize) -> bool {
        self.pages.get(page).is_some_and(|slot| slot.sealed)
    }

    /// True when `page` still retains its CPU RGBA8 backing buffer.
    #[must_use]
    pub fn page_has_pixels(&self, page: usize) -> bool {
        self.pages
            .get(page)
            .is_some_and(|slot| slot.atlas.has_pixels())
    }

    /// Releases the CPU pixel backing of an uploaded read-only or sealed page.
    ///
    /// Returns `true` only when `page` is valid, its current revision matches `revision`,
    /// and the page is oversized or sealed so no further CPU blits will target it before
    /// LRU eviction reallocates its backing.
    pub fn ack_page_uploaded(&mut self, page: usize, revision: u64) -> bool {
        let Some(slot) = self.pages.get_mut(page) else {
            return false;
        };
        if slot.revision != revision || !(slot.oversized || slot.sealed) {
            return false;
        }
        slot.atlas.drop_pixels();
        true
    }

    /// Number of distinct packed entries across all pages.
    #[must_use]
    pub fn len(&self) -> usize {
        self.full_index.len() + self.region_count
    }

    /// True when nothing is packed across any page.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.full_index.is_empty() && self.region_count == 0
    }

    /// Looks up an already-packed entry by cache key.
    #[must_use]
    pub fn entry(&self, name: &str) -> Option<AtlasSlot> {
        if let Some(&(page_idx, rect, _)) = self.full_index.get(name) {
            let slot = self.pages.get(page_idx)?;
            return Some(AtlasSlot {
                page: page_idx as u32,
                page_size: slot.atlas.size(),
                rect,
            });
        }
        let (asset_name, src) = parse_region_key(name)?;
        let entries = self.region_index.get(asset_name)?;
        let &(_, page_idx, rect) = entries
            .iter()
            .find(|(cached_src, _, _)| *cached_src == src)?;
        let slot = self.pages.get(page_idx)?;
        Some(AtlasSlot {
            page: page_idx as u32,
            page_size: slot.atlas.size(),
            rect,
        })
    }

    /// Native size of an already-packed entry.
    #[must_use]
    pub fn source_size(&self, name: &str) -> Option<[u32; 2]> {
        if let Some(&(_, _, size)) = self.full_index.get(name) {
            return Some(size);
        }
        let (asset_name, src) = parse_region_key(name)?;
        let entries = self.region_index.get(asset_name)?;
        let &(_, _, rect) = entries
            .iter()
            .find(|(cached_src, _, _)| *cached_src == src)?;
        Some([rect.w, rect.h])
    }

    /// Packs `image` under `name`, returning its page and rectangle.
    ///
    /// Re-adding an existing key returns its original slot without bumping any revision.
    /// Assets exceeding [`PAGE_SIZE`] receive a dedicated exact-size page (up to
    /// [`MAX_OVERSIZED_DIM`]) so standard pages remain compact.
    pub fn add(&mut self, name: &str, image: &ImageData) -> Option<AtlasSlot> {
        if let Some(slot) = self.lookup_full_and_touch(name) {
            return Some(slot);
        }
        if image.width == 0 || image.height == 0 {
            self.miss(name, [image.width, image.height], AtlasMissReason::Empty);
            return None;
        }
        self.pack_miss(PackRequest::Full { name, image })
    }

    /// Loads an asset by WOLF name and packs it, caching by that name.
    pub fn add_asset(&mut self, assets: &mut Assets, name: &str) -> Option<AtlasSlot> {
        if let Some(slot) = self.lookup_full_and_touch(name) {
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

    /// Packs one `[x, y, w, h]` cell of a named image, keyed by `(name, src)` so cache hits
    /// allocate nothing and misses blit directly without an intermediate crop buffer.
    pub fn add_asset_region(
        &mut self,
        assets: &mut Assets,
        name: &str,
        src: [u32; 4],
    ) -> Option<AtlasSlot> {
        if let Some(slot) = self.lookup_region_and_touch(name, src) {
            return Some(slot);
        }
        let image = match assets.load(name) {
            Ok(image) => image,
            Err(_) => {
                let key = format_region_key(name, src);
                self.miss(&key, [0, 0], AtlasMissReason::LoadFailed);
                return None;
            }
        };
        self.add_region_internal(name, &image, src)
    }

    /// Renders a built-in `<...>` shape at `w x h` and packs it under its sysgraphic key.
    pub fn add_sysgraphic(
        &mut self,
        shape: sysgraphic::Shape,
        w: u32,
        h: u32,
    ) -> Option<AtlasSlot> {
        let key = sysgraphic::atlas_key(shape, w, h);
        if let Some(slot) = self.lookup_full_and_touch(&key) {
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

    fn max_pinned_pages(&self) -> usize {
        if self.max_pages >= 4 {
            2
        } else if self.max_pages >= 3 {
            1
        } else {
            0
        }
    }

    fn qualifies_pinned(&self, w: u32, h: u32, oversized: bool) -> bool {
        self.max_pinned_pages() > 0
            && !oversized
            && w <= PINNED_MAX_DIM
            && h <= PINNED_MAX_DIM
            && (w < self.page_size || h < self.page_size)
    }

    fn lookup_full_and_touch(&mut self, name: &str) -> Option<AtlasSlot> {
        let &(page_idx, rect, _) = self.full_index.get(name)?;
        let slot = self.pages.get_mut(page_idx)?;
        slot.last_used_frame = self.frame_counter;
        Some(AtlasSlot {
            page: page_idx as u32,
            page_size: slot.atlas.size(),
            rect,
        })
    }

    fn lookup_region_and_touch(&mut self, name: &str, src: [u32; 4]) -> Option<AtlasSlot> {
        let entries = self.region_index.get(name)?;
        let &(_, page_idx, rect) = entries
            .iter()
            .find(|(cached_src, _, _)| *cached_src == src)?;
        let slot = self.pages.get_mut(page_idx)?;
        slot.last_used_frame = self.frame_counter;
        Some(AtlasSlot {
            page: page_idx as u32,
            page_size: slot.atlas.size(),
            rect,
        })
    }

    fn add_region_internal(
        &mut self,
        name: &str,
        image: &ImageData,
        src: [u32; 4],
    ) -> Option<AtlasSlot> {
        let [src_x, src_y, w, h] = src;
        let src_valid = w > 0
            && h > 0
            && src_x
                .checked_add(w)
                .is_some_and(|right| right <= image.width)
            && src_y
                .checked_add(h)
                .is_some_and(|bottom| bottom <= image.height)
            && (image.width as usize)
                .checked_mul(image.height as usize)
                .and_then(|pixels| pixels.checked_mul(4))
                .is_some_and(|needed| image.rgba.len() >= needed);
        let atlas_key = format_region_key(name, src);
        if !src_valid {
            self.miss(&atlas_key, [w, h], AtlasMissReason::CropFailed);
            return None;
        }
        self.pack_miss(PackRequest::Region {
            name,
            atlas_key: &atlas_key,
            image,
            src,
        })
    }

    fn pack_miss(&mut self, req: PackRequest<'_>) -> Option<AtlasSlot> {
        let (w, h) = req.dims();
        if w > self.max_oversized_dim || h > self.max_oversized_dim {
            self.miss(req.miss_key(), [w, h], AtlasMissReason::TooLarge);
            return None;
        }

        let exceeds_page = w > self.page_size || h > self.page_size;
        let dedicated = exceeds_page
            || (w >= self.page_size && h > self.page_size / 2)
            || (h >= self.page_size && w > self.page_size / 2);
        let wants_pinned = self.qualifies_pinned(w, h, exceeds_page);

        if wants_pinned {
            if let Some(slot) = self.try_pack_existing(true, &req) {
                return Some(slot);
            }
            let pinned_count = self.pages.iter().filter(|slot| slot.pinned).count();
            if pinned_count < self.max_pinned_pages() && self.pages.len() < self.max_pages {
                return self.allocate_new_page(w, h, false, true, &req);
            }
        }

        if !exceeds_page {
            if let Some(slot) = self.try_pack_existing(false, &req) {
                return Some(slot);
            }
        }

        if self.pages.len() < self.max_pages {
            return self.allocate_new_page(w, h, dedicated, false, &req);
        }

        let target_size = if dedicated {
            [w, h]
        } else {
            [self.page_size, self.page_size]
        };
        if let Some(victim_idx) = self.find_eviction_victim(target_size) {
            self.remove_page_entries(victim_idx);
            let victim = &mut self.pages[victim_idx];
            if victim.atlas.size() == target_size {
                victim.atlas.clear_page_reusing_buffer();
            } else {
                victim.atlas = Atlas::with_size(target_size[0], target_size[1]);
            }
            victim.oversized = dedicated;
            victim.pinned = false;
            victim.sealed = dedicated;
            victim.last_used_frame = self.frame_counter;
            let packed = req.pack_into(&mut victim.atlas);
            let page_size = victim.atlas.size();
            if packed.is_some() && victim.atlas.is_nearly_full() {
                victim.sealed = true;
            }
            let rev = self.bump_revision();
            self.pages[victim_idx].revision = rev;
            if let Some(rect) = packed {
                self.record_in_index(victim_idx, rect, &req);
                return Some(AtlasSlot {
                    page: victim_idx as u32,
                    page_size,
                    rect,
                });
            }
            self.miss(req.miss_key(), [w, h], AtlasMissReason::TooLarge);
            return None;
        }

        // Every non-pinned page was already drawn on this frame; evicting one now
        // would corrupt quads emitted earlier in the same draw packet.
        if !self.is_empty() {
            self.reset_pending = true;
        }
        self.miss(req.miss_key(), [w, h], AtlasMissReason::Full);
        None
    }

    fn try_pack_existing(&mut self, pinned_tier: bool, req: &PackRequest<'_>) -> Option<AtlasSlot> {
        let mut packed = None;
        for (page_idx, slot) in self.pages.iter_mut().enumerate() {
            if slot.pinned != pinned_tier
                || slot.oversized
                || slot.sealed
                || !slot.atlas.has_pixels()
            {
                continue;
            }
            if let Some(rect) = req.pack_into(&mut slot.atlas) {
                let page_size = slot.atlas.size();
                slot.last_used_frame = self.frame_counter;
                if slot.atlas.is_nearly_full() {
                    slot.sealed = true;
                }
                packed = Some((page_idx, rect, page_size));
                break;
            }
        }
        let (page_idx, rect, page_size) = packed?;
        let rev = self.bump_revision();
        self.pages[page_idx].revision = rev;
        self.record_in_index(page_idx, rect, req);
        Some(AtlasSlot {
            page: page_idx as u32,
            page_size,
            rect,
        })
    }

    fn allocate_new_page(
        &mut self,
        w: u32,
        h: u32,
        oversized: bool,
        pinned: bool,
        req: &PackRequest<'_>,
    ) -> Option<AtlasSlot> {
        let (pw, ph) = if oversized {
            (w, h)
        } else {
            (self.page_size, self.page_size)
        };
        let mut atlas = Atlas::with_size(pw, ph);
        let Some(rect) = req.pack_into(&mut atlas) else {
            self.miss(req.miss_key(), [w, h], AtlasMissReason::TooLarge);
            return None;
        };
        let sealed = oversized || atlas.is_nearly_full();
        let page_size = atlas.size();
        let page_idx = self.pages.len();
        let rev = self.bump_revision();
        self.pages.push(PageSlot {
            atlas,
            revision: rev,
            oversized,
            pinned,
            sealed,
            last_used_frame: self.frame_counter,
            full_keys: Vec::new(),
            region_keys: Vec::new(),
        });
        self.record_in_index(page_idx, rect, req);
        Some(AtlasSlot {
            page: page_idx as u32,
            page_size,
            rect,
        })
    }

    /// Selects the least-recently-used non-pinned page from an earlier frame,
    /// tie-breaking in favour of matching `target_size` so pages reuse their
    /// existing backing buffer in place when still resident.
    fn find_eviction_victim(&self, target_size: [u32; 2]) -> Option<usize> {
        let mut best: Option<(usize, u64, bool)> = None;
        for (idx, slot) in self.pages.iter().enumerate() {
            if slot.pinned || slot.last_used_frame >= self.frame_counter {
                continue;
            }
            let mismatch = slot.atlas.size() != target_size;
            let better = match best {
                None => true,
                Some((_, best_frame, best_mismatch)) => {
                    (slot.last_used_frame, mismatch) < (best_frame, best_mismatch)
                }
            };
            if better {
                best = Some((idx, slot.last_used_frame, mismatch));
            }
        }
        best.map(|(idx, _, _)| idx)
    }

    fn remove_page_entries(&mut self, page_idx: usize) {
        let full_keys = std::mem::take(&mut self.pages[page_idx].full_keys);
        for key in full_keys {
            if self
                .full_index
                .get(&key)
                .is_some_and(|(idx, _, _)| *idx == page_idx)
            {
                self.full_index.remove(&key);
            }
        }
        let region_keys = std::mem::take(&mut self.pages[page_idx].region_keys);
        for (name, src) in region_keys {
            let mut remove_bucket = false;
            if let Some(entries) = self.region_index.get_mut(&name) {
                if let Some(pos) = entries
                    .iter()
                    .position(|(cached_src, idx, _)| *cached_src == src && *idx == page_idx)
                {
                    entries.swap_remove(pos);
                    self.region_count = self.region_count.saturating_sub(1);
                }
                remove_bucket = entries.is_empty();
            }
            if remove_bucket {
                self.region_index.remove(&name);
            }
        }
    }

    fn record_in_index(&mut self, page_idx: usize, rect: AtlasRect, req: &PackRequest<'_>) {
        match *req {
            PackRequest::Full { name, image } => {
                let owned = name.to_owned();
                self.full_index
                    .insert(owned.clone(), (page_idx, rect, [image.width, image.height]));
                self.pages[page_idx].full_keys.push(owned);
            }
            PackRequest::Region { name, src, .. } => {
                let owned = name.to_owned();
                self.region_index
                    .entry(owned.clone())
                    .or_default()
                    .push((src, page_idx, rect));
                self.region_count += 1;
                self.pages[page_idx].region_keys.push((owned, src));
            }
        }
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
    use std::path::PathBuf;

    use super::*;

    fn solid_image(w: u32, h: u32, fill: u8) -> ImageData {
        ImageData::new(w, h, vec![fill; (w * h * 4) as usize]).expect("image")
    }

    fn scratch_dir(tag: &str) -> PathBuf {
        let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        path.pop();
        path.pop();
        path.push("target");
        path.push("test-scratch");
        path.push(format!("paged-atlas-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("scratch dir");
        path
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
        assert!(atlas.page_is_oversized(0));
        assert!(atlas.page_is_sealed(0));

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
    fn set_max_pages_grows_lazily_and_shrinks_with_floor_and_revision() {
        let mut atlas = PagedAtlas::with_limits(64, 4, 256);
        for index in 0..4 {
            atlas.begin_frame();
            let slot = atlas
                .add(&format!("img{index}"), &solid_image(64, 64, index as u8))
                .expect("initial page");
            assert_eq!(slot.page as usize, index);
        }
        assert_eq!(atlas.page_count(), 4);
        let page0_rev = atlas.page_revision(0);
        let total_before_grow = atlas.total_revision();

        atlas.set_max_pages(24);
        assert_eq!(atlas.max_pages, 24);
        assert_eq!(atlas.page_count(), 4, "growing keeps resident pages");
        assert_eq!(atlas.page_revision(0), page0_rev);
        assert_eq!(atlas.total_revision(), total_before_grow);

        for index in 4..24 {
            atlas.begin_frame();
            let slot = atlas
                .add(&format!("img{index}"), &solid_image(64, 64, index as u8))
                .expect("expanded page");
            assert_eq!(slot.page as usize, index);
        }
        assert_eq!(atlas.page_count(), 24);

        atlas.begin_frame();
        let evicted = atlas
            .add("img24", &solid_image(64, 64, 24))
            .expect("25th image evicts oldest page");
        assert_eq!(evicted.page, 0);
        assert_eq!(atlas.page_count(), 24);
        assert!(atlas.entry("img0").is_none());

        let rev_before_shrink = atlas.total_revision();
        atlas.set_max_pages(2);
        assert_eq!(atlas.max_pages, 4, "minimum page limit is 4");
        assert_eq!(
            atlas.page_count(),
            0,
            "shrinking below resident pages clears"
        );
        assert!(atlas.is_empty());
        assert!(atlas.total_revision() > rev_before_shrink);

        for index in 0..4 {
            atlas.begin_frame();
            let slot = atlas
                .add(&format!("small{index}"), &solid_image(64, 64, index as u8))
                .expect("fits after shrink");
            assert_eq!(slot.page as usize, index);
        }
        atlas.begin_frame();
        let reused = atlas
            .add("small4", &solid_image(64, 64, 4))
            .expect("fifth image evicts under clamped limit");
        assert_eq!(reused.page, 0);
        assert_eq!(atlas.page_count(), 4);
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

    #[test]
    fn lru_evicts_only_oldest_non_pinned_page_and_preserves_pinned_hud() {
        let mut atlas = PagedAtlas::new();
        // Frame 1: pack pinned HUD entries on page 0.
        let hud_a = atlas
            .add("hud_icon_a", &solid_image(64, 64, 0x10))
            .expect("hud_a");
        let hud_b = atlas
            .add("hud_icon_b", &solid_image(128, 64, 0x20))
            .expect("hud_b");
        assert_eq!(hud_a.page, 0);
        assert_eq!(hud_b.page, 0);
        let pinned_rev = atlas.page_revision(0);

        // Fill the remaining 15 pages across distinct frames so page 1 is oldest.
        for index in 1..MAX_PAGES {
            atlas.begin_frame();
            let slot = atlas
                .add(&format!("bg_{index}"), &solid_image(1024, 576, index as u8))
                .expect("bg fits");
            assert_eq!(slot.page as usize, index);
        }
        assert_eq!(atlas.page_count(), MAX_PAGES);

        let revisions_before: Vec<u64> = (0..MAX_PAGES)
            .map(|page| atlas.page_revision(page))
            .collect();
        let total_before = atlas.total_revision();

        atlas.begin_frame();
        let evicted_slot = atlas
            .add("bg_17", &solid_image(1024, 576, 0xEE))
            .expect("17th image evicts oldest non-pinned page on the same frame");
        assert_eq!(evicted_slot.page, 1);
        assert_eq!(atlas.page_count(), MAX_PAGES);
        assert!(atlas.misses().is_empty());
        assert!(atlas.total_revision() > total_before);

        let bumped_pages: Vec<usize> = (0..MAX_PAGES)
            .filter(|&page| atlas.page_revision(page) != revisions_before[page])
            .collect();
        assert_eq!(bumped_pages, vec![1]);
        assert!(atlas.page_revision(1) > revisions_before[1]);

        assert_eq!(atlas.page_revision(0), pinned_rev);
        assert_eq!(atlas.entry("hud_icon_a"), Some(hud_a));
        assert_eq!(atlas.entry("hud_icon_b"), Some(hud_b));
        assert!(atlas.entry("bg_1").is_none());
        assert!(atlas.entry("bg_2").is_some());
        assert_eq!(atlas.entry("bg_17"), Some(evicted_slot));

        // Touching page 2 updates its recency so the next eviction targets page 3.
        atlas.begin_frame();
        let touched = atlas
            .add("bg_2", &solid_image(1024, 576, 0x02))
            .expect("bg_2 cache hit");
        assert_eq!(touched.page, 2);
        let evicted_next = atlas
            .add("bg_18", &solid_image(1024, 576, 0xFF))
            .expect("18th image evicts page 3");
        assert_eq!(evicted_next.page, 3);
        assert!(atlas.entry("bg_2").is_some());
        assert!(atlas.entry("bg_3").is_none());
        assert_eq!(atlas.page_revision(0), pinned_rev);
    }

    #[test]
    fn add_asset_region_direct_blit_matches_crop_and_reuses_slot() {
        let root = scratch_dir("region");
        std::fs::create_dir_all(root.join("Picture")).expect("picture dir");
        let (w, h) = (12u32, 10u32);
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                rgba.extend_from_slice(&[
                    (x * 19) as u8,
                    (y * 23) as u8,
                    ((x + y) * 11) as u8,
                    255,
                ]);
            }
        }
        image::save_buffer(
            root.join("Picture/sheet.png"),
            &rgba,
            w,
            h,
            image::ColorType::Rgba8,
        )
        .expect("write sheet png");

        let mut assets = Assets::new(&root);
        let sheet = assets.load("Picture/sheet.png").expect("load sheet");
        let src_a = [2, 3, 5, 4];
        let src_b = [7, 1, 4, 6];
        let crop_a = sheet.crop(src_a).expect("crop_a");
        let crop_b = sheet.crop(src_b).expect("crop_b");

        let mut atlas = PagedAtlas::with_limits(64, 4, 256);
        let slot_a = atlas
            .add_asset_region(&mut assets, "Picture/sheet.png", src_a)
            .expect("slot_a");
        let slot_b = atlas
            .add_asset_region(&mut assets, "Picture/sheet.png", src_b)
            .expect("slot_b");
        assert_ne!(slot_a.rect, slot_b.rect, "distinct cells must not collide");
        assert_eq!(atlas.len(), 2);

        let rev_before = atlas.page_revision(slot_a.page as usize);
        let total_before = atlas.total_revision();
        let slot_a_again = atlas
            .add_asset_region(&mut assets, "Picture/sheet.png", src_a)
            .expect("slot_a cached");
        assert_eq!(slot_a_again, slot_a);
        assert_eq!(atlas.page_revision(slot_a.page as usize), rev_before);
        assert_eq!(atlas.total_revision(), total_before);
        assert_eq!(atlas.entry("Picture/sheet.png#2,3,5,4"), Some(slot_a));
        assert_eq!(atlas.source_size("Picture/sheet.png#2,3,5,4"), Some([5, 4]));

        let target = atlas.page_content_size(slot_a.page as usize);
        let mut page_px = vec![0u8; (target[0] * target[1] * 4) as usize];
        assert!(atlas.copy_page_content_pixels(slot_a.page as usize, target, &mut page_px));
        for (slot, expected) in [(slot_a, &crop_a), (slot_b, &crop_b)] {
            for row in 0..expected.height {
                let dst_start = ((slot.rect.y + row) * target[0] + slot.rect.x) as usize * 4;
                let src_start = (row * expected.width) as usize * 4;
                let row_bytes = expected.width as usize * 4;
                assert_eq!(
                    &page_px[dst_start..dst_start + row_bytes],
                    &expected.rgba[src_start..src_start + row_bytes]
                );
            }
        }

        assert!(atlas
            .add_asset_region(&mut assets, "Picture/sheet.png", [10, 0, 5, 4])
            .is_none());
        assert_eq!(atlas.misses().len(), 1);
        assert_eq!(atlas.misses()[0].reason, AtlasMissReason::CropFailed);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ack_page_uploaded_drops_pixels_and_lru_eviction_reallocates_cleanly() {
        let mut atlas = PagedAtlas::with_limits(256, 2, 1024);

        // Page 0: dedicated oversized page (sealed immediately).
        let over = atlas
            .add("wide", &solid_image(300, 128, 0x41))
            .expect("oversized");
        assert_eq!(over.page, 0);
        assert!(atlas.page_is_oversized(0));
        assert!(atlas.page_is_sealed(0));
        assert!(atlas.page_has_pixels(0));
        let rev0 = atlas.page_revision(0);

        // Mismatched revision must be ignored and keep pixels intact.
        assert!(!atlas.ack_page_uploaded(0, rev0 + 1));
        assert!(atlas.page_has_pixels(0));

        // Matching revision drops CPU pixels while preserving lookup metadata.
        assert!(atlas.ack_page_uploaded(0, rev0));
        assert!(!atlas.page_has_pixels(0));
        assert_eq!(atlas.entry("wide"), Some(over));
        let mut buf = vec![0u8; 300 * 128 * 4];
        assert!(!atlas.copy_page_content_pixels(0, [300, 128], &mut buf));

        // Page 1: standard open page refuses upload ack until sealed.
        atlas.begin_frame();
        let small = atlas
            .add("small", &solid_image(128, 64, 0x52))
            .expect("small");
        assert_eq!(small.page, 1);
        assert!(!atlas.page_is_oversized(1));
        assert!(!atlas.page_is_sealed(1));
        assert!(!atlas.ack_page_uploaded(1, atlas.page_revision(1)));
        assert!(atlas.page_has_pixels(1));

        // Packing 256x192 brings occupancy to 87.5%, sealing page 1 so ack frees pixels.
        let fill = atlas
            .add("fill", &solid_image(256, 192, 0x63))
            .expect("fill");
        assert_eq!(fill.page, 1);
        assert!(atlas.page_is_sealed(1));
        let rev1 = atlas.page_revision(1);
        assert!(atlas.ack_page_uploaded(1, rev1));
        assert!(!atlas.page_has_pixels(1));

        // Next frame: evict oldest page 0 (frame 1) and replace with a standard page.
        atlas.begin_frame();
        let fresh = atlas
            .add("fresh_std", &solid_image(128, 128, 0x77))
            .expect("evicts page 0");
        assert_eq!(fresh.page, 0);
        assert!(!atlas.page_is_oversized(0));
        assert!(!atlas.page_is_sealed(0));
        assert!(atlas.page_has_pixels(0));
        assert!(atlas.entry("wide").is_none());

        // Following frame: evict oldest page 1 (frame 2, pixels dropped) and verify
        // its backing buffer reallocates cleanly and copies the new pixels.
        atlas.begin_frame();
        let fresh2 = atlas
            .add("fresh_full", &solid_image(256, 256, 0x88))
            .expect("evicts dropped standard page 1");
        assert_eq!(fresh2.page, 1);
        assert!(atlas.page_has_pixels(1));
        assert!(atlas.page_is_sealed(1));
        assert!(atlas.entry("small").is_none());
        assert!(atlas.entry("fill").is_none());
        let target = atlas.page_content_size(1);
        let mut out = vec![0u8; (target[0] * target[1] * 4) as usize];
        assert!(atlas.copy_page_content_pixels(1, target, &mut out));
        assert_eq!(&out[..4], &[0x88, 0x88, 0x88, 0x88]);
    }
}
