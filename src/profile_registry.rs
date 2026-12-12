//! Bounded, named launch bindings. Reading never creates or migrates settings.
//! Registry presence is authoritative, including an explicitly empty registry.
pub use crate::appearance::AppearancePreset;
use crate::{
    Result, RouterError,
    discovery::{read_bounded, strict_json},
    model::BrowserSelection,
    native, owned_profiles,
    paths::{self, KnownRoots},
    store,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
};

pub const MAX_PROFILES: usize = 64;
const MAX_BYTES: usize = 1024 * 1024;
const FILE_NAME: &str = "profile-registry.json";
static MUTATION: Mutex<()> = Mutex::new(());

fn default_appearance() -> AppearancePreset {
    AppearancePreset::BrowserDefault
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NamedSetup {
    pub id: String,
    pub name: String,
    pub selection: BrowserSelection,
    #[serde(default = "default_appearance")]
    pub appearance: AppearancePreset,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Registry {
    pub schema_version: u32,
    pub default_id: Option<String>,
    pub entries: Vec<NamedSetup>,
}

impl Registry {
    pub fn empty() -> Self {
        Self {
            schema_version: 1,
            default_id: None,
            entries: Vec::new(),
        }
    }

    pub fn default_entry(&self) -> Option<&NamedSetup> {
        self.default_id
            .as_ref()
            .and_then(|id| self.entries.iter().find(|entry| &entry.id == id))
    }
}

pub fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Names are display labels, never paths. Reject unsafe input rather than
/// silently truncating it or changing a label the caller asked to save.
pub fn validate_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 256
        || name.chars().count() > 80
        || name.trim() != name
        || matches!(name, "." | "..")
        || name.ends_with('.')
        || name.chars().any(|character| {
            character.is_control()
                || matches!(character, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                || "\\/:*?\"<>|%".contains(character)
        })
    {
        Err(RouterError::InvalidSelection)
    } else {
        Ok(())
    }
}

pub fn path(roots: &KnownRoots) -> Result<PathBuf> {
    Ok(roots.prototype_directory()?.join(FILE_NAME))
}

fn selection_key(
    selection: &BrowserSelection,
    roots: &KnownRoots,
) -> Result<(String, String, String)> {
    // Parsing validates portable tokens and schema only. A temporarily missing
    // browser/profile remains listed and is revalidated by the launch path.
    let bytes = serde_json::to_vec(selection).map_err(|_| RouterError::InvalidSelection)?;
    store::parse(&bytes, roots)?;
    Ok((
        selection.browser_kind.name().into(),
        roots
            .decode(&selection.executable_path)?
            .to_string_lossy()
            .to_ascii_lowercase(),
        roots
            .decode(&selection.profile_directory)?
            .to_string_lossy()
            .to_ascii_lowercase(),
    ))
}

pub fn parse(bytes: &[u8], roots: &KnownRoots) -> Result<Registry> {
    if bytes.len() > MAX_BYTES {
        return Err(RouterError::MetadataInvalid);
    }
    strict_json(bytes)?;
    let registry: Registry =
        serde_json::from_slice(bytes).map_err(|_| RouterError::MetadataInvalid)?;
    if registry.schema_version != 1 || registry.entries.len() > MAX_PROFILES {
        return Err(RouterError::MetadataInvalid);
    }
    let mut ids = HashSet::new();
    let mut bindings = HashSet::new();
    for entry in &registry.entries {
        if !valid_id(&entry.id) || !ids.insert(entry.id.as_str()) {
            return Err(RouterError::MetadataInvalid);
        }
        validate_name(&entry.name)?;
        if !bindings.insert(selection_key(&entry.selection, roots)?) {
            return Err(RouterError::MetadataInvalid);
        }
    }
    if registry
        .default_id
        .as_ref()
        .is_some_and(|id| !valid_id(id) || !ids.contains(id.as_str()))
    {
        return Err(RouterError::MetadataInvalid);
    }
    Ok(registry)
}

fn load_from(destination: &Path, roots: &KnownRoots) -> Result<Option<Registry>> {
    match fs::symlink_metadata(destination) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(RouterError::StorageUnavailable),
        Ok(metadata) if !metadata.is_file() => return Err(RouterError::MetadataInvalid),
        _ => (),
    }
    paths::no_redirected_ancestors(destination)?;
    parse(&read_bounded(destination, MAX_BYTES)?, roots).map(Some)
}

/// No discovery, migration, launch or write takes place when reading.
pub fn load(roots: &KnownRoots) -> Result<Option<Registry>> {
    load_from(&path(roots)?, roots)
}

pub fn list(roots: &KnownRoots) -> Result<Vec<NamedSetup>> {
    Ok(load(roots)?
        .map(|registry| registry.entries)
        .unwrap_or_default())
}

pub fn resolve(id: &str, roots: &KnownRoots) -> Result<NamedSetup> {
    if !valid_id(id) {
        return Err(RouterError::InvalidSelection);
    }
    load(roots)?
        .and_then(|registry| registry.entries.into_iter().find(|entry| entry.id == id))
        .ok_or(RouterError::InvalidSelection)
}

fn default_name(selection: &BrowserSelection) -> String {
    format!("YouTube — {}", selection.browser_kind.name())
}

fn inferred_appearance(selection: &BrowserSelection, roots: &KnownRoots) -> AppearancePreset {
    let Ok(directory) = roots.decode(&selection.profile_directory) else {
        return AppearancePreset::BrowserDefault;
    };
    owned_profiles::discover(selection.browser_kind, roots)
        .iter()
        .find(|profile| paths::equal(&profile.directory, &directory))
        .map(|profile| owned_profiles::appearance_for(selection.browser_kind, profile, roots))
        .unwrap_or(AppearancePreset::BrowserDefault)
}

/// Build a migration in memory. The caller commits one registry transaction;
/// the legacy selection remains byte-for-byte untouched for rollback.
fn read_or_import(roots: &KnownRoots) -> Result<(Registry, bool)> {
    if let Some(registry) = load(roots)? {
        return Ok((registry, false));
    }
    let mut registry = Registry::empty();
    if let Some(selection) = store::load_from(&store::path(roots)?, roots)? {
        let id = native::random_identifier()?;
        registry.default_id = Some(id.clone());
        registry.entries.push(NamedSetup {
            id,
            name: default_name(&selection),
            appearance: inferred_appearance(&selection, roots),
            selection,
        });
        Ok((registry, true))
    } else {
        Ok((registry, false))
    }
}

pub fn load_or_migrate(roots: &KnownRoots) -> Result<Registry> {
    let _guard = MUTATION
        .lock()
        .map_err(|_| RouterError::StorageUnavailable)?;
    let (registry, migrated) = read_or_import(roots)?;
    if migrated {
        write(&registry, roots)?;
    }
    Ok(registry)
}

pub fn upsert(
    selection: &BrowserSelection,
    name: Option<&str>,
    appearance: Option<AppearancePreset>,
    make_default: bool,
    roots: &KnownRoots,
) -> Result<NamedSetup> {
    let key = selection_key(selection, roots)?;
    if let Some(name) = name {
        validate_name(name)?;
    }
    let _guard = MUTATION
        .lock()
        .map_err(|_| RouterError::StorageUnavailable)?;
    let (mut registry, _) = read_or_import(roots)?;
    let existing = registry.entries.iter().position(|entry| {
        selection_key(&entry.selection, roots).is_ok_and(|candidate| candidate == key)
    });
    let entry = if let Some(index) = existing {
        let entry = &mut registry.entries[index];
        entry.selection = selection.clone();
        if let Some(name) = name {
            entry.name = name.into();
        }
        if let Some(appearance) = appearance {
            entry.appearance = appearance;
        }
        entry.clone()
    } else {
        if registry.entries.len() == MAX_PROFILES {
            return Err(RouterError::InvalidSelection);
        }
        let entry = NamedSetup {
            id: native::random_identifier()?,
            name: name
                .map(str::to_owned)
                .unwrap_or_else(|| default_name(selection)),
            selection: selection.clone(),
            appearance: appearance.unwrap_or_else(|| inferred_appearance(selection, roots)),
        };
        registry.entries.push(entry.clone());
        entry
    };
    if make_default {
        registry.default_id = Some(entry.id.clone());
    }
    write(&registry, roots)?;
    Ok(entry)
}

pub fn rename(id: &str, name: &str, roots: &KnownRoots) -> Result<()> {
    validate_name(name)?;
    edit(id, roots, |entry| entry.name = name.into())
}

pub fn set_appearance(id: &str, appearance: AppearancePreset, roots: &KnownRoots) -> Result<()> {
    edit(id, roots, |entry| entry.appearance = appearance)
}

fn edit(id: &str, roots: &KnownRoots, change: impl FnOnce(&mut NamedSetup)) -> Result<()> {
    if !valid_id(id) {
        return Err(RouterError::InvalidSelection);
    }
    let _guard = MUTATION
        .lock()
        .map_err(|_| RouterError::StorageUnavailable)?;
    let (mut registry, _) = read_or_import(roots)?;
    let entry = registry
        .entries
        .iter_mut()
        .find(|entry| entry.id == id)
        .ok_or(RouterError::InvalidSelection)?;
    change(entry);
    write(&registry, roots)
}

pub fn set_default(id: Option<&str>, roots: &KnownRoots) -> Result<()> {
    if id.is_some_and(|id| !valid_id(id)) {
        return Err(RouterError::InvalidSelection);
    }
    let _guard = MUTATION
        .lock()
        .map_err(|_| RouterError::StorageUnavailable)?;
    let (mut registry, _) = read_or_import(roots)?;
    if id.is_some_and(|id| !registry.entries.iter().any(|entry| entry.id == id)) {
        return Err(RouterError::InvalidSelection);
    }
    registry.default_id = id.map(str::to_owned);
    write(&registry, roots)
}

/// Remove only the launch binding. Browser profile data is never deleted here.
pub fn remove(id: &str, roots: &KnownRoots) -> Result<NamedSetup> {
    remove_many(&[id.to_owned()], roots)?
        .into_iter()
        .next()
        .ok_or(RouterError::InvalidSelection)
}

/// A single transaction removes all selected bindings or none of them.
pub fn remove_many(ids: &[String], roots: &KnownRoots) -> Result<Vec<NamedSetup>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut selected = HashSet::new();
    for id in ids {
        if !valid_id(id) || !selected.insert(id.as_str()) {
            return Err(RouterError::InvalidSelection);
        }
    }
    let _guard = MUTATION
        .lock()
        .map_err(|_| RouterError::StorageUnavailable)?;
    let (mut registry, _) = read_or_import(roots)?;
    if selected
        .iter()
        .any(|id| !registry.entries.iter().any(|entry| entry.id == *id))
    {
        return Err(RouterError::InvalidSelection);
    }
    let mut removed = Vec::new();
    registry.entries.retain(|entry| {
        if selected.contains(entry.id.as_str()) {
            removed.push(entry.clone());
            false
        } else {
            true
        }
    });
    if registry
        .default_id
        .as_ref()
        .is_some_and(|id| selected.contains(id.as_str()))
    {
        registry.default_id = None;
    }
    write(&registry, roots)?;
    Ok(removed)
}

