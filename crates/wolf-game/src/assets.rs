//! Resolving WOLF asset names and decoding them to RGBA8.
//!
//! Every asset reference in the game data is a *relative* path with forward slashes,
//! resolved against the game root - for example `SystemGraphic/TitleGraphic.jpg`,
//! `MapChip/kiri_project.png` or `Kagura/bg.png`. Three quirks matter:
//!
//! 1. **The name may have no extension.** Some `150` commands store a bare stem and let
//!    the engine probe the codecs, so resolution has to try the extensions the game
//!    actually ships before giving up.
//! 2. **DxLib is case-insensitive on Windows.** A data tree extracted on a
//!    case-sensitive filesystem must still resolve `Kagura/bg.png` when the file on disk
//!    is `kagura/BG.png`, so lookup falls back to a segment-by-segment case-insensitive
//!    walk instead of failing.
//! 3. **Missing assets are normal.** The M1 title screen only needs one image, and the
//!    map backgrounds live in `Picture.wolf` which is not unpacked yet, so the caller
//!    gets a typed error and draws nothing rather than a panic.
//!
//! Decoding yields premultiplied-free RGBA8 in sRGB space, which is exactly what the
//! renderer uploads as `Rgba8UnormSrgb`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::patch::PatchSet;
use wolf_format::media_pack::{MediaPack, MediaPackError};

/// Extensions probed when an asset name carries none, in the order WOLF tries them.
pub const PROBE_EXTENSIONS: [&str; 5] = ["png", "jpg", "bmp", "jpeg", "webp"];

/// Refuse absurd dimensions early: a corrupt header must not ask for a 4 GiB buffer.
pub const MAX_DIMENSION: u32 = 16_384;

/// Hard upper bound for a single loose asset file read from disk (128 MiB).
pub const MAX_ASSET_BYTES: u64 = 128 * 1024 * 1024;

/// Maximum per-image decode allocation budget passed to `image::Limits` (128 MiB).
pub const MAX_DECODE_ALLOC_BYTES: u64 = 128 * 1024 * 1024;

/// Pixel cap aligned with `MAX_DECODE_ALLOC_BYTES` for RGBA8 output (`width * height * 4`).
pub const MAX_DECODE_PIXELS: u64 = MAX_DECODE_ALLOC_BYTES / 4;

/// The self-describing delta body used by the exact media pipeline.
const DELTA_MAGIC: &[u8; 8] = b"WOLFDLT1";
const DELTA_HEADER_LEN: usize = 24;
const DELTA_MODE_RECT_PATCH: u8 = 1;
const DELTA_MODE_SPARSE_CROP: u8 = 2;
const DELTA_MODE_MASKED_PATCH: u8 = 3;
const MAX_DELTA_DEPTH: u8 = 3;
const MAX_DELTA_BASE_PATH: usize = 512;

/// Upper bound for a reconstructed `WOLFDLT1` canvas.
///
/// The retail data's largest image is well below this; the cap keeps a corrupt
/// header from turning a small delta into a multi-gigabyte allocation.
pub const MAX_DELTA_PIXELS: u64 = 4096 * 4096;

/// Upper bound for decoded RGBA held by [`Assets`].
///
/// One image may exceed this on its own; refusing to cache that image would
/// decode it again on every frame. All other images are evicted first.
pub const DEFAULT_CACHE_BYTES: usize = 256 * 1024 * 1024;

/// Decoded RGBA cache budget for desktop sessions (32 MiB).
///
/// Matches Godot `GameView.gd::DESKTOP_ASSET_CACHE_BYTES`.
pub const DESKTOP_ASSET_CACHE_BYTES: usize = 32 * 1024 * 1024;

/// Decoded RGBA cache budget for mobile low-memory profiles (32 MiB).
pub const MOBILE_LOW_MEMORY_CACHE_BYTES: usize = 32 * 1024 * 1024;

/// Hard cap on pending fallback resolution notices buffered by [`Assets`].
pub const MAX_FALLBACK_MESSAGES: usize = 256;

/// Maximum entry count for negative and metadata caches (`missing`,
/// `texture_sizes`, `alpha_bounds_cache`, `delta_depths`, and `asset_sources`).
const MAX_METADATA_CACHE_ENTRIES: usize = 2_048;

/// Oldest-entry batch evicted when a metadata or negative cache reaches
/// `MAX_METADATA_CACHE_ENTRIES` (25% keeps the recent working set warm).
const METADATA_CACHE_EVICT_COUNT: usize = MAX_METADATA_CACHE_ENTRIES / 4;

/// One decoded image, ready to be uploaded as a texture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageData {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Tightly packed RGBA8, `width * height * 4` bytes, row-major, no padding.
    pub rgba: Vec<u8>,
}

type AlphaBoundsKey = ([u32; 4], u8);
type AlphaBoundsCache = HashMap<String, HashMap<AlphaBoundsKey, (Option<[u32; 4]>, u64)>>;
type TransientAncestors = HashMap<String, (Arc<ImageData>, AssetSource, u8)>;

/// Where an asset body came from before decoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AssetSource {
    /// An overlay, a loose file under the data root, or bytes changed by a mod patch.
    External,
    /// The untouched read-only media pack.
    MediaPack,
}

impl ImageData {
    /// Wraps raw pixels, rejecting a buffer whose length disagrees with the size.
    #[must_use]
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Option<Self> {
        let expected = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)?;
        if rgba.len() != expected {
            return None;
        }
        Some(Self {
            width,
            height,
            rgba,
        })
    }

    /// Size as the tuple tex_size callbacks want.
    #[must_use]
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Copies one `[x, y, w, h]` rectangle out of this image.
    ///
    /// Sprite sheets are the caller: a 2400x1300 character sheet is larger than any
    /// texture page the atlas can hold, but the one 400x650 cell a picture asks for fits.
    /// Returns None when the rectangle does not lie inside the image.
    #[must_use]
    pub fn crop(&self, rect: [u32; 4]) -> Option<Self> {
        let [x, y, width, height] = rect;
        let right = x.checked_add(width)?;
        let bottom = y.checked_add(height)?;
        if width == 0 || height == 0 || right > self.width || bottom > self.height {
            return None;
        }
        let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
        for row in y..bottom {
            let start = (row as usize * self.width as usize + x as usize) * 4;
            let end = start + width as usize * 4;
            rgba.extend_from_slice(&self.rgba[start..end]);
        }
        Self::new(width, height, rgba)
    }

    /// Bytes per row, for `Queue::write_texture`.
    #[must_use]
    pub fn stride(&self) -> u32 {
        self.width * 4
    }

    /// True when the image has no pixels at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Reads one pixel, or None when out of bounds.
    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let offset = (y as usize * self.width as usize + x as usize) * 4;
        let slice = self.rgba.get(offset..offset + 4)?;
        Some([slice[0], slice[1], slice[2], slice[3]])
    }

    /// Bounding box of pixels whose alpha is above the requested threshold.
    ///
    /// Returns `[x, y, width, height]` in source-image pixels, not an exclusive
    /// right/bottom edge. The UI controls in this game are drawn on transparent
    /// canvases (80x60 for the HUD icons), so their picture rectangles contain
    /// large dead margins. Callers that need a click surface matching the visible
    /// art can map this box through the same destination rectangle the renderer
    /// uses.
    #[must_use]
    pub fn alpha_bounds(&self, threshold: u8) -> Option<[u32; 4]> {
        self.alpha_bounds_in([0, 0, self.width, self.height], threshold)
    }

    /// Bounding box of opaque pixels inside one source-image rectangle.
    ///
    /// Sprite sheets need this for click surfaces: a standing-character atlas is
    /// much larger than one visible pose, so scanning the whole file would turn the
    /// transparent margins of every other cell into dead-but-clickable space.
    #[must_use]
    pub fn alpha_bounds_in(&self, region: [u32; 4], threshold: u8) -> Option<[u32; 4]> {
        let [region_x, region_y, region_w, region_h] = region;
        let region_right = region_x.checked_add(region_w)?;
        let region_bottom = region_y.checked_add(region_h)?;
        if region_w == 0
            || region_h == 0
            || region_right > self.width
            || region_bottom > self.height
        {
            return None;
        }
        let mut left = region_right;
        let mut top = region_bottom;
        let mut right = region_x;
        let mut bottom = region_y;
        for y in region_y..region_bottom {
            for x in region_x..region_right {
                let offset = (y as usize * self.width as usize + x as usize) * 4 + 3;
                if self.rgba[offset] > threshold {
                    left = left.min(x);
                    top = top.min(y);
                    right = right.max(x);
                    bottom = bottom.max(y);
                }
            }
        }
        (right >= left && bottom >= top).then_some([left, top, right - left + 1, bottom - top + 1])
    }
}

/// Why an asset could not be produced.
#[derive(Debug)]
pub enum AssetError {
    /// The name is not a legal relative path (empty, absolute, or containing "..").
    BadName {
        /// The offending name.
        name: String,
    },
    /// Nothing on disk matched the name, even case-insensitively and with extensions.
    NotFound {
        /// The requested name.
        name: String,
        /// Root the search was anchored at.
        root: PathBuf,
    },
    /// The file exists but could not be read.
    Io {
        /// The requested name.
        name: String,
        /// Underlying error.
        source: std::io::Error,
    },
    /// The bytes are not a PNG/JPEG the decoder accepts.
    Decode {
        /// The requested name.
        name: String,
        /// Underlying error.
        source: image::ImageError,
    },
    /// Decoded, but the dimensions are unusable (zero, or above `MAX_DIMENSION`).
    BadSize {
        /// The requested name.
        name: String,
        /// Decoded width.
        width: u32,
        /// Decoded height.
        height: u32,
    },
    /// The media pack is corrupt or unreadable.
    Pack {
        /// The requested name.
        name: String,
        /// Underlying pack error.
        source: MediaPackError,
    },
    /// A `WOLFDLT1` body has an invalid header, base or payload.
    Delta {
        /// The requested asset name.
        name: String,
        /// Why reconstruction failed.
        detail: String,
    },
}

impl fmt::Display for AssetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadName { name } => write!(f, "invalid asset name: {name}"),
            Self::NotFound { name, root } => {
                write!(f, "asset not found: {name} under {}", root.display())
            }
            Self::Io { name, source } => write!(f, "cannot read asset {name}: {source}"),
            Self::Decode { name, source } => write!(f, "cannot decode asset {name}: {source}"),
            Self::BadSize {
                name,
                width,
                height,
            } => write!(f, "asset {name} has unusable size {width}x{height}"),
            Self::Pack { name, source } => write!(f, "cannot read packed asset {name}: {source}"),
            Self::Delta { name, detail } => {
                write!(f, "cannot reconstruct delta asset {name}: {detail}")
            }
        }
    }
}

impl std::error::Error for AssetError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Decode { source, .. } => Some(source),
            Self::Pack { source, .. } => Some(source),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
struct RootEntry {
    path: PathBuf,
    canonical: Option<PathBuf>,
    /// Lowercased top-level entry names (and bare stems for extension-bearing
    /// entries) snapshotted at construction / `clear()`. Used only when
    /// `Assets::media` is present to skip loose-file walks for absent roots.
    top_entries: Option<HashSet<String>>,
}

impl RootEntry {
    fn new(path: PathBuf) -> Self {
        let canonical = std::fs::canonicalize(&path).ok();
        let top_entries = snapshot_top_entries(&path);
        Self {
            path,
            canonical,
            top_entries,
        }
    }

    fn refresh(&mut self) {
        self.canonical = std::fs::canonicalize(&self.path).ok();
        self.top_entries = snapshot_top_entries(&self.path);
    }

    fn might_contain(&self, relative: &str) -> bool {
        let Some(entries) = &self.top_entries else {
            return true;
        };
        let first_segment = relative.split('/').next().unwrap_or(relative);
        if first_segment.bytes().all(|byte| !byte.is_ascii_uppercase()) {
            entries.contains(first_segment)
        } else {
            entries.contains(&first_segment.to_ascii_lowercase())
        }
    }
}

#[derive(Clone, Debug)]
struct LruNode {
    key: String,
    normalized_key: Option<String>,
    image: Arc<ImageData>,
    delta_base: Option<String>,
    source: AssetSource,
    delta_depth: u8,
    prev: Option<usize>,
    next: Option<usize>,
}

/// Index-backed doubly-linked-list LRU cache for decoded RGBA images.
///
/// `head` holds the most recently used entry and `tail` holds the least
/// recently used entry.
#[derive(Clone, Debug, Default)]
struct ImageLruCache {
    index: HashMap<String, usize>,
    normalized_index: HashMap<String, Vec<usize>>,
    nodes: Vec<Option<LruNode>>,
    free_slots: Vec<usize>,
    head: Option<usize>,
    tail: Option<usize>,
    bytes: usize,
    delta_base_refs: HashMap<String, usize>,
}

impl ImageLruCache {
    fn len(&self) -> usize {
        self.index.len()
    }

    fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    fn bytes(&self) -> usize {
        self.bytes
    }

    fn get(&self, key: &str) -> Option<Arc<ImageData>> {
        let &slot = self.index.get(key)?;
        let node = self.nodes[slot].as_ref()?;
        Some(Arc::clone(&node.image))
    }

    fn get_and_touch_by_normalized(
        &mut self,
        key: &str,
        normalized_key: &str,
    ) -> Option<(Arc<ImageData>, AssetSource, u8)> {
        let slot = self
            .index
            .get(key)
            .copied()
            .or_else(|| self.normalized_index.get(normalized_key)?.first().copied())?;
        self.move_to_head(slot);
        let node = self.nodes[slot].as_ref()?;
        Some((Arc::clone(&node.image), node.source, node.delta_depth))
    }

    fn get_and_touch_with_bases(&mut self, key: &str) -> Option<Arc<ImageData>> {
        let &root_slot = self.index.get(key)?;
        if self.nodes[root_slot]
            .as_ref()
            .and_then(|node| node.delta_base.as_deref())
            .is_none()
        {
            self.move_to_head(root_slot);
            let node = self.nodes[root_slot].as_ref()?;
            return Some(Arc::clone(&node.image));
        }
        let mut chain_slots = Vec::with_capacity(MAX_DELTA_DEPTH as usize + 1);
        chain_slots.push(root_slot);
        let mut frontier_start = 0usize;
        for _ in 0..MAX_DELTA_DEPTH {
            let frontier_end = chain_slots.len();
            for idx in frontier_start..frontier_end {
                let current = chain_slots[idx];
                let Some(base_key) = self.nodes[current]
                    .as_ref()
                    .and_then(|node| node.delta_base.as_deref())
                else {
                    continue;
                };
                if let Some(slots) = self.normalized_index.get(base_key) {
                    for &slot in slots {
                        if !chain_slots.contains(&slot) {
                            chain_slots.push(slot);
                        }
                    }
                }
            }
            if chain_slots.len() == frontier_end {
                break;
            }
            frontier_start = frontier_end;
        }
        // Touch deepest ancestors first so `key` stays at MRU head while active
        // delta base images sit immediately behind it.
        for &slot in chain_slots.iter().rev() {
            self.move_to_head(slot);
        }
        let node = self.nodes[root_slot].as_ref()?;
        Some(Arc::clone(&node.image))
    }

    fn insert(
        &mut self,
        key: String,
        image: Arc<ImageData>,
        delta_base: Option<String>,
        source: AssetSource,
        delta_depth: u8,
    ) {
        let delta_base = delta_base.and_then(|base| delta_base_key(&base));
        let stored_bytes = image.rgba.len();
        if let Some(&slot) = self.index.get(&key) {
            let old_base = self.nodes[slot]
                .as_ref()
                .and_then(|node| node.delta_base.clone());
            if old_base.as_deref() != delta_base.as_deref() {
                self.release_delta_base(old_base.as_deref());
                self.note_delta_base(delta_base.as_deref());
            }
            if let Some(node) = self.nodes[slot].as_mut() {
                self.bytes = self
                    .bytes
                    .saturating_sub(node.image.rgba.len())
                    .saturating_add(stored_bytes);
                node.image = image;
                node.delta_base = delta_base;
                node.source = source;
                node.delta_depth = delta_depth;
            }
            self.move_to_head(slot);
            return;
        }
        let normalized_key = delta_base_key(&key);
        self.note_delta_base(delta_base.as_deref());
        let node = LruNode {
            key: key.clone(),
            normalized_key: normalized_key.clone(),
            image,
            delta_base,
            source,
            delta_depth,
            prev: None,
            next: None,
        };
        let slot = if let Some(free) = self.free_slots.pop() {
            self.nodes[free] = Some(node);
            free
        } else {
            let slot = self.nodes.len();
            self.nodes.push(Some(node));
            slot
        };
        self.index.insert(key, slot);
        if let Some(norm) = normalized_key {
            self.normalized_index.entry(norm).or_default().push(slot);
        }
        self.bytes = self.bytes.saturating_add(stored_bytes);
        self.attach_head(slot);
    }

