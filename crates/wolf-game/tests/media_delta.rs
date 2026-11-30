//! `WOLFDLT1` runtime reconstruction tests.
//!
//! These fixtures are deliberately tiny: they exercise the format contract, not
//! the packer's savings. The delta bodies are written as ordinary loose files so
//! the tests do not need a media pack or retail game data.
//!
//! Setting `WOLF_DELTA_MEDIA_PAK` and `WOLF_BASELINE_MEDIA_PAK` additionally
//! sweeps every packed image against the baseline pack.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use wolf_format::media_pack::{MediaPack, MediaPackWriter};
use wolf_game::assets::{AssetError, Assets, DEFAULT_CACHE_BYTES, MAX_DELTA_PIXELS};

const WEBP_2X2: &[u8] = &[
    0x52, 0x49, 0x46, 0x46, 0x16, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50, 0x56, 0x50, 0x38, 0x4C,
    0x0A, 0x00, 0x00, 0x00, 0x2F, 0x01, 0x40, 0x00, 0x00, 0x88, 0xFE, 0x47, 0xFF, 0x03,
];

fn scratch_dir(tag: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-scratch")
        .join(format!("media-delta-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(path.join("Picture")).expect("scratch dir");
    path
}

fn write_file(root: &Path, name: &str, bytes: &[u8]) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().expect("parent")).expect("parent dir");
    fs::write(path, bytes).expect("write fixture");
}

fn base_3x3() -> Vec<u8> {
    (0u8..9)
        .flat_map(|value| {
            [
                value.wrapping_mul(10),
                value.wrapping_mul(10) + 1,
                value.wrapping_mul(10) + 2,
                255,
            ]
        })
        .collect()
}

fn delta_bytes(
    mode: u8,
    canvas: (u16, u16),
    rect: (u16, u16, u16, u16),
    base_path: &str,
    payload: &[u8],
) -> Vec<u8> {
    delta_bytes_raw(mode, canvas, rect, base_path.as_bytes(), payload)
}

fn delta_bytes_raw(
    mode: u8,
    canvas: (u16, u16),
    rect: (u16, u16, u16, u16),
    base_path: &[u8],
    payload: &[u8],
) -> Vec<u8> {
    let (canvas_w, canvas_h) = canvas;
    let (x, y, w, h) = rect;
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"WOLFDLT1");
    bytes.push(mode);
    bytes.push(0);
    for value in [canvas_w, canvas_h, x, y, w, h] {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes.extend_from_slice(&(u16::try_from(base_path.len()).expect("short path")).to_le_bytes());
    bytes.extend_from_slice(base_path);
    bytes.extend_from_slice(payload);
    bytes
}

fn decode_2x2() -> image::RgbaImage {
    let patch = image::load_from_memory(WEBP_2X2).expect("fixture WebP");
    assert_eq!((patch.width(), patch.height()), (2, 2));
    patch.to_rgba8()
}

fn expected_mode1() -> Vec<u8> {
    let mut expected = base_3x3();
    let patch = decode_2x2();
    for y in 0..2 {
        for x in 0..2 {
            let src = (y * 2 + x) as usize * 4;
            let dst = ((y + 1) * 3 + (x + 1)) as usize * 4;
            expected[dst..dst + 4].copy_from_slice(&patch.as_raw()[src..src + 4]);
        }
    }
    expected
}

