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

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::patch::PatchSet;
use wolf_format::media_pack::{MediaPack, MediaPackError};

/// Extensions probed when an asset name carries none, in the order WOLF tries them.
pub const PROBE_EXTENSIONS: [&str; 5] = ["png", "jpg", "bmp", "jpeg", "webp"];

/// Refuse absurd dimensions early: a corrupt header must not ask for a 4 GiB buffer.
pub const MAX_DIMENSION: u32 = 16_384;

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

/// Maximum entry count for negative and metadata caches (`missing`,
/// `alpha_bounds_cache`, `delta_depths`, and `asset_sources`).
const MAX_METADATA_CACHE_ENTRIES: usize = 2_048;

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
type AlphaBoundsCache = HashMap<String, HashMap<AlphaBoundsKey, Option<[u32; 4]>>>;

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

/// The asset database: a data-root path plus a decode cache.
///
/// The cache is keyed by the *requested* name rather than the resolved path (the two are
/// usually identical and the requested name is what the interpreter keeps handing us). It
/// stores `Arc<ImageData>` so the renderer can hold a texture reference while the game
/// keeps loading other pictures.
#[derive(Clone, Debug)]
pub struct Assets {
    root: PathBuf,
    /// Optional mod roots, highest priority last (a later overlay wins a name clash).
    /// Empty for a plain data root; see Assets::with_overlays.
    overlays: Vec<PathBuf>,
    /// Optional read-only media pack at `<root>/media.pak`.
    media: Option<Arc<MediaPack>>,
    /// Why an existing pack could not be opened. Kept so a release install with
    /// only media.pak reports corruption instead of pretending the files are
    /// simply absent.
    media_open_error: Option<String>,
    cache: HashMap<String, CachedImage>,
    cache_bytes: usize,
    cache_byte_limit: usize,
    cache_clock: u64,
    /// Names that are not files (built-in `<SHAPE>` system graphics) or whose
    /// resolution failed. The picture layer asks for a size on every draw, and a
    /// repeated miss costs a case-insensitive directory walk each time; remembering
    /// it turns the per-frame probe into a hash lookup (see docs/milestones/M4_PERF.md §6.1).
    missing: HashSet<String>,
    /// Asset names that were resolved through a fallback alias (currently the
    /// `Picture/word_effect* -> hword/` author typo). The game layer drains these into
    /// its diagnostics so a silent path fix stays visible.
    fallbacks: Vec<String>,
    /// Byte-range patches declared by the mod overlays, applied to raw file bytes
    /// before decoding (see [`crate::patch`] and `docs/milestones/M7_PATCH.md`).
    patches: PatchSet,
    /// Memoised alpha bounding boxes: asset name, then `(source rectangle,
    /// threshold)`. The picture hit test asks for the same box every frame and
    /// one 330x576 panel scan walks 190,080 pixels, so the answer is kept until
    /// `clear()` drops the decoded images it was derived from. Two levels rather
    /// than one flat key so a hit borrows the name instead of allocating it.
    alpha_bounds_cache: AlphaBoundsCache,
    /// Total `(region, threshold)` entries across `alpha_bounds_cache`.
    alpha_bounds_entries: usize,
    /// Dependency depth of `WOLFDLT1` bodies, in delta nodes. The map survives
    /// LRU eviction so a cached nested base still enforces `MAX_DELTA_DEPTH`.
    delta_depths: HashMap<String, u8>,
    /// Last source observed for each normalized asset name. Kept across LRU
    /// eviction so a cached delta base still carries its provenance.
    asset_sources: HashMap<String, AssetSource>,
}