    fn pop_lru(&mut self, keep: Option<&str>) -> Option<String> {
        let mut cursor = self.tail;
        let mut fallback_base_slot = None;
        while let Some(slot) = cursor {
            let Some(node) = self.nodes[slot].as_ref() else {
                break;
            };
            if Some(node.key.as_str()) != keep {
                let is_base = node
                    .normalized_key
                    .as_deref()
                    .is_some_and(|norm| self.is_delta_base_normalized(norm));
                if !is_base {
                    return self.remove_slot(slot).map(|removed| removed.key);
                }
                if fallback_base_slot.is_none() {
                    fallback_base_slot = Some(slot);
                }
            }
            cursor = node.prev;
        }
        fallback_base_slot.and_then(|slot| self.remove_slot(slot).map(|removed| removed.key))
    }

    fn remove(&mut self, key: &str) -> Option<Arc<ImageData>> {
        let &slot = self.index.get(key)?;
        self.remove_slot(slot).map(|node| node.image)
    }

    fn is_delta_base(&self, key: &str) -> bool {
        let Some(norm) = delta_base_key(key) else {
            return false;
        };
        self.is_delta_base_normalized(&norm)
    }

    fn is_delta_base_normalized(&self, normalized_key: &str) -> bool {
        self.delta_base_refs
            .get(normalized_key)
            .is_some_and(|&count| count > 0)
    }

    fn normalized_keys(&self) -> HashSet<String> {
        self.normalized_index.keys().cloned().collect()
    }

    fn note_delta_base(&mut self, base: Option<&str>) {
        let Some(base) = base.and_then(delta_base_key) else {
            return;
        };
        let count = self.delta_base_refs.entry(base).or_insert(0);
        *count = count.saturating_add(1);
    }

    fn release_delta_base(&mut self, base: Option<&str>) {
        let Some(base) = base.and_then(delta_base_key) else {
            return;
        };
        let remove = match self.delta_base_refs.get_mut(&base) {
            Some(count) if *count > 1 => {
                *count -= 1;
                false
            }
            Some(_) => true,
            None => false,
        };
        if remove {
            self.delta_base_refs.remove(&base);
        }
    }

    fn clear(&mut self) {
        self.index.clear();
        self.normalized_index.clear();
        self.nodes.clear();
        self.free_slots.clear();
        self.head = None;
        self.tail = None;
        self.bytes = 0;
        self.delta_base_refs.clear();
    }

    fn detach(&mut self, slot: usize) {
        let (prev, next) = match self.nodes[slot].as_mut() {
            Some(node) => (node.prev.take(), node.next.take()),
            None => return,
        };
        match prev {
            Some(prev_slot) => {
                if let Some(prev_node) = self.nodes[prev_slot].as_mut() {
                    prev_node.next = next;
                }
            }
            None => self.head = next,
        }
        match next {
            Some(next_slot) => {
                if let Some(next_node) = self.nodes[next_slot].as_mut() {
                    next_node.prev = prev;
                }
            }
            None => self.tail = prev,
        }
    }

    fn attach_head(&mut self, slot: usize) {
        let old_head = self.head;
        if let Some(node) = self.nodes[slot].as_mut() {
            node.prev = None;
            node.next = old_head;
        }
        match old_head {
            Some(head_slot) => {
                if let Some(head_node) = self.nodes[head_slot].as_mut() {
                    head_node.prev = Some(slot);
                }
            }
            None => self.tail = Some(slot),
        }
        self.head = Some(slot);
    }

    fn move_to_head(&mut self, slot: usize) {
        if self.head == Some(slot) {
            return;
        }
        self.detach(slot);
        self.attach_head(slot);
    }

    fn remove_slot(&mut self, slot: usize) -> Option<LruNode> {
        self.detach(slot);
        let node = self.nodes[slot].take()?;
        self.index.remove(&node.key);
        if let Some(norm) = node.normalized_key.as_deref() {
            let mut remove_bucket = false;
            if let Some(slots) = self.normalized_index.get_mut(norm) {
                if let Some(pos) = slots.iter().position(|&entry| entry == slot) {
                    slots.swap_remove(pos);
                }
                remove_bucket = slots.is_empty();
            }
            if remove_bucket {
                self.normalized_index.remove(norm);
            }
        }
        self.bytes = self.bytes.saturating_sub(node.image.rgba.len());
        self.free_slots.push(slot);
        self.release_delta_base(node.delta_base.as_deref());
        Some(node)
    }
}

/// The asset database: a data-root path plus a decode cache.
///
/// The cache is keyed by the *requested* name rather than the resolved path (the two are
/// usually identical and the requested name is what the interpreter keeps handing us). It
/// stores `Arc<ImageData>` so the renderer can hold a texture reference while the game
/// keeps loading other pictures.
#[derive(Clone, Debug)]
pub struct Assets {
    root_entry: RootEntry,
    /// Optional mod roots, highest priority last (a later overlay wins a name clash).
    /// Empty for a plain data root; see Assets::with_overlays.
    overlays: Vec<PathBuf>,
    overlay_entries: Vec<RootEntry>,
    /// Optional read-only media pack at `<root>/media.pak`.
    media: Option<Arc<MediaPack>>,
    /// Why an existing pack could not be opened. Kept so a release install with
    /// only media.pak reports corruption instead of pretending the files are
    /// simply absent.
    media_open_error: Option<String>,
    cache: ImageLruCache,
    cache_byte_limit: usize,
    /// Names that are not files (built-in `<SHAPE>` system graphics) or whose
    /// resolution failed. Remembering misses turns repeated per-frame probes into
    /// hash lookups.
    missing: HashSet<String>,
    missing_order: VecDeque<String>,
    /// Memoised native pixel dimensions per requested asset name. Survives LRU
    /// eviction so `texture_size()` does not re-decode images already resident
    /// in `PagedAtlas`.
    texture_sizes: HashMap<String, (u32, u32)>,
    texture_sizes_order: VecDeque<String>,
    /// Asset names that were resolved through a fallback alias (currently the
    /// `Picture/word_effect* -> hword/` author typo). The game layer drains these into
    /// its diagnostics so a silent path fix stays visible.
    fallbacks: Vec<String>,
    /// Byte-range patches declared by the mod overlays, applied to raw file bytes
    /// before decoding (see [`crate::patch`] and `docs/milestones/M7_PATCH.md`).
    patches: PatchSet,
    /// Memoised alpha bounding boxes: asset name, then `(source rectangle,
    /// threshold)`. Two levels rather than one flat key so a hit borrows the
    /// name instead of allocating it.
    alpha_bounds_cache: AlphaBoundsCache,
    alpha_bounds_order: VecDeque<(String, AlphaBoundsKey, u64)>,
    alpha_bounds_seq: u64,
    /// Total `(region, threshold)` entries across `alpha_bounds_cache`.
    alpha_bounds_entries: usize,
    /// Dependency depth of `WOLFDLT1` bodies, in delta nodes. The map survives
    /// LRU eviction so a cached nested base still enforces `MAX_DELTA_DEPTH`.
    delta_depths: HashMap<String, u8>,
    delta_depths_order: VecDeque<String>,
    /// Last source observed for each normalized asset name. Kept across LRU
    /// eviction so a cached delta base still carries its provenance.
    asset_sources: HashMap<String, AssetSource>,
    asset_sources_order: VecDeque<String>,
}

