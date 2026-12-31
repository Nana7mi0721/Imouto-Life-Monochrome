//! Metal / iOS lifecycle and backend contracts for `wolf-render`.
//!
//! Pure backend-selection and surface-configuration invariants live in
//! `renderer.rs` unit tests. The GPU tests here run offscreen on any backend:
//! with `WOLF_RENDER_BACKEND=metal` on macOS they execute on Metal; on targets
//! without Metal compiled they skip cleanly via `BackendNotCompiled`.

use std::path::PathBuf;

use wolf_render::{
    BlendMode, EyeCareMode, LayeredText, PagedSprite, RenderError, Renderer, ScaleMode, SdfBatch,
    SdfPrimitive, SpriteInstance, TextItem, LOGICAL_H, LOGICAL_W,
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

fn solid_atlas(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut buf = vec![0u8; (w * h * 4) as usize];
    for px in buf.chunks_exact_mut(4) {
        px.copy_from_slice(&rgba);
    }
    buf
}

fn pixel_at(pixels: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * width + x) * 4) as usize;
    [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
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
            if pred(pixel_at(pixels, width, x, y)) {
                count += 1;
            }
        }
    }
    count
}

#[test]
fn metal_env_override_selects_only_metal_or_reports_not_compiled() {
    let raw = std::env::var("WOLF_RENDER_BACKEND").unwrap_or_default();
    let metal_only = raw.trim().eq_ignore_ascii_case("metal");
    if !metal_only && !cfg!(any(target_os = "macos", target_os = "ios")) {
        return;
    }

    match Renderer::new_offscreen() {
        Ok(renderer) => {
            assert_eq!(
                renderer.adapter_info().backend,
                wgpu::Backend::Metal,
                "expected Metal adapter for WOLF_RENDER_BACKEND={raw:?} (macOS default is also Metal), got {:?}",
                renderer.adapter_info().backend
            );
            assert!(!renderer.is_device_lost());
        }
        Err(RenderError::BackendNotCompiled {
            requested,
            compiled,
        }) => {
            eprintln!(
                "skipping Metal adapter check: Metal backend not compiled on this target (requested={requested}, compiled={compiled})"
            );
        }
        Err(RenderError::NoAdapter { backends }) => {
            eprintln!("skipping Metal adapter check: no Metal adapter available ({backends})");
        }
        Err(err) => {
            panic!("unexpected renderer init error with WOLF_RENDER_BACKEND={raw:?}: {err}");
        }
    }
}

#[test]
fn wait_idle_and_reconfigure_surface_are_safe_offscreen_and_repeated() {
    let Some(mut r) = offscreen_or_skip() else {
        return;
    };
    assert!(!r.has_surface());

    for _ in 0..3 {
        r.wait_idle().expect("wait_idle");
        r.reconfigure_surface();
    }
    assert!(!r.has_surface());
    assert!(!r.is_device_lost());

    r.set_atlas(&solid_atlas(16, 16, [255, 255, 255, 255]), 16, 16)
        .expect("upload atlas");
    r.draw(&[SpriteInstance::new(
        [0.0, 0.0, 512.0, LOGICAL_H as f32],
        [0.0, 0.0, 1.0, 1.0],
    )]);
    r.present();
    for _ in 0..3 {
        r.wait_idle().expect("wait_idle");
    }

    let pixels = r.capture_swapchain_rgba().expect("swapchain capture");
    assert_eq!(pixel_at(&pixels, LOGICAL_W, 10, 10), [255, 255, 255, 255]);
    assert_eq!(pixel_at(&pixels, LOGICAL_W, 700, 100), [0, 0, 0, 255]);

    r.wait_idle().expect("wait_idle");
    r.reconfigure_surface();
    r.reconfigure_surface();
    r.wait_idle().expect("wait_idle");
    assert!(!r.has_surface());
    assert!(!r.is_device_lost());

    r.resize(winit::dpi::PhysicalSize::new(0, 0));
    r.reconfigure_surface();
    r.wait_idle().expect("wait_idle");
    r.resize(winit::dpi::PhysicalSize::new(640, 360));
    r.reconfigure_surface();
    r.wait_idle().expect("wait_idle");
    let resized = r.capture_swapchain_rgba().expect("capture after resize");
    assert_eq!(resized.len(), 640 * 360 * 4);

    r.detach_surface();
    r.reconfigure_surface();
    r.wait_idle().expect("wait_idle");
    assert!(!r.has_surface());
    assert_eq!(r.validation_error_count(), 0);
}

