//! Godot 4 GDExtension facade for the WOLF runtime.
//!
//! The heavy parts of the original WOLF engine are already implemented and tested in
//! pure Rust (`wolf-format` / `wolf-vm` / `wolf-save` / `wolf-game`). This crate is the
//! thin bridge that lets a Godot scene drive that runtime:
//!
//! * [`WolfGame`] owns one [`Game`] plus the packed [`PagedAtlas`].
//! * Every frame the scene calls [`WolfGame::frame`], then draws the returned sprite
//!   and text quads itself. No wgpu, winit or audio device is compiled into this DLL;
//!   Godot owns the window, the renderer and the mixer.
//! * Atlas pages travel as raw RGBA8 `PackedByteArray`s, only when a page's revision
//!   changed. Text quads carry logical-pixel rectangles and style runs, so the scene
//!   only has to pick a face and draw.
//!
//! Deliberately absent from the P0 surface: font shaping (Godot's `TextParagraph`
//! handles it), audio playback (Godot's own decoders handle ogg/mp3/wav), and the
//! engine-side debug overlays. Those arrive in later migration phases.

use std::collections::hash_map::DefaultHasher;
use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use godot::builtin::VarDictionary;
use godot::classes::{FileAccess, Image, ProjectSettings, RefCounted};
use godot::prelude::*;

#[cfg(any(target_os = "ios", test))]
mod ios_file_picker;
mod localclock;

use wolf_format::media_pack::{MediaPack, PackSource};
use wolf_game::atlas::{sprite_from_with, PagedSpriteQuad, SpriteQuad, TextQuad};
use wolf_game::game::BOOT_MAP;
use wolf_game::message::{self, Run as MessageRun};
use wolf_game::overlay::ScreenOverlay;
use wolf_game::{Game, OverlayLayer, PagedAtlas};
use wolf_vm::{ChoiceReply, SoundAction, SoundChannel, WaitState};

/// Upper bounds for values crossing the GDScript boundary.
const MAX_ASSET_CACHE_BYTES: i64 = 1024 * 1024 * 1024;
#[cfg(any(windows, test))]
const MAX_TITLEBAR_ICON_DIMENSION: i32 = 1024;
#[cfg(any(windows, test))]
const MAX_TITLEBAR_ICON_CACHE_ENTRIES: usize = 16;

#[cfg(any(windows, test))]
struct TitlebarIconCache {
    entries: Vec<(u64, isize)>,
}

#[cfg(any(windows, test))]
impl TitlebarIconCache {
    const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    fn get(&mut self, key: u64) -> Option<isize> {
        let index = self.entries.iter().position(|(k, _)| *k == key)?;
        let entry = self.entries.remove(index);
        let icon = entry.1;
        self.entries.push(entry);
        Some(icon)
    }

    fn insert(&mut self, key: u64, icon: isize) -> Option<isize> {
        if let Some(index) = self.entries.iter().position(|(k, _)| *k == key) {
            let (_, old_icon) = self.entries.remove(index);
            self.entries.push((key, icon));
            return (old_icon != icon).then_some(old_icon);
        }
        let evicted = (self.entries.len() >= MAX_TITLEBAR_ICON_CACHE_ENTRIES)
            .then(|| self.entries.remove(0).1);
        self.entries.push((key, icon));
        evicted
    }
}

fn contains_parent_dir(path: &Path) -> bool {
    path.components()
        .any(|component| matches!(component, Component::ParentDir))
}

/// Validates that `source` and `destination` are non-symlink regular files (or
/// absent for `destination`) whose canonical parent directories share one of
/// `allowed_roots`, then performs an atomic `rename`.
fn replace_file_atomic_in_roots(
    source: &Path,
    destination: &Path,
    allowed_roots: &[PathBuf],
) -> io::Result<()> {
    if source.as_os_str().is_empty() || destination.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "source or destination path is empty",
        ));
    }
    if contains_parent_dir(source) || contains_parent_dir(destination) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "parent traversal components are not allowed",
        ));
    }
    let Some(source_name) = source.file_name() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "source path has no file name",
        ));
    };
    let Some(dest_name) = destination.file_name() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "destination path has no file name",
        ));
    };
    let Some(source_parent) = source.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "source path has no parent directory",
        ));
    };
    let Some(dest_parent) = destination.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "destination path has no parent directory",
        ));
    };

    let source_parent = source_parent.canonicalize()?;
    let dest_parent = dest_parent.canonicalize()?;
    let canonical_roots: Vec<PathBuf> = allowed_roots
        .iter()
        .filter_map(|root| root.canonicalize().ok())
        .collect();
    if !canonical_roots
        .iter()
        .any(|root| source_parent.starts_with(root) && dest_parent.starts_with(root))
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "atomic replace paths must lie within the same allowed root",
        ));
    }

    let safe_source = source_parent.join(source_name);
    let safe_dest = dest_parent.join(dest_name);
    let source_meta = std::fs::symlink_metadata(&safe_source)?;
    if source_meta.file_type().is_symlink() || !source_meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "source path must be a regular file and not a symlink",
        ));
    }
    match std::fs::symlink_metadata(&safe_dest) {
        Ok(dest_meta) => {
            if dest_meta.file_type().is_symlink() || !dest_meta.file_type().is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "destination path must be a regular file and not a symlink",
                ));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }

    std::fs::rename(&safe_source, &safe_dest)
}

fn asset_cache_limit(bytes: i64) -> Option<usize> {
    if bytes <= 0 || bytes > MAX_ASSET_CACHE_BYTES {
        return None;
    }
    usize::try_from(bytes).ok()
}

#[cfg(any(windows, test))]
fn titlebar_icon_size_supported(width: i32, height: i32) -> bool {
    (1..=MAX_TITLEBAR_ICON_DIMENSION).contains(&width)
        && (1..=MAX_TITLEBAR_ICON_DIMENSION).contains(&height)
}

/// Builds the diagnostics lines only when `(len, sum)` changed.
///
/// The public Godot array is rebuilt from this vector and marked read-only, so
/// scripts can never mutate the cache that the cheap signature reuse relies on.
#[derive(Default)]
struct DiagnosticsSnapshot {
    signature: (usize, u64),
    lines: Vec<String>,
}

impl DiagnosticsSnapshot {
    fn refresh(&mut self, diagnostics: &BTreeMap<String, u64>) -> bool {
        let signature = (
            diagnostics.len(),
            diagnostics
                .values()
                .fold(0u64, |total, count| total.wrapping_add(*count)),
        );
        if self.signature == signature {
            return false;
        }
        self.signature = signature;
        self.lines.clear();
        self.lines.extend(
            diagnostics
                .iter()
                .take(20)
                .map(|(text, count)| format!("{count}x {text}")),
        );
        true
    }
}

struct WolfGdext;

#[gdextension]
unsafe impl ExtensionLibrary for WolfGdext {
    fn on_stage_deinit(stage: InitStage) {
        if stage == InitStage::Scene {
            ios_cancel_picker_impl();
        }
    }
}

/// Adapts Godot's random-access `FileAccess` to [`wolf_format::media_pack`].
///
/// `res://` paths on Android live inside the APK, so `std::fs::File` cannot
/// open them. Godot's `FileAccess` can seek in exported files and is kept alive
/// by the `Gd` handle for as long as the game session reads media.
struct GodotFileSource {
    file: Gd<FileAccess>,
    owner_thread: std::thread::ThreadId,
}

impl GodotFileSource {
    fn new(file: Gd<FileAccess>) -> Self {
        Self {
            file,
            owner_thread: std::thread::current().id(),
        }
    }

    fn check_owner_thread(&self) -> io::Result<()> {
        if std::thread::current().id() == self.owner_thread {
            Ok(())
        } else {
            Err(io::Error::other(
                "GodotFileSource accessed off owner thread",
            ))
        }
    }
}

// SAFETY: `WolfGame` owns and drops its `MediaPack` exclusively on Godot's
// main thread, never shares it with background threads, and every `PackSource`
// method verifies `owner_thread` before touching `Gd<FileAccess>`.
unsafe impl Send for GodotFileSource {}

impl PackSource for GodotFileSource {
    fn len(&mut self) -> io::Result<u64> {
        self.check_owner_thread()?;
        let length = self.file.get_length();
        let error = self.file.get_error();
        if error == godot::global::Error::OK {
            Ok(length)
        } else {
            Err(io::Error::other(format!(
                "Godot FileAccess length failed: {error:?}"
            )))
        }
    }

    fn read_exact_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.check_owner_thread()?;
        self.file.seek(offset);
        let seek_error = self.file.get_error();
        if seek_error != godot::global::Error::OK {
            return Err(io::Error::other(format!(
                "Godot FileAccess seek to {offset} failed: {seek_error:?}"
            )));
        }
        let requested = i64::try_from(buf.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "read is too large"))?;
        let data = self.file.get_buffer(requested);
        if data.len() != buf.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!(
                    "Godot FileAccess returned {} bytes at {offset}, expected {}",
                    data.len(),
                    buf.len()
                ),
            ));
        }
        buf.copy_from_slice(data.as_slice());
        Ok(())
    }
}

