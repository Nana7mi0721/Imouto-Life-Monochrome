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

const WEBP_MASKED_2X2: &[u8] = &[
    0x52, 0x49, 0x46, 0x46, 0x2C, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50, 0x56, 0x50, 0x38, 0x4C,
    0x20, 0x00, 0x00, 0x00, 0x2F, 0x01, 0x40, 0x00, 0x10, 0x10, 0x08, 0x90, 0x29, 0x0B, 0x4A, 0xEC,
    0x10, 0x08, 0x10, 0x4E, 0xC4, 0xA9, 0x75, 0x25, 0x10, 0x20, 0x53, 0x46, 0xA4, 0x48, 0x30, 0xFF,
    0xE1, 0xBE, 0x01, 0xB2,
];

const WEBP_SEMITRANSPARENT_2X2: &[u8] = &[
    0x52, 0x49, 0x46, 0x46, 0x28, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50, 0x56, 0x50, 0x38, 0x4C,
    0x1B, 0x00, 0x00, 0x00, 0x2F, 0x01, 0x40, 0x00, 0x10, 0x85, 0xE2, 0xB6, 0x4D, 0xE0, 0x54, 0x4F,
    0xE0, 0xCB, 0x71, 0xFF, 0x97, 0x41, 0x40, 0x50, 0x98, 0xEE, 0x79, 0xF1, 0xAE, 0x34, 0x57, 0x00,
];

const WEBP_GREEN_2X2: &[u8] = &[
    0x52, 0x49, 0x46, 0x46, 0x18, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50, 0x56, 0x50, 0x38, 0x4C,
    0x0B, 0x00, 0x00, 0x00, 0x2F, 0x01, 0x40, 0x00, 0x00, 0x28, 0x72, 0x94, 0xA2, 0xFF, 0x01, 0x00,
];

const WEBP_BLUE_2X2: &[u8] = &[
    0x52, 0x49, 0x46, 0x46, 0x18, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50, 0x56, 0x50, 0x38, 0x4C,
    0x0B, 0x00, 0x00, 0x00, 0x2F, 0x01, 0x40, 0x00, 0x00, 0x28, 0x45, 0x14, 0xB9, 0xFF, 0x01, 0x00,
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
    decode_webp_2x2(WEBP_2X2)
}