#[derive(Clone, Debug)]
struct CachedImage {
    image: Arc<ImageData>,
    last_used: u64,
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
    #[allow(clippy::arc_with_non_send_sync)] // host-bound PackSource, single-threaded Assets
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
        Self {
            root,
            overlays,
            media,
            media_open_error,
            cache: HashMap::new(),
            cache_bytes: 0,
            cache_byte_limit: DEFAULT_CACHE_BYTES,
            cache_clock: 0,
            missing: HashSet::new(),
            fallbacks: Vec::new(),
            patches,
            alpha_bounds_cache: HashMap::new(),
            alpha_bounds_entries: 0,
            delta_depths: HashMap::new(),
            asset_sources: HashMap::new(),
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
        &self.root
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
        self.cache_bytes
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
        self.cache.clear();
        self.cache_bytes = 0;
        self.cache_clock = 0;
        self.missing.clear();
        self.alpha_bounds_cache.clear();
        self.alpha_bounds_entries = 0;
        self.delta_depths.clear();
        self.asset_sources.clear();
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
        if let Some(cached) = self
            .alpha_bounds_cache
            .get(name)
            .and_then(|regions| regions.get(&key))
        {
            return *cached;
        }
        let bounds = self
            .load(name)
            .ok()
            .and_then(|image| image.alpha_bounds_in(region, key.1));
        if self.alpha_bounds_entries >= MAX_METADATA_CACHE_ENTRIES {
            self.alpha_bounds_cache.clear();
            self.alpha_bounds_entries = 0;
        }
        let regions = self.alpha_bounds_cache.entry(name.to_owned()).or_default();
        if regions.insert(key, bounds).is_none() {
            self.alpha_bounds_entries += 1;
        }
        bounds
    }