/// Flat FFI sprite buffer strides shared with `GameView.gd`.
///
/// Float layout per sprite: dst rect `[x, y, w, h]`, src rect `[x, y, w, h]`,
/// tint RGB and alpha `[r, g, b, alpha]`.
/// Int layout per sprite: `[page, blend, z, number]`.
const SPRITE_FLOAT_STRIDE: usize = 12;
const SPRITE_INT_STRIDE: usize = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct FlatSpriteSummary {
    count: usize,
    has_blend_sprites: bool,
    has_runtime_cursor: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextEntrySource {
    Game(usize),
    Choice(usize),
    Message(usize),
}

/// One live WOLF session, exposed to GDScript as `WolfGame`.
#[derive(GodotClass)]
#[class(base = RefCounted)]
struct WolfGame {
    base: Base<RefCounted>,
    game: Option<Game>,
    atlas: PagedAtlas,
    atlas_scratch: PackedByteArray,
    root: Option<PathBuf>,
    save_dir: Option<PathBuf>,
    touch_mode: bool,
    asset_cache_bytes: Option<usize>,
    diagnostics_cache: Array<GString>,
    diagnostics_snapshot: DiagnosticsSnapshot,
    draw_revision: u64,
    last_scene_epoch: u64,
    last_draw_sig: u64,
    has_draw_cache: bool,
    flat_sprites: bool,
    cached_sprites: Array<VarDictionary>,
    cached_sprite_floats: PackedFloat32Array,
    cached_sprite_ints: PackedInt32Array,
    cached_sprite_count: i64,
    cached_has_blend_sprites: bool,
    cached_has_runtime_cursor: bool,
    cached_texts: Array<VarDictionary>,
    cached_overlays: Array<VarDictionary>,
    cached_options: Array<GString>,
    empty_sounds: Array<VarDictionary>,
    scratch_sprites: Vec<(PagedSpriteQuad, i64)>,
    scratch_pic_quads: Vec<PagedSpriteQuad>,
    scratch_text_entries: Vec<(i64, TextEntrySource)>,
}

#[godot_api]
impl IRefCounted for WolfGame {
    fn init(base: Base<RefCounted>) -> Self {
        Self {
            base,
            game: None,
            atlas: PagedAtlas::new(),
            atlas_scratch: PackedByteArray::new(),
            root: None,
            save_dir: None,
            touch_mode: false,
            asset_cache_bytes: None,
            diagnostics_cache: Array::new().into_read_only(),
            diagnostics_snapshot: DiagnosticsSnapshot::default(),
            draw_revision: 0,
            last_scene_epoch: 0,
            last_draw_sig: 0,
            has_draw_cache: false,
            flat_sprites: false,
            cached_sprites: Array::new().into_read_only(),
            cached_sprite_floats: PackedFloat32Array::new(),
            cached_sprite_ints: PackedInt32Array::new(),
            cached_sprite_count: 0,
            cached_has_blend_sprites: false,
            cached_has_runtime_cursor: false,
            cached_texts: Array::new().into_read_only(),
            cached_overlays: Array::new().into_read_only(),
            cached_options: Array::new().into_read_only(),
            empty_sounds: Array::new().into_read_only(),
            scratch_sprites: Vec::new(),
            scratch_pic_quads: Vec::new(),
            scratch_text_entries: Vec::new(),
        }
    }
}

impl WolfGame {
    fn reset_draw_cache(&mut self) {
        self.has_draw_cache = false;
        self.cached_sprites = Array::new().into_read_only();
        self.cached_sprite_floats.resize(0);
        self.cached_sprite_ints.resize(0);
        self.cached_sprite_count = 0;
        self.cached_has_blend_sprites = false;
        self.cached_has_runtime_cursor = false;
        self.cached_texts = Array::new().into_read_only();
        self.cached_overlays = Array::new().into_read_only();
        self.cached_options = Array::new().into_read_only();
        self.atlas_scratch.resize(0);
        self.scratch_sprites.clear();
        self.scratch_pic_quads.clear();
        self.scratch_text_entries.clear();
    }

    fn copy_atlas_pixels(&mut self, index: usize, target: [u32; 2]) -> PackedByteArray {
        let [width, height] = target;
        if width == 0 || height == 0 {
            return PackedByteArray::new();
        }
        let Some(needed) = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
        else {
            return PackedByteArray::new();
        };
        self.atlas_scratch.resize(needed);
        if !self
            .atlas
            .copy_page_content_pixels(index, target, self.atlas_scratch.as_mut_slice())
        {
            self.atlas_scratch.resize(0);
            return PackedByteArray::new();
        }
        self.atlas_scratch.clone()
    }

    fn invalidate_save_summary_cache(&mut self) {
        if let Some(game) = self.game.as_mut() {
            game.invalidate_save_summaries();
        }
        self.reset_draw_cache();
    }

    fn open_impl(
        &mut self,
        root: PathBuf,
        save_dir: PathBuf,
        media: Option<Arc<MediaPack>>,
    ) -> bool {
        // The retail engine reads the *local* wall clock; the game layer is
        // pure Rust, so the host hands it a reader before the game is built.
        localclock::install();
        let started = std::time::Instant::now();
        match Game::with_overlays_and_save_dir_and_media(&root, Vec::new(), &save_dir, media) {
            Ok(mut game) => {
                let load_ms = started.elapsed().as_secs_f64() * 1000.0;
                game.set_touch_mode(self.touch_mode);
                // iOS rejects self-termination, so the title's quit row is removed there.
                game.set_title_quit_enabled(!cfg!(target_os = "ios"));
                if let Some(limit) = self.asset_cache_bytes {
                    game.set_asset_cache_bytes(limit);
                }
                game.apply_settings();
                let font_started = std::time::Instant::now();
                install_font_metrics(&mut game, &root);
                let font_ms = font_started.elapsed().as_secs_f64() * 1000.0;
                godot_print!(
                    "wolf-gdext: open game={load_ms:.1}ms font={font_ms:.1}ms total={:.1}ms [build v{}]",
                    started.elapsed().as_secs_f64() * 1000.0,
                    env!("CARGO_PKG_VERSION")
                );
                self.root = Some(root);
                self.save_dir = Some(save_dir);
                self.diagnostics_cache = Array::new().into_read_only();
                self.diagnostics_snapshot = DiagnosticsSnapshot::default();
                self.reset_draw_cache();
                self.game = Some(game);
                true
            }
            Err(err) => {
                godot_error!("wolf-gdext: cannot load {}: {err}", root.display());
                false
            }
        }
    }
}

#[cfg(target_os = "ios")]
fn ios_pick_import_file(callback: Callable) -> bool {
    ios_file_picker::pick_import(callback)
}

#[cfg(not(target_os = "ios"))]
fn ios_pick_import_file(_callback: Callable) -> bool {
    false
}

#[cfg(target_os = "ios")]
fn ios_export_file(source_path: &str, suggested_name: &str, callback: Callable) -> bool {
    ios_file_picker::export_file(source_path, suggested_name, callback)
}

#[cfg(not(target_os = "ios"))]
fn ios_export_file(_source_path: &str, _suggested_name: &str, _callback: Callable) -> bool {
    false
}

#[cfg(target_os = "ios")]
fn ios_poll_picker_result() -> bool {
    ios_file_picker::poll_result()
}

#[cfg(not(target_os = "ios"))]
fn ios_poll_picker_result() -> bool {
    false
}

#[cfg(target_os = "ios")]
fn ios_cancel_picker_impl() {
    ios_file_picker::cancel_pending();
}

#[cfg(not(target_os = "ios"))]
fn ios_cancel_picker_impl() {}

/// Resolves Godot's virtual `res://` / `user://` roots for `std::fs`.
fn globalize_path(path: &str) -> PathBuf {
    if path.starts_with("user://") || path.starts_with("res://") {
        PathBuf::from(
            ProjectSettings::singleton()
                .globalize_path(path)
                .to_string(),
        )
    } else {
        PathBuf::from(path)
    }
}

#[godot_api]
impl WolfGame {
    /// Physical pixel size Windows uses for `ICON_SMALL` at the window's DPI.
    ///
    /// Returning 0 tells the scene to use its original 256x256 fallback. On
    /// Windows this is normally 16/20/24/32 px depending on desktop scale.
    #[func]
    fn titlebar_icon_size(&self) -> i32 {
        #[cfg(windows)]
        {
            windows_titlebar_icon::small_icon_size().unwrap_or(0)
        }
        #[cfg(not(windows))]
        {
            0
        }
    }

    /// Updates the Windows small window icons and mirrors them into the class.
    ///
    /// Godot's native-icon path picks an exact 16x16 frame for `ICON_SMALL`,
    /// which looks coarse when Windows scales the caption for high DPI. This
    /// bridge installs a DPI-sized HICON as `ICON_SMALL`, `ICON_SMALL2` and
    /// `GCLP_HICONSM`, while keeping Godot's existing large icon for `ICON_BIG`,
    /// `GCLP_HICON` and Alt-Tab. It is a no-op off Windows and in headless mode.
    #[func]
    fn set_titlebar_icon(&self, image: Gd<Image>) -> bool {
        #[cfg(windows)]
        {
            let mut image = image;
            windows_titlebar_icon::set(&mut image)
        }
        #[cfg(not(windows))]
        {
            let _ = image;
            false
        }
    }

    /// Loads the WOLF data root and builds an idle VM.
    ///
    /// `root` is the unpacked data directory (the folder that contains `BasicData/`).
    /// Returns false and logs a Godot error when a mandatory file is missing.
    #[func]
    fn open(&mut self, root: GString) -> bool {
        let root_path = PathBuf::from(root.to_string());
        let save_dir = root_path.join("Save");
        self.open_impl(root_path, save_dir, None)
    }

    /// Loads a read-only WOLF data root together with a separate writable `save_dir`.
    ///
    /// When `save_dir` is empty, falls back to `<root>/Save`.
    #[func]
    fn open_with_save_dir(&mut self, root: GString, save_dir: GString) -> bool {
        let root_path = PathBuf::from(root.to_string());
        let save_str = save_dir.to_string();
        let save_path = if save_str.is_empty() {
            root_path.join("Save")
        } else {
            PathBuf::from(save_str)
        };
        self.open_impl(root_path, save_path, None)
    }

    /// Loads a data root whose `media.pak` lives inside a host package.
    ///
    /// Android opens `res://android_data/media.pak.blob` with Godot's
    /// random-access `FileAccess` and hands it here. The pack is read in place,
    /// so first launch no longer copies ~100 MB into `user://data`.
    #[func]
    fn open_with_media_file(
        &mut self,
        root: GString,
        save_dir: GString,
        media: Gd<FileAccess>,
    ) -> bool {
        let root_path = PathBuf::from(root.to_string());
        let save_str = save_dir.to_string();
        let save_path = if save_str.is_empty() {
            root_path.join("Save")
        } else {
            PathBuf::from(save_str)
        };
        let label = PathBuf::from(media.get_path().to_string());
        let source = GodotFileSource::new(media);
        match MediaPack::open_source(label, Box::new(source)) {
            Ok(pack) => self.open_impl(root_path, save_path, Some(Arc::new(pack))),
            Err(error) => {
                godot_error!("wolf-gdext: cannot open package media pack: {error}");
                false
            }
        }
    }

    /// Configures the decoded RGBA asset cache limit in bytes.
    ///
    /// The value must be in `1..=MAX_ASSET_CACHE_BYTES`; out-of-range values are
    /// rejected instead of being silently clamped to the platform `usize` limit.
    #[func]
    fn set_asset_cache_bytes(&mut self, bytes: i64) {
        let Some(limit) = asset_cache_limit(bytes) else {
            godot_warn!(
                "wolf-gdext: rejected asset cache limit {bytes} bytes (allowed 1..={MAX_ASSET_CACHE_BYTES})"
            );
            return;
        };
        self.asset_cache_bytes = Some(limit);
        if let Some(game) = self.game.as_mut() {
            game.set_asset_cache_bytes(limit);
        }
    }

    /// Updates the maximum resident atlas pages, clamped to at least 4.
    #[func]
    fn set_atlas_max_pages(&mut self, max_pages: i64) {
        let max_pages = usize::try_from(max_pages.max(4)).unwrap_or(4);
        self.atlas.set_max_pages(max_pages);
        self.reset_draw_cache();
    }

    /// Releases rebuildable CPU-side image, text-layout and save-summary caches.
    ///
    /// Mobile hosts call this when the app moves to the background. The live game
    /// state is preserved and the next frame rebuilds only what it needs.
    #[func]
    fn trim_memory_caches(&mut self) {
        if let Some(game) = self.game.as_mut() {
            game.trim_memory_caches();
        }
        self.atlas.clear_preserving_revision();
        self.reset_draw_cache();
        self.scratch_sprites.shrink_to_fit();
        self.scratch_pic_quads.shrink_to_fit();
        self.scratch_text_entries.shrink_to_fit();
    }

    /// Marks cached save-slot summaries stale after external save-file changes.
    #[func]
    fn invalidate_save_summaries(&mut self) {
        self.invalidate_save_summary_cache();
    }

    /// Enables or disables touch-mode input and UI adaptations.
    #[func]
    fn set_touch_mode(&mut self, enabled: bool) {
        self.touch_mode = enabled;
        if let Some(game) = self.game.as_mut() {
            game.set_touch_mode(enabled);
        }
    }

    /// Whether touch mode is currently enabled.
    #[func]
    fn touch_mode(&self) -> bool {
        self.game.as_ref().map_or(self.touch_mode, Game::touch_mode)
    }

    /// True while a choice prompt is currently active.
    #[func]
    fn choices_active(&self) -> bool {
        self.game.as_ref().is_some_and(Game::choices_active)
    }

    /// True while either the status or item side panel is open.
    #[func]
    fn any_side_panel_open(&self) -> bool {
        self.game.as_ref().is_some_and(Game::any_side_panel_open)
    }

    /// Opens a side panel (`0` = status 320 / CE238, `1` = item 2300 / CE239).
    #[func]
    fn open_side_panel(&mut self, kind: i32) -> bool {
        self.game
            .as_mut()
            .is_some_and(|game| game.open_side_panel(kind))
    }

    /// Closes any currently open side panel.
    #[func]
    fn close_side_panels(&mut self) -> bool {
        self.game.as_mut().is_some_and(Game::close_side_panels)
    }

    /// Enables fresh RNG seeding for this session.
    ///
    /// `GameView.gd` calls this only for a real windowed session, after
    /// `open` and before `boot`/`prime_engine`. Headless runs and captures
    /// leave the deterministic stream untouched.
    #[func]
    fn set_live_rng(&mut self, enabled: bool) {
        if let Some(game) = self.game.as_mut() {
            game.set_live_rng(enabled);
        }
    }

    /// Runs the boot map event (the title splash / title screen sequence).
    #[func]
    fn boot(&mut self) -> bool {
        let Some(game) = self.game.as_mut() else {
            godot_error!("wolf-gdext: boot before open");
            return false;
        };
        match game.boot() {
            Ok(()) => true,
            Err(err) => {
                godot_error!("wolf-gdext: boot failed: {err}");
                false
            }
        }
    }

    /// Starts common event 42 (the title menu) without the boot map.
    #[func]
    fn start_title(&mut self) -> bool {
        let Some(game) = self.game.as_mut() else {
            godot_error!("wolf-gdext: start_title before open");
            return false;
        };
        match game.start_title() {
            Ok(()) => true,
            Err(err) => {
                godot_error!("wolf-gdext: start_title failed: {err}");
                false
            }
        }
    }

    /// Queues a choice answer for the next frame. `index` is the visible row index.
    #[func]
    fn reply(&mut self, index: i64) {
        if let Some(game) = self.game.as_mut() {
            game.reply(ChoiceReply::Index(index.max(0) as usize));
        }
    }

    /// Queues a cancel/back answer for the next frame.
    #[func]
    fn cancel(&mut self) {
        if let Some(game) = self.game.as_mut() {
            game.reply(ChoiceReply::Cancel);
        }
    }

    /// Moves the highlighted choice row (used by scripted captures and tests).
    #[func]
    fn set_choice_cursor(&mut self, index: i64) {
        if let Some(game) = self.game.as_mut() {
            game.set_choice_cursor(index.max(0) as usize);
        }
    }

    /// Enables the headless capture behaviour used by `wolf-cli capture --answer 0`:
    /// messages dismiss themselves and every choice prompt answers option 0 after
    /// `delay` frames. Enable only for scripted captures, never for interactive play.
    #[func]
    fn set_auto_play(&mut self, enabled: bool, delay: u32) {
        if let Some(game) = self.game.as_mut() {
            game.auto_advance = enabled;
            game.auto_choice = enabled;
            game.auto_choice_delay = delay;
        }
    }

    /// Toggles automatic message dismissal independently of choice answering.
    #[func]
    fn set_auto_advance(&mut self, enabled: bool) {
        if let Some(game) = self.game.as_mut() {
            game.auto_advance = enabled;
        }
    }

    /// The six key bindings the settings screen edits (`Sys52..57`).
    ///
    /// Only the even entries are keyboard decide/cancel/sub; the odd entries are the
    /// file's flag words (see `wolf_game::settings::GlobalSettings::key_config`). A
    /// front-end needs this to turn held physical keys into the logical `key_bits`
    /// mask after the player rebinds them in CE132, exactly like `wolf-cli play`.
    #[func]
    fn key_config(&self) -> PackedInt32Array {
        let mut out = PackedInt32Array::new();
        let Some(game) = self.game.as_ref() else {
            return out;
        };
        for word in game.live_settings().key_config {
            out.push(i32::try_from(word).unwrap_or(0));
        }
        out
    }

    /// Cheap fingerprint of [`Self::key_config`].
    ///
    /// The front-end used to rebuild a `PackedInt32Array` plus a GDScript `Array`
    /// every physics tick just to turn held keys into WOLF codes, even though the
    /// six words only change when CE132 writes Sys52..57. This FNV-1a hash lets
    /// the caller keep the array and refresh it only when the revision moves.
    #[func]
    fn key_config_revision(&self) -> i64 {
        let Some(game) = self.game.as_ref() else {
            return -1;
        };
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        for word in game.live_settings().key_config {
            hash ^= u64::from(word);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash as i64
    }

    /// Queues this frame's mouse-wheel notches: positive is up, negative down.
    ///
    /// `Game::frame` turns them into a choice-cursor step, a save-grid page key
    /// (left/right) or an up/down menu key, then clears the queue. The front-end
    /// accumulates `InputEventMouseButton` wheel events between physics ticks.
    #[func]
    fn set_wheel(&mut self, notches: i32) {
        if let Some(game) = self.game.as_mut() {
            game.wheel = notches;
        }
    }

    /// The message history (oldest first), for the in-game log and bug reports.
    ///
    /// Bounded by `wolf_game::HISTORY_LIMIT` (200 lines). New messages append; a
    /// load does not clear it, so a transcript can span a save/load session.
    #[func]
    fn transcript(&self) -> Array<GString> {
        let mut out = Array::new();
        let Some(game) = self.game.as_ref() else {
            return out;
        };
        for message in game.message_history() {
            let line = GString::from(message.text.as_str());
            out.push(&line);
        }
        out
    }

    /// Monotonic revision counter bumped whenever `transcript()` changes, or -1 if unloaded.
    #[func]
    fn transcript_revision(&self) -> i64 {
        let Some(game) = self.game.as_ref() else {
            return -1;
        };
        i64::try_from(game.transcript_revision()).unwrap_or(i64::MAX)
    }

    /// Snapshot of every live VM coroutine, for probe diagnostics.
    ///
    /// The wait field is a stable category: `none`, `timer`, `message`,
    /// `message_choice`, `choice`, `child`, or `key`. `page` is the active map
    /// page that owns the instance, or -1 for common/child/unowned instances.
    #[func]
    fn debug_event_snapshot(&self) -> Array<VarDictionary> {
        let mut out: Array<VarDictionary> = Array::new();
        let Some(game) = self.game.as_ref() else {
            return out;
        };
        let pages = game.runtime.slots();
        for instance in game.vm.instances() {
            let mut event = VarDictionary::new();
            event.set("event", i64::from(instance.event));
            event.set("instance", i64::from(instance.id));
            event.set("parallel", instance.is_parallel);
            event.set("pc", instance.pc as i64);
            event.set("wait", wait_state_name(&instance.wait));
            event.set("self_base", instance.program.self_base as i64);
            let page = pages
                .iter()
                .find(|slot| slot.instance() == Some(instance.id))
                .map_or(-1, |slot| slot.page as i64);
            event.set("page", page);
            out.push(&event);
        }
        out
    }

    /// Snapshot of the current map's clickable ActionKey hotspots, for probes.
    ///
    /// Each entry contains `event`, `name`, `page`, `rect`, `running` and
    /// `starts`. The list is read-only: it does not start any page.
    #[func]
    fn debug_action_targets(&self) -> Array<VarDictionary> {
        let mut out: Array<VarDictionary> = Array::new();
        let Some(game) = self.game.as_ref() else {
            return out;
        };
        for target in game.runtime.action_key_targets(&game.vm) {
            let mut dict = VarDictionary::new();
            dict.set("event", i64::from(target.event));
            let name = GString::from(target.name.as_str());
            dict.set("name", &name);
            dict.set("page", target.page as i64);
            let (left, top, width, height) = target.rect;
            dict.set(
                "rect",
                rect2([left as f32, top as f32, width as f32, height as f32]),
            );
            dict.set("running", target.running);
            dict.set("starts", target.starts as i64);
            out.push(&dict);
        }
        out
    }

    /// True while the native message layer has a visible message.
    #[func]
    fn message_active(&self) -> bool {
        self.game
            .as_ref()
            .is_some_and(|game| !game.messages.is_empty())
    }

    /// Text of the newest visible message, or an empty string when none is active.
    #[func]
    fn message_text(&self) -> GString {
        let Some(message) = self.game.as_ref().and_then(|game| game.messages.last()) else {
            return GString::new();
        };
        GString::from(message.text.as_str())
    }

    /// Reads one raw media file from the mod/loose/`media.pak` lookup chain.
    ///
    /// `GameView.gd` uses this for audio buffers so a release can delete the
    /// loose BGM/SE files. A failed read returns an empty array, which makes the
    /// scene fall back to its normal file loader before reporting a warning.
    #[func]
    fn read_media(&self, name: GString) -> PackedByteArray {
        let mut out = PackedByteArray::new();
        let Some(game) = self.game.as_ref() else {
            return out;
        };
        match game.read_media_bytes(&name.to_string()) {
            Ok(bytes) => {
                out.resize(bytes.len());
                out.as_mut_slice().copy_from_slice(&bytes);
            }
            Err(error) => {
                godot_warn!("wolf-gdext: read_media {name}: {error}");
            }
        }
        out
    }

    /// Event ids of the common-event coroutines currently alive, for diagnostics.
    #[func]
    fn running_events(&self) -> PackedInt32Array {
        let mut out = PackedInt32Array::new();
        let Some(game) = self.game.as_ref() else {
            return out;
        };
        for instance in game.vm.instances() {
            out.push(i32::try_from(instance.event).unwrap_or(0));
        }
        out
    }

    /// Publishes this frame's input state into the runtime.
    ///
    /// `key_bits` uses the port's host bitmask (`wolf_game::key::OK` = 1, CANCEL = 2,
    /// SUB = 4, directions 16/32/64/128). `raw_keys` are WOLF keyboard codes
    /// (scancode + 100) used only by the key-config screen. `mouse` is in logical
    /// 1024x576 pixels, `mouse_buttons` is 1 left / 2 right / 4 middle.
    #[func]
    fn set_input(
        &mut self,
        key_bits: u32,
        raw_keys: PackedInt32Array,
        mouse: Vector2i,
        mouse_buttons: u32,
    ) {
        let Some(game) = self.game.as_mut() else {
            return;
        };
        game.key_bits = key_bits;
        game.raw_keys.clear();
        game.raw_keys.extend_from_slice(raw_keys.as_slice());
        game.mouse = [mouse.x, mouse.y];
        game.mouse_buttons = mouse_buttons;
    }

    /// Switches `frame()` between dictionary sprites and the flat packed sprite buffers.
    ///
    /// When enabled, `frame()` omits `"sprites"` and callers read [`Self::sprite_floats`]
    /// and [`Self::sprite_ints`] instead.
    #[func]
    fn set_flat_sprites(&mut self, enabled: bool) {
        if self.flat_sprites != enabled {
            self.flat_sprites = enabled;
            self.has_draw_cache = false;
            if enabled {
                self.cached_sprites = Array::new().into_read_only();
            }
        }
    }

    /// Cached flat sprite float payload (`SPRITE_FLOAT_STRIDE` floats per sprite, z-sorted).
    #[func]
    fn sprite_floats(&self) -> PackedFloat32Array {
        self.cached_sprite_floats.clone()
    }

    /// Cached flat sprite integer payload (`SPRITE_INT_STRIDE` ints per sprite, z-sorted).
    #[func]
    fn sprite_ints(&self) -> PackedInt32Array {
        self.cached_sprite_ints.clone()
    }

    /// Materializes cached flat sprite buffers into dictionaries for debug/test callers.
    #[func]
    fn sprite_dicts(&self) -> Array<VarDictionary> {
        let mut out: Array<VarDictionary> = Array::new();
        let floats = self.cached_sprite_floats.as_slice();
        let ints = self.cached_sprite_ints.as_slice();
        let count = (floats.len() / SPRITE_FLOAT_STRIDE).min(ints.len() / SPRITE_INT_STRIDE);
        for index in 0..count {
            let f = index * SPRITE_FLOAT_STRIDE;
            let i = index * SPRITE_INT_STRIDE;
            let mut dict = VarDictionary::new();
            dict.set("number", i64::from(ints[i + 3]));
            dict.set("z", i64::from(ints[i + 2]));
            dict.set("blend", i64::from(ints[i + 1]));
            dict.set("page", i64::from(ints[i]));
            dict.set(
                "rect",
                rect2([floats[f], floats[f + 1], floats[f + 2], floats[f + 3]]),
            );
            dict.set(
                "src",
                rect2([floats[f + 4], floats[f + 5], floats[f + 6], floats[f + 7]]),
            );
            dict.set("alpha", floats[f + 11]);
            dict.set(
                "tint",
                tint_colour([floats[f + 8], floats[f + 9], floats[f + 10]]),
            );
            out.push(&dict);
        }
        out
    }

    /// Advances the VM by one 1/60 s frame and returns this frame's draw packet.
    ///
    /// The returned dictionary contains:
    /// * `sprites`: z-sorted dynamic picture quads (`{page, rect, src, alpha, tint, blend, number, z}`),
    ///   omitted when flat sprite mode is enabled via [`Self::set_flat_sprites`];
    /// * `sprite_count`, `has_blend_sprites`, `has_runtime_cursor`, `sprites_sorted`, `texts_sorted`;
    /// * `texts`: z-sorted array of `{text, rect, alpha, font_px, colour, outline, weight}`;
    /// * `overlays`: array of `{kind: "colour"|"frozen", color: Color, alpha: float}`;
    /// * `sounds`: array of `{channel, action, file, volume, frames}`;
    /// * `draw_revision` and `draw_unchanged` (true when cached read-only buffers were reused);
    /// * `freeze`: true when the scene should snapshot the previous frame;
    /// * `pictures`, `idle`, and a read-only `diagnostics` array.
    #[func]
    fn frame(&mut self) -> VarDictionary {
        let mut packet = VarDictionary::new();
        let Self {
            game,
            atlas,
            diagnostics_cache,
            diagnostics_snapshot,
            draw_revision,
            last_scene_epoch,
            last_draw_sig,
            has_draw_cache,
            flat_sprites,
            cached_sprites,
            cached_sprite_floats,
            cached_sprite_ints,
            cached_sprite_count,
            cached_has_blend_sprites,
            cached_has_runtime_cursor,
            cached_texts,
            cached_overlays,
            cached_options,
            empty_sounds,
            scratch_sprites,
            scratch_pic_quads,
            scratch_text_entries,
            ..
        } = self;
        let Some(game) = game.as_mut() else {
            return packet;
        };

        let outcome = game.frame();
        // Drop pages if the previous frame exhausted MAX_PAGES before rebuilding.
        atlas.begin_frame();
        let scene_epoch = game.scene_epoch();
        if scene_epoch != *last_scene_epoch {
            *last_scene_epoch = scene_epoch;
            atlas.reclaim_non_pinned_pages();
        }
        let freeze = game.take_freeze_request();
        let transition_active = game.screen_transition.is_active();
        let save_ui_active = game.save_grid_open();
        let choice_cursor = game.choice_cursor() as i64;
        let (choice_x, choice_y) = game.choice_anchor();
        let ap = game.hud_action_points();

        scratch_sprites.clear();
        if let Some(scenery) = game.scenery_quad_paged(atlas) {
            let z = sprite_z(scenery.quad.number);
            scratch_sprites.push((scenery, z));
        }
        scratch_pic_quads.clear();
        game.picture_quads_paged_into(atlas, scratch_pic_quads);
        for entry in scratch_pic_quads.drain(..) {
            let z = sprite_z(entry.quad.number);
            scratch_sprites.push((entry, z));
        }

        // The engine paints the choice panel and the pause cursor itself; they are not
        // picture slots and `picture_quads_paged_into` cannot reproduce them.
        let choice_data = game.choices.as_ref().map(|_| {
            (
                game.choice_cursor(),
                game.choice_anchor(),
                game.font_px(),
                game.choice_touch_layout(),
                game.choice_bottom_limit_y(),
            )
        });
        let mut choice_texts: Vec<TextQuad> = Vec::new();
        if let (Some((cursor, (x, y), font_px, touch, bottom_limit_y)), Some(choices)) =
            (choice_data, game.choices.as_ref())
        {
            let options = &choices.options;
            if let Some((panel, rows)) = wolf_game::choice::overlay_at_sized_touch_paged(
                atlas,
                &mut game.assets,
                options,
                cursor,
                x,
                y,
                font_px,
                touch,
                bottom_limit_y,
            ) {
                for entry in panel {
                    // The engine's own menu chrome sits above every picture slot.
                    scratch_sprites.push((entry, UI_Z));
                }
                choice_texts = rows;
            }
        }

        // Both the cursor and the native text runs consume this layout.
        let message_layout = game.rendered_message_layout();
        let cursor_data = message_layout.as_ref().and_then(|layout| {
            layout
                .cursor
                .map(|at| (at, game.messages.last().map_or(0, |message| message.frames)))
        });
        if let Some((at, frames)) = cursor_data {
            let frame = message::cursor_frame(frames);
            let src = [
                0,
                frame * message::CURSOR_FRAME_H,
                message::CURSOR_FRAME_W,
                message::CURSOR_FRAME_H,
            ];
            let dst = [
                at[0],
                at[1],
                message::CURSOR_FRAME_W as f32,
                message::CURSOR_FRAME_H as f32,
            ];
            if let Some(entry) = sprite_from_with(
                atlas,
                &mut game.assets,
                message::CURSOR_FILE,
                message::CURSOR_SLOT,
                src,
                dst,
                1.0,
            ) {
                scratch_sprites.push((entry, UI_Z));
            }
        }

        scratch_sprites.sort_by_key(|(_, z)| *z);
        drain_atlas_warnings(atlas, game);

        let game_texts = game.text_quads();
        let overlays_raw = game.screen_overlays();
        let options_raw = game
            .choices
            .as_ref()
            .map(|choices| choices.options.as_slice());

        let sig = hash_draw_state(
            atlas.total_revision(),
            freeze,
            transition_active,
            save_ui_active,
            choice_cursor,
            ap,
            scratch_sprites.as_slice(),
            &game_texts,
            &choice_texts,
            message_layout.as_ref().map(|layout| layout.runs.as_slice()),
            &overlays_raw,
            options_raw,
        );

        let draw_unchanged = *has_draw_cache && sig == *last_draw_sig;
        if !draw_unchanged {
            let count = scratch_sprites.len();
            cached_sprite_floats.resize(count * SPRITE_FLOAT_STRIDE);
            cached_sprite_ints.resize(count * SPRITE_INT_STRIDE);
            let summary = if count > 0 {
                pack_flat_sprites_into(
                    scratch_sprites.as_slice(),
                    cached_sprite_floats.as_mut_slice(),
                    cached_sprite_ints.as_mut_slice(),
                )
            } else {
                FlatSpriteSummary::default()
            };
            *cached_sprite_count = summary.count as i64;
            *cached_has_blend_sprites = summary.has_blend_sprites;
            *cached_has_runtime_cursor = summary.has_runtime_cursor;

            if !*flat_sprites {
                let mut sprites_arr: Array<VarDictionary> = Array::new();
                for (entry, z) in scratch_sprites.iter() {
                    let mut sprite = sprite_dict_paged(entry);
                    if *z != sprite_z(entry.quad.number) {
                        sprite.set("z", *z);
                    }
                    sprites_arr.push(&sprite);
                }
                *cached_sprites = sprites_arr.into_read_only();
            }

            let message_run_count = message_layout
                .as_ref()
                .map_or(0, |layout| layout.runs.len());
            collect_sorted_text_entries(
                &game_texts,
                choice_texts.len(),
                message_run_count,
                scratch_text_entries,
            );
            let mut texts_arr: Array<VarDictionary> = Array::new();
            for &(_, source) in scratch_text_entries.iter() {
                let text = match source {
                    TextEntrySource::Game(index) => text_dict(&game_texts[index]),
                    TextEntrySource::Choice(index) => {
                        let mut text = text_dict(&choice_texts[index]);
                        text.set("z", UI_Z);
                        text
                    }
                    TextEntrySource::Message(index) => {
                        let Some(run) = message_layout
                            .as_ref()
                            .and_then(|layout| layout.runs.get(index))
                        else {
                            continue;
                        };
                        message_run_dict(run)
                    }
                };
                texts_arr.push(&text);
            }

            let mut overlays_arr: Array<VarDictionary> = Array::new();
            for overlay in &overlays_raw {
                let mut dict = VarDictionary::new();
                match overlay.layer {
                    OverlayLayer::Colour(rgb) => {
                        dict.set("kind", "colour");
                        dict.set("color", colour(rgb));
                    }
                    OverlayLayer::FrozenFrame => {
                        dict.set("kind", "frozen");
                        dict.set("color", Color::from_rgba(1.0, 1.0, 1.0, 1.0));
                    }
                }
                dict.set("alpha", overlay.alpha);
                overlays_arr.push(&dict);
            }

            let mut options_arr: Array<GString> = Array::new();
            if let Some(options) = options_raw {
                for option in options {
                    let value = GString::from(option.as_str());
                    options_arr.push(&value);
                }
            }

            *cached_texts = texts_arr.into_read_only();
            *cached_overlays = overlays_arr.into_read_only();
            *cached_options = options_arr.into_read_only();
            *draw_revision = draw_revision.wrapping_add(1).max(1);
            *last_draw_sig = sig;
            *has_draw_cache = true;
        }

        // Diagnostics only grow during a session: entries are never removed and
        // their counts only increase. A cheap (len, sum) signature is therefore
        // enough to tell whether the formatted snapshot changed, and it keeps
        // twenty `format!` allocations off every idle frame.
        if diagnostics_snapshot.refresh(&game.diagnostics) {
            let mut cache: Array<GString> = Array::new();
            for line in &diagnostics_snapshot.lines {
                cache.push(&GString::from(line.as_str()));
            }
            // GDScript must never clear/append the array it receives: the cache
            // is only rebuilt when the signature changes. A new array is created
            // before marking it read-only so the next update stays writable.
            *diagnostics_cache = cache.into_read_only();
        }

        if !*flat_sprites {
            packet.set("sprites", &*cached_sprites);
        }
        packet.set("sprite_count", *cached_sprite_count);
        packet.set("has_blend_sprites", *cached_has_blend_sprites);
        packet.set("has_runtime_cursor", *cached_has_runtime_cursor);
        packet.set("sprites_sorted", true);
        packet.set("texts_sorted", true);
        packet.set("texts", &*cached_texts);
        packet.set("overlays", &*cached_overlays);
        packet.set("draw_unchanged", draw_unchanged);
        packet.set("draw_revision", *draw_revision as i64);
        if game.sounds.is_empty() {
            packet.set("sounds", &*empty_sounds);
        } else {
            let mut sounds: Array<VarDictionary> = Array::new();
            for cmd in &game.sounds {
                let mut dict = VarDictionary::new();
                dict.set(
                    "channel",
                    match cmd.channel {
                        SoundChannel::Bgm => "bgm",
                        SoundChannel::Bgs => "bgs",
                        SoundChannel::Se => "se",
                    },
                );
                dict.set(
                    "action",
                    match cmd.action {
                        SoundAction::Play => "play",
                        SoundAction::Stop => "stop",
                    },
                );
                dict.set("file", cmd.file.clone());
                dict.set("volume", cmd.volume as i64);
                dict.set("pitch", cmd.pitch as i64);
                dict.set("frames", cmd.frames as i64);
                sounds.push(&dict);
            }
            packet.set("sounds", &sounds);
        }
        packet.set("bgm_volume", game.bgm_volume() as i64);
        packet.set("se_volume", game.se_volume() as i64);
        packet.set("freeze", freeze);
        packet.set("transition_active", transition_active);
        packet.set("pictures", outcome.pictures as i64);
        packet.set("idle", outcome.idle);
        packet.set("can_idle_throttle", game.can_idle_throttle());
        // The daily auto-save finished; the front-end may show a short banner.
        packet.set("auto_saved", game.auto_saved_banner());
        packet.set("manual_saved", game.manual_saved());
        // A queued 220 load failed to parse. The front-end may offer the sibling
        // `.prev` backup; an empty string means no failure this frame.
        let load_failed = game.take_load_failure().map_or_else(GString::new, |path| {
            GString::from(path.to_string_lossy().as_ref())
        });
        packet.set("load_failed", &load_failed);
        if let Some((current, maximum)) = ap {
            let mut ap_dict = VarDictionary::new();
            ap_dict.set("current", current as i64);
            ap_dict.set("max", maximum as i64);
            let bar = Game::hud_action_bar_rect();
            ap_dict.set(
                "bar",
                Rect2::new(Vector2::new(bar[0], bar[1]), Vector2::new(bar[2], bar[3])),
            );
            packet.set("ap", &ap_dict);
        }
        // Opcode 175 (title → おわる) asks the process to exit; the front-end owns the
        // window, so it polls this instead of the engine calling exit() mid-frame.
        packet.set("quit", game.quit_requested);
        packet.set("diagnostics", &*diagnostics_cache);
        let mut stats = VarDictionary::new();
        stats.set("frames", game.stats.frames as i64);
        stats.set("instructions", game.stats.instructions as i64);
        stats.set("pictures", game.stats.pictures as i64);
        stats.set("messages", game.stats.messages as i64);
        stats.set("choices", game.stats.choices as i64);
        stats.set("warnings", game.stats.warnings as i64);
        stats.set("unmodelled", game.stats.unmodelled as i64);
        packet.set("stats", &stats);
        packet.set("choices", &*cached_options);
        packet.set("choice_cursor", choice_cursor);
        packet.set("choice_anchor", Vector2i::new(choice_x, choice_y));
        // -1 = no map hotspot has been activated by a click/OK yet. A front-end log
        // showing this unchanged after a click means the pointer missed every
        // trigger-0 hit box (or a message/choice owned the press).
        packet.set(
            "last_action_event",
            game.last_action_event.map_or(-1, i64::from),
        );
        packet
    }

    /// Number of currently allocated atlas pages.
    #[func]
    fn atlas_page_count(&self) -> i64 {
        self.atlas.page_count() as i64
    }

    /// Monotonic revision for one atlas page, or `0` when out of range.
    #[func]
    fn atlas_page_revision(&self, page: i64) -> i64 {
        let Ok(index) = usize::try_from(page) else {
            return 0;
        };
        self.atlas.page_revision(index) as i64
    }

    /// Aligned top-left upload size for one atlas page, or `Vector2i::ZERO` if empty/out of range.
    #[func]
    fn atlas_page_size(&self, page: i64) -> Vector2i {
        let Ok(index) = usize::try_from(page) else {
            return Vector2i::ZERO;
        };
        let [width, height] = self.atlas.page_content_size(index);
        if width == 0 || height == 0 {
            return Vector2i::ZERO;
        }
        Vector2i::new(width as i32, height as i32)
    }

    /// Raw RGBA8 pixels cropped to [`WolfGame::atlas_page_size`] for one page.
    ///
    /// Reuses an internal `PackedByteArray` scratch buffer; Godot's copy-on-write
    /// storage avoids heap reallocation once the caller drops the prior reference.
    #[func]
    fn atlas_page_pixels(&mut self, page: i64) -> PackedByteArray {
        let Ok(index) = usize::try_from(page) else {
            return PackedByteArray::new();
        };
        let target = self.atlas.page_content_size(index);
        self.copy_atlas_pixels(index, target)
    }

    /// Top-left `width` x `height` RGBA8 pixels of one atlas page.
    ///
    /// Front-ends that keep a fixed-size texture tier request the whole tier so
    /// `ImageTexture.update` keeps its dimensions while packed content grows.
    #[func]
    fn atlas_page_pixels_sized(&mut self, page: i64, width: i64, height: i64) -> PackedByteArray {
        let (Ok(index), Ok(width), Ok(height)) = (
            usize::try_from(page),
            u32::try_from(width),
            u32::try_from(height),
        ) else {
            return PackedByteArray::new();
        };
        self.copy_atlas_pixels(index, [width, height])
    }

    /// True when `page` is a dedicated oversized atlas page rather than a shared shelf page.
    #[func]
    fn atlas_page_is_oversized(&self, page: i64) -> bool {
        usize::try_from(page)
            .ok()
            .is_some_and(|index| self.atlas.page_is_oversized(index))
    }

    /// Acknowledges that `page` at `revision` is resident on the GPU so CPU backing pixels
    /// can be released when safe.
    #[func]
    fn ack_atlas_page_uploaded(&mut self, page: i64, revision: i64) -> bool {
        let (Ok(index), Ok(rev)) = (usize::try_from(page), u64::try_from(revision)) else {
            return false;
        };
        self.atlas.ack_page_uploaded(index, rev)
    }

    /// Decoded RGBA bytes currently retained by the asset cache.
    #[func]
    fn asset_cache_bytes(&self) -> i64 {
        self.game
            .as_ref()
            .map_or(0, |game| game.assets.cache_bytes() as i64)
    }

    /// Total atlas revision across all pages. Changes when artwork was added or pages reset.
    #[func]
    fn atlas_len(&self) -> i64 {
        self.atlas.total_revision() as i64
    }

    /// Uploaded dimensions of atlas page 0 (legacy single-page helper).
    #[func]
    fn atlas_size(&self) -> Vector2i {
        self.atlas_page_size(0)
    }

    /// Raw RGBA8 pixels of atlas page 0 (legacy single-page helper).
    #[func]
    fn atlas_pixels(&mut self) -> PackedByteArray {
        self.atlas_page_pixels(0)
    }

    /// Runs the one-shot engine initialisation (common event 48) before a save load.
    /// Mirrors `wolf-cli capture --load-save`, which does this to stop CE48's first
    /// pass from overwriting the restored status cells. Returns the frames driven.
    #[func]
    fn prime_engine(&mut self) -> i64 {
        let Some(game) = self.game.as_mut() else {
            return 0;
        };
        game.prime_engine() as i64
    }

    /// Builds the first visible draw packet before the window presents a frame.
    ///
    /// `open`/`load_save` only parse data; picture decoding and the first atlas
    /// pack happen lazily in `frame()`. On a cold disk that made the first
    /// visible frame much slower than `ready_ms` suggested. This calls the same
    /// render-only paths as `frame()` without advancing the VM, so the caller
    /// can upload the atlas once while still showing its loading state.
    #[func]
    fn prewarm_draw(&mut self) {
        let Self {
            game,
            atlas,
            scratch_pic_quads,
            ..
        } = self;
        let Some(game) = game.as_mut() else {
            return;
        };
        scratch_pic_quads.clear();
        game.picture_quads_paged_into(atlas, scratch_pic_quads);
        drain_atlas_warnings(atlas, game);
        let _ = game.text_quads();
    }

    /// Saves the live session to a WOLF `.sav` file.
    #[func]
    fn save_to(&mut self, path: GString) -> bool {
        let Some(game) = self.game.as_mut() else {
            return false;
        };
        match game.save_to(Path::new(&path.to_string())) {
            Ok(bytes) => {
                godot_print!("wolf-gdext: wrote {bytes} byte(s) to {path}");
                true
            }
            Err(err) => {
                godot_error!("wolf-gdext: save failed: {err}");
                false
            }
        }
    }

    /// Persists live system settings on front-end shutdown, when they changed.
    ///
    /// Returns true when the settings are already on disk or were written; false
    /// when there is no session or the write failed.
    #[func]
    fn save_settings(&mut self) -> bool {
        let Some(game) = self.game.as_mut() else {
            return false;
        };
        if !game.settings_dirty() {
            return true;
        }
        match game.save_system_settings() {
            Ok(()) => true,
            Err(err) => {
                godot_error!("wolf-gdext: settings save failed: {err}");
                false
            }
        }
    }

    /// Loads a WOLF `.sav` file and resumes its map, if one is stored.
    #[func]
    fn load_save(&mut self, path: GString) -> bool {
        let Some(game) = self.game.as_mut() else {
            return false;
        };
        let loaded = match game.load_save(Path::new(&path.to_string())) {
            Ok(loaded) => loaded,
            Err(err) => {
                godot_error!("wolf-gdext: load failed: {err}");
                return false;
            }
        };
        if !loaded.checksum_valid {
            godot_warn!(
                "wolf-gdext: save checksum mismatch in {}; loading anyway",
                path
            );
        }
        let map = match game.resume_loaded_map_with_fallback() {
            Ok(map) => map,
            Err(err) => {
                godot_error!("wolf-gdext: resume after load failed: {err}");
                return false;
            }
        };
        let scene_epoch = game.scene_epoch();
        if scene_epoch != self.last_scene_epoch {
            self.last_scene_epoch = scene_epoch;
            self.atlas.reclaim_non_pinned_pages();
        }
        self.reset_draw_cache();
        godot_print!("wolf-gdext: loaded save, map {map}");
        true
    }

    /// True when the slot has a sibling `.prev` that parses as a WOLF save.
    #[func]
    fn previous_save_available(&self, path: GString) -> bool {
        wolf_game::savegame::has_valid_previous_save(Path::new(&path.to_string()))
    }

    /// Replaces a damaged slot with its validated `.prev` sibling.
    #[func]
    fn recover_previous_save(&mut self, path: GString) -> bool {
        match wolf_game::savegame::recover_previous_save(Path::new(&path.to_string())) {
            Ok(()) => {
                self.invalidate_save_summary_cache();
                godot_print!("wolf-gdext: restored previous save for {path}");
                true
            }
            Err(err) => {
                godot_error!("wolf-gdext: previous-save recovery failed: {err}");
                false
            }
        }
    }

    /// Returns true when `bytes` parses as a structurally valid WOLF `.sav`.
    ///
    /// The front-end uses this before a direct single-save import so a renamed
    /// ZIP or an unrelated binary cannot be written into a save slot. Checksum
    /// mismatches are intentionally accepted here: loading warns but keeps the
    /// save usable (F-05), so import follows the same policy.
    #[func]
    fn validate_save_bytes(&self, bytes: PackedByteArray) -> bool {
        wolf_save::SaveFile::parse(bytes.as_slice()).is_ok()
    }

    /// Replaces `destination_path` with `source_path` in one filesystem step.
    ///
    /// Only paths inside the configured save directory or Godot's `user://`
    /// root are allowed. `std::fs::rename` maps to
    /// `MoveFileExW(MOVEFILE_REPLACE_EXISTING)` on Windows and `rename(2)`
    /// elsewhere, so an existing destination is swapped without a
    /// delete-then-rename window. Returns 0 (`OK`) on success and 1 (`FAILED`)
    /// otherwise.
    #[func]
    fn replace_file_atomic(&mut self, source_path: GString, destination_path: GString) -> i32 {
        let source = globalize_path(&source_path.to_string());
        let destination = globalize_path(&destination_path.to_string());
        let mut allowed_roots = Vec::with_capacity(2);
        if let Some(save_dir) = &self.save_dir {
            allowed_roots.push(save_dir.clone());
        }
        let user_root = globalize_path("user://");
        if !user_root.as_os_str().is_empty() {
            allowed_roots.push(user_root);
        }
        match replace_file_atomic_in_roots(&source, &destination, &allowed_roots) {
            Ok(()) => {
                if destination
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("sav"))
                {
                    self.invalidate_save_summary_cache();
                }
                0
            }
            Err(error) => {
                godot_error!(
                    "wolf-gdext: atomic replace {} -> {} failed: {error}",
                    source.display(),
                    destination.display()
                );
                1
            }
        }
    }

    /// True when the build has the iOS system file picker bridge.
    #[func]
    fn ios_file_picker_available(&self) -> bool {
        cfg!(target_os = "ios")
    }

    /// Presents the iOS Files picker for importing one archive or `.sav`.
    ///
    /// The callback receives `(path, status)`: status 0 is success, 1 is a
    /// user cancel, and 2 carries an error message in `path`.
    #[func]
    fn ios_pick_import_file(&self, callback: Callable) -> bool {
        ios_pick_import_file(callback)
    }

    /// Presents the iOS Files export panel for an already-written archive.
    #[func]
    fn ios_export_file(
        &self,
        source_path: GString,
        suggested_name: GString,
        callback: Callable,
    ) -> bool {
        ios_export_file(
            &source_path.to_string(),
            &suggested_name.to_string(),
            callback,
        )
    }

    /// Delivers a queued iOS file-picker answer to the pending GDScript callback.
    ///
    /// UIKit runs on its own thread, so the Objective-C++ bridge only stores
    /// `(path, status)`; the front-end calls this from `_process` to hand the
    /// result back on the scene thread. Returns true when a result was consumed.
    #[func]
    fn poll_ios_picker_result(&self) -> bool {
        ios_poll_picker_result()
    }

    /// Cancels any pending iOS file picker callback and clears buffered results.
    #[func]
    fn ios_cancel_picker(&self) {
        ios_cancel_picker_impl();
    }

    /// Sends the live session back to the title screen.
    ///
    /// The runtime tears the running map down at the end of the frame that
    /// carries the request, exactly like the script's own `174 ReturnToTitle`,
    /// so a front-end menu can call this without corrupting the scheduler.
    /// Returns false when there is no session.
    #[func]
    fn return_to_title(&mut self) -> bool {
        let Some(game) = self.game.as_mut() else {
            return false;
        };
        game.trigger_return_to_title();
        true
    }

    /// True while the session sits on the title screen.
    ///
    /// The front-end uses it to keep the "back to the title" entry from
    /// replaying the opening when there is nothing to go back from. A session
    /// that was started through the title event instead of the boot map has no
    /// map path at all, and that is the title as well.
    #[func]
    fn at_title(&self) -> bool {
        let Some(game) = self.game.as_ref() else {
            return false;
        };
        match game.current_map_path.as_deref() {
            None => true,
            Some(path) => path == BOOT_MAP,
        }
    }

    /// True while a dialog, menu or other secondary screen owns the input.
    ///
    /// The front end uses this to let Escape act as WOLF's cancel key on a
    /// save/album/settings/choice screen instead of opening the "return to
    /// title" confirmation over it.
    #[func]
    fn in_submenu(&self) -> bool {
        self.game.as_ref().is_some_and(Game::in_submenu)
    }

    /// True while CE131's save/load grid owns the screen.
    #[func]
    fn save_ui_active(&self) -> bool {
        self.game.as_ref().is_some_and(Game::save_grid_open)
    }

    /// The save slot under the pointer, when the save/load grid is up.
    ///
    /// Answers an empty dictionary when the grid is closed or the pointer is
    /// outside every slot panel. A slot that already holds a save comes back
    /// with `occupied` set, which is what the front end needs to decide
    /// between a plain click and a confirmation.
    #[func]
    fn save_slot_at(&mut self, x: i32, y: i32) -> VarDictionary {
        let Some(game) = self.game.as_mut() else {
            return VarDictionary::new();
        };
        let Some(hit) = game.save_slot_at(x, y) else {
            return VarDictionary::new();
        };
        save_hit_dict(&hit)
    }

    /// The save slot under CE131's keyboard cursor.
    ///
    /// A keyboard confirm must open the same front-end confirmation as a mouse
    /// click. The dictionary also carries the row centre so choosing "save"
    /// can replay a click on the game's own grid.
    #[func]
    fn selected_save_slot(&self) -> VarDictionary {
        let Some(game) = self.game.as_ref() else {
            return VarDictionary::new();
        };
        let Some(hit) = game.selected_save_slot() else {
            return VarDictionary::new();
        };
        save_hit_dict(&hit)
    }

    /// Asks the runtime to load a save file at the end of the current frame.
    ///
    /// The load travels the same path as the game's own `220` opcode: the
    /// interpreter cannot read a save while it holds the game, so the request
    /// is queued and the frame applies it, which also retires the menu chain
    /// and resumes the saved map.
    #[func]
    fn request_load(&mut self, path: GString) -> bool {
        let Some(game) = self.game.as_mut() else {
            return false;
        };
        let path = std::path::PathBuf::from(path.to_string());
        game.request_load(&path).is_ok()
    }

    /// Turns the daily auto-save on or off.
    ///
    /// Slot 0 turns it off. The auto-save overwrites a slot the player may have
    /// written by hand, so only a live session asks for it.
    #[func]
    fn set_auto_save_slot(&mut self, slot: i32) {
        let Some(game) = self.game.as_mut() else {
            return;
        };
        game.set_auto_save_slot(if slot > 0 { Some(slot as u32) } else { None });
    }

    /// Logical resolution of the runtime (1024x576 in this game).
    #[func]
    fn screen_size(&self) -> Vector2i {
        Vector2i::new(1024, 576)
    }

    /// True once `open` succeeded.
    #[func]
    fn is_open(&self) -> bool {
        self.game.is_some()
    }

    /// Data root this session was opened with, or an empty string.
    #[func]
    fn data_root(&self) -> GString {
        self.root.as_ref().map_or_else(GString::new, |path| {
            GString::from(path.to_string_lossy().as_ref())
        })
    }

    #[func]
    fn screen_picture_info(&self, number: i32) -> VarDictionary {
        let mut d = VarDictionary::new();
        let Some(game) = self.game.as_ref() else {
            return d;
        };
        if let Some(pic) = game.screen.get(number) {
            d.set("exists", true);
            d.set("file", pic.file.clone());
            d.set("hidden", pic.hidden);
            d.set("opacity", pic.opacity);
            d.set("text", pic.text.clone());
            d.set("x", pic.x);
            d.set("y", pic.y);
            d.set("is_text", pic.kind.is_text());
        } else {
            d.set("exists", false);
        }
        d
    }

    #[func]
    fn get_var(&self, idx: i32) -> i64 {
        let Some(game) = self.game.as_ref() else {
            return 0;
        };
        game.vm.vars.get(idx as usize) as i64
    }

    #[func]
    fn set_var(&mut self, idx: i32, val: i64) {
        let Some(game) = self.game.as_mut() else {
            return;
        };
        game.vm.vars.set(idx as usize, val as i32);
    }

    #[func]
    fn get_sys_var(&self, idx: i32) -> i64 {
        let Some(game) = self.game.as_ref() else {
            return 0;
        };
        game.vm.vars.get_sys(idx as usize) as i64
    }

    #[func]
    fn common_self_str(&self, ce_id: i32, idx: i32) -> GString {
        let Some(game) = self.game.as_ref() else {
            return GString::new();
        };
        game.vm
            .vars
            .common_self
            .get(&(ce_id as u32))
            .map(|b| GString::from(b.get_str(idx as usize)))
            .unwrap_or_default()
    }

    #[func]
    fn common_self_num(&self, ce_id: i32, idx: i32) -> i64 {
        let Some(game) = self.game.as_ref() else {
            return 0;
        };
        game.vm
            .vars
            .common_self
            .get(&(ce_id as u32))
            .map(|b| b.get(idx as usize) as i64)
            .unwrap_or(0)
    }
}

#[cfg(windows)]
mod windows_titlebar_icon {
    use std::sync::Mutex;

    use crate::{titlebar_icon_size_supported, TitlebarIconCache};
    use godot::classes::display_server::HandleType;
    use godot::classes::{image, DisplayServer, Image};
    use godot::obj::Singleton;
    use godot::prelude::Gd;

    const WM_GETICON: u32 = 0x007F;
    const WM_SETICON: u32 = 0x0080;
    const ICON_SMALL: usize = 0;
    const ICON_BIG: usize = 1;
    const ICON_SMALL2: usize = 2;
    const GCLP_HICON: i32 = -14;
    const GCLP_HICONSM: i32 = -34;
    const SM_CXSMICON: i32 = 49;
    const BI_RGB: u32 = 0;
    const ICON_RESOURCE_VERSION: u32 = 0x0003_0000;

    #[link(name = "user32")]
    extern "system" {
        fn SendMessageW(window: isize, message: u32, wparam: usize, lparam: isize) -> isize;
        fn GetDpiForWindow(window: isize) -> u32;
        fn GetSystemMetricsForDpi(index: i32, dpi: u32) -> i32;
        fn GetSystemMetrics(index: i32) -> i32;
        #[cfg(target_pointer_width = "64")]
        fn GetClassLongPtrW(window: isize, index: i32) -> isize;
        #[cfg(target_pointer_width = "64")]
        fn SetClassLongPtrW(window: isize, index: i32, value: isize) -> isize;
        #[cfg(target_pointer_width = "32")]
        fn GetClassLongW(window: isize, index: i32) -> u32;
        #[cfg(target_pointer_width = "32")]
        fn SetClassLongW(window: isize, index: i32, value: u32) -> u32;
        fn CreateIconFromResourceEx(
            resource: *const u8,
            size: u32,
            icon: i32,
            version: u32,
            width: i32,
            height: i32,
            flags: u32,
        ) -> isize;
        fn DestroyIcon(icon: isize) -> i32;
    }

    // Cache up to MAX_TITLEBAR_ICON_CACHE_ENTRIES HICONs per physical size so
    // DPI or window-mode changes reuse handles without leaking USER objects.
    static TITLEBAR_ICONS: Mutex<TitlebarIconCache> = Mutex::new(TitlebarIconCache::new());

    pub(super) fn small_icon_size() -> Option<i32> {
        let window = window_handle()?;
        let dpi = unsafe { GetDpiForWindow(window) };
        let size = if dpi > 0 {
            unsafe { GetSystemMetricsForDpi(SM_CXSMICON, dpi) }
        } else {
            unsafe { GetSystemMetrics(SM_CXSMICON) }
        };
        (size > 0).then_some(size)
    }

    pub(super) fn set(image: &mut Gd<Image>) -> bool {
        let Some(window) = window_handle() else {
            return false;
        };
        let (Ok(width), Ok(height)) = (
            u32::try_from(image.get_width()),
            u32::try_from(image.get_height()),
        ) else {
            return false;
        };
        let key = (u64::from(width) << 32) | u64::from(height);
        let (icon, evicted) = {
            let mut cached = TITLEBAR_ICONS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(icon) = cached.get(key) {
                (icon, None)
            } else {
                drop(cached);
                let Some(icon) = create_icon(image) else {
                    return false;
                };
                let mut cached = TITLEBAR_ICONS
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Some(existing) = cached.get(key) {
                    (existing, Some(icon))
                } else {
                    let evicted = cached.insert(key, icon);
                    (icon, evicted)
                }
            }
        };

        // Never hold the cache mutex while calling into user32: a hook or a
        // synchronous window message may re-enter this function and deadlock.
        // Install the replacement icon before destroying any evicted handle so
        // the live window never holds a dangling HICON.
        let large = unsafe { large_icon(window) };
        unsafe {
            SendMessageW(window, WM_SETICON, ICON_SMALL, icon);
            SendMessageW(window, WM_SETICON, ICON_SMALL2, icon);
            if large != 0 {
                SendMessageW(window, WM_SETICON, ICON_BIG, large);
            }
            set_class_icon(window, GCLP_HICONSM, icon);
            if large != 0 {
                set_class_icon(window, GCLP_HICON, large);
            }
        }
        if let Some(evicted) = evicted {
            if evicted != 0 && evicted != icon {
                unsafe {
                    DestroyIcon(evicted);
                }
            }
        }
        true
    }

    unsafe fn large_icon(window: isize) -> isize {
        let icon = SendMessageW(window, WM_GETICON, ICON_BIG, 0);
        if icon != 0 {
            icon
        } else {
            class_icon(window, GCLP_HICON)
        }
    }

    unsafe fn class_icon(window: isize, index: i32) -> isize {
        #[cfg(target_pointer_width = "64")]
        {
            GetClassLongPtrW(window, index)
        }
        #[cfg(target_pointer_width = "32")]
        {
            GetClassLongW(window, index) as isize
        }
    }

    unsafe fn set_class_icon(window: isize, index: i32, icon: isize) {
        #[cfg(target_pointer_width = "64")]
        {
            SetClassLongPtrW(window, index, icon);
        }
        #[cfg(target_pointer_width = "32")]
        {
            SetClassLongW(window, index, icon as u32);
        }
    }

    fn window_handle() -> Option<isize> {
        let display = DisplayServer::singleton();
        if display.get_name() == "headless" {
            return None;
        }
        let window = display.window_get_native_handle(HandleType::WINDOW_HANDLE);
        (window != 0).then_some(window as isize)
    }

    fn create_icon(image: &mut Gd<Image>) -> Option<isize> {
        let width = image.get_width();
        let height = image.get_height();
        if !titlebar_icon_size_supported(width, height) {
            return None;
        }
        let width = usize::try_from(width).ok()?;
        let height = usize::try_from(height).ok()?;
        let width_i32 = i32::try_from(width).ok()?;
        let height_i32 = i32::try_from(height).ok()?;
        let pixel_bytes = width.checked_mul(height)?.checked_mul(4)?;

        image.convert(image::Format::RGBA8);
        let pixels = image.get_data();
        let pixels = pixels.as_slice();
        if pixels.len() < pixel_bytes {
            return None;
        }

        let mask_stride = width.div_ceil(32) * 4;
        let mask_bytes = mask_stride.checked_mul(height)?;
        let mut resource = Vec::with_capacity(40 + pixel_bytes + mask_bytes);
        push_u32(&mut resource, 40);
        let Ok(width_u32) = u32::try_from(width) else {
            return None;
        };
        let Ok(double_height_u32) = u32::try_from(height.checked_mul(2)?) else {
            return None;
        };
        let Ok(pixel_bytes_u32) = u32::try_from(pixel_bytes) else {
            return None;
        };
        push_u32(&mut resource, width_u32);
        push_u32(&mut resource, double_height_u32);
        push_u16(&mut resource, 1);
        push_u16(&mut resource, 32);
        push_u32(&mut resource, BI_RGB);
        push_u32(&mut resource, pixel_bytes_u32);
        push_u32(&mut resource, 0);
        push_u32(&mut resource, 0);
        push_u32(&mut resource, 0);
        push_u32(&mut resource, 0);

        let xor_start = resource.len();
        resource.resize(xor_start + pixel_bytes, 0);
        let destination = &mut resource[xor_start..xor_start + pixel_bytes];
        for row in 0..height {
            let source_row = height - row - 1;
            let source_start = source_row * width * 4;
            let destination_start = row * width * 4;
            for column in 0..width {
                let source = source_start + column * 4;
                let target = destination_start + column * 4;
                destination[target] = pixels[source + 2];
                destination[target + 1] = pixels[source + 1];
                destination[target + 2] = pixels[source];
                destination[target + 3] = pixels[source + 3];
            }
        }

        let mask_start = resource.len();
        resource.resize(mask_start + mask_bytes, 0);
        for row in 0..height {
            let source_row = height - row - 1;
            let source_start = source_row * width * 4;
            for column in 0..width {
                if pixels[source_start + column * 4 + 3] < 128 {
                    resource[mask_start + row * mask_stride + column / 8] |= 0x80 >> (column % 8);
                }
            }
        }

        let resource_len = u32::try_from(resource.len()).ok()?;
        let icon = unsafe {
            CreateIconFromResourceEx(
                resource.as_ptr(),
                resource_len,
                1,
                ICON_RESOURCE_VERSION,
                width_i32,
                height_i32,
                0,
            )
        };
        (icon != 0).then_some(icon)
    }

    fn push_u16(data: &mut Vec<u8>, value: u16) {
        data.extend_from_slice(&value.to_le_bytes());
    }

    fn push_u32(data: &mut Vec<u8>, value: u32) {
        data.extend_from_slice(&value.to_le_bytes());
    }
}

fn pack_flat_sprites_into(
    sprites: &[(PagedSpriteQuad, i64)],
    floats: &mut [f32],
    ints: &mut [i32],
) -> FlatSpriteSummary {
    debug_assert_eq!(floats.len(), sprites.len() * SPRITE_FLOAT_STRIDE);
    debug_assert_eq!(ints.len(), sprites.len() * SPRITE_INT_STRIDE);

    let mut has_blend_sprites = false;
    let mut has_runtime_cursor = false;

    for (index, &(entry, z)) in sprites.iter().enumerate() {
        let quad = entry.quad;
        let aw = entry.page_size[0] as f32;
        let ah = entry.page_size[1] as f32;
        let f = index * SPRITE_FLOAT_STRIDE;
        floats[f] = quad.rect[0];
        floats[f + 1] = quad.rect[1];
        floats[f + 2] = quad.rect[2];
        floats[f + 3] = quad.rect[3];
        floats[f + 4] = quad.uv[0] * aw;
        floats[f + 5] = quad.uv[1] * ah;
        floats[f + 6] = (quad.uv[2] - quad.uv[0]) * aw;
        floats[f + 7] = (quad.uv[3] - quad.uv[1]) * ah;
        floats[f + 8] = quad.tint[0];
        floats[f + 9] = quad.tint[1];
        floats[f + 10] = quad.tint[2];
        floats[f + 11] = quad.alpha;

        let i = index * SPRITE_INT_STRIDE;
        ints[i] = entry.page as i32;
        ints[i + 1] = quad.blend;
        ints[i + 2] = i32::try_from(z).unwrap_or(i32::MAX);
        ints[i + 3] = quad.number;

        if quad.blend != 0 {
            has_blend_sprites = true;
        }
        if matches!(quad.number, 2998 | 2999) && quad.alpha > 0.0 {
            has_runtime_cursor = true;
        }
    }

    FlatSpriteSummary {
        count: sprites.len(),
        has_blend_sprites,
        has_runtime_cursor,
    }
}

fn collect_sorted_text_entries(
    game_texts: &[TextQuad],
    choice_count: usize,
    message_run_count: usize,
    out: &mut Vec<(i64, TextEntrySource)>,
) {
    out.clear();
    for (index, text) in game_texts.iter().enumerate() {
        out.push((i64::from(text.number), TextEntrySource::Game(index)));
    }
    for index in 0..choice_count {
        out.push((UI_Z, TextEntrySource::Choice(index)));
    }
    for index in 0..message_run_count {
        out.push((UI_Z, TextEntrySource::Message(index)));
    }
    out.sort_by_key(|(z, _)| *z);
}

fn sprite_dict_paged(entry: &PagedSpriteQuad) -> VarDictionary {
    let mut dict = sprite_dict(&entry.quad, entry.page_size);
    dict.set("page", i64::from(entry.page));
    dict
}

#[allow(clippy::too_many_arguments)]
fn hash_draw_state(
    atlas_total_revision: u64,
    freeze: bool,
    transition_active: bool,
    save_ui_active: bool,
    choice_cursor: i64,
    ap: Option<(i32, i32)>,
    sprites: &[(PagedSpriteQuad, i64)],
    game_texts: &[TextQuad],
    choice_texts: &[TextQuad],
    message_runs: Option<&[MessageRun]>,
    overlays: &[ScreenOverlay],
    options: Option<&[String]>,
) -> u64 {
    let mut hasher = DefaultHasher::new();
    atlas_total_revision.hash(&mut hasher);
    freeze.hash(&mut hasher);
    transition_active.hash(&mut hasher);
    save_ui_active.hash(&mut hasher);
    choice_cursor.hash(&mut hasher);
    ap.hash(&mut hasher);

    sprites.len().hash(&mut hasher);
    for (entry, z) in sprites {
        entry.page.hash(&mut hasher);
        entry.page_size.hash(&mut hasher);
        entry.quad.number.hash(&mut hasher);
        for v in entry.quad.rect {
            v.to_bits().hash(&mut hasher);
        }
        for v in entry.quad.uv {
            v.to_bits().hash(&mut hasher);
        }
        entry.quad.alpha.to_bits().hash(&mut hasher);
        for v in entry.quad.tint {
            v.to_bits().hash(&mut hasher);
        }
        entry.quad.blend.hash(&mut hasher);
        z.hash(&mut hasher);
    }

    hash_text_quads(game_texts, &mut hasher);
    hash_text_quads(choice_texts, &mut hasher);

    match message_runs {
        None => 0u8.hash(&mut hasher),
        Some(runs) => {
            1u8.hash(&mut hasher);
            runs.len().hash(&mut hasher);
            for run in runs {
                run.text.hash(&mut hasher);
                for v in run.rect {
                    v.to_bits().hash(&mut hasher);
                }
                run.font_px.to_bits().hash(&mut hasher);
                run.colour.hash(&mut hasher);
                run.outline.hash(&mut hasher);
            }
        }
    }

    overlays.len().hash(&mut hasher);
    for overlay in overlays {
        match overlay.layer {
            OverlayLayer::Colour(rgb) => {
                0u8.hash(&mut hasher);
                rgb.hash(&mut hasher);
            }
            OverlayLayer::FrozenFrame => {
                1u8.hash(&mut hasher);
            }
        }
        overlay.alpha.to_bits().hash(&mut hasher);
    }

    match options {
        None => 0u8.hash(&mut hasher),
        Some(list) => {
            1u8.hash(&mut hasher);
            list.len().hash(&mut hasher);
            for option in list {
                option.hash(&mut hasher);
            }
        }
    }

    hasher.finish()
}

fn hash_text_quads(texts: &[TextQuad], hasher: &mut DefaultHasher) {
    texts.len().hash(hasher);
    for text in texts {
        text.number.hash(hasher);
        text.text.hash(hasher);
        for v in text.rect {
            v.to_bits().hash(hasher);
        }
        text.alpha.to_bits().hash(hasher);
        text.font_px.to_bits().hash(hasher);
        text.colour.hash(hasher);
        text.outline.hash(hasher);
        text.weight.hash(hasher);
    }
}

fn sprite_dict(quad: &SpriteQuad, atlas_size: [u32; 2]) -> VarDictionary {
    let mut dict = VarDictionary::new();
    dict.set("number", quad.number as i64);
    // CE237 draws the two gauge frames at 1994/1998 and then the decorative
    // sleeping overlay at 2000. The retail close-up shows the central sleeping
    // badge covering the inner endpoints of both frames, so keep WOLF's slot
    // order instead of lifting the frames above the decoration.
    let z = sprite_z(quad.number);
    dict.set("z", z);
    dict.set("blend", quad.blend as i64);
    dict.set("rect", rect2(quad.rect));
    dict.set(
        "src",
        Rect2::new(
            Vector2::new(
                quad.uv[0] * atlas_size[0] as f32,
                quad.uv[1] * atlas_size[1] as f32,
            ),
            Vector2::new(
                (quad.uv[2] - quad.uv[0]) * atlas_size[0] as f32,
                (quad.uv[3] - quad.uv[1]) * atlas_size[1] as f32,
            ),
        ),
    );
    dict.set("alpha", quad.alpha);
    dict.set("tint", tint_colour(quad.tint));
    dict
}

fn save_hit_dict(hit: &wolf_game::SaveSlotHit) -> VarDictionary {
    let mut out = VarDictionary::new();
    out.set("slot", hit.slot as i64);
    let path = GString::from(hit.path.to_string_lossy().as_ref());
    out.set("path", &path);
    out.set("x", hit.center[0] as i64);
    out.set("y", hit.center[1] as i64);
    out.set("occupied", hit.occupied);
    out.set("loading", hit.loading);
    out
}

fn sprite_z(number: i32) -> i64 {
    if matches!(number, 2998 | 2999) {
        return UI_Z + 100;
    }
    i64::from(number)
}

/// Draw order for the engine's own menu chrome (choice panel/text, message text and
/// cursor). It must sit above every picture slot, including the 12xxx save grid.
const UI_Z: i64 = 1_000_000;

fn text_dict(text: &TextQuad) -> VarDictionary {
    let mut dict = VarDictionary::new();
    dict.set("text", text.text.clone());
    dict.set("rect", rect2(text.rect));
    dict.set("alpha", text.alpha);
    dict.set("font_px", text.font_px);
    dict.set("colour", colour(text.colour));
    dict.set("outline", text.outline);
    dict.set("weight", i64::from(text.weight));
    // The front-end composites texts and sprites in one pass; without the slot number
    // every text was painted after every sprite, so the HUD (slots 200..252) floated on
    // top of the 12000-range save window instead of being covered by it.
    dict.set("number", i64::from(text.number));
    dict.set("z", i64::from(text.number));
    dict
}

fn message_run_dict(run: &MessageRun) -> VarDictionary {
    let mut dict = VarDictionary::new();
    dict.set("text", run.text.clone());
    // The shaping pass needs one em of slack so the last glyph does not wrap.
    let mut rect = run.rect;
    rect[2] += run.font_px;
    dict.set("rect", rect2(rect));
    dict.set("alpha", 1.0);
    dict.set("font_px", run.font_px);
    dict.set(
        "colour",
        colour(run.colour.unwrap_or(message::DEFAULT_COLOUR)),
    );
    dict.set("outline", run.outline);
    dict.set("weight", 700_i64);
    dict.set("z", UI_Z);
    dict
}

fn wait_state_name(wait: &WaitState) -> &'static str {
    match wait {
        WaitState::None => "none",
        WaitState::Frames(_) => "timer",
        WaitState::Message => "message",
        WaitState::MessageWithChoices { .. } => "message_choice",
        WaitState::Choice { .. } => "choice",
        WaitState::Child(_) => "child",
        WaitState::Key => "key",
    }
}

