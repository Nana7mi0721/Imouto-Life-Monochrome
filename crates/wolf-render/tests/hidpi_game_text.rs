//! End-to-end tests for Pass 2.5 physical-resolution game text and its guards.
//!
//! Tests need a working GPU adapter and skip with a message when none is present.
//! They use `Renderer::capture_swapchain_rgba`, which runs the real swapchain
//! composition order (`Blit -> Pass 2.5 -> EyeCare -> Shell UI`) into an offscreen
//! target at `self.size`, so pass ordering, viewport scissor, and eye-care tint
//! are verified on actual rendered pixels.

use std::path::PathBuf;

use wolf_render::{
    BlendMode, EyeCareMode, LayeredText, PagedSprite, Renderer, ScaleMode, ScreenOverlay,
    SpriteInstance, TextItem, LOGICAL_H, LOGICAL_W,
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

fn pixel_at(pixels: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * width + x) * 4) as usize;
    [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
}

fn count_pixels(pixels: &[u8], pred: impl Fn([u8; 4]) -> bool) -> usize {
    pixels
        .chunks_exact(4)
        .filter(|px| pred([px[0], px[1], px[2], px[3]]))
        .count()
}

fn count_pixels_in_rect(
    pixels: &[u8],
    width: u32,
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
    pred: impl Fn([u8; 4]) -> bool,
) -> usize {
    let mut count = 0;
    for y in y0..y1 {
        for x in x0..x1 {
            let px = pixel_at(pixels, width, x, y);
            if pred(px) {
                count += 1;
            }
        }
    }
    count
}

fn brightest_pixel(
    pixels: &[u8],
    width: u32,
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
) -> (u32, u32, [u8; 4]) {
    let mut best = (x0, y0, pixel_at(pixels, width, x0, y0));
    let mut best_sum = u32::from(best.2[0]) + u32::from(best.2[1]) + u32::from(best.2[2]);
    for y in y0..y1 {
        for x in x0..x1 {
            let px = pixel_at(pixels, width, x, y);
            let sum = u32::from(px[0]) + u32::from(px[1]) + u32::from(px[2]);
            if sum > best_sum {
                best_sum = sum;
                best = (x, y, px);
            }
        }
    }
    best
}

fn scene_text(z: i32, colour: [u8; 3]) -> LayeredText {
    LayeredText {
        z,
        item: TextItem::new("HiDPI", [100.0, 100.0, 320.0, 40.0], 28.0).with_colour(colour),
    }
}

fn solid_atlas(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut buf = vec![0u8; (w * h * 4) as usize];
    for px in buf.chunks_exact_mut(4) {
        px.copy_from_slice(&rgba);
    }
    buf
}

