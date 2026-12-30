use crate::{Result, RouterError};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct KnownRoots(pub Vec<(&'static str, PathBuf)>);

pub fn normalise(value: &str) -> Result<PathBuf> {
    if value.is_empty() || value.len() > 4096 || value.chars().any(char::is_control) {
        return Err(RouterError::InvalidPath);
    }
    let value = value.replace('/', "\\");
    let bytes = value.as_bytes();
    if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || bytes[2] != b'\\' {
        return Err(RouterError::InvalidPath);
    }
    let mut parts = Vec::new();
    for part in value[3..].split('\\') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".."
            || part.ends_with(['.', ' '])
            || part.contains([':', '"', '<', '>', '|', '?', '*'])
        {
            return Err(RouterError::InvalidPath);
        }
        let stem = part.split('.').next().unwrap_or("").to_ascii_uppercase();
        if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || (stem.len() == 4
                && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && matches!(stem.as_bytes()[3], b'1'..=b'9'))
        {
            return Err(RouterError::InvalidPath);
        }
        parts.push(part);
    }
    let drive = (bytes[0] as char).to_ascii_uppercase();
    Ok(PathBuf::from(if parts.is_empty() {
        format!("{drive}:\\")
    } else {
        format!("{drive}:\\{}", parts.join("\\"))
    }))
}

pub fn equal(first: &Path, second: &Path) -> bool {
    match (
        normalise(&first.to_string_lossy()),
        normalise(&second.to_string_lossy()),
    ) {
        (Ok(a), Ok(b)) => a
            .to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy()),
        _ => false,
    }
}

pub fn within(path: &Path, root: &Path) -> bool {
    let (Ok(path), Ok(root)) = (
        normalise(&path.to_string_lossy()),
        normalise(&root.to_string_lossy()),
    ) else {
        return false;
    };
    let prefix =
        format!("{}\\", root.to_string_lossy().trim_end_matches('\\')).to_ascii_lowercase();
    path.to_string_lossy()
        .to_ascii_lowercase()
        .starts_with(&prefix)
}

impl KnownRoots {
    pub fn system() -> Result<Self> {
        let mut roots = Vec::new();
        for (token, name) in [
            ("%LOCALAPPDATA%", "LOCALAPPDATA"),
            ("%APPDATA%", "APPDATA"),
            ("%ProgramFiles%", "ProgramFiles"),
            ("%ProgramFiles(x86)%", "ProgramFiles(x86)"),
        ] {
            if let Ok(value) = std::env::var(name) {
                roots.push((token, normalise(&value)?));
            }
        }
        if !roots.iter().any(|(token, _)| *token == "%LOCALAPPDATA%")
            || !roots.iter().any(|(token, _)| *token == "%APPDATA%")
        {
            return Err(RouterError::InvalidPath);
        }
        Ok(Self(roots))
    }
    pub fn root(&self, token: &str) -> Result<&Path> {
        self.0
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(token))
            .map(|(_, path)| path.as_path())
            .ok_or(RouterError::InvalidPath)
    }
    pub fn encode(&self, path: &Path) -> Result<String> {
        let path = normalise(&path.to_string_lossy())?;
        let mut roots: Vec<_> = self.0.iter().collect();
        roots.sort_by_key(|(_, root)| std::cmp::Reverse(root.as_os_str().len()));
        for (token, root) in roots {
            if equal(&path, root) {
                return Ok((*token).into());
            }
            if within(&path, root) {
                let full = path.to_string_lossy();
                let prefix = root.to_string_lossy();
                let suffix = &full[prefix.trim_end_matches('\\').len() + 1..];
                if suffix.contains('%') {
                    return Err(RouterError::InvalidPath);
                }
                return Ok(format!("{token}\\{suffix}"));
            }
        }
        Err(RouterError::InvalidPath)
    }
    pub fn decode(&self, value: &str) -> Result<PathBuf> {
        for (token, root) in &self.0 {
            if value.eq_ignore_ascii_case(token) {
                return Ok(root.clone());
            }
            if value.len() > token.len()
                && value
                    .get(..token.len())
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(token))
                && matches!(value.as_bytes()[token.len()], b'\\' | b'/')
            {
                let suffix = &value[token.len() + 1..];
                if suffix.is_empty() || suffix.contains('%') || suffix.starts_with(['\\', '/']) {
                    return Err(RouterError::InvalidPath);
                }
                let resolved = normalise(&format!("{}\\{suffix}", root.to_string_lossy()))?;
                return if within(&resolved, root) {
                    Ok(resolved)
                } else {
                    Err(RouterError::InvalidPath)
                };
            }
        }
        Err(RouterError::InvalidPath)
    }
    pub fn prototype_directory(&self) -> Result<PathBuf> {
        Ok(self.root("%LOCALAPPDATA%")?.join("YouTube Router"))
    }

    // Only the running manager, under the shared instance lock, may move data.
    pub fn migrate_legacy_directory(&self) -> Result<()> {
        let old = self
            .root("%LOCALAPPDATA%")?
            .join("YouTubeWindowRouterRustPrototype");
        no_redirected_ancestors(&old)?;
        if !old
            .try_exists()
            .map_err(|_| RouterError::StorageUnavailable)?
        {
            return Ok(());
        }
        let new = self.prototype_directory()?;
        no_redirected_ancestors(&new)?;
        if !old.is_dir()
            || new
                .try_exists()
                .map_err(|_| RouterError::StorageUnavailable)?
        {
            return Err(RouterError::MigrationBlocked);
        }
        std::fs::rename(old, new).map_err(|_| RouterError::MigrationBlocked)
    }
}