fn rect2(rect: [f32; 4]) -> Rect2 {
    Rect2::new(
        Vector2::new(rect[0], rect[1]),
        Vector2::new(rect[2], rect[3]),
    )
}

fn colour(rgb: [u8; 3]) -> Color {
    Color::from_rgba(
        f32::from(rgb[0]) / 255.0,
        f32::from(rgb[1]) / 255.0,
        f32::from(rgb[2]) / 255.0,
        1.0,
    )
}

fn tint_colour(rgb: [f32; 3]) -> Color {
    Color::from_rgba(rgb[0], rgb[1], rgb[2], 1.0)
}

/// CJK faces bundled next to the iOS executable. Godot tries the Bold file
/// before its system font; Regular is a metrics-only fallback for packages
/// that omit Bold.
#[cfg_attr(target_os = "android", allow(dead_code))]
const IOS_BUNDLED_FONT_METRIC_CANDIDATES: [&str; 2] =
    ["NotoSansCJKsc-Bold.otf", "NotoSansCJKsc-Regular.otf"];

/// Installs the game's real font metrics for text-picture anchor maths.
///
/// Desktop/iOS tries the bundled CJK faces, then `C:/Windows/Fonts/msyhbd.ttc` and
/// the data root's fallback faces. Android loads only `Lolita.ttf` from the data
/// root (the face Android `GameView` renders with) and never reads system CJK TTCs;
/// when it is missing or invalid, text layout keeps the em/half-em approximation.
fn install_font_metrics(game: &mut Game, root: &Path) {
    #[cfg(target_os = "android")]
    install_android_font_metrics(game, root);
    #[cfg(not(target_os = "android"))]
    {
        let mut candidates = Vec::new();
        for name in IOS_BUNDLED_FONT_METRIC_CANDIDATES {
            candidates.push(root.join(name));
        }
        candidates.push(PathBuf::from("C:/Windows/Fonts/msyhbd.ttc"));
        for name in [
            "◆GenJyuuGothicX-P-Bold.ttf",
            "07やさしさゴシックボールド.ttf",
        ] {
            candidates.push(root.join(name));
        }
        for path in candidates {
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            if game.set_font_metrics(bytes) {
                godot_print!("wolf-gdext: font metrics {}", path.display());
                return;
            }
        }
        godot_warn!("wolf-gdext: no usable font metrics found");
    }
}

