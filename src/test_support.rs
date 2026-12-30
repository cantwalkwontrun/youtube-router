//! Isolate generated fixtures from installed profiles and other test runs.
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT: AtomicU64 = AtomicU64::new(1);

pub fn fixture_root() -> PathBuf {
    std::env::var_os("ROUTER_TEST_DIR")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| std::env::current_dir().unwrap().join(".build"))
        .join("test-fixtures")
}

pub struct FixtureDirectory(pub PathBuf);
impl FixtureDirectory {
    pub fn new() -> Self {
        let root = fixture_root();
        crate::paths::no_redirected_ancestors(&root).unwrap();
        fs::create_dir_all(&root).unwrap();
        let path = root.join(format!(
            "{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap(); // Never overwrite an existing fixture.
        Self(path)
    }
}
impl Drop for FixtureDirectory {
    fn drop(&mut self) {
        for name in [
            "bounded.bin",
            "browser-selection.json",
            "browser-selection.json.previous",
        ] {
            let _ = fs::remove_file(self.0.join(name));
        }
        // Non-recursive removal fails harmlessly if an unexpected file exists.
        let _ = fs::remove_dir(&self.0);
    }
}