impl Assets {
    /// Anchors the database at an unpacked game root (the folder holding BasicData/).
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self::with_overlays(root, Vec::new())
    }

    /// Anchors the database at a base root plus zero or more mod overlay roots.
    ///
    /// Each overlay is a directory that mirrors the data tree (for example
    /// mod/Picture/status01.png). A name is looked up in every overlay first,
    /// newest overlay first, then in the base root. The first hit wins, so an overlay
    /// only has to carry the files it replaces.
    #[must_use]
    pub fn with_overlays(root: impl Into<PathBuf>, overlays: Vec<PathBuf>) -> Self {
        let root = root.into();
        let media_path = root.join("media.pak");
        let (media, media_open_error) = if media_path.is_file() {
            match MediaPack::open(&media_path) {
                Ok(pack) => (Some(Arc::new(pack)), None),
                Err(error) => {
                    eprintln!("media pack: cannot open {}: {error}", media_path.display());
                    (None, Some(error.to_string()))
                }
            }
        } else {
            (None, None)
        };
        // A malformed patch set is reported and ignored: a broken mod must not stop
        // the game from loading its own assets.
        let patches = match PatchSet::load_from_overlays(&overlays) {
            Ok(set) => set,
            Err(error) => {
                eprintln!("mod patch: cannot load asset patches: {error}");
                PatchSet::default()
            }
        };
        let root_entry = RootEntry::new(root);
        let overlay_entries = overlays.iter().cloned().map(RootEntry::new).collect();
        Self {
            root_entry,
            overlays,
            overlay_entries,
            media,
            media_open_error,
            cache: ImageLruCache::default(),
            cache_byte_limit: DEFAULT_CACHE_BYTES,
            missing: HashSet::new(),
            missing_order: VecDeque::new(),
            texture_sizes: HashMap::new(),
            texture_sizes_order: VecDeque::new(),
            fallbacks: Vec::new(),
            patches,
            alpha_bounds_cache: HashMap::new(),
            alpha_bounds_order: VecDeque::new(),
            alpha_bounds_seq: 0,
            alpha_bounds_entries: 0,
            delta_depths: HashMap::new(),
            delta_depths_order: VecDeque::new(),
            asset_sources: HashMap::new(),
            asset_sources_order: VecDeque::new(),
        }
    }

    /// Anchors the database at a base root plus a pack supplied by the host.
    ///
    /// This is used when the pack is not a loose `<root>/media.pak` file, for
    /// example when Android reads it directly from the APK through Godot's
    /// `FileAccess`. Loose files and mod overlays still take priority.
    #[must_use]
    pub fn with_overlays_and_media_pack(
        root: impl Into<PathBuf>,
        overlays: Vec<PathBuf>,
        media: Arc<MediaPack>,
    ) -> Self {
        let mut assets = Self::with_overlays(root, overlays);
        assets.media = Some(media);
        assets.media_open_error = None;
        assets
    }

    /// The data root this database resolves against.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root_entry.path
    }

    /// The mod overlay roots, lowest priority first.
    #[must_use]
    pub fn overlays(&self) -> &[PathBuf] {
        &self.overlays
    }

    /// Number of decoded images held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.cache.len()
    }

    /// True when nothing has been decoded yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.cache.is_empty()
    }

    /// Decoded RGBA bytes currently held.
    #[must_use]
    pub fn cache_bytes(&self) -> usize {
        self.cache.bytes()
    }

    /// Current decoded RGBA cache budget in bytes.
    #[must_use]
    pub fn cache_byte_limit(&self) -> usize {
        self.cache_byte_limit
    }

    /// Updates the decoded RGBA cache budget and immediately evicts least-recently-used
    /// entries until usage fits within `limit`.
    pub fn set_cache_byte_limit(&mut self, limit: usize) {
        self.cache_byte_limit = limit;
        self.evict_cache(None);
    }

    /// Drops every decoded image. Called when returning to the title.
    pub fn clear(&mut self) {
        self.root_entry.refresh();
        for entry in &mut self.overlay_entries {
            entry.refresh();
        }
        self.cache.clear();
        self.missing.clear();
        self.missing_order.clear();
        self.texture_sizes.clear();
        self.texture_sizes_order.clear();
        self.alpha_bounds_cache.clear();
        self.alpha_bounds_order.clear();
        self.alpha_bounds_seq = 0;
        self.alpha_bounds_entries = 0;
        self.delta_depths.clear();
        self.delta_depths_order.clear();
        self.asset_sources.clear();
        self.asset_sources_order.clear();
    }

    /// Non-transparent bounding box of `name` inside `region`, memoised.
    ///
    /// Same contract as [`ImageData::alpha_bounds_in`], but the pixel scan runs
    /// once per `(name, region, threshold)` instead of once per call, and a hit
    /// is a hash lookup that does not allocate. A name that cannot be loaded
    /// caches `None` for that region instead of retrying every frame.
    ///
    /// The source rectangle and threshold are part of the key because the answer
    /// differs per animated pose and per caller; a sprite sheet asked for one
    /// cell must not answer with another cell's silhouette.
    #[must_use]
    pub fn alpha_bounds_in(
        &mut self,
        name: &str,
        region: [u32; 4],
        threshold: u8,
    ) -> Option<[u32; 4]> {
        let key = (region, threshold);
        if let Some(&(cached, _)) = self
            .alpha_bounds_cache
            .get(name)
            .and_then(|regions| regions.get(&key))
        {
            return cached;
        }
        let was_cached = self.cache.get(name).is_some();
        let loaded = if was_cached {
            self.load(name)
        } else {
            self.load_for_atlas(name)
        };
        let bounds = loaded
            .ok()
            .and_then(|image| image.alpha_bounds_in(region, key.1));
        if self.alpha_bounds_entries >= MAX_METADATA_CACHE_ENTRIES {
            self.evict_alpha_bounds_quarter();
        }
        let seq = self.alpha_bounds_seq;
        self.alpha_bounds_seq = self.alpha_bounds_seq.wrapping_add(1);
        let regions = self.alpha_bounds_cache.entry(name.to_owned()).or_default();
        if regions.insert(key, (bounds, seq)).is_none() {
            self.alpha_bounds_entries += 1;
        }
        self.alpha_bounds_order
            .push_back((name.to_owned(), key, seq));
        if self.alpha_bounds_order.len() > MAX_METADATA_CACHE_ENTRIES * 2 {
            let cache = &self.alpha_bounds_cache;
            self.alpha_bounds_order
                .retain(|(entry_name, entry_key, entry_seq)| {
                    cache
                        .get(entry_name)
                        .and_then(|map| map.get(entry_key))
                        .is_some_and(|&(_, live_seq)| live_seq == *entry_seq)
                });
        }
        bounds
    }

    /// Returns an already decoded image without touching the disk.
    #[must_use]
    pub fn cached(&self, name: &str) -> Option<Arc<ImageData>> {
        self.cache.get(name)
    }

    /// Drains the fallback resolutions taken since the last call.
    ///
    /// The game layer folds each message into its diagnostics (counted like every
    /// other note), so an asset borrowed through an alias such as the
    /// `Picture/word_effect* -> hword/` typo is still reported instead of vanishing.
    pub fn take_fallbacks(&mut self) -> Vec<String> {
        std::mem::take(&mut self.fallbacks)
    }

    /// Resolves a WOLF asset name to a file, or None when the data tree lacks it.
    ///
    /// Public because the M0 verifier and the packer tooling want to know what is
    /// present without paying for a decode.
    #[must_use]
    pub fn resolve(&self, name: &str) -> Option<PathBuf> {
        let relative = normalize(name)?;
        let skip_absent_loose = self.media.is_some();
        for entry in self
            .overlay_entries
            .iter()
            .rev()
            .chain(std::iter::once(&self.root_entry))
        {
            if skip_absent_loose && !entry.might_contain(&relative) {
                continue;
            }
            if let Some(path) = resolve_in_entry(entry, &relative) {
                return Some(path);
            }
        }
        None
    }

    /// The media pack detected at `<root>/media.pak`, when it opened cleanly.
    #[must_use]
    pub fn media_pack(&self) -> Option<&MediaPack> {
        self.media.as_deref()
    }

    /// Reads one asset's raw bytes without decoding it.
    ///
    /// Priority is newest mod overlay, older overlays, the base root's loose
    /// files, then `<root>/media.pak`. Byte patches from the mod overlays are
    /// applied before the bytes are returned, so decoded images and audio see
    /// exactly the same content.
    ///
    /// # Errors
    ///
    /// `BadName` for an illegal relative name, `NotFound` when no layer has the
    /// file, `Io` for unreadable loose files, and `Pack` for a corrupt pack.
    pub fn read_raw(&self, name: &str) -> Result<Vec<u8>, AssetError> {
        self.read_bytes(name).map(|(bytes, _, _)| bytes)
    }

    /// Reads an asset, its fallback alias, and the source layer that supplied it,
    /// then applies any byte patches that target either name.
    fn read_bytes(&self, name: &str) -> Result<(Vec<u8>, Option<String>, AssetSource), AssetError> {
        let relative = normalize(name).ok_or_else(|| AssetError::BadName {
            name: name.to_owned(),
        })?;
        let mut alias = None;
        let (mut bytes, mut source) = match self.read_one(&relative, name)? {
            Some((bytes, source)) => (bytes, source),
            None => {
                // Only the author's `Picture/word_effect* -> hword/` typo gets an
                // alias (docs/HSCENE.md 4.6); every other miss stays fatal.
                let Some(fallback) = word_effect_alias(&relative) else {
                    return Err(AssetError::NotFound {
                        name: name.to_owned(),
                        root: self.root_entry.path.clone(),
                    });
                };
                let Some((bytes, source)) = self.read_one(&fallback, name)? else {
                    return Err(AssetError::NotFound {
                        name: name.to_owned(),
                        root: self.root_entry.path.clone(),
                    });
                };
                alias = Some(fallback);
                (bytes, source)
            }
        };
        // Byte patches run on the raw bytes, before any decoder sees them.
        let mut candidates: Vec<&str> = vec![name];
        if let Some(alias) = alias.as_deref() {
            candidates.push(alias);
        }
        match self.patches.apply_bytes(&mut bytes, &candidates) {
            Ok(applied) if applied > 0 => source = AssetSource::External,
            Ok(_) => {}
            Err(error) => eprintln!("mod patch: asset {name}: {error}"),
        }
        Ok((bytes, alias, source))
    }

    /// Reads one normalized name from every layer, in priority order.
    fn read_one(
        &self,
        relative: &str,
        requested: &str,
    ) -> Result<Option<(Vec<u8>, AssetSource)>, AssetError> {
        let skip_absent_loose = self.media.is_some();
        for entry in self
            .overlay_entries
            .iter()
            .rev()
            .chain(std::iter::once(&self.root_entry))
        {
            if skip_absent_loose && !entry.might_contain(relative) {
                continue;
            }
            if let Some(path) = resolve_in_entry(entry, relative) {
                let bytes = read_file_bounded(&path, requested, MAX_ASSET_BYTES)?;
                return Ok(Some((bytes, AssetSource::External)));
            }
        }
        if let Some(pack) = &self.media {
            return pack
                .read(relative)
                .map(|bytes| bytes.map(|bytes| (bytes, AssetSource::MediaPack)))
                .map_err(|source| AssetError::Pack {
                    name: requested.to_owned(),
                    source,
                });
        }
        if let Some(detail) = &self.media_open_error {
            return Err(AssetError::Pack {
                name: requested.to_owned(),
                source: MediaPackError::Corrupt {
                    detail: format!("media.pak could not be opened: {detail}"),
                },
            });
        }
        Ok(None)
    }

    /// Decodes an image, reusing the cache.
    ///
    /// # Errors
    ///
    /// `BadName` for illegal names, `NotFound` when the data tree lacks the file,
    /// `Io`/`Decode` for unreadable or corrupt files, `BadSize` for zero or absurd
    /// dimensions.
    pub fn load(&mut self, name: &str) -> Result<Arc<ImageData>, AssetError> {
        self.load_inner(name, 1, &mut Vec::new(), None, true)
    }

    /// Decodes an image for [`crate::paged_atlas::PagedAtlas`].
    ///
    /// Cache hits are evicted unless referenced as an active delta base. Cache
    /// misses decode any uncached `WOLFDLT1` ancestors transiently so neither the
    /// packed leaf nor cross-scene ancestors remain in [`Self::cache`].
    ///
    /// # Errors
    ///
    /// Same as [`Self::load`].
    pub fn load_for_atlas(&mut self, name: &str) -> Result<Arc<ImageData>, AssetError> {
        if let Some(hit) = self.cache.get_and_touch_with_bases(name) {
            self.restore_cached_metadata(name);
            let _ = self.evict_non_base(name);
            return Ok(hit);
        }
        let mut transient = HashMap::new();
        self.load_inner(name, 1, &mut Vec::new(), Some(&mut transient), false)
    }

    /// Decodes a multi-cell sprite sheet for [`crate::paged_atlas::PagedAtlas`].
    ///
    /// Keeps the materialized sheet itself in [`Self::cache`] for neighboring cell
    /// crops while decoding any uncached `WOLFDLT1` ancestors transiently so they
    /// never bloat or pin the persistent cache.
    pub(crate) fn load_for_atlas_region(
        &mut self,
        name: &str,
    ) -> Result<Arc<ImageData>, AssetError> {
        let mut transient = HashMap::new();
        self.load_inner(name, 1, &mut Vec::new(), Some(&mut transient), true)
    }

    /// Drops a cached whole image unless a cached `WOLFDLT1` delta still uses it
    /// as its base. Alpha-bounds metadata is intentionally left intact.
    pub fn evict_non_base(&mut self, name: &str) -> bool {
        if self.cache.is_delta_base(name) {
            return false;
        }
        self.cache.remove(name).is_some()
    }

    /// Decodes an image, following up to `MAX_DELTA_DEPTH` chained bases.
    ///
    /// `depth` counts delta nodes in the active chain, so a caller-visible delta
    /// starts at depth 1. `chain` holds the canonical names of those delta nodes.
    /// When `transient_ancestors` is `Some`, recursive delta bases not already in
    /// `self.cache` live only in that per-call map instead of entering `self.cache`.
    fn load_inner(
        &mut self,
        name: &str,
        depth: u8,
        chain: &mut Vec<String>,
        mut transient_ancestors: Option<&mut TransientAncestors>,
        cache_result: bool,
    ) -> Result<Arc<ImageData>, AssetError> {
        // Invalid names are never inserted into the cache, so a top-level raw-name
        // hit bypasses normalization without weakening path validation.
        if chain.is_empty() {
            if let Some(hit) = self.cache.get_and_touch_with_bases(name) {
                self.restore_cached_metadata(name);
                return Ok(hit);
            }
        }
        let Some(normalized) = normalize(name) else {
            return Err(AssetError::BadName {
                name: name.to_owned(),
            });
        };
        let normalized_key = normalized.to_ascii_lowercase();
        if chain.iter().any(|active| active == &normalized_key) {
            return Err(delta_error(
                name,
                format!(
                    "delta dependency cycle: {} -> {normalized_key}",
                    chain.join(" -> ")
                ),
            ));
        }
        if !chain.is_empty() {
            if let Some((hit, source, delta_depth)) = self
                .cache
                .get_and_touch_by_normalized(name, &normalized_key)
            {
                self.restore_metadata_for_key(&normalized_key, source, delta_depth);
                return Ok(hit);
            }
            if let Some((hit, source, delta_depth)) = transient_ancestors
                .as_deref()
                .and_then(|map| map.get(&normalized_key))
                .map(|(img, src, d)| (Arc::clone(img), *src, *d))
            {
                self.restore_metadata_for_key(&normalized_key, source, delta_depth);
                return Ok(hit);
            }
        }
        let (bytes, alias, source) = self.read_bytes(name)?;
        self.record_asset_source(normalized_key.clone(), source);
        if let Some(alias) = &alias {
            if let Some(alias_key) = delta_base_key(alias) {
                self.record_asset_source(alias_key, source);
            }
            self.record_fallback(format!("asset fallback: {name} -> {alias}"));
        }

        if let Some(delta) = parse_delta(name, &bytes)? {
            if depth > MAX_DELTA_DEPTH {
                return Err(delta_error(
                    name,
                    format!("delta depth {depth} exceeds MAX_DELTA_DEPTH ({MAX_DELTA_DEPTH})"),
                ));
            }
            let mut identity_keys = vec![normalized_key.clone()];
            if let Some(alias_key) = alias.as_deref().and_then(delta_base_key) {
                if !identity_keys.contains(&alias_key) {
                    identity_keys.push(alias_key);
                }
            }
            for key in &identity_keys {
                if chain.iter().any(|active| active == key) {
                    return Err(delta_error(
                        name,
                        format!("delta dependency cycle: {} -> {key}", chain.join(" -> ")),
                    ));
                }
            }
            let chain_len = chain.len();
            chain.extend(identity_keys.iter().cloned());
            let composed = self.compose_delta(
                name,
                depth,
                &delta,
                source,
                chain,
                transient_ancestors.as_deref_mut(),
            );
            chain.truncate(chain_len);
            let (composed, delta_depth) = composed?;
            for key in identity_keys {
                self.record_delta_depth(key, delta_depth);
            }
            if !cache_result {
                let shared = Arc::new(composed);
                self.record_texture_size(name, shared.size());
                if !chain.is_empty() {
                    if let Some(map) = transient_ancestors {
                        map.insert(normalized_key, (Arc::clone(&shared), source, delta_depth));
                    }
                }
                return Ok(shared);
            }
            let delta_base = if transient_ancestors.is_some() {
                None
            } else {
                (!delta.base_path.is_empty())
                    .then(|| delta_base_key(delta.base_path))
                    .flatten()
            };
            return Ok(self.cache_decoded(name, composed, delta_base, source, delta_depth));
        }

        let data = decode_image_bounded(&bytes, MAX_DIMENSION, None).map_err(|err| match err {
            BoundedDecodeError::Decode(source) => AssetError::Decode {
                name: name.to_owned(),
                source,
            },
            BoundedDecodeError::BadSize { width, height }
            | BoundedDecodeError::SizeMismatch { width, height, .. } => AssetError::BadSize {
                name: name.to_owned(),
                width,
                height,
            },
        })?;
        if !cache_result {
            let shared = Arc::new(data);
            self.record_texture_size(name, shared.size());
            if !chain.is_empty() {
                if let Some(map) = transient_ancestors {
                    map.insert(normalized_key, (Arc::clone(&shared), source, 0));
                }
            }
            return Ok(shared);
        }
        Ok(self.cache_decoded(name, data, None, source, 0))
    }

    /// Reconstructs one delta body and validates every dimension before allocating.
    fn compose_delta(
        &mut self,
        name: &str,
        depth: u8,
        delta: &DeltaHeader<'_>,
        delta_source: AssetSource,
        chain: &mut Vec<String>,
        transient_ancestors: Option<&mut TransientAncestors>,
    ) -> Result<(ImageData, u8), AssetError> {
        let patch = decode_image_bounded(delta.payload, MAX_DIMENSION, Some((delta.w, delta.h)))
            .map_err(|err| match err {
                BoundedDecodeError::SizeMismatch {
                    width,
                    height,
                    expected_width,
                    expected_height,
                } => delta_error(
                    name,
                    format!(
                        "patch is {width}x{height}, expected {expected_width}x{expected_height}"
                    ),
                ),
                BoundedDecodeError::BadSize { width, height } => {
                    delta_error(name, format!("patch has unusable size {width}x{height}"))
                }
                BoundedDecodeError::Decode(source) => {
                    delta_error(name, format!("cannot decode patch: {source}"))
                }
            })?;
        let patch_rgba = patch.rgba;
        let canvas_len = usize::try_from(delta.canvas_w)
            .ok()
            .and_then(|width| {
                usize::try_from(delta.canvas_h)
                    .ok()
                    .and_then(|height| width.checked_mul(height))
            })
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| delta_error(name, "canvas byte length overflows usize"))?;

        let (mut rgba, delta_depth) = match delta.mode {
            DELTA_MODE_RECT_PATCH | DELTA_MODE_MASKED_PATCH => {
                let cache_base = transient_ancestors.is_none();
                let base = self.load_inner(
                    delta.base_path,
                    depth
                        .checked_add(1)
                        .ok_or_else(|| delta_error(name, "delta depth overflow"))?,
                    chain,
                    transient_ancestors,
                    cache_base,
                )?;
                let base_key = delta_base_key(delta.base_path)
                    .ok_or_else(|| delta_error(name, "delta base path is invalid"))?;
                let base_source = self.asset_sources.get(&base_key).copied();
                if delta_source == AssetSource::MediaPack
                    && base_source != Some(AssetSource::MediaPack)
                {
                    return Err(delta_error(
                        name,
                        format!(
                            "delta base {} was overridden by an external overlay, loose file, or byte patch",
                            delta.base_path
                        ),
                    ));
                }
                if base.width != delta.canvas_w || base.height != delta.canvas_h {
                    return Err(delta_error(
                        name,
                        format!(
                            "base is {}x{}, expected {}x{}",
                            base.width, base.height, delta.canvas_w, delta.canvas_h
                        ),
                    ));
                }
                if base.rgba.len() != canvas_len {
                    return Err(delta_error(name, "base RGBA length disagrees with canvas"));
                }
                let base_depth = self.delta_depths.get(&base_key).copied().unwrap_or(0);
                let delta_depth = base_depth
                    .checked_add(1)
                    .ok_or_else(|| delta_error(name, "delta depth overflow"))?;
                if delta_depth > MAX_DELTA_DEPTH {
                    return Err(delta_error(
                        name,
                        format!(
                            "delta chain depth {delta_depth} exceeds MAX_DELTA_DEPTH \
                             ({MAX_DELTA_DEPTH})"
                        ),
                    ));
                }
                (base.rgba.clone(), delta_depth)
            }
            DELTA_MODE_SPARSE_CROP => {
                let mut pixels = Vec::new();
                pixels
                    .try_reserve_exact(canvas_len)
                    .map_err(|_| delta_error(name, "cannot allocate delta canvas"))?;
                pixels.resize(canvas_len, 0);
                (pixels, 1)
            }
            _ => return Err(delta_error(name, "unsupported delta mode")),
        };

        match delta.mode {
            DELTA_MODE_RECT_PATCH | DELTA_MODE_SPARSE_CROP => {
                if !blit_rect(
                    &mut rgba,
                    delta.canvas_w,
                    &patch_rgba,
                    delta.x,
                    delta.y,
                    delta.w,
                    delta.h,
                ) {
                    return Err(delta_error(name, "patch rectangle is outside the canvas"));
                }
            }
            DELTA_MODE_MASKED_PATCH => {
                blit_masked_rect(
                    name,
                    &mut rgba,
                    delta.canvas_w,
                    &patch_rgba,
                    [delta.x, delta.y, delta.w, delta.h],
                )?;
            }
            _ => return Err(delta_error(name, "unsupported delta mode")),
        }
        let image = ImageData::new(delta.canvas_w, delta.canvas_h, rgba)
            .ok_or_else(|| delta_error(name, "reconstructed RGBA length disagrees with canvas"))?;
        Ok((image, delta_depth))
    }

    /// Inserts one fully decoded image into the existing LRU accounting.
    fn cache_decoded(
        &mut self,
        name: &str,
        data: ImageData,
        delta_base: Option<String>,
        source: AssetSource,
        delta_depth: u8,
    ) -> Arc<ImageData> {
        let shared = Arc::new(data);
        self.record_texture_size(name, shared.size());
        self.cache.insert(
            name.to_owned(),
            Arc::clone(&shared),
            delta_base,
            source,
            delta_depth,
        );
        self.evict_cache(Some(name));
        shared
    }

    /// Re-establishes provenance and chain depth from a resident cache node after
    /// its metadata-cache entries were evicted or dropped.
    fn restore_cached_metadata(&mut self, name: &str) {
        let (source, delta_depth) = {
            let Some(&slot) = self.cache.index.get(name) else {
                return;
            };
            let Some(node) = self.cache.nodes.get(slot).and_then(Option::as_ref) else {
                return;
            };
            (node.source, node.delta_depth)
        };
        let Some(key) = delta_base_key(name) else {
            return;
        };
        self.restore_metadata_for_key(&key, source, delta_depth);
    }

    fn restore_metadata_for_key(&mut self, key: &str, source: AssetSource, delta_depth: u8) {
        if self.asset_sources.get(key).copied() != Some(source) {
            self.record_asset_source(key.to_owned(), source);
        }
        if delta_depth > 0 && self.delta_depths.get(key).copied() != Some(delta_depth) {
            self.record_delta_depth(key.to_owned(), delta_depth);
        }
    }

    fn record_fallback(&mut self, message: String) {
        if self.fallbacks.len() >= MAX_FALLBACK_MESSAGES {
            return;
        }
        if !self.fallbacks.iter().any(|existing| existing == &message) {
            self.fallbacks.push(message);
        }
    }

    fn record_missing(&mut self, name: &str) {
        if self.missing.contains(name) {
            return;
        }
        if self.missing.len() >= MAX_METADATA_CACHE_ENTRIES {
            let mut evicted = 0;
            while evicted < METADATA_CACHE_EVICT_COUNT {
                let Some(oldest) = self.missing_order.pop_front() else {
                    break;
                };
                if self.missing.remove(&oldest) {
                    evicted += 1;
                }
            }
        }
        let owned = name.to_owned();
        self.missing.insert(owned.clone());
        self.missing_order.push_back(owned);
    }

    fn record_texture_size(&mut self, name: &str, size: (u32, u32)) {
        if let Some(existing) = self.texture_sizes.get_mut(name) {
            *existing = size;
            return;
        }
        if self.texture_sizes.len() >= MAX_METADATA_CACHE_ENTRIES {
            let mut evicted = 0;
            while evicted < METADATA_CACHE_EVICT_COUNT {
                let Some(oldest) = self.texture_sizes_order.pop_front() else {
                    break;
                };
                if self.texture_sizes.remove(&oldest).is_some() {
                    evicted += 1;
                }
            }
        }
        let owned = name.to_owned();
        self.texture_sizes.insert(owned.clone(), size);
        self.texture_sizes_order.push_back(owned);
    }

    fn record_asset_source(&mut self, key: String, source: AssetSource) {
        if let Some(existing) = self.asset_sources.get_mut(&key) {
            *existing = source;
            return;
        }
        evict_metadata_preserving_cached(
            &mut self.asset_sources,
            &mut self.asset_sources_order,
            &self.cache,
        );
        self.asset_sources_order.push_back(key.clone());
        self.asset_sources.insert(key, source);
    }

    fn record_delta_depth(&mut self, key: String, depth: u8) {
        if let Some(existing) = self.delta_depths.get_mut(&key) {
            *existing = depth;
            return;
        }
        evict_metadata_preserving_cached(
            &mut self.delta_depths,
            &mut self.delta_depths_order,
            &self.cache,
        );
        self.delta_depths_order.push_back(key.clone());
        self.delta_depths.insert(key, depth);
    }

    fn evict_alpha_bounds_quarter(&mut self) {
        let mut evicted = 0;
        while evicted < METADATA_CACHE_EVICT_COUNT {
            let Some((name, key, seq)) = self.alpha_bounds_order.pop_front() else {
                break;
            };
            let mut remove_bucket = false;
            if let Some(regions) = self.alpha_bounds_cache.get_mut(&name) {
                if regions
                    .get(&key)
                    .is_some_and(|&(_, live_seq)| live_seq == seq)
                {
                    regions.remove(&key);
                    self.alpha_bounds_entries = self.alpha_bounds_entries.saturating_sub(1);
                    evicted += 1;
                    remove_bucket = regions.is_empty();
                }
            }
            if remove_bucket {
                self.alpha_bounds_cache.remove(&name);
            }
        }
    }

    fn evict_cache(&mut self, keep: Option<&str>) {
        while self.cache.bytes() > self.cache_byte_limit {
            let Some(name) = self.cache.pop_lru(keep) else {
                break;
            };
            if let Some(removed) = self.alpha_bounds_cache.remove(&name) {
                self.alpha_bounds_entries = self.alpha_bounds_entries.saturating_sub(removed.len());
            }
        }
    }

    /// tex_size callback for [`crate::picture::Screen::quads`](crate::picture::Screen).
    ///
    /// Probes container or `WOLFDLT1` headers without decoding pixels into
    /// [`Self::cache`], falling back to [`Self::load_for_atlas`] only for exotic
    /// formats whose headers cannot be probed directly.
    pub fn texture_size(&mut self, name: &str) -> Option<(u32, u32)> {
        if name.is_empty() {
            return None;
        }
        // Built-in system graphics are never files; answering here avoids the
        // directory walk below on every draw.
        if crate::sysgraphic::parse(name).is_some() {
            return None;
        }
        if let Some(&size) = self.texture_sizes.get(name) {
            return Some(size);
        }
        if let Some(image) = self.cache.get(name) {
            let size = image.size();
            self.record_texture_size(name, size);
            return Some(size);
        }
        if self.missing.contains(name) {
            return None;
        }
        let Ok((bytes, alias, _source)) = self.read_bytes(name) else {
            self.record_missing(name);
            return None;
        };
        if let Some(alias) = &alias {
            self.record_fallback(format!("asset fallback: {name} -> {alias}"));
        }
        if bytes.starts_with(DELTA_MAGIC) {
            return match parse_delta(name, &bytes) {
                Ok(Some(delta)) => {
                    let size = (delta.canvas_w, delta.canvas_h);
                    self.record_texture_size(name, size);
                    Some(size)
                }
                _ => {
                    self.record_missing(name);
                    None
                }
            };
        }
        if let Some(size) = probe_image_dimensions(&bytes) {
            self.record_texture_size(name, size);
            return Some(size);
        }
        match self.load_for_atlas(name) {
            Ok(image) => {
                let size = image.size();
                self.record_texture_size(name, size);
                Some(size)
            }
            Err(_) => {
                self.record_missing(name);
                None
            }
        }
    }
}