#[test]
fn all_four_wgsl_shaders_render_offscreen_with_pixel_verification() {
    let Some(mut r) = offscreen_or_skip() else {
        return;
    };

    // sprite.wgsl: gamma-space alpha blending in logical pass.
    let mut half_white = vec![0u8; (64 * 64 * 4) as usize];
    for y in 0..64 {
        for x in 0..32 {
            let i = ((y * 64 + x) * 4) as usize;
            half_white[i..i + 4].copy_from_slice(&[255, 255, 255, 255]);
        }
    }
    r.set_atlas(&half_white, 64, 64).expect("upload atlas");
    let half_alpha_quad = SpriteInstance::new(
        [0.0, 0.0, LOGICAL_W as f32, LOGICAL_H as f32],
        [0.0, 0.0, 0.5, 1.0],
    )
    .with_alpha(0.5);
    r.draw(&[half_alpha_quad]);
    r.present();
    let logical = r.capture_rgba().expect("logical capture");
    let blended = pixel_at(&logical, LOGICAL_W, 256, 288);
    for ch in &blended[..3] {
        assert!(
            (127..=128).contains(ch),
            "sprite.wgsl gamma blend expected 127..=128, got {blended:?}"
        );
    }

    // sdf.wgsl (logical pipeline): rounded rect fill + border over cleared sprites.
    r.draw(&[]);
    r.set_logical_sdf(&[SdfBatch::new(vec![SdfPrimitive::rounded_rect(
        [40.0, 40.0, 160.0, 100.0],
        24.0,
        [0.0, 1.0, 0.0, 1.0],
        6.0,
        [1.0, 0.0, 0.0, 1.0],
    )])]);
    r.present();
    let sdf_logical = r.capture_rgba().expect("logical SDF capture");
    assert_eq!(
        pixel_at(&sdf_logical, LOGICAL_W, 120, 90),
        [0, 255, 0, 255],
        "logical SDF fill"
    );
    assert_eq!(
        pixel_at(&sdf_logical, LOGICAL_W, 120, 42),
        [255, 0, 0, 255],
        "logical SDF border"
    );

    // eyecare.wgsl (logical pipeline via capture_rgba_filtered).
    r.clear_logical_sdf();
    r.draw(&[SpriteInstance::new(
        [0.0, 0.0, LOGICAL_W as f32, LOGICAL_H as f32],
        [0.0, 0.0, 1.0, 1.0],
    )]);
    r.set_eye_care(EyeCareMode::WarmPaper);
    r.present();
    let filtered = r.capture_rgba_filtered().expect("filtered capture");
    let warm = pixel_at(&filtered, LOGICAL_W, 100, 100);
    assert!(
        (244..=246).contains(&warm[0])
            && (234..=235).contains(&warm[1])
            && (213..=215).contains(&warm[2]),
        "eyecare.wgsl logical multiply expected WarmPaper tint on white, got {warm:?}"
    );

    // blit.wgsl + eyecare_swapchain_pipeline + sdf.wgsl (UI pipeline) on swapchain target.
    r.set_eye_care(EyeCareMode::Night);
    r.set_atlas(&solid_atlas(16, 16, [255, 255, 255, 255]), 16, 16)
        .expect("upload solid white atlas");
    r.draw(&[SpriteInstance::new(
        [0.0, 0.0, LOGICAL_W as f32, LOGICAL_H as f32],
        [0.0, 0.0, 1.0, 1.0],
    )]);
    r.resize(winit::dpi::PhysicalSize::new(2048, 1152));
    r.set_scale_mode(ScaleMode::FitNearest);
    r.set_ui_overlay(
        &[SdfBatch::new(vec![SdfPrimitive::rounded_rect(
            [1500.0, 800.0, 120.0, 120.0],
            0.0,
            [0.0, 0.0, 1.0, 1.0],
            0.0,
            [0.0; 4],
        )])],
        &[],
    );
    let swapchain = r.capture_swapchain_rgba().expect("swapchain capture");
    assert_eq!(swapchain.len(), 2048 * 1152 * 4);

    let blit_tinted = pixel_at(&swapchain, 2048, 300, 300);
    assert!(
        (198..=200).contains(&blit_tinted[0]) && (193..=195).contains(&blit_tinted[1]),
        "blit.wgsl + eyecare swapchain expected ~199/194 Night tint, got {blit_tinted:?}"
    );
    assert_eq!(
        pixel_at(&swapchain, 2048, 1560, 860),
        [0, 0, 255, 255],
        "sdf.wgsl UI pipeline runs after eye-care and must stay exact blue"
    );

    // Letterbox bars from blit.wgsl viewport quad stay black.
    r.set_eye_care(EyeCareMode::Off);
    r.clear_ui_overlay();
    r.resize(winit::dpi::PhysicalSize::new(2560, 1152));
    let wide = r.capture_swapchain_rgba().expect("letterbox capture");
    assert_eq!(
        pixel_at(&wide, 2560, 10, 10),
        [0, 0, 0, 255],
        "left letterbox bar must be clear black"
    );
    assert_eq!(r.validation_error_count(), 0);
}