fn write(registry: &Registry, roots: &KnownRoots) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(registry).map_err(|_| RouterError::MetadataInvalid)?;
    parse(&bytes, roots)?;
    let destination = path(roots)?;
    paths::no_redirected_ancestors(&destination)?;
    let previous = validated_file_bytes(&destination, roots)?;
    let directory = destination.parent().ok_or(RouterError::InvalidPath)?;
    fs::create_dir_all(directory).map_err(|_| RouterError::StorageUnavailable)?;
    paths::no_redirected_ancestors(&destination)?;
    let backup = directory.join("profile-registry.json.previous");
    paths::no_redirected_ancestors(&backup)?;
    // An unrelated or damaged recovery file is evidence, not a scratch file.
    // Validate it only when this transaction would actually replace it.
    let old_backup = if previous.is_some() {
        validated_file_bytes(&backup, roots)?
    } else {
        None
    };
    let temporary = directory.join(format!(
        ".profile-registry-{}.tmp",
        native::random_identifier()?
    ));
    let backup_temporary = directory.join(format!(
        ".profile-registry-previous-{}.tmp",
        native::random_identifier()?
    ));
    let mut owned = false;
    let mut backup_owned = false;
    let result = (|| {
        let mut stream = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|_| RouterError::StorageUnavailable)?;
        owned = true;
        stream
            .write_all(&bytes)
            .and_then(|_| stream.sync_all())
            .map_err(|_| RouterError::StorageUnavailable)?;
        drop(stream);
        if let Some(previous) = &previous {
            let mut stream = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&backup_temporary)
                .map_err(|_| RouterError::StorageUnavailable)?;
            backup_owned = true;
            stream
                .write_all(previous)
                .and_then(|_| stream.sync_all())
                .map_err(|_| RouterError::StorageUnavailable)?;
            drop(stream);
        }
        // Refuse a replacement during commit preparation. The single manager
        // also serialises its full read/modify/write mutations above.
        let current = validated_file_bytes(&destination, roots)?;
        if current != previous {
            return Err(RouterError::StorageUnavailable);
        }
        if previous.is_some() {
            if validated_file_bytes(&backup, roots)? != old_backup {
                return Err(RouterError::StorageUnavailable);
            }
            if old_backup.is_some() {
                native::atomic_replace(&backup_temporary, &backup)?;
            } else {
                install_new(&backup_temporary, &backup)?;
            }
        }
        // Do not change the latest valid destination if backup preparation or
        // commitment failed, or if it changed while committing the backup.
        if validated_file_bytes(&destination, roots)? != previous {
            return Err(RouterError::StorageUnavailable);
        }
        if previous.is_some() {
            native::atomic_replace(&temporary, &destination)
        } else {
            install_new(&temporary, &destination)
        }
    })();
    if owned {
        let _ = fs::remove_file(&temporary);
    }
    if backup_owned {
        let _ = fs::remove_file(&backup_temporary);
    }
    result
}