fn evict_metadata_preserving_cached<V>(
    map: &mut HashMap<String, V>,
    order: &mut VecDeque<String>,
    cache: &ImageLruCache,
) {
    if map.len() < MAX_METADATA_CACHE_ENTRIES {
        return;
    }
    // Keys still resident in `cache` keep their metadata even if every queued
    // candidate is resident; non-resident entries are evicted first and stale
    // queue nodes are dropped without re-queueing, so queue and map stay 1:1.
    let cached_keys = cache.normalized_keys();
    let queued = order.len();
    let mut scanned = 0;
    let mut evicted = 0;
    while evicted < METADATA_CACHE_EVICT_COUNT && scanned < queued {
        let Some(oldest) = order.pop_front() else {
            break;
        };
        scanned += 1;
        if !map.contains_key(&oldest) {
            continue;
        }
        if cached_keys.contains(&oldest) || cache.is_delta_base_normalized(&oldest) {
            order.push_back(oldest);
            continue;
        }
        map.remove(&oldest);
        evicted += 1;
    }
}

fn delta_base_key(name: &str) -> Option<String> {
    normalize(name).map(|value| value.to_ascii_lowercase())
}

/// Normalises a WOLF asset name, rejecting anything that could escape the data root.
///
/// Returns None for an empty name, an absolute path, or a name containing ".." - the
/// game never stores those, so treating them as invalid is free fidelity plus free safety.
fn normalize(name: &str) -> Option<String> {
    let trimmed = name.trim().replace('\\', "/");
    let trimmed = trimmed.trim_start_matches("./").trim_start_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains(':') {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for segment in trimmed.split('/') {
        match segment {
            "" | "." => continue,
            ".." => return None,
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

fn snapshot_top_entries(path: &Path) -> Option<HashSet<String>> {
    let read_dir = std::fs::read_dir(path).ok()?;
    let mut entries = HashSet::new();
    for entry in read_dir {
        let entry = entry.ok()?;
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if Path::new(&lower).extension().is_some() {
            if let Some(stem) = Path::new(&lower).file_stem().and_then(|s| s.to_str()) {
                entries.insert(stem.to_owned());
            }
        }
        entries.insert(lower);
    }
    Some(entries)
}

/// Reads a regular file from disk while enforcing `max_bytes` against both its
/// reported metadata length and the actual byte stream read.
fn read_file_bounded(path: &Path, requested: &str, max_bytes: u64) -> Result<Vec<u8>, AssetError> {
    let file = std::fs::File::open(path).map_err(|source| AssetError::Io {
        name: requested.to_owned(),
        source,
    })?;
    let metadata = file.metadata().map_err(|source| AssetError::Io {
        name: requested.to_owned(),
        source,
    })?;
    if !metadata.is_file() {
        return Err(AssetError::Io {
            name: requested.to_owned(),
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "asset path is not a regular file",
            ),
        });
    }
    if metadata.len() > max_bytes {
        return Err(AssetError::Io {
            name: requested.to_owned(),
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("asset exceeds {max_bytes} bytes"),
            ),
        });
    }
    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|source| AssetError::Io {
            name: requested.to_owned(),
            source,
        })?;
    if bytes.len() as u64 > max_bytes {
        return Err(AssetError::Io {
            name: requested.to_owned(),
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("asset exceeds {max_bytes} bytes"),
            ),
        });
    }
    Ok(bytes)
}

fn resolve_in_entry(entry: &RootEntry, relative: &str) -> Option<PathBuf> {
    if let Some(canonical_root) = entry.canonical.as_deref() {
        resolve_in_canonical(&entry.path, canonical_root, relative)
    } else {
        resolve_in(&entry.path, relative)
    }
}

/// Resolves one already-normalised name under a single root, applying the same
/// extension probe and case-insensitive walk the public lookup uses.
///
/// Canonicalises the root and resolved path so symlinks cannot escape `root`, and
/// returns the canonical path to avoid re-resolving on open.
fn resolve_in(root: &Path, relative: &str) -> Option<PathBuf> {
    let canonical_root = std::fs::canonicalize(root).ok()?;
    resolve_in_canonical(root, &canonical_root, relative)
}

fn resolve_in_canonical(root: &Path, canonical_root: &Path, relative: &str) -> Option<PathBuf> {
    let direct = root.join(relative);
    if direct.is_file() {
        return contained_file(canonical_root, &direct);
    }
    // Case-insensitive walk, one path segment at a time. The last segment also
    // probes the codec extensions case-insensitively, so a bare stem still resolves
    // on a case-sensitive filesystem when the file on disk is `kagura/BG.PNG`.
    let segments: Vec<&str> = relative.split('/').collect();
    let (last, directories) = segments.split_last()?;
    let mut current = canonical_root.to_path_buf();
    for segment in directories {
        current = find_entry(&current, segment, false)?;
        let canonical_dir = std::fs::canonicalize(&current).ok()?;
        if !canonical_dir.starts_with(canonical_root) {
            return None;
        }
        current = canonical_dir;
    }
    let found = find_entry(&current, last, true)?;
    contained_file(canonical_root, &found)
}

fn contained_file(canonical_root: &Path, candidate: &Path) -> Option<PathBuf> {
    if !candidate.is_file() {
        return None;
    }
    let canonical_candidate = std::fs::canonicalize(candidate).ok()?;
    canonical_candidate
        .starts_with(canonical_root)
        .then_some(canonical_candidate)
}

/// Finds one entry of `dir` whose name equals `segment` case-insensitively.
///
/// With `probe_extension`, a segment that carries no extension also matches
/// `segment.<ext>` for each extension in [`PROBE_EXTENSIONS`], in that order, and
/// the comparison is case-insensitive on both the stem and the extension.
fn find_entry(dir: &Path, segment: &str, probe_extension: bool) -> Option<PathBuf> {
    let entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .collect();
    let find = |wanted: &str| {
        entries
            .iter()
            .find(|candidate| {
                candidate
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.eq_ignore_ascii_case(wanted))
            })
            .cloned()
    };
    if let Some(exact) = find(segment) {
        if !probe_extension || exact.is_file() {
            return Some(exact);
        }
    }
    if !probe_extension || Path::new(segment).extension().is_some() {
        return None;
    }
    PROBE_EXTENSIONS
        .iter()
        .find_map(|extension| find(&format!("{segment}.{extension}")))
}

/// Maps the author's misspelt `Picture/word_effectNN.png` to the real
/// `hword/word_effectNN.png` (docs/HSCENE.md 4.6, docs/UNVERIFIED.md).
///
/// Deliberately narrow: only a `Picture/` directory and a `word_effect` filename.
/// Any other missing asset is left to fail as before.
fn word_effect_alias(name: &str) -> Option<String> {
    let relative = normalize(name)?;
    let (directory, file) = relative.rsplit_once('/')?;
    if !directory.eq_ignore_ascii_case("Picture") {
        return None;
    }
    if !file.to_ascii_lowercase().starts_with("word_effect") {
        return None;
    }
    Some(format!("hword/{file}"))
}

struct DeltaHeader<'a> {
    mode: u8,
    canvas_w: u32,
    canvas_h: u32,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    base_path: &'a str,
    payload: &'a [u8],
}

fn delta_error(name: &str, detail: impl Into<String>) -> AssetError {
    AssetError::Delta {
        name: name.to_owned(),
        detail: detail.into(),
    }
}

#[derive(Debug)]
enum BoundedDecodeError {
    Decode(image::ImageError),
    BadSize {
        width: u32,
        height: u32,
    },
    SizeMismatch {
        width: u32,
        height: u32,
        expected_width: u32,
        expected_height: u32,
    },
}

/// Reads image dimensions from container headers without allocating or decoding pixels.
fn probe_image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DIMENSION);
    limits.max_image_height = Some(MAX_DIMENSION);
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    reader.limits(limits);
    let (width, height) = reader.into_dimensions().ok()?;
    let pixel_count = u64::from(width).checked_mul(u64::from(height))?;
    if width == 0
        || height == 0
        || width > MAX_DIMENSION
        || height > MAX_DIMENSION
        || pixel_count > MAX_DECODE_PIXELS
    {
        return None;
    }
    Some((width, height))
}

/// Validates container header dimensions against `max_dim`, pixel cap, and optional
/// `expected_size` before allocating the full decode buffer.
fn decode_image_bounded(
    bytes: &[u8],
    max_dim: u32,
    expected_size: Option<(u32, u32)>,
) -> Result<ImageData, BoundedDecodeError> {
    use image::ImageDecoder;

    let mut limits = image::Limits::default();
    limits.max_image_width = Some(max_dim);
    limits.max_image_height = Some(max_dim);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);

    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|err| BoundedDecodeError::Decode(image::ImageError::IoError(err)))?;
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder().map_err(BoundedDecodeError::Decode)?;
    let (width, height) = decoder.dimensions();

    let pixel_count = u64::from(width).checked_mul(u64::from(height));
    if width == 0
        || height == 0
        || width > max_dim
        || height > max_dim
        || pixel_count.is_none_or(|pixels| pixels > MAX_DECODE_PIXELS)
    {
        return Err(BoundedDecodeError::BadSize { width, height });
    }
    if let Some((expected_width, expected_height)) = expected_size {
        if width != expected_width || height != expected_height {
            return Err(BoundedDecodeError::SizeMismatch {
                width,
                height,
                expected_width,
                expected_height,
            });
        }
    }

    // Reserve output buffer bytes before decoding (mirrors ImageReader::decode).
    limits
        .reserve(decoder.total_bytes())
        .map_err(BoundedDecodeError::Decode)?;
    decoder
        .set_limits(limits)
        .map_err(BoundedDecodeError::Decode)?;
    let decoded = image::DynamicImage::from_decoder(decoder).map_err(BoundedDecodeError::Decode)?;
    let (decoded_w, decoded_h) = (decoded.width(), decoded.height());
    if decoded_w != width || decoded_h != height {
        return Err(BoundedDecodeError::BadSize {
            width: decoded_w,
            height: decoded_h,
        });
    }
    let rgba = decoded.into_rgba8().into_raw();
    ImageData::new(decoded_w, decoded_h, rgba).ok_or(BoundedDecodeError::BadSize {
        width: decoded_w,
        height: decoded_h,
    })
}