#[test]
fn pass2_5_glyphon_hidpi_text_renders_and_survives_idle_lifecycle_calls() {
    let Some(font) = find_test_font() else {
        return;
    };
    let Some(mut r) = offscreen_or_skip() else {
        return;
    };
    r.set_font(&font).expect("install font");
    r.resize(winit::dpi::PhysicalSize::new(2048, 1152));
    r.set_scale_mode(ScaleMode::FitNearest);
    r.set_eye_care(EyeCareMode::Off);

    let text = LayeredText {
        z: 100,
        item: TextItem::new("HiDPI", [100.0, 100.0, 320.0, 40.0], 28.0)
            .with_colour([255, 255, 255]),
    };
    r.draw_paged_scene(&[], std::slice::from_ref(&text));
    r.wait_idle().expect("wait_idle");
    let first = r.capture_swapchain_rgba().expect("Pass 2.5 capture");
    assert!(
        r.game_hidpi_text_active(),
        "scale 2.0 text must enter Pass 2.5"
    );
    assert_eq!(r.game_hidpi_text_items().len(), 1);
    assert_eq!(
        r.text_stats().items,
        0,
        "Pass 1 must not duplicate Pass 2.5 text"
    );
    let lit = count_pixels_in_rect(&first, 2048, 180, 180, 860, 300, |p| p[0] > 200);
    assert!(
        lit > 50,
        "expected bright glyph pixels in Pass 2.5, got {lit}"
    );
    assert!(r.game_hidpi_text_error().is_none());

    r.present();
    r.wait_idle().expect("wait_idle");
    r.reconfigure_surface();
    r.wait_idle().expect("wait_idle");

    r.draw_paged_scene(&[], std::slice::from_ref(&text));
    let after = r
        .capture_swapchain_rgba()
        .expect("Pass 2.5 capture after lifecycle calls");
    assert!(r.game_hidpi_text_active());
    let lit_after = count_pixels_in_rect(&after, 2048, 180, 180, 860, 300, |p| p[0] > 200);
    assert!(
        lit_after > 50,
        "Pass 2.5 glyphs must still render after wait_idle/reconfigure_surface, got {lit_after}"
    );
    assert_eq!(r.validation_error_count(), 0);
}

#[test]
fn sprite_and_text_blend_modes_still_work_with_wait_idle() {
    let Some(font) = find_test_font() else {
        return;
    };
    let Some(mut r) = offscreen_or_skip() else {
        return;
    };
    r.set_font(&font).expect("install font");
    r.set_atlas_page(0, &solid_atlas(16, 16, [0, 200, 0, 255]), 16, 16)
        .expect("upload green atlas");
    r.set_atlas_page(1, &solid_atlas(16, 16, [200, 0, 0, 255]), 16, 16)
        .expect("upload red atlas");

    let sprites = [
        PagedSprite {
            page: 0,
            blend: BlendMode::Normal,
            z: 0,
            instance: SpriteInstance::new([0.0, 0.0, 1024.0, 576.0], [0.0, 0.0, 1.0, 1.0]),
        },
        PagedSprite {
            page: 1,
            blend: BlendMode::Normal,
            z: 10,
            instance: SpriteInstance::new([100.0, 100.0, 200.0, 200.0], [0.0, 0.0, 1.0, 1.0]),
        },
    ];
    r.draw_paged_scene(&sprites, &[]);
    r.present();
    r.wait_idle().expect("wait_idle");
    let pixels = r.capture_rgba().expect("logical capture");
    assert_eq!(pixel_at(&pixels, LOGICAL_W, 200, 200), [200, 0, 0, 255]);
    assert_eq!(pixel_at(&pixels, LOGICAL_W, 50, 50), [0, 200, 0, 255]);
}