    /// Returns an already decoded image without touching the disk.
    #[must_use]
    pub fn cached(&self, name: &str) -> Option<Arc<ImageData>> {
        self.cache.get(name).map(|entry| Arc::clone(&entry.image))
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
        for root in self
            .overlays
            .iter()
            .rev()
            .chain(std::iter::once(&self.root))
        {
            if let Some(path) = resolve_in(root, &relative) {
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
                        root: self.root.clone(),
                    });
                };
                let Some((bytes, source)) = self.read_one(&fallback, name)? else {
                    return Err(AssetError::NotFound {
                        name: name.to_owned(),
                        root: self.root.clone(),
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
        for root in self
            .overlays
            .iter()
            .rev()
            .chain(std::iter::once(&self.root))
        {
            if let Some(path) = resolve_in(root, relative) {
                let bytes = std::fs::read(&path).map_err(|source| AssetError::Io {
                    name: requested.to_owned(),
                    source,
                })?;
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
        self.load_inner(name, 1, &mut Vec::new())
    }

    /// Decodes an image, following up to `MAX_DELTA_DEPTH` chained bases.
    ///
    /// `depth` counts delta nodes in the active chain, so a caller-visible delta
    /// starts at depth 1. `chain` holds the canonical names of those delta nodes.
    fn load_inner(
        &mut self,
        name: &str,
        depth: u8,
        chain: &mut Vec<String>,
    ) -> Result<Arc<ImageData>, AssetError> {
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
        if let Some(hit) = self.cached(name) {
            self.touch_cache(name);
            return Ok(hit);
        }
        let (bytes, alias, source) = self.read_bytes(name)?;
        self.record_asset_source(normalized_key.clone(), source);
        if let Some(alias) = &alias {
            if let Some(alias_key) = normalize(alias).map(|value| value.to_ascii_lowercase()) {
                self.record_asset_source(alias_key, source);
            }
            let message = format!("asset fallback: {name} -> {alias}");
            if !self.fallbacks.iter().any(|existing| existing == &message) {
                self.fallbacks.push(message);
            }
        }

        if let Some(delta) = parse_delta(name, &bytes)? {
            if depth > MAX_DELTA_DEPTH {
                return Err(delta_error(
                    name,
                    format!("delta depth {depth} exceeds MAX_DELTA_DEPTH ({MAX_DELTA_DEPTH})"),
                ));
            }
            let mut identity_keys = vec![normalized_key];
            if let Some(alias_key) = alias
                .as_deref()
                .and_then(normalize)
                .map(|value| value.to_ascii_lowercase())
            {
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
            let composed = self.compose_delta(name, depth, &delta, source, chain);
            chain.truncate(chain_len);
            let (composed, delta_depth) = composed?;
            for key in identity_keys {
                self.record_delta_depth(key, delta_depth);
            }
            return Ok(self.cache_decoded(name, composed));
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
        Ok(self.cache_decoded(name, data))
    }

    /// Reconstructs one delta body and validates every dimension before allocating.
    fn compose_delta(
        &mut self,
        name: &str,
        depth: u8,
        delta: &DeltaHeader<'_>,
        delta_source: AssetSource,
        chain: &mut Vec<String>,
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
                let base = self.load_inner(
                    delta.base_path,
                    depth
                        .checked_add(1)
                        .ok_or_else(|| delta_error(name, "delta depth overflow"))?,
                    chain,
                )?;
                let base_key = normalize(delta.base_path)
                    .map(|value| value.to_ascii_lowercase())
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
    fn cache_decoded(&mut self, name: &str, data: ImageData) -> Arc<ImageData> {
        let shared = Arc::new(data);
        let stored_bytes = shared.rgba.len();
        self.cache_clock = self.cache_clock.wrapping_add(1);
        self.cache_bytes = self.cache_bytes.saturating_add(stored_bytes);
        self.cache.insert(
            name.to_owned(),
            CachedImage {
                image: Arc::clone(&shared),
                last_used: self.cache_clock,
            },
        );
        self.evict_cache(Some(name));
        shared
    }

    fn record_asset_source(&mut self, key: String, source: AssetSource) {
        if !self.asset_sources.contains_key(&key)
            && self.asset_sources.len() >= MAX_METADATA_CACHE_ENTRIES
        {
            self.asset_sources.clear();
        }
        self.asset_sources.insert(key, source);
    }

    fn record_delta_depth(&mut self, key: String, depth: u8) {
        if !self.delta_depths.contains_key(&key)
            && self.delta_depths.len() >= MAX_METADATA_CACHE_ENTRIES
        {
            self.delta_depths.clear();
        }
        self.delta_depths.insert(key, depth);
    }

    fn touch_cache(&mut self, name: &str) {
        self.cache_clock = self.cache_clock.wrapping_add(1);
        if let Some(entry) = self.cache.get_mut(name) {
            entry.last_used = self.cache_clock;
        }
    }

    fn evict_cache(&mut self, keep: Option<&str>) {
        while self.cache_bytes > self.cache_byte_limit {
            let victim = self
                .cache
                .iter()
                .filter(|(name, _)| Some(name.as_str()) != keep)
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(name, _)| name.clone());
            let Some(name) = victim else {
                break;
            };
            if let Some(entry) = self.cache.remove(&name) {
                self.cache_bytes = self.cache_bytes.saturating_sub(entry.image.rgba.len());
                if let Some(removed) = self.alpha_bounds_cache.remove(&name) {
                    self.alpha_bounds_entries =
                        self.alpha_bounds_entries.saturating_sub(removed.len());
                }
            }
        }
    }

    /// tex_size callback for [`crate::picture::Screen::quads`](crate::picture::Screen).
    ///
    /// Decodes on demand; a missing asset returns None, which makes the picture layer
    /// skip that slot instead of drawing a garbage-sized quad.
    pub fn texture_size(&mut self, name: &str) -> Option<(u32, u32)> {
        if name.is_empty() {
            return None;
        }
        // Built-in system graphics are never files; answering here avoids the
        // directory walk below on every draw (docs/milestones/M4_PERF.md §6.1).
        if crate::sysgraphic::parse(name).is_some() {
            return None;
        }
        if self.missing.contains(name) {
            return None;
        }
        match self.load(name) {
            Ok(image) => Some(image.size()),
            Err(err) => {
                // Not a warning per call: the picture layer re-asks every frame and the
                // same missing background would bury the log. Remember the miss so the
                // next frame does not repeat the filesystem probe.
                let _ = err;
                if !self.missing.contains(name) && self.missing.len() >= MAX_METADATA_CACHE_ENTRIES
                {
                    self.missing.clear();
                }
                self.missing.insert(name.to_owned());
                None
            }
        }
    }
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

/// Resolves one already-normalised name under a single root, applying the same
/// extension probe and case-insensitive walk the public lookup uses.
///
/// Canonicalises the root and resolved path so symlinks cannot escape `root`, and
/// returns the canonical path to avoid re-resolving on open.
fn resolve_in(root: &Path, relative: &str) -> Option<PathBuf> {
    let canonical_root = std::fs::canonicalize(root).ok()?;
    let direct = root.join(relative);
    if direct.is_file() {
        return contained_file(&canonical_root, &direct);
    }
    // Case-insensitive walk, one path segment at a time. The last segment also
    // probes the codec extensions case-insensitively, so a bare stem still resolves
    // on a case-sensitive filesystem when the file on disk is `kagura/BG.PNG`.
    let segments: Vec<&str> = relative.split('/').collect();
    let (last, directories) = segments.split_last()?;
    let mut current = canonical_root.clone();
    for segment in directories {
        current = find_entry(&current, segment, false)?;
        let canonical_dir = std::fs::canonicalize(&current).ok()?;
        if !canonical_dir.starts_with(&canonical_root) {
            return None;
        }
        current = canonical_dir;
    }
    let found = find_entry(&current, last, true)?;
    contained_file(&canonical_root, &found)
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

/// Validates container header dimensions against `max_dim`, pixel cap, and optional
/// `expected_size` before allocating the full decode buffer.
fn decode_image_bounded(
    bytes: &[u8],
    max_dim: u32,
    expected_size: Option<(u32, u32)>,
) -> Result<ImageData, BoundedDecodeError> {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(max_dim);
    limits.max_image_height = Some(max_dim);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);

    let mut probe = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|err| BoundedDecodeError::Decode(image::ImageError::IoError(err)))?;
    probe.limits(limits.clone());
    let (width, height) = probe
        .into_dimensions()
        .map_err(BoundedDecodeError::Decode)?;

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

    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|err| BoundedDecodeError::Decode(image::ImageError::IoError(err)))?;
    reader.limits(limits);
    let decoded = reader.decode().map_err(BoundedDecodeError::Decode)?;
    let (decoded_w, decoded_h) = (decoded.width(), decoded.height());
    if decoded_w != width || decoded_h != height {
        return Err(BoundedDecodeError::BadSize {
            width: decoded_w,
            height: decoded_h,
        });
    }
    let rgba = decoded.to_rgba8().into_raw();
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
        for column in 0..width {
            let alpha = src[row * row_bytes + column * 4 + 3];
            if alpha != 0 && alpha != 255 {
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

    for row in 0..rows {
        let src_start = row * row_bytes;
        let dst_start = (y_offset + row) * dst_stride + x_offset;
        for column in 0..width {
            let src_pixel = src_start + column * 4;
            if src[src_pixel + 3] == 255 {
                let dst_pixel = dst_start + column * 4;
                dst[dst_pixel..dst_pixel + 4].copy_from_slice(&src[src_pixel..src_pixel + 4]);
            }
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

        assert!(assets.missing.len() <= MAX_METADATA_CACHE_ENTRIES);
        assert!(!assets.missing.is_empty());
        assert!(assets.alpha_bounds_entries <= MAX_METADATA_CACHE_ENTRIES);
        assert!(!assets.alpha_bounds_cache.is_empty());
        assert!(assets.asset_sources.len() <= MAX_METADATA_CACHE_ENTRIES);
        assert!(!assets.asset_sources.is_empty());
        assert!(assets.delta_depths.len() <= MAX_METADATA_CACHE_ENTRIES);
        assert!(!assets.delta_depths.is_empty());

        assets.clear();
        assert!(assets.missing.is_empty());
        assert!(assets.alpha_bounds_cache.is_empty());
        assert_eq!(assets.alpha_bounds_entries, 0);
        assert!(assets.asset_sources.is_empty());
        assert!(assets.delta_depths.is_empty());
    }
}