fn validated_file_bytes(path: &Path, roots: &KnownRoots) -> Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(RouterError::StorageUnavailable),
        Ok(metadata) if !metadata.is_file() => return Err(RouterError::MetadataInvalid),
        _ => (),
    }
    paths::no_redirected_ancestors(path)?;
    let bytes = read_bounded(path, MAX_BYTES)?;
    parse(&bytes, roots)?;
    Ok(Some(bytes))
}

fn install_new(source: &Path, destination: &Path) -> Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
    paths::no_redirected_ancestors(source)?;
    paths::no_redirected_ancestors(destination)?;
    // No REPLACE_EXISTING: a foreign file created since preflight must survive.
    if unsafe {
        MoveFileExW(
            native::wide(source).as_ptr(),
            native::wide(destination).as_ptr(),
            MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        Err(RouterError::StorageUnavailable)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::BrowserKind;

    struct Fixture {
        directory: crate::test_support::FixtureDirectory,
        roots: KnownRoots,
    }

    impl Fixture {
        fn new() -> Self {
            let directory = crate::test_support::FixtureDirectory::new();
            let roots = KnownRoots(vec![
                ("%LOCALAPPDATA%", directory.0.clone()),
                ("%APPDATA%", PathBuf::from(r"C:\Fixtures\Roaming")),
                ("%ProgramFiles%", PathBuf::from(r"C:\Fixtures\Programs")),
            ]);
            Self { directory, roots }
        }
        fn selection(&self, profile: usize) -> BrowserSelection {
            BrowserSelection {
                schema_version: 1,
                browser_kind: BrowserKind::Firefox,
                executable_path: r"%ProgramFiles%\Mozilla Firefox\firefox.exe".into(),
                profile_directory: format!(r"%APPDATA%\Profiles\Test{profile}"),
                web_app_id: None,
            }
        }
        fn legacy(&self, selection: &BrowserSelection) -> Vec<u8> {
            let destination = store::path(&self.roots).unwrap();
            fs::create_dir(destination.parent().unwrap()).unwrap();
            let bytes = serde_json::to_vec(selection).unwrap();
            fs::write(destination, &bytes).unwrap();
            bytes
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let root = self.roots.prototype_directory().unwrap();
            assert!(root.starts_with(&self.directory.0));
            for name in [
                FILE_NAME,
                "profile-registry.json.previous",
                "browser-selection.json",
            ] {
                let _ = fs::remove_file(root.join(name));
            }
            let _ = fs::remove_dir(root);
        }
    }

    #[test]
    fn reads_are_non_mutating_and_missing_browsers_remain_listed() {
        let fixture = Fixture::new();
        assert!(load(&fixture.roots).unwrap().is_none());
        assert!(list(&fixture.roots).unwrap().is_empty());
        assert!(load_or_migrate(&fixture.roots).unwrap().entries.is_empty());
        assert!(!fixture.roots.prototype_directory().unwrap().exists());
        let entry = upsert(&fixture.selection(0), None, None, true, &fixture.roots).unwrap();
        assert_eq!(resolve(&entry.id, &fixture.roots).unwrap(), entry);
        assert_eq!(
            load(&fixture.roots).unwrap().unwrap().default_entry(),
            Some(&entry)
        );
    }

    #[test]
    fn legacy_import_is_explicit_once_and_preserves_legacy_bytes() {
        let fixture = Fixture::new();
        let selection = fixture.selection(0);
        let legacy = fixture.legacy(&selection);
        assert!(load(&fixture.roots).unwrap().is_none());
        assert_eq!(
            store::load(&fixture.roots).unwrap(),
            Some(selection.clone())
        );
        assert!(!path(&fixture.roots).unwrap().exists());
        let migrated = load_or_migrate(&fixture.roots).unwrap();
        assert_eq!(migrated.entries.len(), 1);
        assert!(valid_id(&migrated.entries[0].id));
        assert_eq!(migrated.default_entry().unwrap().selection, selection);
        assert_eq!(load_or_migrate(&fixture.roots).unwrap(), migrated);
        assert_eq!(
            fs::read(store::path(&fixture.roots).unwrap()).unwrap(),
            legacy
        );
    }

    #[test]
    fn upsert_migrates_without_losing_entries_or_overwriting_existing_labels() {
        let fixture = Fixture::new();
        let first_selection = fixture.selection(0);
        let legacy = fixture.legacy(&first_selection);
        let first = upsert(
            &first_selection,
            Some("Study"),
            Some(AppearancePreset::BlackCompact),
            true,
            &fixture.roots,
        )
        .unwrap();
        let second = upsert(
            &fixture.selection(1),
            Some("Living room"),
            None,
            true,
            &fixture.roots,
        )
        .unwrap();
        let mut modified = first_selection;
        modified.executable_path = modified.executable_path.to_ascii_uppercase();
        modified.profile_directory = modified
            .profile_directory
            .replace('\\', "/")
            .to_ascii_uppercase();
        modified.web_app_id = Some("01234567-89ab-cdef-0123-456789abcdef".into());
        let updated = upsert(&modified, None, None, false, &fixture.roots).unwrap();
        assert_eq!(updated.id, first.id);
        assert_eq!(updated.name, "Study");
        assert_eq!(updated.appearance, AppearancePreset::BlackCompact);
        assert_eq!(updated.selection, modified);
        let registry = load(&fixture.roots).unwrap().unwrap();
        assert_eq!(registry.entries.len(), 2);
        assert_eq!(registry.default_id.as_deref(), Some(second.id.as_str()));
        assert_eq!(
            fs::read(store::path(&fixture.roots).unwrap()).unwrap(),
            legacy
        );
    }

    #[test]
    fn rename_default_and_remove_touch_only_the_named_binding() {
        let fixture = Fixture::new();
        let first = upsert(
            &fixture.selection(0),
            Some("First"),
            None,
            true,
            &fixture.roots,
        )
        .unwrap();
        let second = upsert(
            &fixture.selection(1),
            Some("Second"),
            None,
            false,
            &fixture.roots,
        )
        .unwrap();
        rename(&first.id, "Desk", &fixture.roots).unwrap();
        set_appearance(&first.id, AppearancePreset::BlackCompact, &fixture.roots).unwrap();
        set_default(Some(&second.id), &fixture.roots).unwrap();
        let removed = remove(&second.id, &fixture.roots).unwrap();
        assert_eq!(removed.id, second.id);
        let registry = load(&fixture.roots).unwrap().unwrap();
        assert!(registry.default_id.is_none());
        assert_eq!(registry.entries.len(), 1);
        assert_eq!(registry.entries[0].name, "Desk");
        assert_eq!(
            registry.entries[0].appearance,
            AppearancePreset::BlackCompact
        );
        assert!(store::load(&fixture.roots).unwrap().is_none());
        assert!(resolve(&second.id, &fixture.roots).is_err());
        remove(&first.id, &fixture.roots).unwrap();
        assert!(list(&fixture.roots).unwrap().is_empty());
    }

    #[test]
    fn registry_presence_never_falls_back_to_legacy_even_if_empty_or_no_default() {
        let fixture = Fixture::new();
        fixture.legacy(&fixture.selection(0));
        let entry = upsert(&fixture.selection(1), None, None, false, &fixture.roots).unwrap();
        set_default(None, &fixture.roots).unwrap();
        assert!(store::load(&fixture.roots).unwrap().is_none());
        remove(&entry.id, &fixture.roots).unwrap();
        let legacy_id = list(&fixture.roots).unwrap()[0].id.clone();
        remove(&legacy_id, &fixture.roots).unwrap();
        assert!(store::load(&fixture.roots).unwrap().is_none());
    }

    #[test]
    fn bulk_remove_validates_every_id_and_commits_one_previous_snapshot() {
        let fixture = Fixture::new();
        let first = upsert(&fixture.selection(0), None, None, true, &fixture.roots).unwrap();
        let second = upsert(&fixture.selection(1), None, None, false, &fixture.roots).unwrap();
        let third = upsert(&fixture.selection(2), None, None, true, &fixture.roots).unwrap();
        let before = fs::read(path(&fixture.roots).unwrap()).unwrap();
        for ids in [
            vec![first.id.clone(), "bad".into()],
            vec![first.id.clone(), "f".repeat(32)],
            vec![first.id.clone(), first.id.clone()],
        ] {
            assert!(remove_many(&ids, &fixture.roots).is_err());
            assert_eq!(fs::read(path(&fixture.roots).unwrap()).unwrap(), before);
        }
        assert!(remove_many(&[], &fixture.roots).unwrap().is_empty());
        let removed = remove_many(&[third.id.clone(), first.id.clone()], &fixture.roots).unwrap();
        assert_eq!(
            removed
                .iter()
                .map(|entry| entry.id.as_str())
                .collect::<Vec<_>>(),
            [first.id.as_str(), third.id.as_str()]
        );
        let registry = load(&fixture.roots).unwrap().unwrap();
        assert_eq!(registry.entries, std::slice::from_ref(&second));
        assert!(registry.default_id.is_none());
        assert_eq!(
            fs::read(
                path(&fixture.roots)
                    .unwrap()
                    .with_file_name("profile-registry.json.previous")
            )
            .unwrap(),
            before
        );
        remove_many(&[second.id], &fixture.roots).unwrap();
        assert!(load(&fixture.roots).unwrap().unwrap().entries.is_empty());
    }

    #[test]
    fn a_new_owned_zen_binding_infers_its_marker_without_changing_the_profile() {
        let fixture = Fixture::new();
        let profile = owned_profiles::create_blank(BrowserKind::Zen, &fixture.roots).unwrap();
        let marker = fs::read(profile.user_data.join(".router-profile.json")).unwrap();
        let mut selection = fixture.selection(0);
        selection.browser_kind = BrowserKind::Zen;
        selection.executable_path = r"%ProgramFiles%\Zen Browser\zen.exe".into();
        selection.profile_directory = fixture.roots.encode(&profile.directory).unwrap();
        let entry = upsert(&selection, None, None, true, &fixture.roots).unwrap();
        assert_eq!(entry.appearance, AppearancePreset::BlackCompact);
        assert_eq!(
            fs::read(profile.user_data.join(".router-profile.json")).unwrap(),
            marker
        );
        // Remove only the exact files created in this generated fixture.
        fs::remove_file(profile.user_data.join("chrome/userChrome.css")).unwrap();
        fs::remove_dir(profile.user_data.join("chrome")).unwrap();
        fs::remove_file(profile.user_data.join("user.js")).unwrap();
        fs::remove_file(profile.user_data.join(".router-profile.json")).unwrap();
        fs::remove_dir(&profile.user_data).unwrap();
        let kind_root = profile.user_data.parent().unwrap();
        fs::remove_dir(kind_root).unwrap();
        fs::remove_dir(kind_root.parent().unwrap()).unwrap();
    }

    #[test]
    fn malformed_registry_or_legacy_is_preserved_and_blocks_every_mutation() {
        for registry_exists in [false, true] {
            let fixture = Fixture::new();
            let destination = if registry_exists {
                path(&fixture.roots).unwrap()
            } else {
                store::path(&fixture.roots).unwrap()
            };
            fs::create_dir(destination.parent().unwrap()).unwrap();
            fs::write(&destination, b"not valid settings").unwrap();
            assert!(load_or_migrate(&fixture.roots).is_err());
            assert!(upsert(&fixture.selection(0), None, None, true, &fixture.roots).is_err());
            assert!(set_default(None, &fixture.roots).is_err());
            assert_eq!(fs::read(&destination).unwrap(), b"not valid settings");
            assert_eq!(
                fs::read_dir(destination.parent().unwrap()).unwrap().count(),
                1
            );
        }
    }

    #[test]
    fn atomic_updates_preserve_exact_previous_registry_and_invalid_inputs_do_not_write() {
        let fixture = Fixture::new();
        let first = upsert(&fixture.selection(0), None, None, true, &fixture.roots).unwrap();
        let before = fs::read(path(&fixture.roots).unwrap()).unwrap();
        rename(&first.id, "Desk", &fixture.roots).unwrap();
        let backup = path(&fixture.roots)
            .unwrap()
            .with_file_name("profile-registry.json.previous");
        assert_eq!(fs::read(backup).unwrap(), before);
        let saved = fs::read(path(&fixture.roots).unwrap()).unwrap();
        assert!(rename(&first.id, "unsafe/name", &fixture.roots).is_err());
        assert!(set_default(Some("bad"), &fixture.roots).is_err());
        assert!(remove(&"f".repeat(32), &fixture.roots).is_err());
        assert_eq!(fs::read(path(&fixture.roots).unwrap()).unwrap(), saved);
        assert_eq!(
            fs::read_dir(path(&fixture.roots).unwrap().parent().unwrap())
                .unwrap()
                .count(),
            2
        );
    }

    #[test]
    fn corrupt_or_unrelated_previous_files_are_preserved_and_block_registry_replacement() {
        for invalid in [
            b"unrelated recovery file".to_vec(),
            br#"{"schemaVersion":9,"entries":[]}"#.to_vec(),
            vec![b' '; MAX_BYTES + 1],
        ] {
            let fixture = Fixture::new();
            let first = upsert(&fixture.selection(0), None, None, true, &fixture.roots).unwrap();
            let destination = path(&fixture.roots).unwrap();
            let before = fs::read(&destination).unwrap();
            let backup = destination.with_file_name("profile-registry.json.previous");
            fs::write(&backup, &invalid).unwrap();
            assert!(rename(&first.id, "Desk", &fixture.roots).is_err());
            assert_eq!(fs::read(&destination).unwrap(), before);
            assert_eq!(fs::read(&backup).unwrap(), invalid);
            assert_eq!(
                fs::read_dir(destination.parent().unwrap()).unwrap().count(),
                2
            );
        }
    }

    #[test]
    fn a_foreign_directory_at_the_previous_file_path_is_not_changed() {
        let fixture = Fixture::new();
        let first = upsert(&fixture.selection(0), None, None, true, &fixture.roots).unwrap();
        let destination = path(&fixture.roots).unwrap();
        let before = fs::read(&destination).unwrap();
        let backup = destination.with_file_name("profile-registry.json.previous");
        fs::create_dir(&backup).unwrap();
        fs::write(backup.join("foreign.bin"), b"preserve this directory").unwrap();
        assert!(rename(&first.id, "Desk", &fixture.roots).is_err());
        assert_eq!(fs::read(&destination).unwrap(), before);
        assert_eq!(
            fs::read(backup.join("foreign.bin")).unwrap(),
            b"preserve this directory"
        );
        fs::remove_file(backup.join("foreign.bin")).unwrap();
        fs::remove_dir(backup).unwrap();
    }

    #[test]
    fn an_unreplaceable_backup_preserves_both_valid_records_and_cleans_prepared_files() {
        use std::{fs::OpenOptions, os::windows::fs::OpenOptionsExt};
        use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
        let fixture = Fixture::new();
        let first = upsert(&fixture.selection(0), None, None, true, &fixture.roots).unwrap();
        rename(&first.id, "First rename", &fixture.roots).unwrap();
        let destination = path(&fixture.roots).unwrap();
        let backup = destination.with_file_name("profile-registry.json.previous");
        let before = fs::read(&destination).unwrap();
        let previous = fs::read(&backup).unwrap();
        let lock = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&backup)
            .unwrap();
        let result = rename(&first.id, "Second rename", &fixture.roots);
        drop(lock);
        assert_eq!(result, Err(RouterError::StorageUnavailable));
        assert_eq!(fs::read(&destination).unwrap(), before);
        assert_eq!(fs::read(&backup).unwrap(), previous);
        assert_eq!(
            fs::read_dir(destination.parent().unwrap()).unwrap().count(),
            2
        );
    }

    #[test]
    fn installing_a_new_file_never_replaces_a_foreign_destination() {
        let fixture = crate::test_support::FixtureDirectory::new();
        let source = fixture.0.join("prepared-registry.tmp");
        let destination = fixture.0.join("foreign-registry.json");
        fs::write(&source, b"prepared registry").unwrap();
        fs::write(&destination, b"foreign destination").unwrap();
        assert_eq!(
            install_new(&source, &destination),
            Err(RouterError::StorageUnavailable)
        );
        assert_eq!(fs::read(&source).unwrap(), b"prepared registry");
        assert_eq!(fs::read(&destination).unwrap(), b"foreign destination");
        fs::remove_file(source).unwrap();
        fs::remove_file(destination).unwrap();
    }

    #[test]
    fn identifiers_labels_and_unknown_json_are_strictly_bounded() {
        for id in [
            "",
            "..",
            "0123456789ABCDEF0123456789ABCDEF",
            "fffffffffffffffffffffffffffffff/",
        ] {
            assert!(!valid_id(id));
        }
        for name in [
            "",
            " ",
            " Padded",
            "Padded ",
            "Bad\nname",
            "C:\\Private",
            "<script>",
            "bad\u{202e}name",
            "Ending.",
        ] {
            assert!(validate_name(name).is_err());
        }
        assert!(validate_name(&"a".repeat(81)).is_err());
        assert!(validate_name("Study & music — 🎵").is_ok());
        let fixture = Fixture::new();
        let mut registry = Registry::empty();
        registry.entries.push(NamedSetup {
            id: "0".repeat(32),
            name: "Desk".into(),
            selection: fixture.selection(0),
            appearance: AppearancePreset::BrowserDefault,
        });
        let json = serde_json::to_string(&registry).unwrap();
        for invalid in [
            json.replace("\"schemaVersion\":1", "\"schemaVersion\":2"),
            json.replace(
                "\"schemaVersion\":1",
                "\"schemaVersion\":1,\"schemaVersion\":1",
            ),
            json.replace(
                "\"browserKind\":\"Firefox\"",
                "\"browserKind\":\"Firefox\",\"browserKind\":\"Zen\"",
            ),
            json.replace("\"schemaVersion\":1,", ""),
            json.replace("\"name\":\"Desk\"", "\"name\":\"Desk\",\"unexpected\":true"),
            json.replace(
                "\"appearance\":\"browserDefault\"",
                "\"appearance\":\"automatic\"",
            ),
            json.replace("\"appearance\":\"browserDefault\"", "\"appearance\":null"),
            json.replace("%APPDATA%\\\\Profiles\\\\Test0", "C:\\\\Private"),
            " ".repeat(MAX_BYTES + 1),
        ] {
            assert!(parse(invalid.as_bytes(), &fixture.roots).is_err());
        }
        registry.default_id = Some("f".repeat(32));
        assert!(parse(&serde_json::to_vec(&registry).unwrap(), &fixture.roots).is_err());
    }

    #[test]
    fn duplicate_ids_bindings_and_excess_entries_are_rejected() {
        let fixture = Fixture::new();
        let entry = NamedSetup {
            id: "0".repeat(32),
            name: "Desk".into(),
            selection: fixture.selection(0),
            appearance: AppearancePreset::BrowserDefault,
        };
        let mut duplicate = entry.clone();
        duplicate.id = "1".repeat(32);
        duplicate.selection.profile_directory =
            duplicate.selection.profile_directory.to_ascii_uppercase();
        duplicate.selection.web_app_id = Some("01234567-89ab-cdef-0123-456789abcdef".into());
        let mut registry = Registry {
            schema_version: 1,
            default_id: None,
            entries: vec![entry.clone(), duplicate],
        };
        assert!(parse(&serde_json::to_vec(&registry).unwrap(), &fixture.roots).is_err());
        registry.entries[1].selection = fixture.selection(1);
        registry.entries[1].id = entry.id;
        assert!(parse(&serde_json::to_vec(&registry).unwrap(), &fixture.roots).is_err());
        registry.entries = (0..=MAX_PROFILES)
            .map(|index| NamedSetup {
                id: format!("{index:032x}"),
                name: format!("Setup {index}"),
                selection: fixture.selection(index),
                appearance: AppearancePreset::BrowserDefault,
            })
            .collect();
        assert!(parse(&serde_json::to_vec(&registry).unwrap(), &fixture.roots).is_err());
        registry.entries.pop();
        write(&registry, &fixture.roots).unwrap();
        assert!(
            upsert(
                &fixture.selection(MAX_PROFILES),
                None,
                None,
                false,
                &fixture.roots
            )
            .is_err()
        );
        assert_eq!(list(&fixture.roots).unwrap().len(), MAX_PROFILES);
    }
}
