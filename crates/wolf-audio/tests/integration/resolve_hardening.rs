//! `Engine::resolve` must stay inside the configured asset roots while preserving
//! overlay priority and the `Data/` fallback.

use std::path::{Path, PathBuf};

use wolf_audio::Engine;

fn scratch_dir(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("target/test-scratch/audio_resolve")
        .join(name);
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch dir");
    path
}

fn write_file(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("parent dir");
    }
    std::fs::write(path, bytes).expect("write fixture");
}

#[test]
fn relative_traversal_empty_names_and_nul_are_rejected() {
    let root = scratch_dir("traversal");
    write_file(&root.join("BGM/ok.ogg"), b"ok");
    write_file(&root.join("../outside.ogg"), b"outside");

    let engine = Engine::null_with_overlays(&root, Vec::new());
    assert_eq!(
        engine.resolve("BGM/ok.ogg"),
        Some(std::fs::canonicalize(root.join("BGM/ok.ogg")).expect("canonical"))
    );
    assert_eq!(engine.resolve("../outside.ogg"), None);
    assert_eq!(engine.resolve("BGM/../../outside.ogg"), None);
    assert_eq!(engine.resolve("..\\outside.ogg"), None);
    assert_eq!(engine.resolve("BGM/..\\outside.ogg"), None);
    // Rooted-but-not-absolute on Windows ("\foo") and absolute on Unix ("/foo")
    // must both be rejected rather than replacing the configured root on join.
    assert_eq!(engine.resolve("/BGM/ok.ogg"), None);
    assert_eq!(engine.resolve(""), None);
    assert_eq!(engine.resolve("BGM/\0ok.ogg"), None);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn absolute_paths_outside_the_roots_are_rejected_but_inside_paths_survive() {
    let root = scratch_dir("absolute");
    let inside = root.join("BGM/inside.ogg");
    let outside = root.parent().expect("parent").join("outside-absolute.ogg");
    write_file(&inside, b"inside");
    write_file(&outside, b"outside");

    let engine = Engine::null_with_overlays(&root, Vec::new());
    assert_eq!(
        engine.resolve(&inside.to_string_lossy()),
        Some(std::fs::canonicalize(&inside).expect("canonical")),
        "an absolute path inside the asset root is still valid"
    );
    assert_eq!(
        engine.resolve(&outside.to_string_lossy()),
        None,
        "an absolute path outside every root must not be read"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn absolute_paths_inside_an_overlay_are_accepted() {
    let base = scratch_dir("overlay_base");
    let overlay = scratch_dir("overlay_root");
    let file = overlay.join("SE/click.ogg");
    write_file(&file, b"click");

    let engine = Engine::null_with_overlays(&base, vec![overlay.clone()]);
    assert_eq!(
        engine.resolve(&file.to_string_lossy()),
        Some(std::fs::canonicalize(&file).expect("canonical"))
    );

    let _ = std::fs::remove_dir_all(&base);
    let _ = std::fs::remove_dir_all(&overlay);
}

#[test]
fn overlays_and_the_data_fallback_keep_their_priority() {
    let base = scratch_dir("priority_base");
    let first = scratch_dir("priority_first");
    let second = scratch_dir("priority_second");
    write_file(&base.join("BGM/theme.ogg"), b"base");
    write_file(&base.join("Data/BGM/root-only.ogg"), b"data");
    write_file(&first.join("BGM/theme.ogg"), b"first");
    write_file(&second.join("BGM/theme.ogg"), b"second");

    let engine = Engine::null_with_overlays(&base, vec![first.clone(), second.clone()]);
    assert_eq!(
        engine.resolve("BGM/theme.ogg"),
        Some(std::fs::canonicalize(second.join("BGM/theme.ogg")).expect("canonical")),
        "the later overlay wins"
    );
    assert_eq!(
        engine.resolve("BGM/root-only.ogg"),
        Some(std::fs::canonicalize(base.join("Data/BGM/root-only.ogg")).expect("canonical")),
        "the Data/ fallback remains available"
    );

    let _ = std::fs::remove_dir_all(&base);
    let _ = std::fs::remove_dir_all(&first);
    let _ = std::fs::remove_dir_all(&second);
}