#[test]
fn pass2_5_scale2_text_renders_crisp_and_receives_pass3_eyecare_tint_and_logical_readback() {
    let Some(mut r) = offscreen_or_skip() else {
        return;
    };
    let Some(font) = find_test_font() else {
        return;
    };
    r.set_font(&font).expect("install font");
    r.resize(winit::dpi::PhysicalSize::new(2048, 1152));
    r.set_scale_mode(ScaleMode::FitNearest);
    r.set_eye_care(EyeCareMode::Off);
    r.draw_paged_scene(&[], &[scene_text(100, [255, 255, 255])]);

    let plain = r.capture_swapchain_rgba().expect("swapchain capture");
    assert_eq!(plain.len(), 2048 * 1152 * 4);
    assert!(
        r.game_hidpi_text_active(),
        "scale 2.0 unoccluded text must enter Pass 2.5"
    );
    assert_eq!(r.game_hidpi_text_items().len(), 1);
    assert_eq!(
        r.text_stats().items,
        0,
        "Pass 1 must not duplicate text that went to Pass 2.5"
    );
    let lit_count = count_pixels_in_rect(&plain, 2048, 180, 180, 860, 300, |p| p[0] > 200);
    assert!(
        lit_count > 50,
        "expected bright glyph pixels, got {lit_count}"
    );
    let (bx, by, brightest) = brightest_pixel(&plain, 2048, 180, 180, 860, 300);
    assert!(
        brightest[0] > 240,
        "expected near-white glyph core: {brightest:?}"
    );

    // Logical 1024x576 capture must still contain the text even though it drew in Pass 2.5.
    let logical = r.capture_rgba().expect("logical capture");
    assert_eq!(logical.len(), (LOGICAL_W * LOGICAL_H * 4) as usize);
    let logical_lit = count_pixels_in_rect(&logical, LOGICAL_W, 90, 90, 450, 150, |p| p[0] > 180);
    assert!(
        logical_lit > 30,
        "logical capture lost Pass 2.5 text: {logical_lit}"
    );
    let filtered_logical = r.capture_rgba_filtered().expect("filtered logical capture");
    let filtered_lit = count_pixels_in_rect(&filtered_logical, LOGICAL_W, 90, 90, 450, 150, |p| {
        p[0] > 150
    });
    assert!(filtered_lit > 30, "filtered logical capture lost text");

    // Pass 3 EyeCare multiply must tint Pass 2.5 text together with the blitted frame.
    r.set_eye_care(EyeCareMode::Night);
    let tinted = r
        .capture_swapchain_rgba()
        .expect("tinted swapchain capture");
    assert!(r.game_hidpi_text_active());
    let tp = pixel_at(&tinted, 2048, bx, by);
    assert!((f32::from(tp[0]) - f32::from(brightest[0]) * 0.78).abs() <= 12.0);
    assert!((f32::from(tp[2]) - f32::from(brightest[2]) * 0.72).abs() <= 12.0);

    r.set_eye_care(EyeCareMode::WarmPaper);
    let warm = r.capture_swapchain_rgba().expect("warm paper capture");
    assert!(r.game_hidpi_text_active());
    let wp = pixel_at(&warm, 2048, bx, by);
    assert!((f32::from(wp[0]) - f32::from(brightest[0]) * 0.96).abs() <= 10.0);
    assert!((f32::from(wp[2]) - f32::from(brightest[2]) * 0.84).abs() <= 10.0);

    // Letterbox scissor: 2560x1152 gives a 2048x1152 game viewport offset by x=256;
    // text near the left/right edges must never bleed into the black bars.
    r.set_eye_care(EyeCareMode::Off);
    r.resize(winit::dpi::PhysicalSize::new(2560, 1152));
    let edge_text = LayeredText {
        z: 100,
        item: TextItem::new("Edge", [0.0, 100.0, 200.0, 40.0], 28.0),
    };
    r.draw_paged_scene(&[], &[edge_text]);
    let wide = r.capture_swapchain_rgba().expect("letterboxed capture");
    assert!(r.game_hidpi_text_active());
    let left_bar_lit = count_pixels_in_rect(&wide, 2560, 0, 0, 256, 1152, |p| p != [0, 0, 0, 255]);
    let right_bar_lit =
        count_pixels_in_rect(&wide, 2560, 2304, 0, 2560, 1152, |p| p != [0, 0, 0, 255]);
    assert_eq!(left_bar_lit, 0, "left letterbox bar must stay black");
    assert_eq!(right_bar_lit, 0, "right letterbox bar must stay black");

    // scale <= 1.0 falls back to Pass 1 with zero Pass 2.5 overhead and still renders text.
    r.set_scale_mode(ScaleMode::Integer);
    r.resize(winit::dpi::PhysicalSize::new(1024, 576));
    r.draw_paged_scene(&[], &[scene_text(100, [255, 255, 255])]);
    let one_x = r.capture_swapchain_rgba().expect("1x capture");
    assert!(!r.game_hidpi_text_active());
    assert!(r.game_hidpi_text_items().is_empty());
    assert_eq!(r.text_stats().items, 1);
    assert!(
        count_pixels(&one_x, |p| p[0] > 180) > 30,
        "Pass 1 fallback text must still be visible"
    );
}

#[test]
fn high_z_sprite_covering_text_falls_back_to_pass1_and_occludes_it() {
    let Some(mut r) = offscreen_or_skip() else {
        return;
    };
    let Some(font) = find_test_font() else {
        return;
    };
    r.set_font(&font).expect("install font");
    r.resize(winit::dpi::PhysicalSize::new(2048, 1152));
    r.set_scale_mode(ScaleMode::FitNearest);
    r.set_atlas_page(0, &solid_atlas(64, 64, [0, 220, 0, 255]), 64, 64)
        .expect("upload green atlas");

    let text = scene_text(100, [255, 0, 0]);
    let green_rect = [80.0, 80.0, 360.0, 100.0];
    let make_sprite = |z: i32| PagedSprite {
        page: 0,
        blend: BlendMode::Normal,
        z,
        instance: SpriteInstance::new(green_rect, [0.0, 0.0, 1.0, 1.0]),
    };
    let is_red = |p: [u8; 4]| p[0] > 180 && p[1] < 80 && p[2] < 80;
    let is_green = |p: [u8; 4]| p[1] > 170 && p[0] < 80 && p[2] < 80;

    // Behind text: text enters Pass 2.5 and paints on top of the sprite.
    r.draw_paged_scene(&[make_sprite(50)], std::slice::from_ref(&text));
    let behind = r.capture_swapchain_rgba().expect("behind capture");
    assert!(
        r.game_hidpi_text_active(),
        "lower-Z sprite must not occlude text"
    );
    assert!(
        count_pixels(&behind, is_red) > 50,
        "text should be drawn above the background sprite"
    );

    // In front of text: high-Z sprite overlapping bbox forces Pass 1 fallback.
    r.draw_paged_scene(&[make_sprite(300)], &[text]);
    let front = r.capture_swapchain_rgba().expect("front capture");
    assert!(!r.game_hidpi_text_active());
    assert!(r.game_hidpi_text_items().is_empty());
    assert_eq!(r.text_stats().items, 1);
    assert_eq!(
        count_pixels(&front, is_red),
        0,
        "foreground sprite must fully cover Pass 1 fallback text"
    );
    assert!(
        count_pixels_in_rect(&front, 2048, 200, 200, 840, 300, is_green) > 500,
        "foreground sprite should be visible"
    );

    // Logical capture also shows correct Z ordering (no Pass 2.5 text above sprite).
    let logical = r.capture_rgba().expect("logical capture");
    assert_eq!(count_pixels(&logical, is_red), 0);
}

