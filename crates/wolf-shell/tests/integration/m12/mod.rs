pub mod save_fixture;
use std::fs;
use std::path::{Path, PathBuf};

pub struct Fixture(pub PathBuf);
impl Fixture {
    pub fn new(label: &str) -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../work/out")
            .join(format!("m12-{label}-{}", std::process::id()));
        fs::create_dir_all(root.join("Save")).unwrap();
        Self(root)
    }

    pub fn save(&self) -> PathBuf {
        self.0.join("Save")
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