#[cfg(any(target_os = "android", test))]
fn install_android_font_metrics(game: &mut Game, root: &Path) -> bool {
    let path = root.join("Lolita.ttf");
    let Ok(bytes) = std::fs::read(&path) else {
        #[cfg(not(test))]
        godot_warn!(
            "wolf-gdext: Android bundled font metrics {} unavailable; using em/half-em fallback",
            path.display()
        );
        return false;
    };
    let loaded = game.set_font_metrics(bytes);
    if loaded {
        #[cfg(not(test))]
        godot_print!("wolf-gdext: Android font metrics {}", path.display());
    } else {
        #[cfg(not(test))]
        godot_warn!(
            "wolf-gdext: Android bundled font metrics {} invalid; using em/half-em fallback",
            path.display()
        );
    }
    loaded
}

fn drain_atlas_warnings(atlas: &mut PagedAtlas, game: &mut Game) {
    drain_atlas_warnings_into(atlas, &mut game.diagnostics);
}

fn drain_atlas_warnings_into(atlas: &mut PagedAtlas, diagnostics: &mut BTreeMap<String, u64>) {
    for warning in atlas.take_warnings() {
        let count = diagnostics.entry(warning.clone()).or_insert(0);
        *count += 1;
        let seen = *count;
        if seen == 1 || seen.is_multiple_of(60) {
            #[cfg(not(test))]
            godot_warn!("wolf-gdext: {warning} (x{seen})");
            #[cfg(test)]
            let _ = (&warning, seen);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        asset_cache_limit, collect_sorted_text_entries, drain_atlas_warnings_into, hash_draw_state,
        install_android_font_metrics, pack_flat_sprites_into, replace_file_atomic_in_roots,
        sprite_z, titlebar_icon_size_supported, DiagnosticsSnapshot, FlatSpriteSummary,
        TextEntrySource, TitlebarIconCache, MAX_ASSET_CACHE_BYTES, MAX_TITLEBAR_ICON_CACHE_ENTRIES,
        MAX_TITLEBAR_ICON_DIMENSION, SPRITE_FLOAT_STRIDE, SPRITE_INT_STRIDE, UI_Z,
    };
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use wolf_game::atlas::{PagedSpriteQuad, SpriteQuad, TextQuad};
    use wolf_game::overlay::{OverlayLayer, ScreenOverlay};

    #[test]
    fn shared_status_frames_stay_below_the_sleeping_decoration() {
        assert!(sprite_z(1994) < sprite_z(2000));
        assert!(sprite_z(1998) < sprite_z(2000));
        assert_eq!(sprite_z(1996), 1996);
    }

    #[test]
    fn both_pointers_stay_above_every_game_picture_and_ui_text() {
        assert!(sprite_z(2998) > UI_Z);
        assert!(sprite_z(2999) > UI_Z);
        assert_eq!(sprite_z(2998), sprite_z(2999));
    }

    #[test]
    fn drain_atlas_warnings_records_full_misses_into_diagnostics() {
        let mut atlas = wolf_game::PagedAtlas::new();
        atlas.set_max_pages(4);
        let full = wolf_game::assets::ImageData::new(1024, 576, vec![255u8; 1024 * 576 * 4])
            .expect("1024x576 image");
        for idx in 0..4 {
            assert!(
                atlas
                    .add(&format!("Picture/layer_{idx}.png"), &full)
                    .is_some(),
                "first four dedicated pages must fit in max_pages=4"
            );
        }
        assert!(
            atlas.add("Picture/clothes_overflow.png", &full).is_none(),
            "fifth dedicated page in the same frame must report AtlasMissReason::Full"
        );
        let mut diagnostics = BTreeMap::new();
        drain_atlas_warnings_into(&mut atlas, &mut diagnostics);
        assert_eq!(
            diagnostics.get("atlas full: Picture/clothes_overflow.png"),
            Some(&1)
        );
        assert!(atlas.misses().is_empty());
    }

    #[test]
    fn android_font_metrics_reads_only_bundled_lolita_ttf() {
        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("crates/wolf-gdext lives below the repository root");
        let data_root = repo_root.join("work/Data");
        let font_src = data_root.join("Lolita.ttf");
        if !font_src.is_file() || !data_root.join("BasicData/CommonEvent.dat").is_file() {
            eprintln!("skipping android font metrics test: work/Data unavailable");
            return;
        }
        let Ok(font_bytes) = std::fs::read(&font_src) else {
            eprintln!("skipping android font metrics test: cannot read Lolita.ttf");
            return;
        };

        let base = std::env::temp_dir().join(format!(
            "wolf-gdext-android-font-{}-{}",
            std::process::id(),
            ATOMIC_TEST_SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&base);
        let valid_root = base.join("valid");
        let missing_root = base.join("missing");
        let invalid_root = base.join("invalid");
        let save_dir = base.join("save");
        for dir in [&valid_root, &missing_root, &invalid_root, &save_dir] {
            std::fs::create_dir_all(dir).expect("create font metric test dir");
        }
        std::fs::write(valid_root.join("Lolita.ttf"), &font_bytes).expect("write Lolita.ttf");
        std::fs::write(missing_root.join("NotoSansCJK-Bold.ttc"), &font_bytes)
            .expect("write decoy system-named font");
        std::fs::write(invalid_root.join("Lolita.ttf"), b"not a truetype font")
            .expect("write invalid Lolita.ttf");

        let mut game =
            wolf_game::Game::with_overlays_and_save_dir(&data_root, Vec::new(), &save_dir)
                .expect("open game with isolated save dir");
        assert!(game.font_metrics.is_none());
        assert!(install_android_font_metrics(&mut game, &valid_root));
        assert!(game.font_metrics.is_some());

        let mut fresh_game =
            wolf_game::Game::with_overlays_and_save_dir(&data_root, Vec::new(), &save_dir)
                .expect("open second game with isolated save dir");
        assert!(!install_android_font_metrics(
            &mut fresh_game,
            &missing_root
        ));
        assert!(fresh_game.font_metrics.is_none());
        assert!(!install_android_font_metrics(
            &mut fresh_game,
            &invalid_root
        ));
        assert!(fresh_game.font_metrics.is_none());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn asset_cache_limit_rejects_values_outside_the_safe_range() {
        assert_eq!(
            asset_cache_limit(128 * 1024 * 1024),
            Some(128 * 1024 * 1024)
        );
        assert_eq!(
            asset_cache_limit(MAX_ASSET_CACHE_BYTES),
            Some(MAX_ASSET_CACHE_BYTES as usize)
        );
        assert_eq!(asset_cache_limit(0), None);
        assert_eq!(asset_cache_limit(-1), None);
        assert_eq!(asset_cache_limit(MAX_ASSET_CACHE_BYTES + 1), None);
        assert_eq!(asset_cache_limit(i64::MAX), None);
    }

    #[test]
    fn titlebar_icon_size_rejects_zero_and_oversized_images() {
        assert!(titlebar_icon_size_supported(16, 16));
        assert!(titlebar_icon_size_supported(
            MAX_TITLEBAR_ICON_DIMENSION,
            MAX_TITLEBAR_ICON_DIMENSION
        ));
        assert!(!titlebar_icon_size_supported(0, 16));
        assert!(!titlebar_icon_size_supported(16, 0));
        assert!(!titlebar_icon_size_supported(-1, 16));
        assert!(!titlebar_icon_size_supported(
            MAX_TITLEBAR_ICON_DIMENSION + 1,
            16
        ));
        assert!(!titlebar_icon_size_supported(
            16,
            MAX_TITLEBAR_ICON_DIMENSION + 1
        ));
    }

    #[test]
    fn diagnostics_snapshot_rebuilds_only_when_signature_changes() {
        let mut snapshot = DiagnosticsSnapshot::default();
        let mut diagnostics = BTreeMap::new();
        assert!(!snapshot.refresh(&diagnostics));

        diagnostics.insert("first warning".to_owned(), 1);
        assert!(snapshot.refresh(&diagnostics));
        assert_eq!(snapshot.lines, ["1x first warning"]);
        assert!(!snapshot.refresh(&diagnostics));

        diagnostics.insert("second warning".to_owned(), 2);
        assert!(snapshot.refresh(&diagnostics));
        assert_eq!(snapshot.lines, ["1x first warning", "2x second warning"]);

        for index in 0..25 {
            diagnostics.insert(format!("warning {index}"), 1);
        }
        assert!(snapshot.refresh(&diagnostics));
        assert_eq!(snapshot.lines.len(), 20);
    }

    static ATOMIC_TEST_SERIAL: AtomicU64 = AtomicU64::new(0);

    fn atomic_scratch(label: &str) -> PathBuf {
        let serial = ATOMIC_TEST_SERIAL.fetch_add(1, Ordering::Relaxed);
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("crates/wolf-gdext lives below the repository root")
            .join("target/test-scratch/gdext-atomic")
            .join(format!("{label}-{}-{serial}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create atomic scratch dir");
        path
    }

    #[test]
    fn replace_file_atomic_allows_renames_inside_allowed_root() {
        let base = atomic_scratch("ok");
        let root = base.join("root");
        std::fs::create_dir_all(&root).expect("create root");
        let src = root.join("new.sav");
        let dst = root.join("slot1.sav");
        std::fs::write(&src, b"new-data").expect("write src");
        std::fs::write(&dst, b"old-data").expect("write dst");

        replace_file_atomic_in_roots(&src, &dst, std::slice::from_ref(&root))
            .expect("rename within allowed root");

        assert!(!src.exists());
        assert_eq!(std::fs::read(&dst).expect("read dst"), b"new-data");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn replace_file_atomic_rejects_parent_dir_components() {
        let base = atomic_scratch("dotdot");
        let root = base.join("root");
        let nested = root.join("sub");
        std::fs::create_dir_all(&nested).expect("create nested");
        let src = nested.join("a.sav");
        let dst = root.join("b.sav");
        std::fs::write(&src, b"a").expect("write src");

        let traversal_src = nested.join("..").join("sub").join("a.sav");
        let traversal_dst = nested.join("..").join("b.sav");
        assert!(
            replace_file_atomic_in_roots(&traversal_src, &dst, std::slice::from_ref(&root))
                .is_err()
        );
        assert!(
            replace_file_atomic_in_roots(&src, &traversal_dst, std::slice::from_ref(&root))
                .is_err()
        );
        assert!(src.is_file());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn replace_file_atomic_rejects_paths_outside_allowed_roots_and_cross_root_moves() {
        let base = atomic_scratch("outside");
        let root_a = base.join("root_a");
        let root_b = base.join("root_b");
        let outside = base.join("outside");
        std::fs::create_dir_all(&root_a).expect("create root_a");
        std::fs::create_dir_all(&root_b).expect("create root_b");
        std::fs::create_dir_all(&outside).expect("create outside");

        let in_a = root_a.join("a.sav");
        let in_b = root_b.join("b.sav");
        let out_file = outside.join("out.sav");
        std::fs::write(&in_a, b"a").expect("write a");
        std::fs::write(&out_file, b"out").expect("write out");

        let roots = vec![root_a.clone(), root_b.clone()];
        assert!(replace_file_atomic_in_roots(&in_a, &out_file, &roots).is_err());
        assert!(replace_file_atomic_in_roots(&out_file, &root_a.join("x.sav"), &roots).is_err());
        assert!(replace_file_atomic_in_roots(&in_a, &in_b, &roots).is_err());
        assert!(in_a.is_file());
        assert!(out_file.is_file());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn replace_file_atomic_rejects_symlink_source_and_destination() {
        let base = atomic_scratch("symlink");
        let root = base.join("root");
        std::fs::create_dir_all(&root).expect("create root");
        let real_file = root.join("real.sav");
        let dst_file = root.join("dst.sav");
        let link_src = root.join("link_src.sav");
        let link_dst = root.join("link_dst.sav");
        std::fs::write(&real_file, b"real").expect("write real");
        std::fs::write(&dst_file, b"dst").expect("write dst");

        #[cfg(unix)]
        let created_src = std::os::unix::fs::symlink(&real_file, &link_src);
        #[cfg(windows)]
        let created_src = std::os::windows::fs::symlink_file(&real_file, &link_src);

        if created_src.is_ok() {
            assert!(replace_file_atomic_in_roots(
                &link_src,
                &dst_file,
                std::slice::from_ref(&root)
            )
            .is_err());
            assert_eq!(std::fs::read(&dst_file).expect("read dst"), b"dst");
        }

        #[cfg(unix)]
        let created_dst = std::os::unix::fs::symlink(&real_file, &link_dst);
        #[cfg(windows)]
        let created_dst = std::os::windows::fs::symlink_file(&real_file, &link_dst);

        if created_dst.is_ok() {
            assert!(replace_file_atomic_in_roots(
                &dst_file,
                &link_dst,
                std::slice::from_ref(&root)
            )
            .is_err());
            assert_eq!(std::fs::read(&real_file).expect("read real"), b"real");
            assert_eq!(std::fs::read(&dst_file).expect("read dst"), b"dst");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn titlebar_icon_cache_caps_entries_and_evicts_oldest() {
        let mut cache = TitlebarIconCache::new();
        for i in 1..=MAX_TITLEBAR_ICON_CACHE_ENTRIES {
            assert_eq!(cache.insert(i as u64, (i * 10) as isize), None);
        }
        // Touch entry 1 so entry 2 becomes the oldest untouched item.
        assert_eq!(cache.get(1), Some(10));
        assert_eq!(
            cache.insert((MAX_TITLEBAR_ICON_CACHE_ENTRIES + 1) as u64, 999),
            Some(20)
        );
        assert_eq!(cache.get(2), None);
        assert_eq!(cache.get(1), Some(10));
        assert_eq!(
            cache.get((MAX_TITLEBAR_ICON_CACHE_ENTRIES + 1) as u64),
            Some(999)
        );
        assert_eq!(cache.insert(1, 100), Some(10));
        assert_eq!(cache.get(1), Some(100));
    }

    #[test]
    fn hash_draw_state_tracks_every_visual_field() {
        let sprite = PagedSpriteQuad {
            page: 0,
            page_size: [1024, 1024],
            quad: SpriteQuad {
                number: 10,
                rect: [1.0, 2.0, 3.0, 4.0],
                uv: [0.0, 0.0, 0.5, 0.5],
                alpha: 1.0,
                tint: [1.0, 1.0, 1.0],
                blend: 0,
            },
        };
        let text = TextQuad {
            number: 10,
            text: "hi".to_owned(),
            rect: [0.0, 0.0, 20.0, 20.0],
            alpha: 1.0,
            font_px: 20.0,
            colour: [255, 255, 255],
            outline: false,
            weight: 700,
        };
        let overlay = ScreenOverlay {
            layer: OverlayLayer::Colour([0, 0, 0]),
            alpha: 0.5,
        };
        let opts = vec!["a".to_owned()];

        let base = hash_draw_state(
            1,
            false,
            false,
            false,
            0,
            Some((10, 20)),
            &[(sprite, 10)],
            std::slice::from_ref(&text),
            &[],
            None,
            &[overlay],
            Some(&opts),
        );
        let same = hash_draw_state(
            1,
            false,
            false,
            false,
            0,
            Some((10, 20)),
            &[(sprite, 10)],
            std::slice::from_ref(&text),
            &[],
            None,
            &[overlay],
            Some(&opts),
        );
        assert_eq!(base, same);

        let mut moved_page = sprite;
        moved_page.page = 1;
        assert_ne!(
            base,
            hash_draw_state(
                1,
                false,
                false,
                false,
                0,
                Some((10, 20)),
                &[(moved_page, 10)],
                std::slice::from_ref(&text),
                &[],
                None,
                &[overlay],
                Some(&opts),
            )
        );
        assert_ne!(
            base,
            hash_draw_state(
                2,
                false,
                false,
                false,
                0,
                Some((10, 20)),
                &[(sprite, 10)],
                std::slice::from_ref(&text),
                &[],
                None,
                &[overlay],
                Some(&opts),
            )
        );
        assert_ne!(
            base,
            hash_draw_state(
                1,
                false,
                false,
                true,
                0,
                Some((10, 20)),
                &[(sprite, 10)],
                std::slice::from_ref(&text),
                &[],
                None,
                &[overlay],
                Some(&opts),
            )
        );
        assert_ne!(
            base,
            hash_draw_state(
                1,
                false,
                false,
                false,
                1,
                Some((10, 20)),
                &[(sprite, 10)],
                std::slice::from_ref(&text),
                &[],
                None,
                &[overlay],
                Some(&opts),
            )
        );
        assert_ne!(
            base,
            hash_draw_state(
                1,
                false,
                false,
                false,
                0,
                Some((11, 20)),
                &[(sprite, 10)],
                std::slice::from_ref(&text),
                &[],
                None,
                &[overlay],
                Some(&opts),
            )
        );
        assert_ne!(
            base,
            hash_draw_state(
                1,
                false,
                false,
                false,
                0,
                Some((10, 20)),
                &[(sprite, 99)],
                std::slice::from_ref(&text),
                &[],
                None,
                &[overlay],
                Some(&opts),
            )
        );
        assert_ne!(
            base,
            hash_draw_state(
                1,
                false,
                false,
                false,
                0,
                Some((10, 20)),
                &[(sprite, 10)],
                &[],
                std::slice::from_ref(&text),
                None,
                &[overlay],
                Some(&opts),
            )
        );
    }

    #[test]
    fn flat_sprite_packing_writes_sorted_stride_layout() {
        let make_sprite = |page: u32,
                           page_size: [u32; 2],
                           number: i32,
                           rect: [f32; 4],
                           uv: [f32; 4],
                           tint: [f32; 3],
                           alpha: f32,
                           blend: i32| PagedSpriteQuad {
            page,
            page_size,
            quad: SpriteQuad {
                number,
                rect,
                uv,
                alpha,
                tint,
                blend,
            },
        };

        let mut sprites = vec![
            (
                make_sprite(
                    1,
                    [2048, 1024],
                    500,
                    [10.0, 20.0, 300.0, 400.0],
                    [0.25, 0.5, 0.75, 1.0],
                    [0.5, 0.6, 0.7],
                    0.75,
                    0,
                ),
                sprite_z(500),
            ),
            (
                make_sprite(
                    0,
                    [1024, 1024],
                    100,
                    [1.0, 2.0, 3.0, 4.0],
                    [0.0, 0.0, 0.5, 0.25],
                    [1.0, 1.0, 1.0],
                    1.0,
                    0,
                ),
                100,
            ),
            (
                make_sprite(
                    2,
                    [1024, 512],
                    101,
                    [5.0, 6.0, 7.0, 8.0],
                    [0.5, 0.25, 1.0, 0.75],
                    [0.2, 0.3, 0.4],
                    0.5,
                    2,
                ),
                100,
            ),
            (
                make_sprite(
                    0,
                    [1024, 1024],
                    2999,
                    [40.0, 50.0, 32.0, 32.0],
                    [0.0, 0.0, 0.03125, 0.03125],
                    [1.0, 1.0, 1.0],
                    1.0,
                    0,
                ),
                sprite_z(2999),
            ),
            (
                make_sprite(
                    0,
                    [1024, 1024],
                    77,
                    [100.0, 120.0, 200.0, 60.0],
                    [0.125, 0.25, 0.375, 0.5],
                    [0.9, 0.8, 0.7],
                    0.9,
                    0,
                ),
                UI_Z,
            ),
        ];

        sprites.sort_by_key(|(_, z)| *z);
        let mut floats = vec![0.0_f32; sprites.len() * SPRITE_FLOAT_STRIDE];
        let mut ints = vec![0_i32; sprites.len() * SPRITE_INT_STRIDE];
        let summary = pack_flat_sprites_into(&sprites, &mut floats, &mut ints);

        assert_eq!(
            summary,
            FlatSpriteSummary {
                count: 5,
                has_blend_sprites: true,
                has_runtime_cursor: true,
            }
        );

        // Stable z-order: z=100 (100 then 101), z=500, z=UI_Z (77), z=UI_Z+100 (2999).
        let numbers: Vec<i32> = (0..5)
            .map(|idx| ints[idx * SPRITE_INT_STRIDE + 3])
            .collect();
        assert_eq!(numbers, vec![100, 101, 500, 77, 2999]);

        // Verify slot 1 (number=101, page=2, blend=2, z=100, page_size=[1024, 512]).
        assert_eq!(
            &ints[SPRITE_INT_STRIDE..2 * SPRITE_INT_STRIDE],
            &[2, 2, 100, 101]
        );
        assert_eq!(
            &floats[SPRITE_FLOAT_STRIDE..2 * SPRITE_FLOAT_STRIDE],
            &[
                5.0, 6.0, 7.0, 8.0, // dst rect
                512.0, 128.0, 512.0, 256.0, // src rect in page pixels
                0.2, 0.3, 0.4, 0.5, // tint + alpha
            ]
        );

        // Verify slot 2 (number=500, page=1, blend=0, z=500, page_size=[2048, 1024]).
        assert_eq!(
            &ints[2 * SPRITE_INT_STRIDE..3 * SPRITE_INT_STRIDE],
            &[1, 0, 500, 500]
        );
        assert_eq!(
            &floats[2 * SPRITE_FLOAT_STRIDE..3 * SPRITE_FLOAT_STRIDE],
            &[
                10.0, 20.0, 300.0, 400.0, // dst rect
                512.0, 512.0, 1024.0, 512.0, // src rect in page pixels
                0.5, 0.6, 0.7, 0.75, // tint + alpha
            ]
        );

        // Verify overridden UI_Z slot (number=77, z=UI_Z) and runtime cursor (number=2999).
        assert_eq!(
            &ints[3 * SPRITE_INT_STRIDE..4 * SPRITE_INT_STRIDE],
            &[0, 0, UI_Z as i32, 77]
        );
        assert_eq!(
            &ints[4 * SPRITE_INT_STRIDE..5 * SPRITE_INT_STRIDE],
            &[0, 0, (UI_Z + 100) as i32, 2999]
        );
    }

    #[test]
    fn flat_sprite_packing_tracks_blend_and_cursor_flags() {
        let sprite = |number: i32, alpha: f32, blend: i32| {
            (
                PagedSpriteQuad {
                    page: 0,
                    page_size: [1024, 1024],
                    quad: SpriteQuad {
                        number,
                        rect: [0.0, 0.0, 16.0, 16.0],
                        uv: [0.0, 0.0, 0.125, 0.125],
                        alpha,
                        tint: [1.0, 1.0, 1.0],
                        blend,
                    },
                },
                sprite_z(number),
            )
        };

        let empty = pack_flat_sprites_into(&[], &mut [], &mut []);
        assert_eq!(empty, FlatSpriteSummary::default());

        let hidden_cursor = [sprite(10, 1.0, 0), sprite(2998, 0.0, 0)];
        let mut floats = vec![0.0; 2 * SPRITE_FLOAT_STRIDE];
        let mut ints = vec![0; 2 * SPRITE_INT_STRIDE];
        let summary = pack_flat_sprites_into(&hidden_cursor, &mut floats, &mut ints);
        assert_eq!(
            summary,
            FlatSpriteSummary {
                count: 2,
                has_blend_sprites: false,
                has_runtime_cursor: false,
            }
        );

        let visible_cursor = [sprite(2998, 0.25, 0)];
        let summary = pack_flat_sprites_into(
            &visible_cursor,
            &mut floats[..SPRITE_FLOAT_STRIDE],
            &mut ints[..SPRITE_INT_STRIDE],
        );
        assert_eq!(
            summary,
            FlatSpriteSummary {
                count: 1,
                has_blend_sprites: false,
                has_runtime_cursor: true,
            }
        );

        let blended = [sprite(42, 1.0, 3)];
        let summary = pack_flat_sprites_into(
            &blended,
            &mut floats[..SPRITE_FLOAT_STRIDE],
            &mut ints[..SPRITE_INT_STRIDE],
        );
        assert_eq!(
            summary,
            FlatSpriteSummary {
                count: 1,
                has_blend_sprites: true,
                has_runtime_cursor: false,
            }
        );
    }

    #[test]
    fn text_entries_sort_stably_across_layers() {
        let make_text = |number: i32| TextQuad {
            number,
            text: format!("t{number}"),
            rect: [0.0, 0.0, 10.0, 10.0],
            alpha: 1.0,
            font_px: 18.0,
            colour: [255, 255, 255],
            outline: false,
            weight: 700,
        };
        let game_texts = [
            make_text(12000),
            make_text(200),
            make_text(200),
            make_text(UI_Z as i32),
        ];
        let mut sorted = Vec::new();
        collect_sorted_text_entries(&game_texts, 2, 2, &mut sorted);

        assert_eq!(
            sorted,
            vec![
                (200, TextEntrySource::Game(1)),
                (200, TextEntrySource::Game(2)),
                (12000, TextEntrySource::Game(0)),
                (UI_Z, TextEntrySource::Game(3)),
                (UI_Z, TextEntrySource::Choice(0)),
                (UI_Z, TextEntrySource::Choice(1)),
                (UI_Z, TextEntrySource::Message(0)),
                (UI_Z, TextEntrySource::Message(1)),
            ]
        );
    }
}