pub fn no_redirected_ancestors(path: &Path) -> Result<()> {
    use std::os::windows::fs::MetadataExt;
    for parent in path.ancestors() {
        match std::fs::symlink_metadata(parent) {
            Ok(metadata)
                if metadata.file_attributes()
                    & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
                    != 0 =>
            {
                return Err(RouterError::InvalidPath);
            }
            Ok(_) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(_) => return Err(RouterError::InvalidPath),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn migration_preserves_contents_and_refuses_collisions() {
        let fixture = crate::test_support::FixtureDirectory::new();
        let roots = KnownRoots(vec![("%LOCALAPPDATA%", fixture.0.clone())]);
        let old = fixture.0.join("YouTubeWindowRouterRustPrototype");
        let new = fixture.0.join("YouTube Router");
        std::fs::create_dir(&old).unwrap();
        std::fs::create_dir(&new).unwrap();
        std::fs::write(old.join("profile-registry.json"), b"saved").unwrap();
        assert!(matches!(
            roots.migrate_legacy_directory(),
            Err(RouterError::MigrationBlocked)
        ));
        std::fs::remove_dir(&new).unwrap();
        roots.migrate_legacy_directory().unwrap();
        roots.migrate_legacy_directory().unwrap();
        assert!(!old.exists());
        let file = new.join("profile-registry.json");
        assert_eq!(std::fs::read(&file).unwrap(), b"saved");
        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(new).unwrap();
    }
    pub fn roots() -> KnownRoots {
        KnownRoots(vec![
            (
                "%LOCALAPPDATA%",
                PathBuf::from(r"C:\Users\Example\AppData\Local"),
            ),
            (
                "%APPDATA%",
                PathBuf::from(r"C:\Users\Example\AppData\Roaming"),
            ),
            ("%ProgramFiles%", PathBuf::from(r"C:\Program Files")),
        ])
    }
    #[test]
    fn reject_ambiguous_and_device_paths() {
        for bad in [
            r"..\file",
            r"\server\share",
            r"\\?\C:\file",
            r"C:relative",
            r"C:\a\..\b",
            "C:\\bad\0",
            r"C:\NUL.txt",
            r"C:\x:stream",
            r"C:\name.",
            r"C:\name ",
        ] {
            assert!(normalise(bad).is_err(), "{bad:?}");
        }
        assert_eq!(
            normalise("c:/Program Files/Browser/").unwrap(),
            PathBuf::from(r"C:\Program Files\Browser")
        );
    }
    #[test]
    fn sibling_prefix_is_not_containment() {
        assert!(within(Path::new(r"C:\Root\Child"), Path::new(r"C:\Root")));
        assert!(!within(
            Path::new(r"C:\RootOther\Child"),
            Path::new(r"C:\Root")
        ));
        assert!(!within(Path::new(r"C:\Root"), Path::new(r"C:\Root")));
    }
    #[test]
    fn drive_root_preserves_first_character() {
        let roots = KnownRoots(vec![("%DRIVE%", PathBuf::from(r"D:\"))]);
        for name in ["Profiles", "École"] {
            let path = PathBuf::from(format!(r"D:\{name}"));
            let token = roots.encode(&path).unwrap();
            assert_eq!(roots.decode(&token).unwrap(), path);
        }
    }
    #[test]
    fn portable_tokens_round_trip_without_private_roots() {
        let roots = roots();
        let path = Path::new(r"C:\Users\Example\AppData\Local\Browser\Default");
        assert_eq!(
            roots.encode(path).unwrap(),
            r"%LOCALAPPDATA%\Browser\Default"
        );
        assert!(equal(
            &roots.decode(r"%localappdata%\Browser\Default").unwrap(),
            path
        ));
    }
    #[test]
    fn saved_tokens_cannot_escape_or_nest() {
        for bad in [
            r"%LOCALAPPDATA%\..\Outside",
            r"%LOCALAPPDATA%\C:\Outside",
            r"%LOCALAPPDATA%\%APPDATA%\x",
            r"%UNKNOWN%\x",
            r"C:\Users\Example\x",
            r"%LOCALAPPDATA%\\server\x",
        ] {
            assert!(roots().decode(bad).is_err(), "{bad}");
        }
        assert!(
            roots()
                .encode(Path::new(r"D:\Outside\browser.exe"))
                .is_err()
        );
    }

    #[test]
    fn unicode_profiles_round_trip_and_invalid_unicode_tokens_do_not_panic() {
        let roots = roots();
        let path = Path::new(r"C:\Users\Example\AppData\Roaming\Profiles\日本語 🧲");
        assert!(equal(
            &roots.decode(&roots.encode(path).unwrap()).unwrap(),
            path
        ));
        for bad in ["🧲🧲🧲🧲🧲", "%APPDATA🧲%\\Profile", "%APPDATA%\\Profile\0"] {
            assert!(roots.decode(bad).is_err());
        }
    }
}