#[test]
fn mode1_reconstructs_the_exact_rectangle_and_reports_the_canvas_size() {
    let root = scratch_dir("mode1");
    let base = base_3x3();
    image::save_buffer(
        root.join("Picture/base.png"),
        &base,
        3,
        3,
        image::ColorType::Rgba8,
    )
    .expect("base png");
    write_file(
        &root,
        "Picture/delta.png",
        &delta_bytes(1, (3, 3), (1, 1, 2, 2), "Picture/base.png", WEBP_2X2),
    );

    let mut assets = Assets::new(&root);
    assert_eq!(assets.texture_size("Picture/delta.png"), Some((3, 3)));
    let image = assets.load("Picture/delta.png").expect("delta loads");
    assert_eq!(image.size(), (3, 3));
    assert_eq!(image.rgba, expected_mode1());
    assert!(assets.cached("Picture/delta.png").is_some());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn packed_delta_rejects_a_base_overridden_by_an_external_layer() {
    let root = scratch_dir("pack-override");
    let pack_source = root.join("pack-source");
    fs::create_dir_all(&pack_source).expect("pack source dir");
    let base_path = pack_source.join("base.png");
    image::save_buffer(&base_path, &base_3x3(), 3, 3, image::ColorType::Rgba8).expect("base png");
    let delta_path = pack_source.join("delta.png");
    fs::write(
        &delta_path,
        delta_bytes(1, (3, 3), (1, 1, 2, 2), "Picture/base.png", WEBP_2X2),
    )
    .expect("delta body");

    let mut writer = MediaPackWriter::new();
    writer
        .add_file("Picture/base.png", &base_path)
        .expect("pack base");
    writer
        .add_file("Picture/delta.png", &delta_path)
        .expect("pack delta");
    writer.write(root.join("media.pak")).expect("write pack");

    let mut packed = Assets::new(&root);
    let image = packed
        .load("Picture/delta.png")
        .expect("pack-internal base loads");
    assert_eq!(image.rgba, expected_mode1());

    let overlay = root.join("overlay");
    fs::create_dir_all(overlay.join("Picture")).expect("overlay dir");
    let mut changed = base_3x3();
    changed[0] ^= 0xFF;
    image::save_buffer(
        overlay.join("Picture/base.png"),
        &changed,
        3,
        3,
        image::ColorType::Rgba8,
    )
    .expect("overlay base png");

    let mut overridden = Assets::with_overlays(&root, vec![overlay]);
    let error = overridden
        .load("Picture/delta.png")
        .expect_err("pack delta must not accept an external base");
    assert!(
        matches!(
            &error,
            AssetError::Delta { detail, .. } if detail.contains("external")
        ),
        "unexpected error: {error:?}"
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn mode2_keeps_pixels_outside_the_rectangle_transparent() {
    let root = scratch_dir("mode2");
    write_file(
        &root,
        "Picture/sparse.png",
        &delta_bytes(2, (4, 4), (1, 1, 2, 2), "", WEBP_2X2),
    );

    let mut assets = Assets::new(&root);
    let image = assets
        .load("Picture/sparse.png")
        .expect("sparse delta loads");
    assert_eq!(image.size(), (4, 4));
    let patch = decode_2x2();
    for y in 0..4 {
        for x in 0..4 {
            let offset = (y * 4 + x) as usize * 4;
            let pixel = &image.rgba[offset..offset + 4];
            if (1..3).contains(&x) && (1..3).contains(&y) {
                let src = ((y - 1) * 2 + (x - 1)) as usize * 4;
                assert_eq!(pixel, &patch.as_raw()[src..src + 4]);
            } else {
                assert_eq!(pixel, &[0, 0, 0, 0], "transparent canvas at {x},{y}");
            }
        }
    }
    assert_eq!(
        assets.alpha_bounds_in("Picture/sparse.png", [0, 0, 4, 4], 0),
        Some([1, 1, 2, 2])
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn malformed_delta_headers_are_delta_errors() {
    let root = scratch_dir("headers");
    let long_path = format!("Picture/{}.png", "a".repeat(520));
    let cases = [
        ("truncated", b"WOLFDLT1".to_vec()),
        ("flags", {
            let mut body = delta_bytes(1, (3, 3), (0, 0, 1, 1), "Picture/base.png", WEBP_2X2);
            body[9] = 1;
            body
        }),
        ("mode", delta_bytes(9, (3, 3), (0, 0, 1, 1), "", WEBP_2X2)),
        ("bounds", delta_bytes(2, (3, 3), (2, 2, 2, 2), "", WEBP_2X2)),
        (
            "base path",
            delta_bytes(1, (3, 3), (0, 0, 1, 1), "../outside.png", WEBP_2X2),
        ),
        (
            "long base path",
            delta_bytes(1, (3, 3), (0, 0, 1, 1), &long_path, WEBP_2X2),
        ),
        (
            "non-utf8 base path",
            delta_bytes_raw(1, (3, 3), (0, 0, 1, 1), &[0xFF, b'x'], WEBP_2X2),
        ),
        (
            "payload size",
            delta_bytes(2, (4, 4), (0, 0, 2, 1), "", WEBP_2X2),
        ),
        (
            "sparse base",
            delta_bytes(2, (4, 4), (0, 0, 1, 1), "Picture/base.png", WEBP_2X2),
        ),
    ];
    for (tag, body) in cases {
        let name = format!("Picture/{tag}.png");
        write_file(&root, &name, &body);
        let mut assets = Assets::new(&root);
        assert!(
            matches!(assets.load(&name), Err(AssetError::Delta { .. })),
            "{tag} must be rejected as a delta"
        );
    }

    let oversized = delta_bytes(2, (4097, 4096), (0, 0, 1, 1), "", WEBP_2X2);
    assert!(u64::from(4097u32) * 4096 > MAX_DELTA_PIXELS);
    write_file(&root, "Picture/oversized.png", &oversized);
    let mut assets = Assets::new(&root);
    assert!(matches!(
        assets.load("Picture/oversized.png"),
        Err(AssetError::Delta { .. })
    ));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn base_dimensions_and_payload_dimensions_are_checked() {
    let root = scratch_dir("dimensions");
    image::save_buffer(
        root.join("Picture/base.png"),
        &[0u8, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255],
        2,
        2,
        image::ColorType::Rgba8,
    )
    .expect("base png");
    write_file(
        &root,
        "Picture/wrong-base.png",
        &delta_bytes(1, (3, 3), (0, 0, 1, 1), "Picture/base.png", WEBP_2X2),
    );
    write_file(
        &root,
        "Picture/wrong-patch.png",
        &delta_bytes(2, (4, 4), (0, 0, 3, 2), "", WEBP_2X2),
    );
    let mut assets = Assets::new(&root);
    assert!(matches!(
        assets.load("Picture/wrong-base.png"),
        Err(AssetError::Delta { .. })
    ));
    assert!(matches!(
        assets.load("Picture/wrong-patch.png"),
        Err(AssetError::Delta { .. })
    ));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn nested_and_self_referential_bases_are_rejected() {
    let root = scratch_dir("cycles");
    let base_delta = delta_bytes(2, (2, 2), (0, 0, 2, 2), "", WEBP_2X2);
    write_file(&root, "Picture/base-delta.png", &base_delta);
    write_file(
        &root,
        "Picture/nested.png",
        &delta_bytes(1, (2, 2), (0, 0, 2, 2), "Picture/base-delta.png", WEBP_2X2),
    );
    write_file(
        &root,
        "Picture/self.png",
        &delta_bytes(1, (2, 2), (0, 0, 2, 2), "Picture/self.png", WEBP_2X2),
    );

    let mut assets = Assets::new(&root);
    assert!(matches!(
        assets.load("Picture/nested.png"),
        Err(AssetError::Delta { .. })
    ));
    assert!(matches!(
        assets.load("Picture/self.png"),
        Err(AssetError::Delta { .. })
    ));

    // A delta that was already composed at top level must not become a valid
    // base just because its image is sitting in the cache.
    assets
        .load("Picture/base-delta.png")
        .expect("top-level delta loads");
    assert!(assets.cached("Picture/base-delta.png").is_some());
    assert!(matches!(
        assets.load("Picture/nested.png"),
        Err(AssetError::Delta { .. })
    ));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn base_can_be_evicted_and_reloaded_for_a_delta() {
    let root = scratch_dir("lru");
    image::save_buffer(
        root.join("Picture/base.png"),
        &base_3x3(),
        3,
        3,
        image::ColorType::Rgba8,
    )
    .expect("base png");
    write_file(
        &root,
        "Picture/delta.png",
        &delta_bytes(1, (3, 3), (1, 1, 2, 2), "Picture/base.png", WEBP_2X2),
    );

    let mut assets = Assets::new(&root);
    let first = assets.load("Picture/delta.png").expect("first delta load");
    assert_eq!(first.rgba, expected_mode1());
    image::save_buffer(
        root.join("Picture/filler.png"),
        &base_3x3(),
        3,
        3,
        image::ColorType::Rgba8,
    )
    .expect("filler png");
    assets.set_cache_byte_limit(72);
    assets.load("Picture/filler.png").expect("filler loads");
    assert!(
        assets.cached("Picture/base.png").is_none(),
        "the base is the oldest entry and must be evicted first"
    );
    assert!(
        assets.cached("Picture/delta.png").is_some(),
        "the composed delta stays cached when only its base is evicted"
    );
    assets.set_cache_byte_limit(0);
    assert!(assets.cached("Picture/delta.png").is_none());
    assert!(assets.cached("Picture/base.png").is_none());
    assets.set_cache_byte_limit(DEFAULT_CACHE_BYTES);
    let second = assets.load("Picture/delta.png").expect("delta reload");
    assert_eq!(second.rgba, expected_mode1());
    let _ = fs::remove_dir_all(root);
}

#[test]
#[allow(clippy::arc_with_non_send_sync)] // Assets is single-threaded in this test.
fn real_delta_pack_reconstructs_every_image_when_supplied() {
    let (Some(delta_path), Some(baseline_path)) = (
        std::env::var_os("WOLF_DELTA_MEDIA_PAK"),
        std::env::var_os("WOLF_BASELINE_MEDIA_PAK"),
    ) else {
        eprintln!(
            "skipping delta-pack image sweep: WOLF_DELTA_MEDIA_PAK and \
             WOLF_BASELINE_MEDIA_PAK must both be set"
        );
        return;
    };

    let delta_pack = Arc::new(MediaPack::open(&delta_path).expect("open delta media pack"));
    let baseline_pack = MediaPack::open(&baseline_path).expect("open baseline media pack");
    let entries: Vec<_> = delta_pack
        .paths()
        .filter(|relative| {
            matches!(
                Path::new(relative)
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .map(str::to_ascii_lowercase)
                    .as_deref(),
                Some("png" | "jpg" | "jpeg" | "bmp" | "webp")
            )
        })
        .map(|relative| {
            let body = delta_pack
                .read(relative)
                .expect("read delta entry")
                .expect("indexed delta entry");
            let is_delta = body.starts_with(b"WOLFDLT1");
            let base_path = if is_delta {
                let base_len = usize::from(u16::from_le_bytes([body[22], body[23]]));
                Some(
                    String::from_utf8(body[24..24 + base_len].to_vec())
                        .expect("delta base path is UTF-8"),
                )
            } else {
                None
            };
            (relative.to_owned(), base_path)
        })
        .collect();

    let root = scratch_dir("real-pack");
    let mut assets =
        Assets::with_overlays_and_media_pack(&root, Vec::new(), Arc::clone(&delta_pack));
    let mut patches = 0;
    let mut jpeg_images = 0;
    let mut jpeg_pixels = 0;
    let mut max_jpeg_delta = 0;
    let mut worst_jpeg = None;
    for (relative, base_path) in &entries {
        let body = baseline_pack
            .read(relative)
            .expect("read baseline entry")
            .unwrap_or_else(|| panic!("baseline pack lacks {relative}"));
        let expected = image::load_from_memory(&body)
            .unwrap_or_else(|error| panic!("cannot decode baseline image {relative}: {error}"));
        let actual = assets
            .load(relative)
            .unwrap_or_else(|error| panic!("cannot reconstruct {relative}: {error}"));
        assert_eq!(
            actual.size(),
            (expected.width(), expected.height()),
            "size mismatch for {relative}"
        );
        let expected_rgba = expected.to_rgba8().into_raw();
        patches += usize::from(base_path.is_some());
        if actual.rgba != expected_rgba {
            let first_diff = actual
                .rgba
                .iter()
                .zip(&expected_rgba)
                .position(|(actual, expected)| actual != expected)
                .expect("equal lengths have a differing byte");
            let differing_pixels = actual
                .rgba
                .chunks_exact(4)
                .zip(expected_rgba.chunks_exact(4))
                .filter(|(actual, expected)| actual != expected)
                .count();
            let base_same = base_path.as_ref().is_none_or(|base| {
                delta_pack.read(base).expect("read delta base")
                    == baseline_pack.read(base).expect("read baseline base")
            });
            let mut max_delta = 0;
            for (actual, expected) in actual.rgba.iter().zip(&expected_rgba) {
                max_delta = max_delta.max(actual.abs_diff(*expected));
            }
            let is_jpeg = matches!(
                Path::new(relative)
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .map(str::to_ascii_lowercase)
                    .as_deref(),
                Some("jpg" | "jpeg")
            );
            if is_jpeg {
                jpeg_images += 1;
                jpeg_pixels += differing_pixels;
                if max_delta > max_jpeg_delta {
                    max_jpeg_delta = max_delta;
                    worst_jpeg = Some((relative.clone(), first_diff, differing_pixels));
                }
                continue;
            }
            panic!(
                "pixel mismatch for {relative}: base={base_path:?} \
                 delta_base_matches_baseline={base_same} first_byte={first_diff} \
                 differing_pixels={differing_pixels}/{} sample_actual={:?} \
                 sample_expected={:?}",
                actual.rgba.len() / 4,
                &actual.rgba[first_diff.saturating_sub(4)..(first_diff + 8).min(actual.rgba.len())],
                &expected_rgba
                    [first_diff.saturating_sub(4)..(first_diff + 8).min(expected_rgba.len())],
            );
        }
    }
    assert!(
        entries.len() > 500,
        "sweep only covered {} images",
        entries.len()
    );
    assert!(patches > 0, "delta pack contained no WOLFDLT1 bodies");
    eprintln!(
        "JPEG decoder variance: images={jpeg_images} differing_pixels={jpeg_pixels} \
         max_channel_delta={max_jpeg_delta} worst={worst_jpeg:?}"
    );
    // The packer builds JPEG patches from Pillow's decoded pixels, while the
    // runtime uses the Rust image decoder. Their IDCT rounding differs by at
    // most two channel values on this pack; PNG patches remain byte-exact.
    assert!(
        max_jpeg_delta <= 2,
        "unexpected JPEG delta {max_jpeg_delta}"
    );
    let _ = fs::remove_dir_all(root);
}
