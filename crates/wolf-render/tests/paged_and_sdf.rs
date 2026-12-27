//! Offscreen GPU integration tests for M0 `wolf-render` upgrades:
//!
//! * Multi-page atlas GPU pool (upload, same-size texture reuse, clear, bounds check)
//! * Four sprite blend modes (`Normal`, `Add`, `Sub`, `Mul`, including WOLF `Mul` opacity rule)
//! * Z-interleaved multi-page sprites and multi-layer texts inside one logical pass
//! * 2D SDF vector primitives (rounded rect + border, circle, ring) and integer scissor clipping
//! * Zero-copy `SharedFontBytes` font loading
//! * `EyeCareMode` GPU multiply filter (leaving `capture_rgba` untinted) and surface/device-lost APIs

use std::path::PathBuf;
use std::sync::Arc;

use wolf_render::{
    BlendMode, EyeCareMode, LayeredText, PagedSprite, RenderError, Renderer, SdfBatch,
    SdfPrimitive, SharedFontBytes, SpriteInstance, TextItem, LOGICAL_H, LOGICAL_W, MAX_ATLAS_PAGES,
};

fn offscreen_or_skip() -> Option<Renderer> {
    match Renderer::new_offscreen() {
        Ok(renderer) => Some(renderer),
        Err(err) => {
            eprintln!("skipping GPU test: {err}");
            None
        }
    }
}

fn solid_atlas(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut buf = vec![0u8; (w * h * 4) as usize];
    for px in buf.chunks_exact_mut(4) {
        px.copy_from_slice(&rgba);
    }
    buf
}

