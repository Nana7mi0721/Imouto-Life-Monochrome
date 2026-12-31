use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder, RgbImage, RgbaImage};
use wolf_game::assets::MAX_DIMENSION;

struct Scratch {
    path: PathBuf,
}

impl Scratch {
    fn new(tag: &str) -> Self {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-scratch")
            .join(format!("media-raw-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create scratch directory");
        Self { path }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn run_cli(root: &Path, list: &Path, out_dir: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_media-raw"))
        .arg("--root")
        .arg(root)
        .arg("--list")
        .arg(list)
        .arg("--out-dir")
        .arg(out_dir)
        .output()
        .expect("run media-raw")
}

fn assert_failure(output: &Output, needle: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "media-raw unexpectedly succeeded\nstdout:\n{}\nstderr:\n{stderr}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        stderr.contains(needle),
        "stderr did not contain {needle:?}:\n{stderr}"
    );
}

fn png_bytes(image: &RgbaImage) -> Vec<u8> {
    let mut bytes = Vec::new();
    PngEncoder::new(&mut bytes)
        .write_image(
            image.as_raw(),
            image.width(),
            image.height(),
            ExtendedColorType::Rgba8,
        )
        .expect("encode PNG");
    bytes
}

fn jpeg_bytes(image: &RgbImage) -> Vec<u8> {
    let mut bytes = Vec::new();
    JpegEncoder::new_with_quality(&mut bytes, 90)
        .write_image(
            image.as_raw(),
            image.width(),
            image.height(),
            ExtendedColorType::Rgb8,
        )
        .expect("encode JPEG");
    bytes
}

fn assert_raw_matches(path: &Path, encoded: &[u8]) {
    let expected = image::load_from_memory(encoded)
        .expect("decode expected image")
        .to_rgba8();
    let raw = fs::read(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    assert_eq!(&raw[..8], b"WOLFRAW1", "{} header magic", path.display());
    let width = u32::from_le_bytes(raw[8..12].try_into().expect("width"));
    let height = u32::from_le_bytes(raw[12..16].try_into().expect("height"));
    assert_eq!((width, height), expected.dimensions(), "{}", path.display());
    assert_eq!(
        &raw[16..],
        expected.as_raw().as_slice(),
        "{} pixel bytes",
        path.display()
    );
}

#[test]
fn decodes_png_and_jpeg_with_runtime_pixels() {
    let scratch = Scratch::new("decode");
    let root = scratch.path.join("data");
    let out_dir = scratch.path.join("out");
    fs::create_dir_all(root.join("nested")).expect("create nested");
    fs::create_dir_all(root.join("photos")).expect("create photos");
    fs::create_dir_all(&out_dir).expect("create out dir");
    fs::write(out_dir.join("keep.txt"), b"keep me").expect("write sentinel");
    fs::create_dir_all(out_dir.join("nested")).expect("create nested out dir");
    fs::write(out_dir.join("nested/alpha.png.rgba"), b"stale").expect("write stale output");

    let png = RgbaImage::from_raw(
        3,
        2,
        vec![
            0, 0, 0, 0, 255, 0, 0, 255, 0, 255, 0, 128, 0, 0, 255, 255, 255, 255, 255, 255, 12, 34,
            56, 200,
        ],
    )
    .expect("PNG pixels");
    let png = png_bytes(&png);
    fs::write(root.join("nested/alpha.png"), &png).expect("write PNG");

    let mut rgb = Vec::new();
    for y in 0..4u16 {
        for x in 0..5u16 {
            rgb.extend_from_slice(&[(x * 41) as u8, (y * 67) as u8, ((x + y) * 29) as u8]);
        }
    }
    let jpeg = RgbImage::from_raw(5, 4, rgb).expect("JPEG pixels");
    let jpeg = jpeg_bytes(&jpeg);
    fs::write(root.join("photos/color.jpg"), &jpeg).expect("write JPEG");

    let manifest = scratch.path.join("manifest.txt");
    fs::write(
        &manifest,
        "\r\nnested/alpha.png\r\n\r\nphotos/color.jpg\r\n",
    )
    .expect("write manifest");

    let output = run_cli(&root, &manifest, &out_dir);
    assert!(
        output.status.success(),
        "media-raw failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    assert_raw_matches(&out_dir.join("nested/alpha.png.rgba"), &png);
    assert_raw_matches(&out_dir.join("photos/color.jpg.rgba"), &jpeg);
    assert_eq!(
        fs::read(out_dir.join("keep.txt")).expect("sentinel"),
        b"keep me"
    );
}

#[test]
fn rejects_unsafe_manifest_paths() {
    let scratch = Scratch::new("paths");
    let root = scratch.path.join("data");
    let out_dir = scratch.path.join("out");
    fs::create_dir_all(&root).expect("create root");

    let cases = [
        ("/absolute.png", "absolute paths are not allowed"),
        ("../escape.png", "dot and dot-dot segments are not allowed"),
        ("nested\\windows.png", "backslashes are not allowed"),
        ("C:/drive.png", "colon is not allowed"),
        ("nested//empty.png", "empty path segment"),
        ("./dot.png", "dot and dot-dot segments are not allowed"),
    ];
    for (index, (entry, needle)) in cases.into_iter().enumerate() {
        let manifest = scratch.path.join(format!("invalid-{index}.txt"));
        fs::write(&manifest, format!("{entry}\n")).expect("write manifest");
        let output = run_cli(&root, &manifest, &out_dir);
        assert_failure(&output, needle);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let quoted_entry = format!("{entry:?}");
        assert!(
            stderr.contains(&quoted_entry),
            "stderr did not identify {entry:?}:\n{stderr}"
        );
    }
}

#[test]
fn rejects_duplicate_paths() {
    let scratch = Scratch::new("duplicate");
    let root = scratch.path.join("data");
    let out_dir = scratch.path.join("out");
    fs::create_dir_all(&root).expect("create root");
    let manifest = scratch.path.join("manifest.txt");
    fs::write(&manifest, "Picture/same.png\nPicture/same.png\n").expect("write manifest");

    let output = run_cli(&root, &manifest, &out_dir);
    assert_failure(&output, "duplicate path");
}

#[test]
fn rejects_non_utf8_manifest() {
    let scratch = Scratch::new("non-utf8");
    let root = scratch.path.join("data");
    let out_dir = scratch.path.join("out");
    fs::create_dir_all(&root).expect("create root");
    let manifest = scratch.path.join("manifest.txt");
    fs::write(&manifest, [0xFF, 0xFE, b'\n']).expect("write manifest");

    let output = run_cli(&root, &manifest, &out_dir);
    assert_failure(&output, "is not valid UTF-8");
}

#[test]
fn rejects_images_above_the_runtime_dimension_limit() {
    let scratch = Scratch::new("oversize");
    let root = scratch.path.join("data");
    let out_dir = scratch.path.join("out");
    fs::create_dir_all(&root).expect("create root");
    let width = MAX_DIMENSION + 1;
    let pixels = vec![0_u8; width as usize * 4];
    let image = RgbaImage::from_raw(width, 1, pixels).expect("oversized pixels");
    fs::write(root.join("wide.png"), png_bytes(&image)).expect("write PNG");
    let manifest = scratch.path.join("manifest.txt");
    fs::write(&manifest, "wide.png\n").expect("write manifest");

    let output = run_cli(&root, &manifest, &out_dir);
    assert_failure(&output, "exceeding the runtime limit");
    assert!(!out_dir.join("wide.png.rgba").exists());
}

#[test]
fn rejects_symlinks_that_escape_the_root() {
    let scratch = Scratch::new("symlink");
    let root = scratch.path.join("data");
    let outside = scratch.path.join("outside");
    let out_dir = scratch.path.join("out");
    fs::create_dir_all(&root).expect("create root");
    fs::create_dir_all(&outside).expect("create outside");
    let image = RgbaImage::from_raw(1, 1, vec![1, 2, 3, 255]).expect("PNG pixels");
    fs::write(outside.join("escape.png"), png_bytes(&image)).expect("write outside PNG");

    let link = root.join("escape");
    if !make_dir_symlink(&outside, &link) {
        eprintln!("skipping symlink escape test: directory symlinks are unavailable");
        return;
    }
    let manifest = scratch.path.join("manifest.txt");
    fs::write(&manifest, "escape/escape.png\n").expect("write manifest");

    let output = run_cli(&root, &manifest, &out_dir);
    assert_failure(&output, "escapes the data root via a symlink");
}

#[cfg(unix)]
fn make_dir_symlink(target: &Path, link: &Path) -> bool {
    std::os::unix::fs::symlink(target, link).is_ok()
}

#[cfg(windows)]
fn make_dir_symlink(target: &Path, link: &Path) -> bool {
    std::os::windows::fs::symlink_dir(target, link).is_ok()
}

#[cfg(not(any(unix, windows)))]
fn make_dir_symlink(_target: &Path, _link: &Path) -> bool {
    false
}
