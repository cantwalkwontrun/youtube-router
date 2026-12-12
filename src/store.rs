#[cfg(test)]
use crate::native;
use crate::{
    Result, RouterError,
    discovery::read_bounded,
    launch,
    model::{BrowserInstallation, BrowserSelection},
    paths::{self, KnownRoots},
    profile_registry,
};
use std::{
    fs,
    path::{Path, PathBuf},
};
#[cfg(test)]
use std::{
    fs::OpenOptions,
    io::Write,
    sync::atomic::{AtomicU64, Ordering},
};

const MAX_BYTES: usize = 16 * 1024;
#[cfg(test)]
static NEXT_TEMPORARY: AtomicU64 = AtomicU64::new(1);

pub fn parse(bytes: &[u8], roots: &KnownRoots) -> Result<BrowserSelection> {
    if bytes.len() > MAX_BYTES {
        return Err(RouterError::InvalidSelection);
    }
    let selection: BrowserSelection =
        serde_json::from_slice(bytes).map_err(|_| RouterError::InvalidSelection)?;
    if selection.schema_version != 1 {
        return Err(RouterError::InvalidSelection);
    }
    roots.decode(&selection.executable_path)?;
    roots.decode(&selection.profile_directory)?;
    if selection
        .web_app_id
        .as_deref()
        .is_some_and(|id| !crate::extensions::uuid(id))
    {
        return Err(RouterError::InvalidSelection);
    }
    Ok(selection)
}

pub fn path(roots: &KnownRoots) -> Result<PathBuf> {
    Ok(roots.prototype_directory()?.join("browser-selection.json"))
}

pub fn load_from(path: &Path, roots: &KnownRoots) -> Result<Option<BrowserSelection>> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(RouterError::StorageUnavailable),
        _ => (),
    }
    paths::no_redirected_ancestors(path)?;
    parse(&read_bounded(path, MAX_BYTES)?, roots).map(Some)
}

pub fn load(roots: &KnownRoots) -> Result<Option<BrowserSelection>> {
    match profile_registry::load(roots)? {
        Some(registry) => Ok(registry
            .default_entry()
            .map(|entry| entry.selection.clone())),
        None => load_from(&path(roots)?, roots),
    }
}

pub const RECOVERY_MESSAGE: &str = "Saved settings could not be read. Saving and launching are disabled; no profile has been changed. Preserve profile-registry.json and its .previous backup in %LOCALAPPDATA%\\YouTubeWindowRouterRustPrototype for recovery; older setups use browser-selection.json. Do not delete BrowserProfiles.";

pub fn load_status(
    result: Result<Option<BrowserSelection>>,
) -> (Option<BrowserSelection>, Option<RouterError>) {
    match result {
        Ok(selection) => (selection, None),
        Err(error) => (None, Some(error)),
    }
}

pub fn save(
    selection: &BrowserSelection,
    catalog: &[BrowserInstallation],
    roots: &KnownRoots,
) -> Result<()> {
    launch::validate_selection(selection, catalog, roots)?;
    persist_selection(selection, roots)
}

fn persist_selection(selection: &BrowserSelection, roots: &KnownRoots) -> Result<()> {
    profile_registry::upsert(selection, None, None, true, roots).map(|_| ())
}