/// Parses a `WOLFDLT1` body, returning `None` for an ordinary image.
///
/// Every field is validated before any pixel buffer is allocated or any base is
/// loaded. The returned slices borrow the caller's bytes for the duration of
/// reconstruction.
fn parse_delta<'a>(name: &str, bytes: &'a [u8]) -> Result<Option<DeltaHeader<'a>>, AssetError> {
    if !bytes.starts_with(DELTA_MAGIC) {
        return Ok(None);
    }
    if bytes.len() < DELTA_HEADER_LEN {
        return Err(delta_error(name, "truncated header"));
    }
    let mode = bytes[8];
    let flags = bytes[9];
    if flags != 0 {
        return Err(delta_error(
            name,
            format!("unsupported flags 0x{flags:02X}"),
        ));
    }
    let read_u16 =
        |offset: usize| u32::from(u16::from_le_bytes([bytes[offset], bytes[offset + 1]]));
    let canvas_w = read_u16(10);
    let canvas_h = read_u16(12);
    let x = read_u16(14);
    let y = read_u16(16);
    let w = read_u16(18);
    let h = read_u16(20);
    let base_len = usize::from(u16::from_le_bytes([bytes[22], bytes[23]]));

    if canvas_w == 0 || canvas_h == 0 {
        return Err(delta_error(name, "canvas dimensions are zero"));
    }
    if canvas_w > MAX_DIMENSION || canvas_h > MAX_DIMENSION {
        return Err(delta_error(name, "canvas dimensions exceed MAX_DIMENSION"));
    }
    if u64::from(canvas_w) * u64::from(canvas_h) > MAX_DELTA_PIXELS {
        return Err(delta_error(
            name,
            format!("canvas exceeds MAX_DELTA_PIXELS ({MAX_DELTA_PIXELS})"),
        ));
    }
    if w == 0 || h == 0 {
        return Err(delta_error(name, "patch dimensions are zero"));
    }
    if x.checked_add(w).is_none_or(|end| end > canvas_w)
        || y.checked_add(h).is_none_or(|end| end > canvas_h)
    {
        return Err(delta_error(name, "patch rectangle is outside the canvas"));
    }
    if base_len > MAX_DELTA_BASE_PATH {
        return Err(delta_error(
            name,
            format!("base path is longer than {MAX_DELTA_BASE_PATH} bytes"),
        ));
    }
    let payload_start = DELTA_HEADER_LEN
        .checked_add(base_len)
        .filter(|&end| end <= bytes.len())
        .ok_or_else(|| delta_error(name, "base path is truncated"))?;
    let base_path = std::str::from_utf8(&bytes[DELTA_HEADER_LEN..payload_start])
        .map_err(|_| delta_error(name, "base path is not UTF-8"))?;
    match mode {
        DELTA_MODE_RECT_PATCH | DELTA_MODE_MASKED_PATCH => {
            if !valid_delta_base_path(base_path) {
                return Err(delta_error(name, "base path is not a safe relative path"));
            }
        }
        DELTA_MODE_SPARSE_CROP => {
            if !base_path.is_empty() {
                return Err(delta_error(name, "sparse crop must not carry a base path"));
            }
        }
        _ => return Err(delta_error(name, format!("unsupported mode {mode}"))),
    }
    let payload = &bytes[payload_start..];
    if payload.is_empty() {
        return Err(delta_error(name, "empty WebP payload"));
    }
    Ok(Some(DeltaHeader {
        mode,
        canvas_w,
        canvas_h,
        x,
        y,
        w,
        h,
        base_path,
        payload,
    }))
}

fn valid_delta_base_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= MAX_DELTA_BASE_PATH
        && !path.starts_with('/')
        && !path.contains('\\')
        && !path.contains(':')
        && !path.contains('\0')
        && path
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

/// Copies a patch rectangle into a tightly packed RGBA canvas.
///
/// The header parser has already checked the rectangle against the canvas; the
/// length checks here are defensive so a future caller cannot index out of bounds.
fn blit_rect(dst: &mut [u8], dst_w: u32, src: &[u8], x: u32, y: u32, w: u32, h: u32) -> bool {
    let Ok(dst_stride) = usize::try_from(dst_w) else {
        return false;
    };
    let Ok(width) = usize::try_from(w) else {
        return false;
    };
    let Some(row_bytes) = width.checked_mul(4) else {
        return false;
    };
    let Ok(rows) = usize::try_from(h) else {
        return false;
    };
    let Ok(x_pixels) = usize::try_from(x) else {
        return false;
    };
    let Some(x_offset) = x_pixels.checked_mul(4) else {
        return false;
    };
    let Ok(y_offset) = usize::try_from(y) else {
        return false;
    };
    let Some(dst_stride) = dst_stride.checked_mul(4) else {
        return false;
    };
    let Some(row_end) = x_offset.checked_add(row_bytes) else {
        return false;
    };
    if row_end > dst_stride {
        return false;
    }
    let Some(end_row) = rows.checked_add(y_offset) else {
        return false;
    };
    let Some(src_len) = row_bytes.checked_mul(rows) else {
        return false;
    };
    let Some(dst_len) = dst_stride.checked_mul(end_row) else {
        return false;
    };
    if src.len() < src_len || dst.len() < dst_len {
        return false;
    }
    for row in 0..rows {
        let src_start = row * row_bytes;
        let Some(dst_start) = (y_offset + row)
            .checked_mul(dst_stride)
            .and_then(|offset| offset.checked_add(x_offset))
        else {
            return false;
        };
        dst[dst_start..dst_start + row_bytes]
            .copy_from_slice(&src[src_start..src_start + row_bytes]);
    }
    true
}