fn pixel(pixels: &[u8], x: u32, y: u32) -> [u8; 4] {
    let i = ((y * LOGICAL_W + x) * 4) as usize;
    [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
}

fn find_test_font() -> Option<Vec<u8>> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..");
    let windir = std::env::var_os("WINDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("C:/Windows"));
    let candidates = [
        root.join("work/Data/Fonts/Lolita.ttf"),
        root.join("work/full/Data/Fonts/Lolita.ttf"),
        windir.join("Fonts/msyhbd.ttc"),
        windir.join("Fonts/arial.ttf"),
        windir.join("Fonts/segoeui.ttf"),
        PathBuf::from("/System/Library/Fonts/PingFang.ttc"),
        PathBuf::from("/System/Library/Fonts/STHeiti Medium.ttc"),
        PathBuf::from("/Library/Fonts/Arial Unicode.ttf"),
        PathBuf::from("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc"),
        PathBuf::from("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"),
    ];
    for path in candidates {
        if let Ok(bytes) = std::fs::read(&path) {
            if !bytes.is_empty() {
                return Some(bytes);
            }
        }
    }
    eprintln!("skipping font-dependent test: no system or game font found");
    None
}

#[test]
fn multi_page_atlas_uploads_reuses_same_size_and_clears() {
    let Some(mut renderer) = offscreen_or_skip() else {
        return;
    };

    assert_eq!(renderer.atlas_page_count(), 0);
    assert_eq!(renderer.atlas_page_size(0), None);
    assert_eq!(renderer.atlas_allocation_count(), 0);

    // Out-of-range page index must be rejected cleanly.
    assert!(matches!(
        renderer.set_atlas_page(MAX_ATLAS_PAGES, &[0; 16], 2, 2),
        Err(RenderError::AtlasPageOutOfRange {
            page: MAX_ATLAS_PAGES,
            max: MAX_ATLAS_PAGES
        })
    ));

    // Page 0 = red 32x32, Page 2 = green 64x32.
    let red = solid_atlas(32, 32, [255, 0, 0, 255]);
    let blue = solid_atlas(32, 32, [0, 0, 255, 255]);
    let green = solid_atlas(64, 32, [0, 255, 0, 255]);

    renderer.set_atlas_page(0, &red, 32, 32).unwrap();
    assert_eq!(renderer.atlas_page_count(), 1);
    assert_eq!(renderer.atlas_page_size(0), Some([32, 32]));
    assert_eq!(renderer.atlas_size(), [32, 32]);
    assert_eq!(renderer.atlas_allocation_count(), 1);

    // Re-uploading page 0 with identical dimensions must reuse the existing GPU texture.
    renderer.set_atlas_page(0, &blue, 32, 32).unwrap();
    assert_eq!(renderer.atlas_allocation_count(), 1);

    // Uploading page 2 allocates a second texture.
    renderer.set_atlas_page(2, &green, 64, 32).unwrap();
    assert_eq!(renderer.atlas_page_count(), 2);
    assert_eq!(renderer.atlas_page_size(1), None);
    assert_eq!(renderer.atlas_page_size(2), Some([64, 32]));
    assert_eq!(renderer.atlas_allocation_count(), 2);

    // Draw from both page 0 (blue) and page 2 (green) in one paged scene.
    renderer.draw_paged_scene(
        &[
            PagedSprite {
                page: 0,
                blend: BlendMode::Normal,
                z: 0,
                instance: SpriteInstance::new([0.0, 0.0, 200.0, 200.0], [0.0, 0.0, 1.0, 1.0]),
            },
            PagedSprite {
                page: 2,
                blend: BlendMode::Normal,
                z: 0,
                instance: SpriteInstance::new([250.0, 0.0, 200.0, 200.0], [0.0, 0.0, 1.0, 1.0]),
            },
        ],
        &[],
    );
    renderer.present();
    let pixels = renderer.capture_rgba().expect("readback");
    assert_eq!(pixel(&pixels, 50, 50), [0, 0, 255, 255]);
    assert_eq!(pixel(&pixels, 300, 50), [0, 255, 0, 255]);

    // Changing dimensions on page 0 reallocates that page's texture.
    let yellow_big = solid_atlas(64, 64, [255, 255, 0, 255]);
    renderer.set_atlas_page(0, &yellow_big, 64, 64).unwrap();
    assert_eq!(renderer.atlas_allocation_count(), 3);
    assert_eq!(renderer.atlas_page_size(0), Some([64, 64]));

    // Clearing removes all pages and restores the default [1, 1] fallback size.
    renderer.clear_atlas_pages();
    assert_eq!(renderer.atlas_page_count(), 0);
    assert_eq!(renderer.atlas_page_size(0), None);
    assert_eq!(renderer.atlas_size(), [1, 1]);
}

#[test]
fn all_four_blend_modes_match_wolf_semantics() {
    assert_eq!(BlendMode::from_wolf(0), BlendMode::Normal);
    assert_eq!(BlendMode::from_wolf(1), BlendMode::Add);
    assert_eq!(BlendMode::from_wolf(2), BlendMode::Sub);
    assert_eq!(BlendMode::from_wolf(3), BlendMode::Mul);
    assert_eq!(BlendMode::from_wolf(99), BlendMode::Normal);
    assert_eq!(BlendMode::from_wolf(-1), BlendMode::Normal);

    let Some(mut renderer) = offscreen_or_skip() else {
        return;
    };

    // Page 0: opaque grey base (200, 100, 50).
    renderer
        .set_atlas_page(0, &solid_atlas(16, 16, [200, 100, 50, 255]), 16, 16)
        .unwrap();
    // Page 1: left half opaque (128, 128, 128, 255), right half transparent (0, 0, 0, 0).
    let mut mul_tex = vec![0u8; (16 * 16 * 4) as usize];
    for y in 0..16 {
        for x in 0..8 {
            let i = ((y * 16 + x) * 4) as usize;
            mul_tex[i..i + 4].copy_from_slice(&[128, 128, 128, 255]);
        }
    }
    renderer.set_atlas_page(1, &mul_tex, 16, 16).unwrap();
    // Page 2: opaque white (255, 255, 255, 255) for Add / Sub tint tests.
    renderer
        .set_atlas_page(2, &solid_atlas(16, 16, [255, 255, 255, 255]), 16, 16)
        .unwrap();

    let full_uv = [0.0, 0.0, 1.0, 1.0];
    let left_uv = [0.0, 0.0, 0.5, 1.0];
    let right_uv = [0.5, 0.0, 1.0, 1.0];

    let sprites = [
        // Base background across the entire canvas (200, 100, 50).
        PagedSprite {
            page: 0,
            blend: BlendMode::Normal,
            z: 0,
            instance: SpriteInstance::new([0.0, 0.0, LOGICAL_W as f32, LOGICAL_H as f32], full_uv),
        },
        // Add region [0..200]: add (100, 100, 100) at alpha 0.5 -> +50 => (250, 150, 100).
        PagedSprite {
            page: 2,
            blend: BlendMode::Add,
            z: 10,
            instance: SpriteInstance::new([0.0, 0.0, 200.0, 200.0], full_uv)
                .with_tint_rgb(100.0 / 255.0, 100.0 / 255.0, 100.0 / 255.0)
                .with_alpha(0.5),
        },
        // Sub region [200..400]: subtract (80, 120, 20) at alpha 1.0 => (120, 0, 30).
        PagedSprite {
            page: 2,
            blend: BlendMode::Sub,
            z: 10,
            instance: SpriteInstance::new([200.0, 0.0, 200.0, 200.0], full_uv)
                .with_tint_rgb(80.0 / 255.0, 120.0 / 255.0, 20.0 / 255.0)
                .with_alpha(1.0),
        },
        // Mul region [400..600]: multiply by 128/255 with picture alpha = 0.0!
        // WOLF manual: Mul ignores picture opacity, so result must be ~ (100, 50, 25), NOT unchanged!
        PagedSprite {
            page: 1,
            blend: BlendMode::Mul,
            z: 10,
            instance: SpriteInstance::new([400.0, 0.0, 200.0, 200.0], left_uv).with_alpha(0.0),
        },
        // Mul transparent texel region [600..800]: texel.a == 0 must leave destination untouched!
        PagedSprite {
            page: 1,
            blend: BlendMode::Mul,
            z: 10,
            instance: SpriteInstance::new([600.0, 0.0, 200.0, 200.0], right_uv).with_alpha(1.0),
        },
    ];

    renderer.draw_paged_scene(&sprites, &[]);
    renderer.present();
    let pixels = renderer.capture_rgba().expect("readback");

    let add_px = pixel(&pixels, 100, 100);
    assert!((249..=251).contains(&add_px[0]), "Add R: {add_px:?}");
    assert!((149..=151).contains(&add_px[1]), "Add G: {add_px:?}");
    assert!((99..=101).contains(&add_px[2]), "Add B: {add_px:?}");
    assert_eq!(add_px[3], 255);

    let sub_px = pixel(&pixels, 300, 100);
    assert!((119..=121).contains(&sub_px[0]), "Sub R: {sub_px:?}");
    assert_eq!(sub_px[1], 0, "Sub G should clamp to 0: {sub_px:?}");
    assert!((29..=31).contains(&sub_px[2]), "Sub B: {sub_px:?}");
    assert_eq!(sub_px[3], 255);

    let mul_px = pixel(&pixels, 500, 100);
    assert!(
        (99..=102).contains(&mul_px[0]),
        "Mul R must ignore picture alpha=0.0 (200 * 128/255 ≈ 100), got {mul_px:?}"
    );
    assert!((49..=52).contains(&mul_px[1]), "Mul G: {mul_px:?}");
    assert!((24..=26).contains(&mul_px[2]), "Mul B: {mul_px:?}");
    assert_eq!(mul_px[3], 255);

    let mul_transparent_px = pixel(&pixels, 700, 100);
    assert_eq!(
        mul_transparent_px,
        [200, 100, 50, 255],
        "transparent texels in a Mul sprite must leave dst intact"
    );
}

#[test]
fn z_interleaving_occludes_lower_text_and_keeps_upper_text_visible() {
    let Some(font) = find_test_font() else {
        return;
    };
    let Some(mut renderer) = offscreen_or_skip() else {
        return;
    };

    // Load font via zero-copy SharedFontBytes to exercise both features together.
    let shared: SharedFontBytes = Arc::new(font);
    renderer.set_font_source(shared).unwrap();
    assert!(renderer.has_font());

    // Page 0: dark green background, Page 1: opaque solid blue occluder.
    renderer
        .set_atlas_page(0, &solid_atlas(16, 16, [0, 40, 0, 255]), 16, 16)
        .unwrap();
    renderer
        .set_atlas_page(1, &solid_atlas(16, 16, [0, 0, 200, 255]), 16, 16)
        .unwrap();

    let covered_rect = [40.0, 40.0, 240.0, 180.0];
    let top_rect = [360.0, 40.0, 240.0, 180.0];

    // Intentionally pass out-of-order Z values to verify sorting and coalescing.
    let sprites = [
        // Z=30 opaque blue covers BOTH text rects.
        PagedSprite {
            page: 1,
            blend: BlendMode::Normal,
            z: 30,
            instance: SpriteInstance::new([20.0, 20.0, 620.0, 240.0], [0.0, 0.0, 1.0, 1.0]),
        },
        // Z=10 background sprite.
        PagedSprite {
            page: 0,
            blend: BlendMode::Normal,
            z: 10,
            instance: SpriteInstance::new(
                [0.0, 0.0, LOGICAL_W as f32, LOGICAL_H as f32],
                [0.0, 0.0, 1.0, 1.0],
            ),
        },
    ];
    let texts = [
        // Z=40 white "M" must appear ABOVE the Z=30 blue occluder.
        LayeredText {
            z: 40,
            item: TextItem::new("M", top_rect, 96.0).with_colour([255, 255, 255]),
        },
        // Z=20 white "M" must be COMPLETELY COVERED by the Z=30 blue occluder.
        LayeredText {
            z: 20,
            item: TextItem::new("M", covered_rect, 96.0).with_colour([255, 255, 255]),
        },
    ];

    renderer.draw_paged_scene(&sprites, &texts);
    renderer.present();
    let pixels = renderer.capture_rgba().expect("readback");

    let count_white = |buf: &[u8], x0: u32, y0: u32, x1: u32, y1: u32| -> usize {
        let mut n = 0;
        for y in y0..y1 {
            for x in x0..x1 {
                let p = pixel(buf, x, y);
                if p[0] > 200 && p[1] > 200 && p[2] > 200 {
                    n += 1;
                }
            }
        }
        n
    };

    assert_eq!(
        count_white(&pixels, 40, 40, 280, 220),
        0,
        "Z=20 text must be completely hidden behind Z=30 opaque sprite"
    );
    assert_eq!(pixel(&pixels, 100, 100), [0, 0, 200, 255]);
    assert!(
        count_white(&pixels, 360, 40, 600, 220) > 50,
        "Z=40 text must render on top of Z=30 opaque sprite"
    );

    // Clearing paged scene empties the frame cleanly.
    renderer.clear_paged_scene();
    renderer.present();
    let cleared = renderer.capture_rgba().expect("readback");
    assert_eq!(pixel(&cleared, 100, 100), [0, 0, 0, 255]);
    assert_eq!(count_white(&cleared, 360, 40, 600, 220), 0);
}

#[test]
fn sdf_primitives_and_integer_scissor_clipping_render_accurately() {
    let Some(mut renderer) = offscreen_or_skip() else {
        return;
    };

    // Rounded rect with fill + border, filled circle, hollow ring, and scissor-clipped bar.
    let rounded = SdfPrimitive::rounded_rect(
        [40.0, 40.0, 160.0, 100.0],
        24.0,
        [0.0, 1.0, 0.0, 1.0], // green fill
        6.0,
        [1.0, 0.0, 0.0, 1.0], // red border
    );
    let circle = SdfPrimitive::circle([320.0, 120.0], 40.0, [0.0, 0.0, 1.0, 1.0]);
    let ring = SdfPrimitive::ring([480.0, 120.0], 40.0, 8.0, [1.0, 1.0, 0.0, 1.0]);
    let clipped_bar = SdfPrimitive::rounded_rect(
        [0.0, 300.0, 500.0, 60.0],
        0.0,
        [1.0, 0.0, 1.0, 1.0],
        0.0,
        [0.0; 4],
    );

    renderer.draw(&[]);
    renderer.set_logical_sdf(&[
        SdfBatch::new(vec![rounded, circle, ring]),
        SdfBatch::clipped([100, 310, 80, 40], vec![clipped_bar]),
        // Out-of-bounds scissor must be skipped cleanly without validation errors.
        SdfBatch::clipped([2000, 2000, 100, 100], vec![clipped_bar]),
    ]);
    renderer.present();
    let pixels = renderer.capture_rgba().expect("readback");

    // Rounded rect: interior is green, top border centre is red, outer corner is rounded away (black).
    assert_eq!(
        pixel(&pixels, 120, 90),
        [0, 255, 0, 255],
        "rounded rect fill"
    );
    assert_eq!(
        pixel(&pixels, 120, 42),
        [255, 0, 0, 255],
        "rounded rect border"
    );
    assert_eq!(
        pixel(&pixels, 42, 42),
        [0, 0, 0, 255],
        "rounded corner outside radius=24 must remain untouched"
    );

    // Circle: centre is blue, bounding-box corner outside radius is black.
    assert_eq!(
        pixel(&pixels, 320, 120),
        [0, 0, 255, 255],
        "circle interior"
    );
    assert_eq!(
        pixel(&pixels, 282, 82),
        [0, 0, 0, 255],
        "outside circle corner must remain black"
    );

    // Ring: centre is hollow (black), stroke at radius ~36 is yellow, outside is black.
    assert_eq!(
        pixel(&pixels, 480, 120),
        [0, 0, 0, 255],
        "ring interior must be hollow"
    );
    assert_eq!(
        pixel(&pixels, 480 + 36, 120),
        [255, 255, 0, 255],
        "ring stroke"
    );
    assert_eq!(
        pixel(&pixels, 480 + 48, 120),
        [0, 0, 0, 255],
        "outside ring"
    );

    // Scissor-clipped bar: inside [100..180, 310..350] is magenta; outside is untouched black.
    assert_eq!(
        pixel(&pixels, 140, 330),
        [255, 0, 255, 255],
        "inside scissor"
    );
    assert_eq!(
        pixel(&pixels, 50, 330),
        [0, 0, 0, 255],
        "left of scissor must be untouched"
    );
    assert_eq!(
        pixel(&pixels, 220, 330),
        [0, 0, 0, 255],
        "right of scissor must be untouched"
    );
    assert_eq!(
        pixel(&pixels, 140, 302),
        [0, 0, 0, 255],
        "above scissor must be untouched"
    );
    assert_eq!(
        pixel(&pixels, 140, 355),
        [0, 0, 0, 255],
        "below scissor must be untouched"
    );

    // Clearing logical SDF removes it on the next frame.
    renderer.clear_logical_sdf();
    renderer.present();
    let cleared = renderer.capture_rgba().expect("readback");
    assert_eq!(pixel(&cleared, 120, 90), [0, 0, 0, 255]);
}

#[test]
fn eye_care_filter_and_surface_lifecycle_work_offscreen() {
    assert_eq!(EyeCareMode::Off.tint(), None);
    assert_eq!(EyeCareMode::WarmPaper.tint(), Some([0.96, 0.92, 0.84]));
    assert_eq!(EyeCareMode::Night.tint(), Some([0.78, 0.76, 0.72]));
    assert_eq!(
        EyeCareMode::Custom([0.5, 0.6, 0.7]).tint(),
        Some([0.5, 0.6, 0.7])
    );

    let Some(mut renderer) = offscreen_or_skip() else {
        return;
    };

    // Offscreen surface lifecycle checks.
    assert!(!renderer.has_surface());
    assert!(!renderer.is_device_lost());
    assert!(!renderer.take_device_lost());

    renderer
        .set_atlas(&solid_atlas(16, 16, [255, 255, 255, 255]), 16, 16)
        .unwrap();
    // Detaching surface preserves GPU device and uploaded atlas pages.
    renderer.detach_surface();
    assert!(!renderer.has_surface());
    assert_eq!(renderer.atlas_page_count(), 1);
    assert_eq!(renderer.atlas_page_size(0), Some([16, 16]));

    // Draw white on left half, leave right half black.
    renderer.draw(&[SpriteInstance::new(
        [0.0, 0.0, 512.0, LOGICAL_H as f32],
        [0.0, 0.0, 1.0, 1.0],
    )]);
    renderer.set_eye_care(EyeCareMode::WarmPaper);
    assert_eq!(renderer.eye_care(), EyeCareMode::WarmPaper);
    renderer.present();

    // `capture_rgba()` must remain pure untinted game pixels (safe for freeze/visual diff).
    let raw = renderer.capture_rgba().expect("raw readback");
    assert_eq!(pixel(&raw, 100, 100), [255, 255, 255, 255]);
    assert_eq!(pixel(&raw, 700, 100), [0, 0, 0, 255]);

    // `capture_rgba_filtered()` applies the real GPU multiply shader without mutating `frame`.
    let filtered = renderer.capture_rgba_filtered().expect("filtered readback");
    let warm = pixel(&filtered, 100, 100);
    // 255 * [0.96, 0.92, 0.84] = [244.8, 234.6, 214.2]
    assert!((244..=246).contains(&warm[0]), "WarmPaper R: {warm:?}");
    assert!((234..=236).contains(&warm[1]), "WarmPaper G: {warm:?}");
    assert!((213..=215).contains(&warm[2]), "WarmPaper B: {warm:?}");
    assert_eq!(warm[3], 255);
    // Black background * tint must stay pure black.
    assert_eq!(pixel(&filtered, 700, 100), [0, 0, 0, 255]);

    // Confirm raw logical frame is still untouched after `capture_rgba_filtered()`.
    let raw_after = renderer.capture_rgba().expect("raw readback after filter");
    assert_eq!(pixel(&raw_after, 100, 100), [255, 255, 255, 255]);

    // Night mode check.
    renderer.set_eye_care(EyeCareMode::Night);
    let night_frame = renderer.capture_rgba_filtered().expect("night readback");
    let night = pixel(&night_frame, 100, 100);
    // 255 * [0.78, 0.76, 0.72] = [198.9, 193.8, 183.6]
    assert!((198..=200).contains(&night[0]), "Night R: {night:?}");
    assert!((193..=195).contains(&night[1]), "Night G: {night:?}");
    assert!((183..=185).contains(&night[2]), "Night B: {night:?}");
    assert_eq!(night[3], 255);

    // Off mode returns clean pixels from both APIs.
    renderer.set_eye_care(EyeCareMode::Off);
    let off_frame = renderer.capture_rgba_filtered().expect("off readback");
    assert_eq!(pixel(&off_frame, 100, 100), [255, 255, 255, 255]);

    // HiDPI UI overlay setter/clearer should work cleanly offscreen (no-op on present without surface).
    renderer.set_ui_overlay(
        &[SdfBatch::new(vec![SdfPrimitive::circle(
            [100.0, 100.0],
            12.0,
            [1.0, 1.0, 1.0, 0.5],
        )])],
        &[TextItem::new("HUD", [10.0, 10.0, 100.0, 30.0], 18.0)],
    );
    renderer.present();
    renderer.clear_ui_overlay();
}
