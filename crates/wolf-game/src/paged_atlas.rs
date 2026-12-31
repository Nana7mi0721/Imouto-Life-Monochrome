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

/// Resident page limit for mobile low-memory profiles (strictly below [`MAX_PAGES`]).
pub const MOBILE_LOW_MEMORY_MAX_PAGES: usize = 8;

/// Default maximum resident GPU VRAM bytes across all live atlas pages (128 MiB).
pub const DEFAULT_MAX_TOTAL_BYTES: usize = 128 * 1024 * 1024;

/// Maximum resident GPU VRAM bytes for mobile low-memory profiles (64 MiB).
pub const MOBILE_LOW_MEMORY_MAX_TOTAL_BYTES: usize = 64 * 1024 * 1024;

/// Largest dimension allowed for a dedicated oversized page.
pub const MAX_OVERSIZED_DIM: u32 = ATLAS_SIZE;

/// Maximum width and height of an asset eligible for the pinned HUD/UI tier.
pub const PINNED_MAX_DIM: u32 = 256;

/// Only reclaim idle pages once more than this many non-empty pages are resident.
const IDLE_RECLAIM_MIN_ACTIVE_PAGES: usize = 8;

/// Frames without a hit before a non-pinned page becomes eligible for idle reclaim.
///
/// A 5 second window at 60 FPS keeps short looping UI pages resident between
/// uses; scene changes still reclaim immediately through
/// `reclaim_non_pinned_pages`.
const IDLE_RECLAIM_AFTER_FRAMES: u64 = 300;

/// Frames without a new pack before an uploaded non-pinned shared page auto-seals
/// and drops its CPU pixel backing.
const SHARED_PAGE_AUTO_SEAL_AFTER_FRAMES: u64 = 120;

struct PageSlot {
    atlas: Atlas,
    revision: u64,
    uploaded_revision: u64,
    oversized: bool,
    pinned: bool,
    sealed: bool,
    last_used_frame: u64,
    last_pack_frame: u64,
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

fn page_gpu_bytes(size: [u32; 2]) -> usize {
    (size[0] as usize)
        .saturating_mul(size[1] as usize)
        .saturating_mul(4)
}

/// Read-only memory usage snapshot for a [`PagedAtlas`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PagedAtlasMemoryStats {
    /// Active non-empty atlas pages currently tracked.
    pub active_pages: usize,
    /// Active dedicated oversized pages.
    pub oversized_pages: usize,
    /// Total CPU RGBA8 backing bytes currently retained across all pages.
    pub cpu_atlas_pixel_bytes: usize,
}

/// Lazily allocated multi-page atlas backed by [`Atlas`] shelf packers.
pub struct PagedAtlas {
    page_size: u32,
    max_pages: usize,
    max_total_bytes: usize,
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
            max_total_bytes: DEFAULT_MAX_TOTAL_BYTES,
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

    /// Current maximum resident page limit.
    #[must_use]
    pub fn max_pages(&self) -> usize {
        self.max_pages
    }

    /// Current maximum resident GPU byte budget across all active pages.
    #[must_use]
    pub fn max_total_bytes(&self) -> usize {
        self.max_total_bytes
    }