/// Applies a Mode 3 mask: `255` replaces a pixel, `0` leaves the base untouched.
fn blit_masked_rect(
    name: &str,
    dst: &mut [u8],
    dst_w: u32,
    src: &[u8],
    rect: [u32; 4],
) -> Result<(), AssetError> {
    let [x, y, w, h] = rect;
    let dst_stride = usize::try_from(dst_w)
        .ok()
        .and_then(|width| width.checked_mul(4))
        .ok_or_else(|| delta_error(name, "masked patch destination stride overflows usize"))?;
    let width =
        usize::try_from(w).map_err(|_| delta_error(name, "masked patch width overflows usize"))?;
    let row_bytes = width
        .checked_mul(4)
        .ok_or_else(|| delta_error(name, "masked patch row length overflows usize"))?;
    let rows =
        usize::try_from(h).map_err(|_| delta_error(name, "masked patch height overflows usize"))?;
    let x_offset = usize::try_from(x)
        .ok()
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| delta_error(name, "masked patch x offset overflows usize"))?;
    let y_offset = usize::try_from(y)
        .map_err(|_| delta_error(name, "masked patch y offset overflows usize"))?;
    if x_offset
        .checked_add(row_bytes)
        .is_none_or(|end| end > dst_stride)
    {
        return Err(delta_error(
            name,
            "masked patch rectangle crosses the canvas stride",
        ));
    }
    let end_row = rows
        .checked_add(y_offset)
        .ok_or_else(|| delta_error(name, "masked patch y range overflows usize"))?;
    let src_len = row_bytes
        .checked_mul(rows)
        .ok_or_else(|| delta_error(name, "masked patch source length overflows usize"))?;
    let dst_len = dst_stride
        .checked_mul(end_row)
        .ok_or_else(|| delta_error(name, "masked patch destination length overflows usize"))?;
    if src.len() < src_len || dst.len() < dst_len {
        return Err(delta_error(
            name,
            "masked patch buffers disagree with their dimensions",
        ));
    }

    for row in 0..rows {
        let src_start = row * row_bytes;
        let dst_start = (y_offset + row) * dst_stride + x_offset;
        let src_row = &src[src_start..src_start + row_bytes];
        let dst_row = &mut dst[dst_start..dst_start + row_bytes];

        let mut run_start: Option<usize> = None;
        for (column, pixel) in src_row.chunks_exact(4).enumerate() {
            let alpha = pixel[3];
            match alpha {
                255 => {
                    if run_start.is_none() {
                        run_start = Some(column * 4);
                    }
                }
                0 => {
                    if let Some(start) = run_start.take() {
                        let end = column * 4;
                        dst_row[start..end].copy_from_slice(&src_row[start..end]);
                    }
                }
                _ => {
                    return Err(delta_error(
                        name,
                        format!(
                            "masked patch alpha must be 0 or 255, got {alpha} at canvas \
                             ({}, {})",
                            x as usize + column,
                            y as usize + row
                        ),
                    ));
                }
            }
        }
        if let Some(start) = run_start {
            dst_row[start..row_bytes].copy_from_slice(&src_row[start..row_bytes]);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_cleans_up_separators() {
        assert_eq!(
            normalize("SystemGraphic/TitleGraphic.jpg").as_deref(),
            Some("SystemGraphic/TitleGraphic.jpg")
        );
        assert_eq!(
            normalize("./Kagura/bg.png").as_deref(),
            Some("Kagura/bg.png")
        );
        assert_eq!(
            normalize("/Kagura/bg.png").as_deref(),
            Some("Kagura/bg.png")
        );
        assert_eq!(
            normalize("Kagura//bg.png").as_deref(),
            Some("Kagura/bg.png")
        );
    }

    #[test]
    fn normalize_rejects_escapes_and_empties() {
        assert!(normalize("").is_none());
        assert!(normalize("   ").is_none());
        assert!(normalize("../secret.png").is_none());
        assert!(normalize("Kagura/../../secret.png").is_none());
        assert!(normalize("C:/Windows/system32/x.png").is_none());
    }

    #[test]
    fn blit_rect_rejects_cross_row_and_overflowing_offsets() {
        let mut dst = vec![0u8; 3 * 2 * 4];
        let src = vec![1u8; 3 * 2 * 4];
        assert!(
            !blit_rect(&mut dst, 3, &src, 1, 0, 3, 1),
            "a row may not cross the destination stride"
        );
        assert!(
            !blit_rect(&mut dst, 3, &src, 0, 1, 3, 2),
            "the final row must stay inside the destination"
        );
        assert!(
            !blit_rect(&mut dst, 3, &src, 0, u32::MAX, 1, 1),
            "an overflowing y offset must be rejected"
        );
    }

    #[test]
    fn image_data_validates_length() {
        assert!(ImageData::new(2, 2, vec![0; 16]).is_some());
        assert!(ImageData::new(2, 2, vec![0; 15]).is_none());
        let image = ImageData::new(2, 1, vec![1, 2, 3, 4, 5, 6, 7, 8]).expect("image");
        assert_eq!(image.stride(), 8);
        assert_eq!(image.pixel(0, 0), Some([1, 2, 3, 4]));
        assert_eq!(image.pixel(1, 0), Some([5, 6, 7, 8]));
        assert_eq!(image.pixel(2, 0), None);
    }

    #[test]
    fn crop_copies_a_rectangle_and_rejects_out_of_bounds() {
        let image = ImageData::new(3, 2, (0u8..24).collect()).expect("image");
        let cell = image.crop([1, 0, 2, 2]).expect("2x2 cell");
        assert_eq!(cell.size(), (2, 2));
        assert_eq!(cell.pixel(0, 0), Some([4, 5, 6, 7]));
        assert_eq!(cell.pixel(1, 0), Some([8, 9, 10, 11]));
        assert_eq!(cell.pixel(0, 1), Some([16, 17, 18, 19]));
        assert!(
            image.crop([2, 0, 2, 2]).is_none(),
            "two columns do not fit after x=2"
        );
        assert!(
            image.crop([0, 1, 3, 2]).is_none(),
            "two rows do not fit after y=1"
        );
        assert!(
            image.crop([0, 0, 0, 1]).is_none(),
            "a zero-width cell is not an image"
        );
    }

    #[test]
    fn missing_asset_is_an_error_not_a_panic() {
        let mut assets = Assets::new("no-such-root");
        assert!(matches!(
            assets.load("SystemGraphic/TitleGraphic.jpg"),
            Err(AssetError::NotFound { .. })
        ));
        assert_eq!(assets.texture_size("SystemGraphic/TitleGraphic.jpg"), None);
        assert!(assets.is_empty());
    }

    /// Builds a throwaway directory tree under the crate's target dir.
    ///
    /// Deliberately NOT %TEMP%: on this machine a bash-spawned child gets
    /// PermissionDenied when it creates files there, which has already cost two
    /// debugging sessions. target/ is always writable by the build that runs the test.
    fn scratch_dir(tag: &str) -> PathBuf {
        let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        path.pop(); // crates/
        path.pop(); // workspace root
        path.push("target");
        path.push("test-scratch");
        path.push(format!("assets-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("scratch dir");
        path
    }

    #[test]
    fn resolves_case_insensitively_and_without_extension() {
        let root = scratch_dir("resolve");
        std::fs::create_dir_all(root.join("systemgraphic")).expect("dir");
        // 1x1 PNG, the smallest legal file the decoder accepts.
        const PNG: [u8; 67] = [
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        std::fs::write(root.join("systemgraphic").join("titlegraphic.png"), PNG).expect("write");

        let mut assets = Assets::new(&root);
        // Mixed case on the directory, bare stem on the file: both quirks at once.
        let image = assets
            .load("SystemGraphic/TitleGraphic")
            .expect("resolved case-insensitively with a probed extension");
        assert_eq!(image.size(), (1, 1));
        assert_eq!(image.rgba.len(), 4);
        assert_eq!(assets.len(), 1);
        assert!(assets.cached("SystemGraphic/TitleGraphic").is_some());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_last_segment_probe_matches_extensions_case_insensitively() {
        let root = scratch_dir("probe-case");
        std::fs::create_dir_all(root.join("kagura")).expect("dir");
        std::fs::write(root.join("kagura").join("BG.PNG"), [0u8; 1]).expect("write");
        // The walk must match without the filesystem's own case folding: both the
        // requested stem and the extension on disk differ in case.
        assert_eq!(
            find_entry(&root.join("kagura"), "bg", true),
            Some(root.join("kagura").join("BG.PNG"))
        );
        assert!(
            find_entry(&root.join("kagura"), "bg", false).is_none(),
            "a directory segment must not guess extensions"
        );
        // With several decodable files the probe order follows PROBE_EXTENSIONS.
        std::fs::write(root.join("kagura").join("twin.jpg"), [0u8; 1]).expect("write");
        std::fs::write(root.join("kagura").join("twin.PNG"), [0u8; 1]).expect("write");
        assert_eq!(
            find_entry(&root.join("kagura"), "Twin", true)
                .and_then(|path| path.file_name().map(|name| name.to_owned())),
            Some(std::ffi::OsString::from("twin.PNG"))
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn word_effect_alias_is_narrowly_scoped() {
        assert_eq!(
            word_effect_alias("Picture/word_effect30.png").as_deref(),
            Some("hword/word_effect30.png")
        );
        // Case on the directory is tolerated (the data tree is case-insensitive).
        assert_eq!(
            word_effect_alias("picture/word_effect30.png").as_deref(),
            Some("hword/word_effect30.png")
        );
        // Anything that is not the misspelt Picture/word_effect* path is untouched.
        assert_eq!(word_effect_alias("hword/word_effect30.png"), None);
        assert_eq!(word_effect_alias("Picture/other.png"), None);
        // A bare stem is still a word_effect name; the loader probes extensions later.
        assert_eq!(
            word_effect_alias("Picture/word_effect").as_deref(),
            Some("hword/word_effect")
        );
        assert_eq!(word_effect_alias("word_effect30.png"), None);
    }

    #[test]
    fn picture_word_effect_falls_back_to_hword_with_a_diagnostic() {
        let root = scratch_dir("word-effect-fallback");
        std::fs::create_dir_all(root.join("hword")).expect("dir");
        // 1x1 PNG, the smallest legal file the decoder accepts.
        const PNG: [u8; 67] = [
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        std::fs::write(root.join("hword").join("word_effect30.png"), PNG).expect("write");

        let mut assets = Assets::new(&root);
        // The misspelt Picture/ path is absent, but the hword/ target exists: it resolves.
        assets
            .load("Picture/word_effect30.png")
            .expect("fallback resolves the real hword asset");
        assert_eq!(
            assets.take_fallbacks(),
            vec![
                "asset fallback: Picture/word_effect30.png -> hword/word_effect30.png".to_string()
            ]
        );
        // Taking the messages clears them: a second frame does not repeat the diagnostic.
        assert!(assets.take_fallbacks().is_empty());

        // A different missing asset is still a hard error, not silently aliased.
        assert!(matches!(
            assets.load("Picture/definitely_missing.png"),
            Err(AssetError::NotFound { .. })
        ));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn decoded_image_cache_evicts_least_recently_used() {
        let root = scratch_dir("lru");
        std::fs::create_dir_all(root.join("Picture")).expect("dir");
        image::save_buffer(
            root.join("Picture").join("a.png"),
            &[1u8, 2, 3, 255],
            1,
            1,
            image::ColorType::Rgba8,
        )
        .expect("a png");
        image::save_buffer(
            root.join("Picture").join("b.png"),
            &[4u8, 5, 6, 255],
            1,
            1,
            image::ColorType::Rgba8,
        )
        .expect("b png");

        let mut assets = Assets::new(&root);
        assets.cache_byte_limit = 4;
        assets.load("Picture/a.png").expect("first image");
        assert_eq!((assets.len(), assets.cache_bytes()), (1, 4));

        assets.load("Picture/b.png").expect("second image");
        assert_eq!((assets.len(), assets.cache_bytes()), (1, 4));
        assert!(assets.cached("Picture/a.png").is_none());
        assert!(assets.cached("Picture/b.png").is_some());

        assets.load("Picture/a.png").expect("reload first image");
        assert_eq!((assets.len(), assets.cache_bytes()), (1, 4));
        assert!(assets.cached("Picture/a.png").is_some());
        assert!(assets.cached("Picture/b.png").is_none());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_mod_overlay_wins_over_the_base_asset() {
        let base = scratch_dir("overlay-base");
        let overlay = scratch_dir("overlay-mod");
        std::fs::create_dir_all(base.join("Picture")).expect("base dir");
        std::fs::create_dir_all(overlay.join("Picture")).expect("overlay dir");
        // Base is 1x1 opaque black; the overlay is 2x1 with two distinct colours.
        let base_px = [0u8, 0, 0, 255];
        image::save_buffer(
            base.join("Picture").join("status01.png"),
            &base_px,
            1,
            1,
            image::ColorType::Rgba8,
        )
        .expect("base png");
        let overlay_px = [1u8, 2, 3, 255, 4, 5, 6, 255];
        image::save_buffer(
            overlay.join("Picture").join("status01.png"),
            &overlay_px,
            2,
            1,
            image::ColorType::Rgba8,
        )
        .expect("overlay png");

        let mut plain = Assets::new(&base);
        assert_eq!(
            plain
                .load("Picture/status01.png")
                .expect("base asset")
                .size(),
            (1, 1)
        );

        let mut layered = Assets::with_overlays(&base, vec![overlay.clone()]);
        let image = layered.load("Picture/status01.png").expect("overlay asset");
        assert_eq!(image.size(), (2, 1));
        assert_eq!(image.pixel(0, 0), Some([1, 2, 3, 255]));
        assert_eq!(image.pixel(1, 0), Some([4, 5, 6, 255]));
        assert_eq!(layered.overlays(), std::slice::from_ref(&overlay));

        let _ = std::fs::remove_dir_all(&base);
        let _ = std::fs::remove_dir_all(&overlay);
    }

    fn png_crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    fn push_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut body = Vec::with_capacity(4 + data.len());
        body.extend_from_slice(chunk_type);
        body.extend_from_slice(data);
        out.extend_from_slice(&body);
        out.extend_from_slice(&png_crc32(&body).to_be_bytes());
    }

    fn minimal_png_header_with(width: u32, height: u32, bit_depth: u8, color_type: u8) -> Vec<u8> {
        let mut out = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[bit_depth, color_type, 0, 0, 0]);
        push_png_chunk(&mut out, b"IHDR", &ihdr);
        // Include a tiny zlib-terminated IDAT so `read_info()` accepts headers when limits pass.
        push_png_chunk(
            &mut out,
            b"IDAT",
            &[0x78, 0x9C, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01],
        );
        push_png_chunk(&mut out, b"IEND", &[]);
        out
    }

    #[test]
    fn decode_image_bounded_rejects_oversized_png_header_without_allocating() {
        let header = minimal_png_header_with(MAX_DIMENSION + 1, MAX_DIMENSION + 1, 8, 6);
        assert!(matches!(
            decode_image_bounded(&header, MAX_DIMENSION, None),
            Err(BoundedDecodeError::Decode(image::ImageError::Limits(_)))
        ));

        let root = scratch_dir("oversized-png-header");
        std::fs::create_dir_all(root.join("Picture")).expect("dir");
        std::fs::write(root.join("Picture/huge.png"), &header).expect("write");
        let mut assets = Assets::new(&root);
        assert!(assets.load("Picture/huge.png").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn decode_image_bounded_and_delta_reject_mismatched_patch_size_before_decoding() {
        // 16384x2049 8-bit grayscale passes max_dim and decoder max_alloc (~32 MiB), so the
        // pre-decode pixel cap (> 33,554,432 pixels) must reject it before allocating RGBA8.
        let big_gray_png = minimal_png_header_with(MAX_DIMENSION, 2049, 8, 0);
        assert!(matches!(
            decode_image_bounded(&big_gray_png, MAX_DIMENSION, Some((1, 1))),
            Err(BoundedDecodeError::BadSize {
                width: MAX_DIMENSION,
                height: 2049,
            })
        ));

        const PNG_1X1: [u8; 67] = [
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        assert!(matches!(
            decode_image_bounded(&PNG_1X1, MAX_DIMENSION, Some((2, 2))),
            Err(BoundedDecodeError::SizeMismatch {
                width: 1,
                height: 1,
                expected_width: 2,
                expected_height: 2,
            })
        ));

        let root = scratch_dir("mismatched-delta");
        std::fs::create_dir_all(root.join("Picture")).expect("dir");
        let mut delta = Vec::with_capacity(DELTA_HEADER_LEN + PNG_1X1.len());
        delta.extend_from_slice(DELTA_MAGIC);
        delta.push(DELTA_MODE_SPARSE_CROP);
        delta.push(0);
        for val in [4u16, 4u16, 0u16, 0u16, 2u16, 2u16, 0u16] {
            delta.extend_from_slice(&val.to_le_bytes());
        }
        delta.extend_from_slice(&PNG_1X1);
        std::fs::write(root.join("Picture/bad_delta.png"), &delta).expect("write");

        let mut assets = Assets::new(&root);
        assert!(matches!(
            assets.load("Picture/bad_delta.png"),
            Err(AssetError::Delta { .. })
        ));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn metadata_and_missing_caches_stay_capped_and_clear_completely() {
        let mut assets = Assets::new("no-such-root");
        for index in 0..(MAX_METADATA_CACHE_ENTRIES + 16) {
            let name = format!("Picture/missing_{index}.png");
            assert_eq!(assets.texture_size(&name), None);
            assert!(assets.missing.len() <= MAX_METADATA_CACHE_ENTRIES);

            let _ = assets.alpha_bounds_in(&name, [0, 0, 1, 1], 1);
            assert!(assets.alpha_bounds_entries <= MAX_METADATA_CACHE_ENTRIES);

            assets.record_asset_source(format!("src_{index}"), AssetSource::External);
            assert!(assets.asset_sources.len() <= MAX_METADATA_CACHE_ENTRIES);

            assets.record_delta_depth(format!("dlt_{index}"), 1);
            assert!(assets.delta_depths.len() <= MAX_METADATA_CACHE_ENTRIES);
        }

        let expected_remaining = MAX_METADATA_CACHE_ENTRIES - METADATA_CACHE_EVICT_COUNT + 16;
        assert_eq!(assets.missing.len(), expected_remaining);
        assert_eq!(assets.alpha_bounds_entries, expected_remaining);
        assert_eq!(assets.asset_sources.len(), expected_remaining);
        assert_eq!(assets.delta_depths.len(), expected_remaining);

        // Oldest 25% must be evicted while the newest ~75% stay warm.
        assert!(!assets.missing.contains("Picture/missing_0.png"));
        assert!(!assets.missing.contains(&format!(
            "Picture/missing_{}.png",
            METADATA_CACHE_EVICT_COUNT - 1
        )));
        assert!(assets
            .missing
            .contains(&format!("Picture/missing_{METADATA_CACHE_EVICT_COUNT}.png")));
        assert!(assets.missing.contains(&format!(
            "Picture/missing_{}.png",
            MAX_METADATA_CACHE_ENTRIES + 15
        )));

        assert!(!assets
            .alpha_bounds_cache
            .contains_key("Picture/missing_0.png"));
        assert!(assets
            .alpha_bounds_cache
            .contains_key(&format!("Picture/missing_{METADATA_CACHE_EVICT_COUNT}.png")));

        assert!(!assets.asset_sources.contains_key("src_0"));
        assert!(assets
            .asset_sources
            .contains_key(&format!("src_{METADATA_CACHE_EVICT_COUNT}")));
        assert!(!assets.delta_depths.contains_key("dlt_0"));
        assert!(assets
            .delta_depths
            .contains_key(&format!("dlt_{METADATA_CACHE_EVICT_COUNT}")));

        assets.clear();
        assert!(assets.missing.is_empty());
        assert!(assets.missing_order.is_empty());
        assert!(assets.alpha_bounds_cache.is_empty());
        assert!(assets.alpha_bounds_order.is_empty());
        assert_eq!(assets.alpha_bounds_entries, 0);
        assert!(assets.asset_sources.is_empty());
        assert!(assets.asset_sources_order.is_empty());
        assert!(assets.delta_depths.is_empty());
        assert!(assets.delta_depths_order.is_empty());
    }

    #[test]
    fn lru_cache_evicts_in_touch_order_and_keeps_oversized_latest() {
        let root = scratch_dir("lru-order");
        std::fs::create_dir_all(root.join("Picture")).expect("dir");
        for (name, rgb) in [
            ("a.png", [1u8, 0, 0, 255]),
            ("b.png", [0u8, 2, 0, 255]),
            ("c.png", [0u8, 0, 3, 255]),
            ("d.png", [4u8, 4, 4, 255]),
        ] {
            image::save_buffer(
                root.join("Picture").join(name),
                &rgb,
                1,
                1,
                image::ColorType::Rgba8,
            )
            .expect("write 1x1 png");
        }

        let mut assets = Assets::new(&root);
        assets.set_cache_byte_limit(12); // Fits 3 images (4 bytes each).
        assets.load("Picture/a.png").expect("load a");
        assets.load("Picture/b.png").expect("load b");
        assets.load("Picture/c.png").expect("load c");
        // Touch `a` via cache hit so LRU order becomes: b (oldest) -> c -> a (newest).
        assets.load("Picture/a.png").expect("touch a");
        // Invalid names still fail normalization instead of slipping past the fast path.
        assert!(matches!(
            assets.load("../escape.png"),
            Err(AssetError::BadName { .. })
        ));

        assets.load("Picture/d.png").expect("load d evicts b");
        assert!(assets.cached("Picture/b.png").is_none());
        assert!(assets.cached("Picture/c.png").is_some());
        assert!(assets.cached("Picture/a.png").is_some());
        assert!(assets.cached("Picture/d.png").is_some());
        assert_eq!(assets.cache_bytes(), 12);

        // Even with a 2-byte budget, the single newly loaded 4-byte image stays cached
        // after all older entries are evicted.
        assets.set_cache_byte_limit(2);
        assert!(assets.is_empty());
        assets
            .load("Picture/a.png")
            .expect("single oversized stays");
        assert_eq!((assets.len(), assets.cache_bytes()), (1, 4));
        assert!(assets.cached("Picture/a.png").is_some());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn delta_cache_hit_touches_base_image_to_keep_it_warm() {
        const PNG_1X1: [u8; 67] = [
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];

        let root = scratch_dir("delta-touch-base");
        std::fs::create_dir_all(root.join("Picture")).expect("dir");
        let pixels_2x2 = [10u8; 16];
        for name in ["base.png", "other1.png", "other2.png"] {
            image::save_buffer(
                root.join("Picture").join(name),
                &pixels_2x2,
                2,
                2,
                image::ColorType::Rgba8,
            )
            .expect("write 2x2 png");
        }
        let base_ref = b"Picture/base.png";
        let mut delta = Vec::with_capacity(DELTA_HEADER_LEN + base_ref.len() + PNG_1X1.len());
        delta.extend_from_slice(DELTA_MAGIC);
        delta.push(DELTA_MODE_RECT_PATCH);
        delta.push(0);
        for val in [2u16, 2u16, 0u16, 0u16, 1u16, 1u16, base_ref.len() as u16] {
            delta.extend_from_slice(&val.to_le_bytes());
        }
        delta.extend_from_slice(base_ref);
        delta.extend_from_slice(&PNG_1X1);
        std::fs::write(root.join("Picture/delta.png"), &delta).expect("write delta");

        let mut assets = Assets::new(&root);
        assets.set_cache_byte_limit(48); // Fits 3 images of 16 bytes each.
        assets.load("Picture/delta.png").expect("load delta");
        assets.load("Picture/other1.png").expect("load other1");
        // Cache hit on delta refreshes both delta and its base ahead of other1.
        assets.load("Picture/delta.png").expect("hit delta");
        assets.load("Picture/other2.png").expect("load other2");

        assert!(
            assets.cached("Picture/other1.png").is_none(),
            "unused image must be evicted before the active delta's base"
        );
        assert!(assets.cached("Picture/base.png").is_some());
        assert!(assets.cached("Picture/delta.png").is_some());
        assert!(assets.cached("Picture/other2.png").is_some());

        assert!(
            !assets.evict_non_base("Picture/base.png"),
            "a cached delta must protect its base from explicit eviction"
        );
        assert!(assets.evict_non_base("Picture/delta.png"));
        assert!(
            assets.evict_non_base("Picture/base.png"),
            "removing the delta must release its base reference"
        );
        assert!(assets.cached("Picture/base.png").is_none());
        assert!(assets.cached("Picture/other2.png").is_some());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn texture_size_uses_metadata_cache_after_eviction() {
        let root = scratch_dir("texture-size-meta");
        std::fs::create_dir_all(root.join("Picture")).expect("picture dir");
        image::save_buffer(
            root.join("Picture/cg.png"),
            &[12u8, 34, 56, 255].repeat(8 * 6),
            8,
            6,
            image::ColorType::Rgba8,
        )
        .expect("write cg");

        let mut assets = Assets::new(&root);
        assets.load("Picture/cg.png").expect("load cg");
        assert_eq!(assets.texture_size("Picture/cg.png"), Some((8, 6)));
        assert!(assets.evict_non_base("Picture/cg.png"));
        assert_eq!(assets.cache_bytes(), 0);

        // Removing the backing file guarantees a re-decode would fail.
        std::fs::remove_file(root.join("Picture/cg.png")).expect("remove cg");
        assert_eq!(assets.texture_size("Picture/cg.png"), Some((8, 6)));
        assert_eq!(assets.cache_bytes(), 0);

        assets.clear();
        assert_eq!(assets.texture_size("Picture/cg.png"), None);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn blit_masked_rect_batches_opaque_runs_and_rejects_invalid_alpha() {
        // 5x2 canvas initialized with distinguishable base pixels.
        let mut dst = Vec::with_capacity(5 * 2 * 4);
        for index in 0u8..10 {
            dst.extend_from_slice(&[index, index + 10, index + 20, 255]);
        }
        let original = dst.clone();

        // 4x2 masked patch at (x=1, y=0):
        // row 0: [0, 255, 255, 0] (interior contiguous run)
        // row 1: [255, 0, 255, 255] (leading single pixel + trailing run to row end)
        let mut src: Vec<u8> = vec![
            100, 1, 2, 0, 101, 1, 2, 255, 102, 1, 2, 255, 103, 1, 2, 0, // row 0
            104, 3, 4, 255, 105, 3, 4, 0, 106, 3, 4, 255, 107, 3, 4, 255, // row 1
        ];
        blit_masked_rect("masked.png", &mut dst, 5, &src, [1, 0, 4, 2]).expect("valid mask");

        fn pixel(buf: &[u8], px: usize, py: usize) -> &[u8] {
            let off = (py * 5 + px) * 4;
            &buf[off..off + 4]
        }
        // Untouched column x=0 and alpha==0 patch positions stay equal to base.
        assert_eq!(pixel(&dst, 0, 0), pixel(&original, 0, 0));
        assert_eq!(pixel(&dst, 1, 0), pixel(&original, 1, 0));
        assert_eq!(pixel(&dst, 4, 0), pixel(&original, 4, 0));
        assert_eq!(pixel(&dst, 0, 1), pixel(&original, 0, 1));
        assert_eq!(pixel(&dst, 2, 1), pixel(&original, 2, 1));
        // Opaque patch runs replace destination pixels.
        assert_eq!(pixel(&dst, 2, 0), &[101, 1, 2, 255]);
        assert_eq!(pixel(&dst, 3, 0), &[102, 1, 2, 255]);
        assert_eq!(pixel(&dst, 1, 1), &[104, 3, 4, 255]);
        assert_eq!(pixel(&dst, 3, 1), &[106, 3, 4, 255]);
        assert_eq!(pixel(&dst, 4, 1), &[107, 3, 4, 255]);

        // Semi-transparent pixel at patch (col=2, row=1) -> canvas (3, 1) must fail.
        src[(4 + 2) * 4 + 3] = 127;
        let err = blit_masked_rect("masked.png", &mut dst, 5, &src, [1, 0, 4, 2])
            .expect_err("invalid mask alpha must fail");
        assert!(
            matches!(
                &err,
                AssetError::Delta { detail, .. }
                    if detail.contains("127") && detail.contains("(3, 1)")
            ),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn media_pack_top_entries_snapshot_handles_bare_stems_and_refreshes_on_clear() {
        let root = scratch_dir("pack-snapshot");
        let pack_src = root.join("pack-src.png");
        image::save_buffer(
            &pack_src,
            &[10u8, 20, 30, 255],
            1,
            1,
            image::ColorType::Rgba8,
        )
        .expect("pack src");
        let mut writer = wolf_format::media_pack::MediaPackWriter::new();
        writer
            .add_file("Picture/item.png", &pack_src)
            .expect("add packed item");
        writer.write(root.join("media.pak")).expect("write pack");
        let _ = std::fs::remove_file(&pack_src);
        // Loose top-level file with uppercase name and extension to verify bare-stem snapshot.
        image::save_buffer(
            root.join("LooseRoot.PNG"),
            &[99u8, 88, 77, 255],
            1,
            1,
            image::ColorType::Rgba8,
        )
        .expect("loose root png");

        let mut assets = Assets::new(&root);
        assert!(assets.media_pack().is_some());
        assert!(
            !assets.root_entry.might_contain("Picture/item.png"),
            "absent Picture/ dir should fast-skip loose probing in media.pak mode"
        );
        assert!(
            assets.root_entry.might_contain("looseroot"),
            "bare stem of top-level loose file must remain discoverable"
        );
        assert_eq!(
            assets
                .load("Picture/item.png")
                .expect("packed image")
                .pixel(0, 0),
            Some([10, 20, 30, 255])
        );
        assert_eq!(
            assets
                .load("looseroot")
                .expect("loose bare stem")
                .pixel(0, 0),
            Some([99, 88, 77, 255])
        );

        // Adding a loose override later is picked up once `clear()` refreshes snapshots.
        std::fs::create_dir_all(root.join("Picture")).expect("loose Picture dir");
        image::save_buffer(
            root.join("Picture/item.png"),
            &[200u8, 210, 220, 255],
            1,
            1,
            image::ColorType::Rgba8,
        )
        .expect("loose override");
        assets.clear();
        assert!(assets.root_entry.might_contain("Picture/item.png"));
        assert_eq!(
            assets
                .load("Picture/item.png")
                .expect("loose override after clear")
                .pixel(0, 0),
            Some([200, 210, 220, 255])
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    fn build_media_delta_fixture(tag: &str) -> (PathBuf, PathBuf) {
        let root = scratch_dir(tag);
        let inputs = scratch_dir(&format!("{tag}-inputs"));
        let base_png = inputs.join("base.png");
        image::save_buffer(
            &base_png,
            &[10u8, 20, 30, 255].repeat(4),
            2,
            2,
            image::ColorType::Rgba8,
        )
        .expect("write base png");

        let patch1_png = inputs.join("patch1.png");
        image::save_buffer(
            &patch1_png,
            &[200u8, 100, 50, 255],
            1,
            1,
            image::ColorType::Rgba8,
        )
        .expect("write patch1 png");
        let patch2_png = inputs.join("patch2.png");
        image::save_buffer(
            &patch2_png,
            &[77u8, 88, 99, 255],
            1,
            1,
            image::ColorType::Rgba8,
        )
        .expect("write patch2 png");

        let make_delta = |base_ref: &[u8], patch_png: &Path, x: u16, y: u16| {
            let payload = std::fs::read(patch_png).expect("read patch png");
            let mut delta = Vec::with_capacity(DELTA_HEADER_LEN + base_ref.len() + payload.len());
            delta.extend_from_slice(DELTA_MAGIC);
            delta.push(DELTA_MODE_RECT_PATCH);
            delta.push(0);
            for val in [2u16, 2u16, x, y, 1u16, 1u16, base_ref.len() as u16] {
                delta.extend_from_slice(&val.to_le_bytes());
            }
            delta.extend_from_slice(base_ref);
            delta.extend_from_slice(&payload);
            delta
        };
        let d1_path = inputs.join("d1.bin");
        std::fs::write(&d1_path, make_delta(b"Picture/base.png", &patch1_png, 1, 0))
            .expect("write d1");
        let d2_path = inputs.join("d2.bin");
        std::fs::write(&d2_path, make_delta(b"Picture/d1.png", &patch2_png, 0, 1))
            .expect("write d2");

        let mut writer = wolf_format::media_pack::MediaPackWriter::new();
        writer
            .add_file("Picture/base.png", &base_png)
            .expect("pack base");
        writer
            .add_file("Picture/d1.png", &d1_path)
            .expect("pack d1");
        writer
            .add_file("Picture/d2.png", &d2_path)
            .expect("pack d2");
        writer
            .write(root.join("media.pak"))
            .expect("write media.pak");
        (root, inputs)
    }

    #[test]
    fn media_pack_delta_base_source_survives_metadata_fifo_churn() {
        let (root, inputs) = build_media_delta_fixture("delta-source-fifo");
        let mut assets = Assets::new(&root);
        assert_eq!(
            assets
                .load("Picture/base.png")
                .expect("load packed base")
                .pixel(0, 0),
            Some([10, 20, 30, 255])
        );
        assert_eq!(
            assets.asset_sources.get("picture/base.png").copied(),
            Some(AssetSource::MediaPack)
        );

        for index in 0..(MAX_METADATA_CACHE_ENTRIES * 2) {
            assets.record_asset_source(format!("picture/churn_{index}.png"), AssetSource::External);
            assets.record_delta_depth(format!("picture/churn_{index}.png"), 3);
        }

        assert!(
            assets.cached("Picture/base.png").is_some(),
            "base must stay resident in the decoded image cache"
        );
        assert_eq!(
            assets.asset_sources.get("picture/base.png").copied(),
            Some(AssetSource::MediaPack),
            "resident base must not lose its source record to FIFO eviction"
        );
        assert!(assets.asset_sources.len() <= MAX_METADATA_CACHE_ENTRIES);
        assert!(assets.delta_depths.len() <= MAX_METADATA_CACHE_ENTRIES);
        assert_eq!(assets.asset_sources_order.len(), assets.asset_sources.len());
        assert_eq!(assets.delta_depths_order.len(), assets.delta_depths.len());

        let d1 = assets
            .load("Picture/d1.png")
            .expect("media.pak delta must pass source validation after churn");
        assert_eq!(d1.pixel(1, 0), Some([200, 100, 50, 255]));
        assert_eq!(d1.pixel(0, 0), Some([10, 20, 30, 255]));
        assert_eq!(
            assets.asset_sources.get("picture/d1.png").copied(),
            Some(AssetSource::MediaPack)
        );
        assert_eq!(assets.delta_depths.get("picture/d1.png").copied(), Some(1));

        let d2 = assets
            .load("Picture/d2.png")
            .expect("nested media.pak delta must also compose");
        assert_eq!(d2.pixel(0, 1), Some([77, 88, 99, 255]));
        assert_eq!(d2.pixel(1, 0), Some([200, 100, 50, 255]));
        assert_eq!(assets.delta_depths.get("picture/d2.png").copied(), Some(2));

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&inputs);
    }

    #[test]
    fn cache_hit_restores_missing_source_and_delta_depth_metadata() {
        let (root, inputs) = build_media_delta_fixture("delta-cache-hit-metadata");
        let mut assets = Assets::new(&root);
        assets
            .load("Picture/d1.png")
            .expect("prime d1 and base into cache");
        assert!(assets.cached("Picture/d1.png").is_some());
        assert!(assets.cached("Picture/base.png").is_some());

        assets.asset_sources.remove("picture/d1.png");
        assets.delta_depths.remove("picture/d1.png");
        assets
            .load("Picture/d1.png")
            .expect("top-level cache hit on d1");
        assert_eq!(
            assets.asset_sources.get("picture/d1.png").copied(),
            Some(AssetSource::MediaPack)
        );
        assert_eq!(assets.delta_depths.get("picture/d1.png").copied(), Some(1));

        assets.asset_sources.remove("picture/d1.png");
        assets.delta_depths.remove("picture/d1.png");
        let d2 = assets
            .load("Picture/d2.png")
            .expect("d2 composes over cached d1 after metadata loss");
        assert_eq!(d2.pixel(1, 0), Some([200, 100, 50, 255]));
        assert_eq!(d2.pixel(0, 1), Some([77, 88, 99, 255]));
        assert_eq!(d2.pixel(0, 0), Some([10, 20, 30, 255]));
        assert_eq!(
            assets.asset_sources.get("picture/d1.png").copied(),
            Some(AssetSource::MediaPack)
        );
        assert_eq!(assets.delta_depths.get("picture/d1.png").copied(), Some(1));
        assert_eq!(assets.delta_depths.get("picture/d2.png").copied(), Some(2));

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&inputs);
    }

    #[test]
    fn metadata_for_evicted_cache_keys_is_reclaimed_first() {
        let mut assets = Assets::new("no-such-root");
        assets.record_asset_source("picture/hot.png".to_owned(), AssetSource::MediaPack);
        assets.cache.insert(
            "Picture/Hot.png".to_owned(),
            Arc::new(ImageData::new(1, 1, vec![0; 4]).expect("1x1 rgba")),
            None,
            AssetSource::MediaPack,
            0,
        );
        for index in 0..(MAX_METADATA_CACHE_ENTRIES * 2) {
            assets.record_asset_source(format!("src_{index}"), AssetSource::External);
        }
        assert_eq!(
            assets.asset_sources.get("picture/hot.png").copied(),
            Some(AssetSource::MediaPack),
            "mixed-case raw cache key still protects its normalized source entry"
        );
        assert!(assets.asset_sources.len() <= MAX_METADATA_CACHE_ENTRIES);

        assets.cache.remove("Picture/Hot.png");
        for index in 0..(MAX_METADATA_CACHE_ENTRIES * 2) {
            assets.record_asset_source(format!("after_{index}"), AssetSource::External);
        }
        assert!(!assets.asset_sources.contains_key("picture/hot.png"));
        assert!(assets.asset_sources.len() <= MAX_METADATA_CACHE_ENTRIES);
        assert_eq!(assets.asset_sources_order.len(), assets.asset_sources.len());
    }

    #[test]
    fn delta_base_protection_normalizes_mixed_case_and_backslashes() {
        const PNG_1X1: [u8; 67] = [
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];

        let root = scratch_dir("delta-base-norm");
        std::fs::create_dir_all(root.join("chara")).expect("chara dir");
        image::save_buffer(
            root.join("chara/base.png"),
            &[20u8, 40, 60, 255].repeat(4),
            2,
            2,
            image::ColorType::Rgba8,
        )
        .expect("write base");

        let make_delta = |base_ref: &[u8]| {
            let mut delta = Vec::with_capacity(DELTA_HEADER_LEN + base_ref.len() + PNG_1X1.len());
            delta.extend_from_slice(DELTA_MAGIC);
            delta.push(DELTA_MODE_RECT_PATCH);
            delta.push(0);
            for val in [2u16, 2u16, 0u16, 0u16, 1u16, 1u16, base_ref.len() as u16] {
                delta.extend_from_slice(&val.to_le_bytes());
            }
            delta.extend_from_slice(base_ref);
            delta.extend_from_slice(&PNG_1X1);
            delta
        };
        std::fs::write(
            root.join("chara/delta_lower_ref.png"),
            make_delta(b"chara/base.png"),
        )
        .expect("write delta_lower_ref");
        std::fs::write(
            root.join("chara/delta_mixed_ref.png"),
            make_delta(b"Chara/Base.PNG"),
        )
        .expect("write delta_mixed_ref");

        // Case 1: base loaded with mixed case and backslash, delta references lowercase forward slash.
        let mut assets = Assets::new(&root);
        assets
            .load(r"Chara\Base.PNG")
            .expect("load base with backslash and mixed case");
        assets
            .load("Chara/delta_lower_ref.png")
            .expect("load delta reusing normalized cached base");
        assert_eq!(
            assets.len(),
            2,
            "delta base lookup must reuse existing mixed-case cache entry"
        );
        assert!(
            !assets.evict_non_base(r"Chara\Base.PNG"),
            "mixed-case backslash base must not be evicted while delta is cached"
        );
        assert!(
            !assets.evict_non_base("chara/base.png"),
            "lowercase alias must also be recognized as an active delta base"
        );
        assert!(assets.cached(r"Chara\Base.PNG").is_some());

        assert!(assets.evict_non_base("Chara/delta_lower_ref.png"));
        assert!(
            assets.evict_non_base(r"Chara\Base.PNG"),
            "once delta is evicted, its base reference must be released"
        );
        assert!(assets.cached(r"Chara\Base.PNG").is_none());

        // Case 2: delta references mixed-case base path; verify protection and touch across spellings.
        assets.clear();
        assets
            .load("chara/delta_mixed_ref.png")
            .expect("load delta with mixed-case base path");
        assert!(assets.cached("Chara/Base.PNG").is_some());
        assert!(!assets.evict_non_base("Chara/Base.PNG"));
        assert!(!assets.evict_non_base("chara/base.png"));
        assert!(!assets.evict_non_base(r"CHARA\base.PNG"));
        // Cache hit on delta must resolve the normalized base key back to the cached slot.
        assets
            .load("chara/delta_mixed_ref.png")
            .expect("cache hit touches mixed-case base");
        assert!(assets.evict_non_base("chara/delta_mixed_ref.png"));
        assert!(assets.evict_non_base("Chara/Base.PNG"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn lru_byte_limit_evicts_non_base_before_older_base_and_falls_back_when_all_bases() {
        const PNG_1X1: [u8; 67] = [
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];

        let root = scratch_dir("lru-base-priority");
        std::fs::create_dir_all(root.join("Picture")).expect("picture dir");
        for (name, px) in [
            ("base.png", [10u8, 20, 30, 255]),
            ("normal1.png", [40u8, 50, 60, 255]),
            ("normal2.png", [70u8, 80, 90, 255]),
        ] {
            image::save_buffer(
                root.join("Picture").join(name),
                &px.repeat(4),
                2,
                2,
                image::ColorType::Rgba8,
            )
            .expect("write 2x2 png");
        }
        let make_delta = |base_ref: &[u8]| {
            let mut delta = Vec::with_capacity(DELTA_HEADER_LEN + base_ref.len() + PNG_1X1.len());
            delta.extend_from_slice(DELTA_MAGIC);
            delta.push(DELTA_MODE_RECT_PATCH);
            delta.push(0);
            for val in [2u16, 2u16, 0u16, 0u16, 1u16, 1u16, base_ref.len() as u16] {
                delta.extend_from_slice(&val.to_le_bytes());
            }
            delta.extend_from_slice(base_ref);
            delta.extend_from_slice(&PNG_1X1);
            delta
        };
        std::fs::write(root.join("Picture/d1.png"), make_delta(b"Picture/base.png"))
            .expect("write d1");
        std::fs::write(root.join("Picture/d2.png"), make_delta(b"Picture/d1.png"))
            .expect("write d2");

        // Part 1: When byte budget is exceeded, evict newer ordinary frames before older delta bases.
        let mut assets = Assets::new(&root);
        assets.set_cache_byte_limit(64); // 4 images x 16 bytes
        assets
            .load("Picture/d2.png")
            .expect("load chain base -> d1 -> d2");
        assets.load("Picture/normal1.png").expect("load normal1");
        // Order (oldest -> newest): base (base), d1 (base), d2 (non-base), normal1 (non-base).
        assets.load("Picture/normal2.png").expect("load normal2");
        assert!(
            assets.cached("Picture/base.png").is_some(),
            "older delta base must survive while non-base entries exist"
        );
        assert!(
            assets.cached("Picture/d1.png").is_some(),
            "intermediate delta base must survive while non-base entries exist"
        );
        assert!(
            assets.cached("Picture/d2.png").is_none(),
            "oldest non-base entry must be evicted first"
        );
        assert!(assets.cached("Picture/normal1.png").is_some());
        assert!(assets.cached("Picture/normal2.png").is_some());
        assert_eq!(assets.cache_bytes(), 64);

        // Part 2: When every evictable entry is a delta base, pass 2 falls back to evicting
        // the oldest non-kept base without looping or stalling.
        assets.clear();
        assets.set_cache_byte_limit(32); // 2 images x 16 bytes
        assets
            .load("Picture/d2.png")
            .expect("chain exceeds 32-byte cap and must fall back to evicting oldest base");
        assert!(
            assets.cached("Picture/base.png").is_none(),
            "oldest base must be evicted via fallback pass"
        );
        assert!(assets.cached("Picture/d1.png").is_some());
        assert!(assets.cached("Picture/d2.png").is_some());
        assert_eq!(assets.cache_bytes(), 32);

        // Extreme cap (16 bytes): only the kept newly loaded entry remains; both older bases evict.
        assets.clear();
        assets.set_cache_byte_limit(16);
        assets
            .load("Picture/d2.png")
            .expect("chain exceeds 16-byte cap and must evict both older bases");
        assert!(assets.cached("Picture/base.png").is_none());
        assert!(assets.cached("Picture/d1.png").is_none());
        assert!(assets.cached("Picture/d2.png").is_some());
        assert_eq!(assets.cache_bytes(), 16);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn fallbacks_list_is_hard_capped_at_256() {
        let mut assets = Assets::new("no-such-root");
        for index in 0..400 {
            assets.record_fallback(format!("asset fallback: Picture/word_effect{index}.png"));
        }
        assert_eq!(assets.fallbacks.len(), MAX_FALLBACK_MESSAGES);
        let drained = assets.take_fallbacks();
        assert_eq!(drained.len(), MAX_FALLBACK_MESSAGES);
        assert!(assets.take_fallbacks().is_empty());

        assets.record_fallback("asset fallback: after_drain".to_owned());
        assert_eq!(assets.take_fallbacks().len(), 1);
    }

    #[test]
    fn set_cache_byte_limit_evicts_immediately_and_preserves_profile_constants() {
        assert_eq!(DEFAULT_CACHE_BYTES, 256 * 1024 * 1024);
        assert_eq!(MOBILE_LOW_MEMORY_CACHE_BYTES, 32 * 1024 * 1024);

        let root = scratch_dir("cache-limit-evict");
        std::fs::create_dir_all(root.join("Picture")).expect("dir");
        for (name, fill) in [("a.png", 1u8), ("b.png", 2), ("c.png", 3)] {
            image::save_buffer(
                root.join("Picture").join(name),
                &[fill; 16],
                2,
                2,
                image::ColorType::Rgba8,
            )
            .expect("write png");
        }

        let mut assets = Assets::new(&root);
        assert_eq!(assets.cache_byte_limit(), DEFAULT_CACHE_BYTES);
        assets.load("Picture/a.png").expect("load a");
        assets.load("Picture/b.png").expect("load b");
        assets.load("Picture/c.png").expect("load c");
        assert_eq!(assets.cache_bytes(), 48);

        assets.set_cache_byte_limit(32);
        assert_eq!(assets.cache_byte_limit(), 32);
        assert_eq!(assets.cache_bytes(), 32);
        assert!(assets.cached("Picture/a.png").is_none());
        assert!(assets.cached("Picture/b.png").is_some());
        assert!(assets.cached("Picture/c.png").is_some());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn delta_depths_eviction_skips_entries_active_in_delta_base_refs() {
        let mut assets = Assets::new("no-such-root");
        let pixel = Arc::new(ImageData::new(1, 1, vec![0; 4]).expect("1x1"));
        // Insert a cached delta referencing `picture/active_base.png` without keeping
        // `picture/active_base.png` itself in `cache.normalized_index`, so only
        // `delta_base_refs` (refcount > 0) marks it active.
        assets.cache.insert(
            "Picture/child_delta.png".to_owned(),
            pixel,
            Some("Picture/active_base.png".to_owned()),
            AssetSource::MediaPack,
            2,
        );
        assert!(assets
            .cache
            .is_delta_base_normalized("picture/active_base.png"));
        assert!(!assets
            .cache
            .normalized_keys()
            .contains("picture/active_base.png"));

        assets.record_delta_depth("picture/active_base.png".to_owned(), 1);
        for index in 0..(MAX_METADATA_CACHE_ENTRIES * 2) {
            assets.record_delta_depth(format!("picture/churn_{index}.png"), 1);
        }
        assert_eq!(
            assets.delta_depths.get("picture/active_base.png").copied(),
            Some(1),
            "active delta_base_refs entry must be skipped during delta_depths eviction"
        );
        assert!(assets.delta_depths.len() <= MAX_METADATA_CACHE_ENTRIES);

        // Once the referencing delta leaves the cache, its base refcount drops to 0
        // and the metadata entry becomes eligible for eviction.
        assert!(assets.cache.remove("Picture/child_delta.png").is_some());
        assert!(!assets
            .cache
            .is_delta_base_normalized("picture/active_base.png"));
        for index in 0..(MAX_METADATA_CACHE_ENTRIES * 2) {
            assets.record_delta_depth(format!("picture/after_{index}.png"), 1);
        }
        assert!(
            !assets.delta_depths.contains_key("picture/active_base.png"),
            "inactive base must be evictable once delta_base_refs drops to 0"
        );
    }

    #[test]
    fn texture_size_reads_header_without_populating_pixel_cache() {
        const WEBP_2X2: &[u8] = &[
            0x52, 0x49, 0x46, 0x46, 0x16, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50, 0x56, 0x50,
            0x38, 0x4C, 0x0A, 0x00, 0x00, 0x00, 0x2F, 0x01, 0x40, 0x00, 0x00, 0x88, 0xFE, 0x47,
            0xFF, 0x03,
        ];
        let root = scratch_dir("texture-size-header");
        std::fs::create_dir_all(root.join("Picture")).expect("picture dir");
        image::save_buffer(
            root.join("Picture/loose.png"),
            &[12u8, 34, 56, 255].repeat(8 * 6),
            8,
            6,
            image::ColorType::Rgba8,
        )
        .expect("write png");
        std::fs::write(root.join("Picture/packed.webp"), WEBP_2X2).expect("write webp");
        let base_ref = b"Picture/loose.png";
        let mut delta = Vec::with_capacity(DELTA_HEADER_LEN + base_ref.len() + WEBP_2X2.len());
        delta.extend_from_slice(DELTA_MAGIC);
        delta.push(DELTA_MODE_RECT_PATCH);
        delta.push(0);
        for val in [16u16, 12u16, 0u16, 0u16, 2u16, 2u16, base_ref.len() as u16] {
            delta.extend_from_slice(&val.to_le_bytes());
        }
        delta.extend_from_slice(base_ref);
        delta.extend_from_slice(WEBP_2X2);
        std::fs::write(root.join("Picture/delta.png"), &delta).expect("write delta");

        let mut assets = Assets::new(&root);
        assert_eq!(assets.texture_size("Picture/loose.png"), Some((8, 6)));
        assert_eq!(assets.texture_size("Picture/packed.webp"), Some((2, 2)));
        assert_eq!(assets.texture_size("Picture/delta.png"), Some((16, 12)));
        assert_eq!(assets.cache_bytes(), 0);
        assert!(assets.is_empty());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn load_for_atlas_evicts_non_base_even_on_cache_hit() {
        let root = scratch_dir("load-for-atlas-hit");
        std::fs::create_dir_all(root.join("Picture")).expect("picture dir");
        image::save_buffer(
            root.join("Picture/cg.png"),
            &[10u8, 20, 30, 255].repeat(4 * 4),
            4,
            4,
            image::ColorType::Rgba8,
        )
        .expect("write cg");

        let mut assets = Assets::new(&root);
        assets.load("Picture/cg.png").expect("warm cache");
        assert_eq!(assets.cache_bytes(), 4 * 4 * 4);

        let hit = assets
            .load_for_atlas("Picture/cg.png")
            .expect("load_for_atlas cache hit");
        assert_eq!(hit.size(), (4, 4));
        assert!(assets.cached("Picture/cg.png").is_none());
        assert_eq!(assets.cache_bytes(), 0);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn alpha_bounds_in_does_not_retain_uncached_image_in_cache() {
        let root = scratch_dir("alpha-bounds-no-leak");
        std::fs::create_dir_all(root.join("Picture")).expect("picture dir");
        let (w, h) = (16u32, 16u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 5..9 {
            for x in 6..10 {
                let off = (y * w + x) as usize * 4;
                rgba[off..off + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        image::save_buffer(
            root.join("Picture/btn.png"),
            &rgba,
            w,
            h,
            image::ColorType::Rgba8,
        )
        .expect("write btn");

        let mut assets = Assets::new(&root);
        assert_eq!(
            assets.alpha_bounds_in("Picture/btn.png", [0, 0, 16, 16], 1),
            Some([6, 5, 4, 4])
        );
        assert_eq!(assets.cache_bytes(), 0);
        assert!(assets.cached("Picture/btn.png").is_none());

        // An already-cached sprite sheet must remain cached when alpha_bounds_in scans a new cell.
        assets.load("Picture/btn.png").expect("cache sheet");
        let cached_bytes = assets.cache_bytes();
        assert_eq!(
            assets.alpha_bounds_in("Picture/btn.png", [4, 4, 8, 8], 1),
            Some([6, 5, 4, 4])
        );
        assert_eq!(assets.cache_bytes(), cached_bytes);
        assert!(assets.cached("Picture/btn.png").is_some());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn delta_transient_ancestors_do_not_bloat_cache_after_leaf_materializes() {
        const PNG_1X1: [u8; 67] = [
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let root = scratch_dir("delta-transient-ancestors");
        std::fs::create_dir_all(root.join("cg")).expect("cg dir");
        image::save_buffer(
            root.join("cg/scene05_root.png"),
            &[10u8, 20, 30, 255].repeat(16 * 16),
            16,
            16,
            image::ColorType::Rgba8,
        )
        .expect("write root");
        let make_delta = |base_ref: &[u8], x: u16, y: u16| {
            let mut delta = Vec::with_capacity(DELTA_HEADER_LEN + base_ref.len() + PNG_1X1.len());
            delta.extend_from_slice(DELTA_MAGIC);
            delta.push(DELTA_MODE_RECT_PATCH);
            delta.push(0);
            for val in [16u16, 16u16, x, y, 1u16, 1u16, base_ref.len() as u16] {
                delta.extend_from_slice(&val.to_le_bytes());
            }
            delta.extend_from_slice(base_ref);
            delta.extend_from_slice(&PNG_1X1);
            delta
        };
        std::fs::write(
            root.join("cg/scene02_mid1.png"),
            make_delta(b"cg/scene05_root.png", 1, 0),
        )
        .expect("write mid1");
        std::fs::write(
            root.join("cg/scene02_mid2.png"),
            make_delta(b"cg/scene02_mid1.png", 2, 0),
        )
        .expect("write mid2");
        std::fs::write(
            root.join("cg/scene01_full.png"),
            make_delta(b"cg/scene02_mid2.png", 3, 0),
        )
        .expect("write full");
        std::fs::write(
            root.join("cg/scene01_sheet.png"),
            make_delta(b"cg/scene02_mid2.png", 4, 0),
        )
        .expect("write sheet");
        std::fs::write(
            root.join("cg/scene01_depth4.png"),
            make_delta(b"cg/scene01_sheet.png", 5, 0),
        )
        .expect("write depth4");

        let mut assets = Assets::new(&root);
        let full = assets
            .load_for_atlas("cg/scene01_full.png")
            .expect("depth-3 full atlas load");
        assert_eq!(full.size(), (16, 16));
        assert_eq!(full.pixel(0, 0), Some([10, 20, 30, 255]));
        assert_eq!(assets.cache_bytes(), 0);
        assert!(assets.is_empty());

        let sheet = assets
            .load_for_atlas_region("cg/scene01_sheet.png")
            .expect("depth-3 sprite sheet load");
        assert_eq!(sheet.size(), (16, 16));
        assert_eq!(assets.len(), 1);
        assert_eq!(assets.cache_bytes(), 16 * 16 * 4);
        assert!(assets.cached("cg/scene01_sheet.png").is_some());
        assert!(assets.cached("cg/scene02_mid2.png").is_none());
        assert!(assets.cached("cg/scene02_mid1.png").is_none());
        assert!(assets.cached("cg/scene05_root.png").is_none());

        // Depth-4 deltas are still rejected even when ancestors were decoded transiently.
        assert!(matches!(
            assets.load_for_atlas("cg/scene01_depth4.png"),
            Err(AssetError::Delta { .. })
        ));
        assert!(matches!(
            assets.load_for_atlas_region("cg/scene01_depth4.png"),
            Err(AssetError::Delta { .. })
        ));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn read_file_bounded_allows_normal_and_rejects_oversized_or_non_regular() {
        let root = scratch_dir("read-file-bounded");
        let dir = root.join("Picture");
        std::fs::create_dir_all(&dir).expect("picture dir");
        let file_path = dir.join("sample.bin");
        let payload = b"bounded-asset-payload";
        std::fs::write(&file_path, payload).expect("write sample");

        // End-to-end read through Assets::read_raw succeeds for normal files.
        let assets = Assets::new(&root);
        assert_eq!(
            assets.read_raw("Picture/sample.bin").expect("read_raw"),
            payload
        );

        // Exact byte limit is allowed.
        assert_eq!(
            read_file_bounded(&file_path, "Picture/sample.bin", payload.len() as u64)
                .expect("exact limit"),
            payload
        );

        // One byte over the limit is rejected with InvalidData.
        let err = read_file_bounded(&file_path, "Picture/sample.bin", payload.len() as u64 - 1)
            .expect_err("oversized must fail");
        match err {
            AssetError::Io { source, .. } => {
                assert_eq!(source.kind(), std::io::ErrorKind::InvalidData);
            }
            other => panic!("expected AssetError::Io, got {other:?}"),
        }

        // Non-regular file (directory) is rejected: Unix opens it and trips
        // `!metadata.is_file()` (InvalidInput); Windows denies opening a
        // directory handle directly (PermissionDenied).
        let err = read_file_bounded(&dir, "Picture", MAX_ASSET_BYTES)
            .expect_err("directory must be rejected");
        match err {
            AssetError::Io { source, .. } => {
                assert!(
                    source.kind() == std::io::ErrorKind::InvalidInput
                        || (cfg!(windows) && source.kind() == std::io::ErrorKind::PermissionDenied),
                    "unexpected error kind for directory: {:?}",
                    source.kind()
                );
            }
            other => panic!("expected AssetError::Io, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&root);
    }
}