#[cfg(test)]
fn write_record(
    selection: &BrowserSelection,
    destination: &Path,
    roots: &KnownRoots,
) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(selection).map_err(|_| RouterError::InvalidSelection)?;
    if bytes.len() > MAX_BYTES {
        return Err(RouterError::InvalidSelection);
    }
    let directory = destination.parent().ok_or(RouterError::InvalidPath)?;
    paths::no_redirected_ancestors(directory)?;
    let backup = directory.join("browser-selection.json.previous");
    paths::no_redirected_ancestors(destination)?;
    paths::no_redirected_ancestors(&backup)?;
    let temporary = directory.join(format!(
        ".selection-{}-{}.tmp",
        std::process::id(),
        NEXT_TEMPORARY.fetch_add(1, Ordering::Relaxed)
    ));
    let mut temporary_owned = false;
    let result = (|| {
        let mut stream = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|_| RouterError::StorageUnavailable)?;
        temporary_owned = true;
        stream
            .write_all(&bytes)
            .and_then(|_| stream.sync_all())
            .map_err(|_| RouterError::StorageUnavailable)?;
        drop(stream);
        // Preserve the previous bounded, validated record before replacement.
        if destination.is_file() {
            let previous = read_bounded(destination, MAX_BYTES)?;
            parse(&previous, roots)?;
            fs::write(&backup, previous).map_err(|_| RouterError::StorageUnavailable)?;
        }
        native::atomic_replace(&temporary, destination)
    })();
    // Remove only this call's exact scratch file, never profiles or directories.
    if temporary_owned {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    fn roots() -> KnownRoots {
        KnownRoots(vec![
            ("%ProgramFiles%", PathBuf::from(r"C:\Program Files")),
            ("%APPDATA%", PathBuf::from(r"C:\AppData")),
        ])
    }
    fn record() -> String {
        r#"{"schemaVersion":1,"browserKind":"Firefox","executablePath":"%ProgramFiles%\\Mozilla Firefox\\firefox.exe","profileDirectory":"%APPDATA%\\Profiles\\Default","webAppId":null}"#.into()
    }
    #[test]
    fn schema_matches_existing_router_without_selecting_native_mode() {
        let parsed = parse(record().as_bytes(), &roots()).unwrap();
        assert_eq!(parsed.schema_version, 1);
        assert!(parsed.web_app_id.is_none());
        assert_eq!(
            parse(&serde_json::to_vec(&parsed).unwrap(), &roots()).unwrap(),
            parsed
        );
    }
    #[test]
    fn duplicate_unknown_missing_and_numeric_fields_are_rejected() {
        for invalid in [
            record().replace(
                "\"schemaVersion\":1",
                "\"schemaVersion\":1,\"schemaVersion\":1",
            ),
            record().replace("\"schemaVersion\":1", "\"schemaVersion\":2"),
            record().replace("\"schemaVersion\":1,", ""),
            record().replace("\"Firefox\"", "0"),
            record().replace("\"webAppId\":null", "\"extra\":true"),
            record().replace("\"webAppId\":null", "\"webAppId\":\"bad\""),
            " ".repeat(MAX_BYTES + 1),
        ] {
            assert!(parse(invalid.as_bytes(), &roots()).is_err());
        }
    }
    #[test]
    fn storage_location_is_not_the_existing_routers_directory() {
        let roots = KnownRoots(vec![("%LOCALAPPDATA%", PathBuf::from(r"C:\Local"))]);
        assert_eq!(
            path(&roots).unwrap(),
            PathBuf::from(r"C:\Local\YouTubeWindowRouterRustPrototype\browser-selection.json")
        );
    }

    #[test]
    fn reads_do_not_create_missing_settings() {
        let fixture = crate::test_support::FixtureDirectory::new();
        let path = fixture.0.join("browser-selection.json");
        assert_eq!(load_from(&path, &roots()).unwrap(), None);
        assert!(!path.exists());
    }

    #[test]
    fn atomic_settings_round_trip_and_previous_record_is_preserved() {
        let fixture = crate::test_support::FixtureDirectory::new();
        let roots = roots();
        // Override only the storage path for this generated fixture.
        let first = parse(record().as_bytes(), &roots).unwrap();
        let destination = fixture.0.join("browser-selection.json");
        write_record(&first, &destination, &roots).unwrap();
        assert_eq!(
            load_from(&destination, &roots).unwrap(),
            Some(first.clone())
        );
        let mut second = first.clone();
        second.profile_directory = "%APPDATA%\\Profiles\\Other".into();
        write_record(&second, &destination, &roots).unwrap();
        assert_eq!(load_from(&destination, &roots).unwrap(), Some(second));
        assert_eq!(
            load_from(&fixture.0.join("browser-selection.json.previous"), &roots).unwrap(),
            Some(first)
        );
        assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 2);
    }

    #[test]
    fn malformed_previous_settings_are_not_overwritten() {
        let fixture = crate::test_support::FixtureDirectory::new();
        let destination = fixture.0.join("browser-selection.json");
        fs::write(&destination, b"invalid record").unwrap();
        let selection = parse(record().as_bytes(), &roots()).unwrap();
        assert!(write_record(&selection, &destination, &roots()).is_err());
        assert_eq!(fs::read(&destination).unwrap(), b"invalid record");
        assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 1);
    }

    #[test]
    fn missing_and_unreadable_settings_are_distinct() {
        assert_eq!(load_status(Ok(None)), (None, None));
        for error in [
            RouterError::InvalidSelection,
            RouterError::StorageUnavailable,
            RouterError::InvalidPath,
        ] {
            assert_eq!(load_status(Err(error)), (None, Some(error)));
        }
        assert!(RECOVERY_MESSAGE.contains("Do not delete BrowserProfiles"));
        assert!(!RECOVERY_MESSAGE.contains("C:\\Users\\"));
    }
}