    /// Estimated resident GPU VRAM bytes across all active (non-empty) pages.
    #[must_use]
    pub fn resident_gpu_bytes(&self) -> usize {
        self.pages
            .iter()
            .filter(|slot| !slot.atlas.is_empty())
            .fold(0usize, |acc, slot| {
                acc.saturating_add(page_gpu_bytes(slot.atlas.size()))
            })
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

    /// Updates the resident GPU byte budget, clamping it to at least one standard page.
    ///
    /// Growing leaves resident pages untouched. Shrinking below the currently
    /// resident byte total clears pages while advancing revisions.
    pub fn set_max_total_bytes(&mut self, max_total_bytes: usize) {
        let min_bytes = page_gpu_bytes([self.page_size, self.page_size]).max(1);
        let max_total_bytes = max_total_bytes.max(min_bytes);
        if self.max_total_bytes == max_total_bytes {
            return;
        }
        self.max_total_bytes = max_total_bytes;
        if self.resident_gpu_bytes() > self.max_total_bytes {
            self.clear_preserving_revision();
        }
    }

    /// Applies the mobile low-memory page count and resident GPU byte budgets
    /// ([`MOBILE_LOW_MEMORY_MAX_PAGES`] and [`MOBILE_LOW_MEMORY_MAX_TOTAL_BYTES`]).
    pub fn apply_mobile_low_memory_profile(&mut self) {
        self.set_max_pages(MOBILE_LOW_MEMORY_MAX_PAGES);
        self.set_max_total_bytes(MOBILE_LOW_MEMORY_MAX_TOTAL_BYTES);
    }

    /// Advances the frame clock, drops all pages when a reset is pending, auto-seals
    /// uploaded shared pages that have been pack-idle for [`SHARED_PAGE_AUTO_SEAL_AFTER_FRAMES`],
    /// and reclaims idle non-pinned pages once more than [`IDLE_RECLAIM_MIN_ACTIVE_PAGES`]
    /// (capped to `max_pages - 2` for smaller mobile budgets) are active.
    pub fn begin_frame(&mut self) {
        self.frame_counter = self.frame_counter.saturating_add(1);
        if self.reset_pending {
            self.clear_preserving_revision();
        }
        for slot in &mut self.pages {
            if !slot.pinned
                && !slot.oversized
                && !slot.sealed
                && !slot.atlas.is_empty()
                && slot.atlas.has_pixels()
                && slot.uploaded_revision == slot.revision
                && self.frame_counter.saturating_sub(slot.last_pack_frame)
                    >= SHARED_PAGE_AUTO_SEAL_AFTER_FRAMES
            {
                slot.sealed = true;
                slot.atlas.drop_pixels();
            }
        }
        let active_pages = self
            .pages
            .iter()
            .filter(|slot| !slot.atlas.is_empty())
            .count();
        let idle_reclaim_min = IDLE_RECLAIM_MIN_ACTIVE_PAGES.min(self.max_pages.saturating_sub(2));
        if active_pages <= idle_reclaim_min {
            return;
        }
        for page_idx in 0..self.pages.len() {
            let reclaim = {
                let slot = &self.pages[page_idx];
                !slot.pinned
                    && !slot.atlas.is_empty()
                    && self.frame_counter.saturating_sub(slot.last_used_frame)
                        > IDLE_RECLAIM_AFTER_FRAMES
            };
            if reclaim {
                self.clear_slot_to_empty(page_idx);
            }
        }
    }

    /// Reclaims every non-pinned, non-empty page in place.
    ///
    /// Pinned HUD pages stay resident so a scene change does not re-upload them.
    /// Surviving page indices are preserved for the front-end texture array.
    pub fn reclaim_non_pinned_pages(&mut self) {
        for page_idx in 0..self.pages.len() {
            let reclaim = {
                let slot = &self.pages[page_idx];
                !slot.pinned && !slot.atlas.is_empty()
            };
            if reclaim {
                self.clear_slot_to_empty(page_idx);
            }
        }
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

    /// Half-open dirty row range `[y0, y1)` for `page`, or `None` when clean or out of range.
    #[must_use]
    pub fn page_dirty_rows(&self, page: usize) -> Option<(u32, u32)> {
        self.pages
            .get(page)
            .and_then(|slot| slot.atlas.dirty_rows())
    }

    /// Copies `row_count` RGBA8 rows starting at `y_offset` (each `width` pixels wide) from `page`.
    pub fn copy_page_rows_pixels(
        &self,
        page: usize,
        width: u32,
        y_offset: u32,
        row_count: u32,
        out: &mut [u8],
    ) -> bool {
        self.pages
            .get(page)
            .is_some_and(|slot| slot.atlas.copy_rows_pixels(width, y_offset, row_count, out))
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

    /// Returns a read-only memory snapshot across all tracked pages.
    #[must_use]
    pub fn memory_stats(&self) -> PagedAtlasMemoryStats {
        let mut stats = PagedAtlasMemoryStats::default();
        for slot in &self.pages {
            let active = !slot.atlas.is_empty();
            if active {
                stats.active_pages += 1;
                if slot.oversized {
                    stats.oversized_pages += 1;
                }
            }
            stats.cpu_atlas_pixel_bytes = stats
                .cpu_atlas_pixel_bytes
                .saturating_add(slot.atlas.pixels().len());
        }
        stats
    }

    /// Records that `revision` of `page` has been uploaded to the GPU, clears its dirty
    /// row range, and drops CPU pixel backing immediately when the page is oversized or sealed.
    ///
    /// Returns `true` only when CPU pixels were released immediately (oversized or sealed).
    pub fn ack_page_uploaded(&mut self, page: usize, revision: u64) -> bool {
        let Some(slot) = self.pages.get_mut(page) else {
            return false;
        };
        if slot.revision != revision {
            return false;
        }
        slot.uploaded_revision = revision;
        slot.atlas.clear_dirty_rows();
        if !(slot.oversized || slot.sealed) {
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
        let image = match assets.load_for_atlas(name) {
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
        let is_full = assets
            .texture_size(name)
            .is_some_and(|(w, h)| src == [0, 0, w, h]);
        let loaded = if is_full {
            assets.load_for_atlas(name)
        } else {
            assets.load_for_atlas_region(name)
        };
        let image = match loaded {
            Ok(image) => image,
            Err(_) => {
                let key = format_region_key(name, src);
                self.miss(&key, [0, 0], AtlasMissReason::LoadFailed);
                return None;
            }
        };
        let packed = self.add_region_internal(name, &image, src);
        // Full-image pictures stay resident in the atlas; evicting non-base copies
        // avoids holding decoded RGBA twice while multi-cell sprite sheets remain
        // cached for neighboring frames.
        if packed.is_some() && src == [0, 0, image.width, image.height] {
            let _ = assets.evict_non_base(name);
        }
        packed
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

        let half_page = self.page_size / 2;
        let exceeds_page = w > self.page_size || h > self.page_size;
        let dedicated = exceeds_page
            || (w > half_page && h > half_page)
            || (w >= self.page_size && h > half_page)
            || (h >= self.page_size && w > half_page);
        let wants_pinned = self.qualifies_pinned(w, h, exceeds_page);

        if wants_pinned {
            if let Some(slot) = self.try_pack_existing(true, &req) {
                return Some(slot);
            }
            let pinned_count = self.pages.iter().filter(|slot| slot.pinned).count();
            if pinned_count < self.max_pinned_pages() {
                if let Some(slot) = self.allocate_new_page(w, h, false, true, &req) {
                    return Some(slot);
                }
            }
        }

        if !exceeds_page {
            if let Some(slot) = self.try_pack_existing(false, &req) {
                return Some(slot);
            }
        }

        let target_size = if dedicated {
            [w, h]
        } else {
            [self.page_size, self.page_size]
        };
        let needed_bytes = page_gpu_bytes(target_size);
        if needed_bytes > self.max_total_bytes {
            self.miss(req.miss_key(), [w, h], AtlasMissReason::TooLarge);
            return None;
        }

        if let Some(slot) = self.allocate_new_page(w, h, dedicated, false, &req) {
            return Some(slot);
        }

        let has_free_slot = self
            .pages
            .iter()
            .any(|slot| !slot.pinned && slot.atlas.is_empty())
            || self.pages.len() < self.max_pages;
        if let Some(victims) =
            self.select_eviction_victims(target_size, needed_bytes, !has_free_slot)
        {
            if let Some((&victim_idx, extra_victims)) = victims.split_first() {
                for &extra_idx in extra_victims {
                    self.clear_slot_to_empty(extra_idx);
                }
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
                victim.last_pack_frame = self.frame_counter;
                victim.uploaded_revision = 0;
                let packed = req.pack_into(&mut victim.atlas);
                let Some(rect) = packed else {
                    victim.atlas.clear_to_empty();
                    victim.oversized = false;
                    victim.pinned = false;
                    victim.sealed = false;
                    victim.last_used_frame = 0;
                    victim.last_pack_frame = 0;
                    victim.uploaded_revision = 0;
                    let rev = self.bump_revision();
                    self.pages[victim_idx].revision = rev;
                    self.miss(req.miss_key(), [w, h], AtlasMissReason::TooLarge);
                    return None;
                };
                let page_size = victim.atlas.size();
                if victim.atlas.is_nearly_full() {
                    victim.sealed = true;
                }
                let rev = self.bump_revision();
                self.pages[victim_idx].revision = rev;
                self.record_in_index(victim_idx, rect, &req);
                return Some(AtlasSlot {
                    page: victim_idx as u32,
                    page_size,
                    rect,
                });
            }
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
                slot.last_pack_frame = self.frame_counter;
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
        let reuse_idx = self
            .pages
            .iter()
            .position(|slot| !slot.pinned && slot.atlas.is_empty());
        if reuse_idx.is_none() && self.pages.len() >= self.max_pages {
            return None;
        }
        let (pw, ph) = if oversized {
            (w, h)
        } else {
            (self.page_size, self.page_size)
        };
        let page_size = [pw, ph];
        let needed_bytes = page_gpu_bytes(page_size);
        if self.resident_gpu_bytes().saturating_add(needed_bytes) > self.max_total_bytes {
            return None;
        }
        let page_idx = if let Some(idx) = reuse_idx {
            let slot = &mut self.pages[idx];
            if slot.atlas.size() == page_size {
                slot.atlas.clear_page_reusing_buffer();
            } else {
                slot.atlas = Atlas::with_size(pw, ph);
            }
            slot.oversized = oversized;
            slot.pinned = pinned;
            slot.sealed = false;
            slot.last_used_frame = self.frame_counter;
            slot.last_pack_frame = self.frame_counter;
            slot.uploaded_revision = 0;
            idx
        } else {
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
                uploaded_revision: 0,
                oversized,
                pinned,
                sealed,
                last_used_frame: self.frame_counter,
                last_pack_frame: self.frame_counter,
                full_keys: Vec::new(),
                region_keys: Vec::new(),
            });
            self.record_in_index(page_idx, rect, req);
            return Some(AtlasSlot {
                page: page_idx as u32,
                page_size,
                rect,
            });
        };
        let packed = req.pack_into(&mut self.pages[page_idx].atlas);
        let Some(rect) = packed else {
            self.pages[page_idx].atlas.clear_to_empty();
            self.pages[page_idx].oversized = false;
            self.pages[page_idx].pinned = false;
            self.pages[page_idx].sealed = false;
            self.pages[page_idx].last_used_frame = 0;
            self.pages[page_idx].last_pack_frame = 0;
            self.pages[page_idx].uploaded_revision = 0;
            let rev = self.bump_revision();
            self.pages[page_idx].revision = rev;
            self.miss(req.miss_key(), [w, h], AtlasMissReason::TooLarge);
            return None;
        };
        let sealed = oversized || self.pages[page_idx].atlas.is_nearly_full();
        self.pages[page_idx].sealed = sealed;
        let rev = self.bump_revision();
        self.pages[page_idx].revision = rev;
        self.record_in_index(page_idx, rect, req);
        Some(AtlasSlot {
            page: page_idx as u32,
            page_size,
            rect,
        })
    }

    /// Selects the least-recently-used non-pinned pages from earlier frames
    /// until both `need_slot` (at least one victim) and `max_total_bytes` (with
    /// `needed_bytes` added) are satisfied. Tie-breaks in favour of matching
    /// `target_size` so reused pages keep their existing backing buffer.
    fn select_eviction_victims(
        &self,
        target_size: [u32; 2],
        needed_bytes: usize,
        need_slot: bool,
    ) -> Option<Vec<usize>> {
        let current_bytes = self.resident_gpu_bytes();
        let need_bytes = current_bytes.saturating_add(needed_bytes) > self.max_total_bytes;
        if !need_bytes && !need_slot {
            return Some(Vec::new());
        }
        let mut candidates: Vec<(usize, u64, bool, usize)> = self
            .pages
            .iter()
            .enumerate()
            .filter(|(_, slot)| {
                !slot.pinned && !slot.atlas.is_empty() && slot.last_used_frame < self.frame_counter
            })
            .map(|(idx, slot)| {
                let size = slot.atlas.size();
                (
                    idx,
                    slot.last_used_frame,
                    size != target_size,
                    page_gpu_bytes(size),
                )
            })
            .collect();
        candidates.sort_by_key(|&(_, last_used, mismatch, _)| (last_used, mismatch));

        let mut victims = Vec::new();
        let mut remaining_bytes = current_bytes;
        for (idx, _, _, bytes) in candidates {
            victims.push(idx);
            remaining_bytes = remaining_bytes.saturating_sub(bytes);
            if remaining_bytes.saturating_add(needed_bytes) <= self.max_total_bytes {
                return Some(victims);
            }
        }
        None
    }

    fn clear_slot_to_empty(&mut self, page_idx: usize) {
        if page_idx >= self.pages.len() {
            return;
        }
        debug_assert!(!self.pages[page_idx].pinned);
        self.remove_page_entries(page_idx);
        let rev = self.bump_revision();
        let slot = &mut self.pages[page_idx];
        slot.atlas.clear_to_empty();
        slot.oversized = false;
        slot.sealed = false;
        slot.last_used_frame = 0;
        slot.last_pack_frame = 0;
        slot.uploaded_revision = 0;
        slot.revision = rev;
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

    const PNG_1X1: [u8; 67] = [
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];

    fn rect_delta(base_path: &str, canvas_w: u16, canvas_h: u16) -> Vec<u8> {
        let mut delta = Vec::with_capacity(24 + base_path.len() + PNG_1X1.len());
        delta.extend_from_slice(b"WOLFDLT1");
        delta.push(1);
        delta.push(0);
        for value in [canvas_w, canvas_h, 0, 0, 1, 1, base_path.len() as u16] {
            delta.extend_from_slice(&value.to_le_bytes());
        }
        delta.extend_from_slice(base_path.as_bytes());
        delta.extend_from_slice(&PNG_1X1);
        delta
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
    fn copy_page_content_pixels_pads_fixed_texture_tier() {
        let mut atlas = PagedAtlas::with_limits(1024, 2, 2048);
        let px = [200u8, 100, 50, 255].repeat(30 * 20);
        let img = ImageData::new(30, 20, px).expect("img");
        atlas.add("small", &img).expect("small");

        let tier = [1024u32, 512u32];
        let mut out = vec![0xAAu8; (tier[0] * tier[1] * 4) as usize];
        assert!(atlas.copy_page_content_pixels(0, tier, &mut out));
        assert_eq!(&out[..4], &[200, 100, 50, 255]);
        let last_pixel_in_row = ((19 * 1024) + 29) * 4;
        assert_eq!(
            &out[last_pixel_in_row..last_pixel_in_row + 4],
            &[200, 100, 50, 255]
        );
        let first_padding_pixel = ((19 * 1024) + 30) * 4;
        assert_eq!(
            &out[first_padding_pixel..first_padding_pixel + 4],
            &[0, 0, 0, 0]
        );
        let first_zero_row = 20 * 1024 * 4;
        assert_eq!(&out[first_zero_row..first_zero_row + 4], &[0, 0, 0, 0]);
        assert!(out[30 * 4..1024 * 4].iter().all(|&b| b == 0));
        assert!(out[first_zero_row..].iter().all(|&b| b == 0));

        assert!(!atlas.copy_page_content_pixels(0, [1024, 1025], &mut out));
        assert!(!atlas.copy_page_content_pixels(0, [1025, 512], &mut out));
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
    fn add_asset_packs_ordinary_image_without_keeping_it_in_asset_cache() {
        let root = scratch_dir("asset-cache");
        std::fs::create_dir_all(root.join("Picture")).expect("picture dir");
        image::save_buffer(
            root.join("Picture/cg.png"),
            &[200u8, 100, 50, 255].repeat(64 * 64),
            64,
            64,
            image::ColorType::Rgba8,
        )
        .expect("write cg");

        let mut assets = Assets::new(&root);
        let mut atlas = PagedAtlas::with_limits(256, 4, 1024);
        let slot = atlas
            .add_asset(&mut assets, "Picture/cg.png")
            .expect("pack cg");
        assert_eq!(slot.page, 0);
        assert!(atlas.entry("Picture/cg.png").is_some());
        assert_eq!(assets.cache_bytes(), 0);
        assert!(assets.cached("Picture/cg.png").is_none());

        let bounds = assets
            .alpha_bounds_in("Picture/cg.png", [0, 0, 64, 64], 1)
            .expect("bounds");
        assert_eq!(assets.cache_bytes(), 0);
        assets.load("Picture/cg.png").expect("reload cg");
        assert!(assets.cache_bytes() > 0);
        assert!(assets.evict_non_base("Picture/cg.png"));
        assert_eq!(assets.cache_bytes(), 0);
        assert_eq!(
            assets.alpha_bounds_in("Picture/cg.png", [0, 0, 64, 64], 1),
            Some(bounds),
            "evicting the whole image must not drop alpha-bounds metadata"
        );
        assert_eq!(assets.cache_bytes(), 0);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn add_asset_delta_drops_transient_base_and_reuses_already_cached_base() {
        let root = scratch_dir("asset-delta-base");
        std::fs::create_dir_all(root.join("Picture")).expect("picture dir");
        image::save_buffer(
            root.join("Picture/base.png"),
            &[10u8, 20, 30, 255].repeat(4 * 4),
            4,
            4,
            image::ColorType::Rgba8,
        )
        .expect("write base");
        let delta = rect_delta("Picture/base.png", 4, 4);
        std::fs::write(root.join("Picture/delta1.png"), &delta).expect("write delta1");
        std::fs::write(root.join("Picture/delta2.png"), &delta).expect("write delta2");

        let mut assets = Assets::new(&root);
        let mut atlas = PagedAtlas::with_limits(256, 4, 1024);
        atlas
            .add_asset(&mut assets, "Picture/delta1.png")
            .expect("pack delta1");
        assert!(atlas.entry("Picture/delta1.png").is_some());
        assert!(assets.cached("Picture/base.png").is_none());
        assert!(assets.cached("Picture/delta1.png").is_none());
        assert_eq!(assets.len(), 0);
        assert_eq!(assets.cache_bytes(), 0);

        // When the base is already resident in the cache, packing a delta reuses it
        // without touching disk and still drops the packed delta itself.
        assets.load("Picture/base.png").expect("cache base");
        std::fs::remove_file(root.join("Picture/base.png")).expect("remove base");
        atlas
            .add_asset(&mut assets, "Picture/delta2.png")
            .expect("second delta reuses cached base");
        assert!(atlas.entry("Picture/delta2.png").is_some());
        assert!(assets.cached("Picture/base.png").is_some());
        assert!(assets.cached("Picture/delta2.png").is_none());
        assert_eq!(assets.len(), 1);
        assert_eq!(assets.cache_bytes(), 4 * 4 * 4);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn add_asset_region_keeps_sprite_sheet_in_asset_cache() {
        let root = scratch_dir("asset-region");
        std::fs::create_dir_all(root.join("Picture")).expect("picture dir");
        image::save_buffer(
            root.join("Picture/sheet.png"),
            &[40u8, 50, 60, 255].repeat(12 * 10),
            12,
            10,
            image::ColorType::Rgba8,
        )
        .expect("write sheet");

        let mut assets = Assets::new(&root);
        let mut atlas = PagedAtlas::with_limits(64, 4, 256);
        assert_eq!(assets.cache_bytes(), 0);
        atlas
            .add_asset_region(&mut assets, "Picture/sheet.png", [2, 3, 5, 4])
            .expect("first cell");
        assert!(assets.cached("Picture/sheet.png").is_some());
        assert_eq!(assets.len(), 1);
        let cached_bytes = assets.cache_bytes();
        assert_eq!(cached_bytes, 12 * 10 * 4);

        atlas
            .add_asset_region(&mut assets, "Picture/sheet.png", [7, 1, 4, 6])
            .expect("second cell");
        assert_eq!(assets.len(), 1);
        assert_eq!(assets.cache_bytes(), cached_bytes);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn add_asset_region_full_image_evicts_non_base_and_keeps_texture_size() {
        let root = scratch_dir("asset-region-full");
        std::fs::create_dir_all(root.join("Picture")).expect("picture dir");
        image::save_buffer(
            root.join("Picture/full.png"),
            &[80u8, 90, 100, 255].repeat(16 * 12),
            16,
            12,
            image::ColorType::Rgba8,
        )
        .expect("write full");

        let mut assets = Assets::new(&root);
        let mut atlas = PagedAtlas::with_limits(64, 4, 256);
        let slot = atlas
            .add_asset_region(&mut assets, "Picture/full.png", [0, 0, 16, 12])
            .expect("pack full region");
        assert_eq!(slot.page, 0);
        assert_eq!(assets.cache_bytes(), 0);
        assert!(assets.cached("Picture/full.png").is_none());
        assert_eq!(assets.texture_size("Picture/full.png"), Some((16, 12)));
        assert_eq!(
            assets.cache_bytes(),
            0,
            "querying texture_size after full-image eviction must not re-decode"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn add_asset_region_full_delta_drops_transient_base_and_evicts_delta() {
        let root = scratch_dir("asset-region-delta");
        std::fs::create_dir_all(root.join("Picture")).expect("picture dir");
        image::save_buffer(
            root.join("Picture/base.png"),
            &[10u8, 20, 30, 255].repeat(4 * 4),
            4,
            4,
            image::ColorType::Rgba8,
        )
        .expect("write base");
        let delta = rect_delta("Picture/base.png", 4, 4);
        std::fs::write(root.join("Picture/delta1.png"), &delta).expect("write delta1");
        std::fs::write(root.join("Picture/delta2.png"), &delta).expect("write delta2");

        let mut assets = Assets::new(&root);
        let mut atlas = PagedAtlas::with_limits(64, 4, 256);
        atlas
            .add_asset_region(&mut assets, "Picture/delta1.png", [0, 0, 4, 4])
            .expect("pack delta1 region");
        assert!(assets.cached("Picture/base.png").is_none());
        assert!(assets.cached("Picture/delta1.png").is_none());
        assert_eq!(assets.len(), 0);
        assert_eq!(assets.cache_bytes(), 0);

        assets.load("Picture/base.png").expect("cache base");
        std::fs::remove_file(root.join("Picture/base.png")).expect("remove base");
        atlas
            .add_asset_region(&mut assets, "Picture/delta2.png", [0, 0, 4, 4])
            .expect("delta2 region must reuse cached base");
        assert!(assets.cached("Picture/base.png").is_some());
        assert!(assets.cached("Picture/delta2.png").is_none());
        assert_eq!(assets.len(), 1);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn idle_reclaim_clears_old_non_pinned_page_in_place_and_reuses_slot() {
        assert_eq!(IDLE_RECLAIM_MIN_ACTIVE_PAGES, 8);
        assert_eq!(
            IDLE_RECLAIM_AFTER_FRAMES, 300,
            "runtime budget keeps looping pages resident for 5 s"
        );
        let mut atlas = PagedAtlas::new();
        let hud = atlas
            .add("hud", &solid_image(64, 64, 0x10))
            .expect("pinned hud");
        assert_eq!(hud.page, 0);

        let mut backgrounds = Vec::new();
        for index in 1..=13 {
            atlas.begin_frame();
            let name = format!("bg_{index}");
            let slot = atlas
                .add(&name, &solid_image(1024, 576, index as u8))
                .expect("background page");
            assert_eq!(slot.page as usize, index);
            backgrounds.push((name, slot));
        }
        assert_eq!(atlas.page_count(), 14);
        assert!(atlas.page_count() > IDLE_RECLAIM_MIN_ACTIVE_PAGES);

        let probe = solid_image(1, 1, 0);
        for (name, _) in &backgrounds {
            atlas.add(name, &probe).expect("touch background");
        }
        let revisions: Vec<u64> = (0..atlas.page_count())
            .map(|page| atlas.page_revision(page))
            .collect();

        for _ in 0..IDLE_RECLAIM_AFTER_FRAMES {
            atlas.begin_frame();
            for (name, _) in backgrounds.iter().skip(1) {
                atlas.add(name, &probe).expect("keep page warm");
            }
        }
        assert!(
            atlas.entry("bg_1").is_some(),
            "idle frames up to the reclaim threshold must not reclaim the page"
        );
        assert_eq!(atlas.page_revision(1), revisions[1]);

        atlas.begin_frame();
        assert!(
            atlas.entry("bg_1").is_none(),
            "one frame past the reclaim threshold must reclaim the page"
        );
        assert_eq!(atlas.page_content_size(1), [0, 0]);
        assert!(!atlas.page_has_pixels(1));
        assert!(atlas.page_revision(1) > revisions[1]);
        assert_eq!(atlas.page_count(), 14, "reclaim must not remove the slot");

        for (offset, (name, slot)) in backgrounds.iter().enumerate().skip(1) {
            let page = offset + 1;
            assert_eq!(slot.page as usize, page);
            assert_eq!(
                atlas.entry(name),
                Some(*slot),
                "surviving page index must not shift"
            );
            assert_eq!(atlas.page_revision(page), revisions[page]);
            assert_ne!(atlas.page_content_size(page), [0, 0]);
            assert!(atlas.page_has_pixels(page));
        }
        assert_eq!(atlas.entry("hud"), Some(hud));
        assert_eq!(atlas.page_revision(0), revisions[0]);
        assert!(atlas.page_has_pixels(0));

        let reused = atlas
            .add("bg_new", &solid_image(1024, 576, 0xAA))
            .expect("reuse reclaimed slot");
        assert_eq!(reused.page, 1);
        assert_eq!(atlas.page_count(), 14);
        assert!(atlas.page_count() <= MAX_PAGES);
        assert_eq!(atlas.entry("bg_new"), Some(reused));
        assert!(atlas.page_revision(1) > revisions[1]);
        assert!(atlas.page_has_pixels(1));
    }

    #[test]
    fn reclaim_non_pinned_pages_keeps_pinned_entries_and_bumps_revisions() {
        let mut atlas = PagedAtlas::with_limits(PAGE_SIZE, 4, MAX_OVERSIZED_DIM);
        let hud = atlas
            .add("hud", &solid_image(64, 64, 0x11))
            .expect("pinned hud");
        assert_eq!(hud.page, 0);

        let mut scenes = Vec::new();
        for index in 1..=2 {
            atlas.begin_frame();
            let name = format!("scene_{index}");
            let slot = atlas
                .add(&name, &solid_image(1024, 576, index as u8))
                .expect("scene page");
            assert_eq!(slot.page as usize, index);
            scenes.push((name, slot));
        }
        let revisions: Vec<u64> = (0..atlas.page_count())
            .map(|page| atlas.page_revision(page))
            .collect();

        atlas.reclaim_non_pinned_pages();
        assert_eq!(atlas.page_count(), 3);
        assert_eq!(atlas.entry("hud"), Some(hud));
        assert_eq!(atlas.page_revision(0), revisions[0]);
        assert!(atlas.page_has_pixels(0));
        assert_eq!(atlas.len(), 1);

        for (offset, (name, _)) in scenes.iter().enumerate() {
            let page = offset + 1;
            assert!(atlas.entry(name).is_none());
            assert_eq!(atlas.page_content_size(page), [0, 0]);
            assert!(!atlas.page_has_pixels(page));
            assert!(atlas.page_revision(page) > revisions[page]);
            assert!(!atlas.page_is_oversized(page));
            assert!(!atlas.page_is_sealed(page));
        }

        let revisions_after: Vec<u64> = (0..atlas.page_count())
            .map(|page| atlas.page_revision(page))
            .collect();
        atlas.reclaim_non_pinned_pages();
        for (page, &revision) in revisions_after.iter().enumerate() {
            assert_eq!(atlas.page_revision(page), revision);
        }

        let reused = atlas
            .add("scene_new", &solid_image(1024, 576, 0x44))
            .expect("reuse empty scene slot");
        assert_eq!(reused.page, 1);
        assert_eq!(atlas.page_count(), 3);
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

    #[test]
    fn eviction_reuse_pack_failure_resets_victim_page_to_clean_empty_state() {
        let mut atlas = PagedAtlas::with_limits(64, 2, 256);
        let p0 = atlas.add("p0", &solid_image(64, 64, 0x11)).expect("p0");
        assert_eq!(p0.page, 0);
        let rev0_before = atlas.page_revision(0);

        atlas.begin_frame();
        let p1 = atlas.add("p1", &solid_image(64, 64, 0x22)).expect("p1");
        assert_eq!(p1.page, 1);

        atlas.begin_frame();
        let small = solid_image(64, 64, 0xFF);
        // Oversized dedicated request (`128x128 > 64`) evicts page 0 and then fails inside
        // `pack_into` because the source region extends beyond `small`.
        let failed = atlas.pack_miss(PackRequest::Region {
            name: "bad",
            atlas_key: "bad#10,0,128,128",
            image: &small,
            src: [10, 0, 128, 128],
        });
        assert!(failed.is_none());
        assert!(atlas.entry("p0").is_none());
        assert_eq!(atlas.entry("p1"), Some(p1));
        assert!(atlas.pages[0].atlas.is_empty());
        assert!(!atlas.page_has_pixels(0));
        assert_eq!(atlas.page_content_size(0), [0, 0]);
        assert!(!atlas.page_is_oversized(0));
        assert!(!atlas.pages[0].pinned);
        assert!(!atlas.page_is_sealed(0));
        assert_eq!(atlas.pages[0].last_used_frame, 0);
        assert!(atlas.page_revision(0) > rev0_before);
        assert_eq!(atlas.misses().len(), 1);
        assert_eq!(atlas.misses()[0].key, "bad#10,0,128,128");
        assert_eq!(atlas.misses()[0].reason, AtlasMissReason::TooLarge);

        // The cleaned slot can be immediately reused on the same frame.
        let reused = atlas
            .add("p2", &solid_image(32, 32, 0x33))
            .expect("cleaned victim slot is reusable");
        assert_eq!(reused.page, 0);
        assert!(atlas.page_has_pixels(0));
        assert!(!atlas.page_is_oversized(0));
    }

    #[test]
    fn max_pages_four_caps_resident_pages_across_twenty_large_uploads() {
        let mut atlas = PagedAtlas::new();
        assert_eq!(atlas.max_pages(), MAX_PAGES);
        atlas.set_max_pages(4);
        assert_eq!(atlas.max_pages(), 4);

        for index in 0..20 {
            atlas.begin_frame();
            let slot = atlas
                .add(
                    &format!("large_bg_{index}"),
                    &solid_image(1024, 576, index as u8),
                )
                .expect("upload fits via LRU eviction");
            assert!((slot.page as usize) < 4);
            assert!(
                atlas.page_count() <= 4,
                "resident pages {} exceeded limit 4 on upload {index}",
                atlas.page_count()
            );
        }
        assert_eq!(atlas.page_count(), 4);
    }

    #[test]
    fn mobile_low_memory_profile_shrinks_and_caps_resident_pages() {
        const {
            assert!(
                MOBILE_LOW_MEMORY_MAX_PAGES < MAX_PAGES,
                "mobile page limit must be strictly below desktop default"
            );
            assert!(
                MOBILE_LOW_MEMORY_MAX_TOTAL_BYTES < DEFAULT_MAX_TOTAL_BYTES,
                "mobile byte budget must be strictly below desktop default"
            );
        }

        let mut atlas = PagedAtlas::new();
        assert_eq!(atlas.max_pages(), 16, "desktop default must stay 16");
        assert_eq!(atlas.max_total_bytes(), DEFAULT_MAX_TOTAL_BYTES);
        for index in 0..10 {
            atlas.begin_frame();
            atlas
                .add(
                    &format!("desk_{index}"),
                    &solid_image(1024, 576, index as u8),
                )
                .expect("desktop upload");
        }
        assert_eq!(atlas.page_count(), 10);

        atlas.apply_mobile_low_memory_profile();
        assert_eq!(atlas.max_pages(), MOBILE_LOW_MEMORY_MAX_PAGES);
        assert_eq!(atlas.max_total_bytes(), MOBILE_LOW_MEMORY_MAX_TOTAL_BYTES);
        assert_eq!(atlas.page_count(), 0);
        assert!(atlas.resident_gpu_bytes() <= MOBILE_LOW_MEMORY_MAX_TOTAL_BYTES);

        for index in 0..12 {
            atlas.begin_frame();
            atlas
                .add(
                    &format!("mob_{index}"),
                    &solid_image(1024, 576, index as u8),
                )
                .expect("mobile upload");
            assert!(atlas.page_count() <= MOBILE_LOW_MEMORY_MAX_PAGES);
            assert!(atlas.resident_gpu_bytes() <= MOBILE_LOW_MEMORY_MAX_TOTAL_BYTES);
        }
    }

    #[test]
    fn mobile_low_memory_profile_enforces_lower_byte_budget_and_evicts_oversized_pages() {
        let mut atlas = PagedAtlas::new();
        let page_bytes = 4096usize * 4096usize * 4;
        assert_eq!(page_bytes, 64 * 1024 * 1024);

        // Desktop budget (128 MiB) fits two 4096x4096 pages.
        let d0 = atlas
            .add("desk_4k_0", &solid_image(4096, 4096, 0x11))
            .expect("desk 4k 0");
        assert_eq!(d0.page, 0);
        atlas.begin_frame();
        let d1 = atlas
            .add("desk_4k_1", &solid_image(4096, 4096, 0x22))
            .expect("desk 4k 1");
        assert_eq!(d1.page, 1);
        assert_eq!(atlas.resident_gpu_bytes(), page_bytes * 2);

        // Applying mobile profile clears pages because 128 MiB > 64 MiB.
        let rev_before = atlas.total_revision();
        atlas.apply_mobile_low_memory_profile();
        assert_eq!(atlas.resident_gpu_bytes(), 0);
        assert_eq!(atlas.page_count(), 0);
        assert!(atlas.total_revision() > rev_before);

        // Inserting three 4096x4096 pages across frames strictly evicts each
        // previous page so resident GPU bytes never exceed 64 MiB.
        for index in 0..3 {
            atlas.begin_frame();
            let slot = atlas
                .add(
                    &format!("mob_4k_{index}"),
                    &solid_image(4096, 4096, (index + 1) as u8),
                )
                .expect("mobile 4k fits via eviction");
            assert_eq!(slot.page, 0);
            assert_eq!(atlas.resident_gpu_bytes(), page_bytes);
            assert!(atlas.resident_gpu_bytes() <= MOBILE_LOW_MEMORY_MAX_TOTAL_BYTES);
            if index > 0 {
                assert!(atlas.entry(&format!("mob_4k_{}", index - 1)).is_none());
            }
        }
    }

    #[test]
    fn byte_budget_evicts_multiple_pages_and_rejects_page_above_budget() {
        let mut atlas = PagedAtlas::with_limits(64, 8, 512);
        let budget = 256 * 256 * 4;
        atlas.set_max_total_bytes(budget);
        assert_eq!(atlas.max_total_bytes(), budget);

        // Four 128x128 dedicated pages = 256 KiB total (exactly at budget).
        for index in 0..4 {
            atlas.begin_frame();
            let slot = atlas
                .add(&format!("p_{index}"), &solid_image(128, 128, index as u8))
                .expect("fits within budget");
            assert_eq!(slot.page as usize, index);
        }
        assert_eq!(atlas.resident_gpu_bytes(), budget);

        // Single page strictly larger than the entire budget is TooLarge without
        // evicting resident pages or arming a reset.
        atlas.begin_frame();
        assert!(atlas.add("too_big", &solid_image(257, 256, 0xFF)).is_none());
        assert_eq!(atlas.misses()[0].reason, AtlasMissReason::TooLarge);
        assert_eq!(atlas.resident_gpu_bytes(), budget);
        assert!(atlas.entry("p_0").is_some());
        atlas.begin_frame();
        assert!(atlas.entry("p_0").is_some(), "no reset must be armed");

        // Inserting a 192x192 page (144 KiB) requires evicting at least three
        // 128x128 pages (64 KiB each) so resident bytes stay <= 256 KiB.
        let big = atlas
            .add("big_192", &solid_image(192, 192, 0xAA))
            .expect("evicts enough older pages to fit");
        assert!(atlas.resident_gpu_bytes() <= budget);
        assert_eq!(atlas.entry("big_192"), Some(big));
        assert!(atlas.entry("p_0").is_none());
        assert!(atlas.entry("p_1").is_none());
        assert!(atlas.entry("p_2").is_none());
        assert!(atlas.entry("p_3").is_some());
    }

    #[test]
    fn title_like_pages_stay_compact_and_keep_byte_identical_lifecycle() {
        let mut atlas = PagedAtlas::new();
        // Title-like HUD/menu textures pack into pinned page 0 (1024x1024 logical,
        // only 256 rows = 1 MiB allocated in CPU RAM).
        let hud_a = ImageData::new(64, 64, [0x11, 0x22, 0x33, 0xFF].repeat(64 * 64)).expect("a");
        let hud_b = ImageData::new(200, 48, [0x44, 0x55, 0x66, 0xFF].repeat(200 * 48)).expect("b");
        let hud_c = ImageData::new(128, 32, [0x77, 0x88, 0x99, 0xFF].repeat(128 * 32)).expect("c");
        let slot_a = atlas.add("hud_a", &hud_a).expect("hud_a");
        let slot_b = atlas.add("hud_b", &hud_b).expect("hud_b");
        let slot_c = atlas.add("hud_c", &hud_c).expect("hud_c");
        assert_eq!(slot_a.page, 0);
        assert_eq!(slot_b.page, 0);
        assert_eq!(slot_c.page, 0);

        let page0_bytes = atlas.pages[0].atlas.pixels().len();
        assert_eq!(
            page0_bytes,
            PAGE_SIZE as usize * ATLAS_HEIGHT_ALIGN as usize * 4,
            "small title page must allocate only one 256-row band (1 MiB)"
        );
        assert!(page0_bytes <= 16 * 1024 * 1024);

        // Add a dedicated 1024x576 title backdrop on page 1 (sealed immediately).
        let title_bg =
            ImageData::new(1024, 576, [0xAA, 0xBB, 0xCC, 0xFF].repeat(1024 * 576)).expect("bg");
        let slot_bg = atlas.add("title_bg", &title_bg).expect("title_bg");
        assert_eq!(slot_bg.page, 1);
        assert!(atlas.page_is_sealed(1));
        let total_cpu_bytes: usize = atlas.pages.iter().map(|p| p.atlas.pixels().len()).sum();
        assert!(
            total_cpu_bytes <= 16 * 1024 * 1024,
            "title-like pages used {total_cpu_bytes} bytes, expected <= 16 MiB"
        );

        // Upload ack drops page 1's CPU buffer while preserving lookup metadata.
        let rev1 = atlas.page_revision(1);
        assert!(atlas.ack_page_uploaded(1, rev1));
        assert!(!atlas.page_has_pixels(1));
        assert!(atlas.pages[1].atlas.pixels().is_empty());

        // Reclaim and reuse page 1 with a new image, verifying byte-identical copy.
        atlas.reclaim_non_pinned_pages();
        assert!(!atlas.page_has_pixels(1));
        assert!(atlas.page_has_pixels(0));

        let next_bg =
            ImageData::new(1024, 576, [0xDE, 0xAD, 0xBE, 0xEF].repeat(1024 * 576)).expect("next");
        let reused = atlas.add("next_bg", &next_bg).expect("reuse page 1");
        assert_eq!(reused.page, 1);
        assert!(atlas.page_has_pixels(1));
        let target = atlas.page_content_size(1);
        assert_eq!(target, [1024, 576]);
        let mut copied = vec![0u8; (target[0] * target[1] * 4) as usize];
        assert!(atlas.copy_page_content_pixels(1, target, &mut copied));
        assert_eq!(copied, next_bg.rgba);

        // Pinned page 0 content also remains byte-identical.
        let p0_target = atlas.page_content_size(0);
        let mut p0_buf = vec![0u8; (p0_target[0] * p0_target[1] * 4) as usize];
        assert!(atlas.copy_page_content_pixels(0, p0_target, &mut p0_buf));
        for (slot, img) in [(slot_a, &hud_a), (slot_b, &hud_b), (slot_c, &hud_c)] {
            for row in 0..img.height {
                let dst = ((slot.rect.y + row) * p0_target[0] + slot.rect.x) as usize * 4;
                let src = (row * img.width) as usize * 4;
                let len = img.width as usize * 4;
                assert_eq!(&p0_buf[dst..dst + len], &img.rgba[src..src + len]);
            }
        }
    }

    #[test]
    fn uploaded_shared_page_auto_seals_and_drops_pixels_while_pinned_stays_open() {
        assert_eq!(SHARED_PAGE_AUTO_SEAL_AFTER_FRAMES, 120);
        let mut atlas = PagedAtlas::new();

        // Non-pinned shared page (300x300 > PINNED_MAX_DIM, < PAGE_SIZE).
        let sprite_a =
            ImageData::new(300, 300, [0x12, 0x34, 0x56, 0xFF].repeat(300 * 300)).expect("a");
        let slot_a = atlas.add("sprite_a", &sprite_a).expect("sprite_a");
        assert_eq!(slot_a.page, 0);
        assert!(!atlas.page_is_oversized(0));
        assert!(!atlas.page_is_sealed(0));
        assert!(atlas.page_has_pixels(0));
        assert_eq!(atlas.page_dirty_rows(0), Some((0, 300)));
        assert!(atlas.memory_stats().cpu_atlas_pixel_bytes > 0);

        // Partial row copy works while CPU pixels are still resident.
        let mut row_buf = vec![0u8; 300 * 4 * 4];
        assert!(atlas.copy_page_rows_pixels(0, 300, 10, 4, &mut row_buf));
        assert_eq!(&row_buf[..4], &[0x12, 0x34, 0x56, 0xFF]);

        // Acknowledge upload on the open shared page: returns false, clears dirty rows, keeps pixels.
        let rev0 = atlas.page_revision(0);
        assert!(!atlas.ack_page_uploaded(0, rev0));
        assert_eq!(atlas.page_dirty_rows(0), None);
        assert!(atlas.page_has_pixels(0));
        assert!(!atlas.page_is_sealed(0));

        // 119 frames without new packs keep the shared page open and resident.
        for _ in 0..(SHARED_PAGE_AUTO_SEAL_AFTER_FRAMES - 1) {
            atlas.begin_frame();
        }
        assert!(!atlas.page_is_sealed(0));
        assert!(atlas.page_has_pixels(0));
        assert!(atlas.memory_stats().cpu_atlas_pixel_bytes > 0);

        // 120th frame auto-seals and drops CPU pixels without bumping revision.
        atlas.begin_frame();
        assert!(atlas.page_is_sealed(0));
        assert!(!atlas.page_has_pixels(0));
        assert_eq!(atlas.page_revision(0), rev0);
        assert_eq!(atlas.memory_stats().cpu_atlas_pixel_bytes, 0);
        assert_eq!(atlas.entry("sprite_a"), Some(slot_a));
        assert!(!atlas.copy_page_rows_pixels(0, 300, 10, 4, &mut row_buf));

        // Packing another shared sprite allocates a fresh page and preserves sprite_a.
        let sprite_b = solid_image(300, 300, 0x77);
        let slot_b = atlas.add("sprite_b", &sprite_b).expect("sprite_b");
        assert_eq!(slot_b.page, 1);
        assert_eq!(atlas.entry("sprite_a"), Some(slot_a));
        assert_eq!(atlas.entry("sprite_b"), Some(slot_b));
        assert!(atlas.page_has_pixels(1));

        // An unacknowledged shared page is never auto-sealed even after 120+ frames.
        for _ in 0..(SHARED_PAGE_AUTO_SEAL_AFTER_FRAMES + 10) {
            atlas.begin_frame();
        }
        assert!(!atlas.page_is_sealed(1));
        assert!(atlas.page_has_pixels(1));

        // Pinned HUD page (<= PINNED_MAX_DIM) is never auto-sealed even after upload ack + 120 frames.
        let hud = atlas
            .add("hud_icon", &solid_image(64, 64, 0x99))
            .expect("hud");
        let hud_page = hud.page as usize;
        assert_eq!(hud_page, 2);
        let hud_rev = atlas.page_revision(hud_page);
        assert!(!atlas.ack_page_uploaded(hud_page, hud_rev));
        for _ in 0..(SHARED_PAGE_AUTO_SEAL_AFTER_FRAMES + 10) {
            atlas.begin_frame();
        }
        assert!(!atlas.page_is_sealed(hud_page));
        assert!(atlas.page_has_pixels(hud_page));
        assert!(atlas.memory_stats().cpu_atlas_pixel_bytes > 0);
        assert_eq!(atlas.entry("hud_icon"), Some(hud));
    }

    #[test]
    fn half_page_exceeding_square_uses_exact_dedicated_page_and_drops_pixels_on_ack() {
        let mut atlas = PagedAtlas::new();
        let first = atlas
            .add("cg_540_a", &solid_image(540, 540, 0x33))
            .expect("540x540 dedicated page");
        assert_eq!(first.page, 0);
        assert_eq!(first.page_size, [540, 540]);
        assert_eq!(atlas.page_content_size(0), [540, 540]);
        assert!(atlas.page_is_oversized(0));
        assert!(atlas.page_is_sealed(0));
        assert_eq!(atlas.memory_stats().cpu_atlas_pixel_bytes, 540 * 540 * 4);

        let rev0 = atlas.page_revision(0);
        assert!(atlas.ack_page_uploaded(0, rev0));
        assert_eq!(atlas.memory_stats().cpu_atlas_pixel_bytes, 0);
        assert!(!atlas.page_has_pixels(0));
        assert_eq!(atlas.entry("cg_540_a"), Some(first));

        // A second 540x540 also gets its own exact dedicated page, while a 512x512
        // still fits two-per-axis and stays on a standard shared 1024x1024 page.
        let second = atlas
            .add("cg_540_b", &solid_image(540, 540, 0x44))
            .expect("second 540x540 dedicated page");
        assert_eq!(second.page, 1);
        assert_eq!(second.page_size, [540, 540]);
        assert!(atlas.page_is_oversized(1));
        assert!(atlas.ack_page_uploaded(1, atlas.page_revision(1)));
        assert_eq!(atlas.memory_stats().cpu_atlas_pixel_bytes, 0);

        let half = atlas
            .add("tile_512", &solid_image(512, 512, 0x55))
            .expect("512x512 shared page");
        assert_eq!(half.page, 2);
        assert_eq!(half.page_size, [PAGE_SIZE, PAGE_SIZE]);
        assert!(!atlas.page_is_oversized(2));
    }
}