fn decode_webp_2x2(fixture: &[u8]) -> image::RgbaImage {
    let patch = image::load_from_memory(fixture).expect("fixture WebP");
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
fn mode3_replaces_only_opaque_mask_pixels() {
    let root = scratch_dir("mode3");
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
        "Picture/masked.png",
        &delta_bytes(3, (3, 3), (1, 1, 2, 2), "Picture/base.png", WEBP_MASKED_2X2),
    );

    let mask = decode_webp_2x2(WEBP_MASKED_2X2);
    assert_eq!(
        mask.as_raw(),
        &[201, 17, 29, 255, 99, 88, 77, 0, 0, 0, 0, 0, 31, 47, 61, 255]
    );

    let mut assets = Assets::new(&root);
    assert_eq!(assets.texture_size("Picture/masked.png"), Some((3, 3)));
    let image = assets
        .load("Picture/masked.png")
        .expect("masked delta loads");
    let mut expected = base;
    expected[4 * 4..4 * 4 + 4].copy_from_slice(&mask.as_raw()[0..4]);
    expected[8 * 4..8 * 4 + 4].copy_from_slice(&mask.as_raw()[12..16]);
    assert_eq!(image.rgba, expected);
    assert_eq!(image.pixel(2, 1), Some([50, 51, 52, 255]));
    assert_eq!(image.pixel(1, 2), Some([70, 71, 72, 255]));
    assert!(assets.cached("Picture/masked.png").is_some());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn mode3_rejects_partially_transparent_mask_pixels() {
    let root = scratch_dir("mode3-alpha");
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
        "Picture/masked.png",
        &delta_bytes(
            3,
            (3, 3),
            (0, 0, 2, 2),
            "Picture/base.png",
            WEBP_SEMITRANSPARENT_2X2,
        ),
    );

    let mut assets = Assets::new(&root);
    let error = assets
        .load("Picture/masked.png")
        .expect_err("semi-transparent mask must fail");
    assert!(
        matches!(
            &error,
            AssetError::Delta { detail, .. }
                if detail.contains("alpha") && detail.contains("128")
        ),
        "unexpected error: {error:?}"
    );
    assert!(assets.cached("Picture/masked.png").is_none());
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
    let nested_path = pack_source.join("nested.png");
    fs::write(
        &nested_path,
        delta_bytes(1, (3, 3), (1, 1, 2, 2), "Picture/delta.png", WEBP_2X2),
    )
    .expect("nested delta body");

    let mut writer = MediaPackWriter::new();
    writer
        .add_file("Picture/base.png", &base_path)
        .expect("pack base");
    writer
        .add_file("Picture/delta.png", &delta_path)
        .expect("pack delta");
    writer
        .add_file("Picture/nested.png", &nested_path)
        .expect("pack nested delta");
    writer.write(root.join("media.pak")).expect("write pack");

    let mut packed = Assets::new(&root);
    let image = packed
        .load("Picture/delta.png")
        .expect("pack-internal base loads");
    assert_eq!(image.rgba, expected_mode1());
    let nested = packed
        .load("Picture/nested.png")
        .expect("pack-internal delta chain loads");
    assert_eq!(nested.rgba, expected_mode1());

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
    let error = overridden
        .load("Picture/nested.png")
        .expect_err("a nested pack delta must not accept an external base");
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
        (
            "masked base",
            delta_bytes(3, (4, 4), (0, 0, 1, 1), "", WEBP_2X2),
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
fn delta_chains_allow_three_layers_and_reject_a_fourth() {
    let root = scratch_dir("depth");
    image::save_buffer(
        root.join("Picture/base.png"),
        &[0u8; 16],
        2,
        2,
        image::ColorType::Rgba8,
    )
    .expect("base png");
    write_file(
        &root,
        "Picture/d1.png",
        &delta_bytes(1, (2, 2), (0, 0, 2, 2), "Picture/base.png", WEBP_GREEN_2X2),
    );
    write_file(
        &root,
        "Picture/d2.png",
        &delta_bytes(1, (2, 2), (0, 0, 2, 2), "Picture/d1.png", WEBP_BLUE_2X2),
    );
    write_file(
        &root,
        "Picture/d3.png",
        &delta_bytes(1, (2, 2), (0, 0, 2, 2), "Picture/d2.png", WEBP_2X2),
    );
    write_file(
        &root,
        "Picture/d4.png",
        &delta_bytes(1, (2, 2), (0, 0, 2, 2), "Picture/d3.png", WEBP_2X2),
    );

    let mut assets = Assets::new(&root);
    let depth_two = assets.load("Picture/d2.png").expect("two delta layers");
    assert_eq!(depth_two.rgba, decode_webp_2x2(WEBP_BLUE_2X2).into_raw());
    assert_eq!(
        assets
            .cached("Picture/d1.png")
            .expect("first layer cached")
            .rgba,
        decode_webp_2x2(WEBP_GREEN_2X2).into_raw()
    );

    let depth_three = assets.load("Picture/d3.png").expect("three delta layers");
    assert_eq!(depth_three.rgba, decode_2x2().into_raw());
    assert_eq!(
        assets
            .cached("Picture/d2.png")
            .expect("second layer cached")
            .rgba,
        decode_webp_2x2(WEBP_BLUE_2X2).into_raw()
    );

    let error = assets
        .load("Picture/d4.png")
        .expect_err("four delta layers must fail even with the third cached");
    assert!(
        matches!(
            &error,
            AssetError::Delta { detail, .. } if detail.contains("MAX_DELTA_DEPTH")
        ),
        "unexpected error: {error:?}"
    );

    let mut fresh = Assets::new(&root);
    let error = fresh
        .load("Picture/d4.png")
        .expect_err("four delta layers must fail during recursion");
    assert!(
        matches!(
            &error,
            AssetError::Delta { detail, .. } if detail.contains("MAX_DELTA_DEPTH")
        ),
        "unexpected error: {error:?}"
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn self_referential_and_multi_node_cycles_are_rejected() {
    let root = scratch_dir("cycles");
    write_file(
        &root,
        "Picture/self.png",
        &delta_bytes(1, (2, 2), (0, 0, 2, 2), "Picture/self.png", WEBP_2X2),
    );
    write_file(
        &root,
        "Picture/a.png",
        &delta_bytes(1, (2, 2), (0, 0, 2, 2), "Picture/b.png", WEBP_2X2),
    );
    write_file(
        &root,
        "Picture/b.png",
        &delta_bytes(1, (2, 2), (0, 0, 2, 2), "Picture/a.png", WEBP_2X2),
    );

    let mut assets = Assets::new(&root);
    for name in ["Picture/self.png", "Picture/a.png"] {
        let error = assets.load(name).expect_err("cycle must fail");
        assert!(
            matches!(
                &error,
                AssetError::Delta { detail, .. } if detail.contains("cycle")
            ),
            "unexpected error for {name}: {error:?}"
        );
    }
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
        assets.cached("Picture/delta.png").is_none(),
        "the non-base delta must be evicted before its active base image"
    );
    assert!(
        assets.cached("Picture/base.png").is_some(),
        "the active delta base stays cached while a non-base entry can be evicted"
    );
    assets.set_cache_byte_limit(36);
    let tight = assets
        .load("Picture/delta.png")
        .expect("delta reloads under tight budget");
    assert_eq!(tight.rgba, expected_mode1());
    assert!(
        assets.cached("Picture/base.png").is_none(),
        "when only the base can be evicted, the fallback pass evicts it"
    );
    assert!(
        assets.cached("Picture/delta.png").is_some(),
        "the composed delta stays cached when its base is evicted"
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
        "strict pixel sweep: images={} patches={patches} max_channel_diff=0",
        entries.len()
    );
    let _ = fs::remove_dir_all(root);
}
