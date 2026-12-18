//! A stray `BGM/theme.ogg` in the process working directory must not shadow the
//! game's data. This lives in its own test binary because it changes the process
//! CWD.

use std::path::Path;

use wolf_audio::Engine;

#[test]
fn a_same_named_file_in_the_current_directory_is_not_picked_up() {
    let base = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("target/test-scratch/audio_resolve_cwd");
    let _ = std::fs::remove_dir_all(&base);
    let cwd = base.join("cwd");
    let root = base.join("root");
    std::fs::create_dir_all(cwd.join("BGM")).expect("cwd BGM dir");
    std::fs::create_dir_all(&root).expect("asset root");
    std::fs::write(cwd.join("BGM/theme.ogg"), b"cwd decoy").expect("decoy file");

    let original = std::env::current_dir().expect("current dir");
    std::env::set_current_dir(&cwd).expect("enter fixture cwd");
    let engine = Engine::null_with_overlays(&root, Vec::new());
    let resolved = engine.resolve("BGM/theme.ogg");
    std::env::set_current_dir(&original).expect("restore current dir");

    assert_eq!(
        resolved, None,
        "the bare-CWD candidate must not find a same-named file"
    );

    let _ = std::fs::remove_dir_all(&base);
}