#[test]
fn overlays_freeze_and_capture_pending_guard_force_pass1_without_losing_text() {
    let Some(mut r) = offscreen_or_skip() else {
        return;
    };
    let Some(font) = find_test_font() else {
        return;
    };
    r.set_font(&font).expect("install font");
    r.resize(winit::dpi::PhysicalSize::new(2048, 1152));
    r.set_scale_mode(ScaleMode::FitNearest);
    let text = scene_text(100, [255, 255, 255]);
    r.draw_paged_scene(&[], std::slice::from_ref(&text));

    let plain = r.capture_swapchain_rgba().expect("plain capture");
    assert!(r.game_hidpi_text_active());
    assert!(count_pixels(&plain, |p| p[0] > 240) > 30);

    // Opaque fullscreen black Colour overlay: Pass 2.5 disabled, text covered in Pass 1.
    r.set_overlays(&[ScreenOverlay::colour([0, 0, 0], 1.0)]);
    let blacked = r.capture_swapchain_rgba().expect("black overlay capture");
    assert!(!r.game_hidpi_text_active());
    assert!(
        count_pixels_in_rect(&blacked, 2048, 180, 180, 860, 300, |p| p[0] > 10) == 0,
        "text must not float above a full-screen black overlay"
    );

    // Partial fade Colour overlay (alpha > 0): also Pass 1 so overlay dims text.
    r.set_overlays(&[ScreenOverlay::colour([0, 0, 0], 0.4)]);
    let faded = r.capture_swapchain_rgba().expect("fade overlay capture");
    assert!(!r.game_hidpi_text_active());
    let (_, _, brightest_fade) = brightest_pixel(&faded, 2048, 180, 180, 860, 300);
    assert!(
        brightest_fade[0] > 110 && brightest_fade[0] < 195,
        "fade overlay must dim Pass 1 text (~153), got {brightest_fade:?}"
    );

    // Remove overlays and freeze(): snapshot composites Pass 2.5 text from last frame,
    // and the immediately following frame stays in Pass 1.
    r.set_overlays(&[]);
    r.draw_paged_scene(&[], std::slice::from_ref(&text));
    let _ = r.capture_swapchain_rgba().expect("pre-freeze capture");
    r.freeze();
    assert!(r.has_frozen_frame());

    r.clear_paged_scene();
    r.set_overlays(&[ScreenOverlay::frozen(1.0)]);
    r.present();
    assert!(
        !r.game_hidpi_text_active(),
        "Frozen overlay must force Pass 1"
    );
    let snapshot = r.capture_rgba().expect("frozen snapshot capture");
    assert!(
        count_pixels(&snapshot, |p| p[0] > 220) > 30,
        "frozen snapshot must contain text that had been in Pass 2.5"
    );

    // Freeze right before a new scene frame guards that frame into Pass 1, and
    // capture_rgba still includes text.
    r.set_overlays(&[]);
    r.draw_paged_scene(&[], &[text]);
    r.freeze();
    let guarded = r.capture_swapchain_rgba().expect("freeze-guarded capture");
    assert!(
        !r.game_hidpi_text_active(),
        "freeze request must guard frame"
    );
    assert!(count_pixels(&guarded, |p| p[0] > 200) > 30);

    let logical_after = r.capture_rgba().expect("capture_rgba after Pass 2.5");
    assert!(count_pixels(&logical_after, |p| p[0] > 180) > 30);

    // External capture-pending toggle also forces Pass 1 until cleared.
    r.draw_paged_scene(&[], &[scene_text(100, [255, 255, 255])]);
    r.set_text_capture_pending(true);
    let cap_guard = r.capture_swapchain_rgba().expect("capture-pending frame");
    assert!(!r.game_hidpi_text_active());
    assert!(count_pixels(&cap_guard, |p| p[0] > 200) > 30);
    r.set_text_capture_pending(false);
    r.capture_swapchain_rgba().expect("resumed frame");
    assert!(r.game_hidpi_text_active());
}
