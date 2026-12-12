//! Profile manager operations. Only router-owned data can be moved to recovery.
use crate::{
    Result, RouterError,
    appearance::AppearancePreset,
    discovery, launch,
    model::{BrowserKind, BrowserSelection},
    native, owned_profiles,
    paths::{self, KnownRoots},
    profile_registry, shell_integration,
};
use serde::Serialize;
use std::{collections::HashSet, fs, path::PathBuf};

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedProfile {
    pub id: String,
    pub name: String,
    pub browser: BrowserKind,
    pub profile_name: String,
    pub is_default: bool,
    pub owned: bool,
    pub available: bool,
    pub appearance: AppearancePreset,
}

pub fn initialise(roots: &KnownRoots) -> Result<()> {
    profile_registry::load_or_migrate(roots).map(|_| ())
}

pub fn list(roots: &KnownRoots) -> Result<Vec<ManagedProfile>> {
    let Some(registry) = profile_registry::load(roots)? else {
        return Ok(Vec::new());
    };
    let catalog = discovery::discover(roots);
    Ok(registry
        .entries
        .iter()
        .map(|entry| {
            let owned = owned_binding(&entry.selection, roots).ok();
            let discovered = catalog
                .iter()
                .find(|browser| browser.kind == entry.selection.browser_kind)
                .and_then(|browser| {
                    browser.profiles.iter().find(|profile| {
                        roots
                            .decode(&entry.selection.profile_directory)
                            .is_ok_and(|directory| paths::equal(&profile.directory, &directory))
                    })
                });
            ManagedProfile {
                id: entry.id.clone(),
                name: entry.name.clone(),
                browser: entry.selection.browser_kind,
                profile_name: discovered
                    .map(|profile| profile.name.clone())
                    .unwrap_or_else(|| "Saved profile".into()),
                is_default: registry.default_id.as_deref() == Some(entry.id.as_str()),
                owned: owned.is_some(),
                available: launch::validate_selection(&entry.selection, &catalog, roots).is_ok(),
                appearance: owned
                    .as_ref()
                    .map(|(_, profile)| {
                        owned_profiles::appearance_for(entry.selection.browser_kind, profile, roots)
                    })
                    .unwrap_or(entry.appearance),
            }
        })
        .collect())
}

pub fn launch(id: &str, roots: &KnownRoots) -> Result<()> {
    let entry = profile_registry::resolve(id, roots)?;
    launch::launch(&entry.selection, roots)
}
pub fn rename(id: &str, name: &str, roots: &KnownRoots) -> Result<()> {
    profile_registry::rename(id, name, roots)
}
pub fn set_default(id: &str, roots: &KnownRoots) -> Result<()> {
    profile_registry::set_default(Some(id), roots)
}
pub fn shortcuts(id: &str, roots: &KnownRoots) -> Result<()> {
    let entry = profile_registry::resolve(id, roots)?;
    launch::validate_selection(&entry.selection, &discovery::discover(roots), roots)?;
    shell_integration::create_profile_shortcuts(id, &entry.name, entry.selection.browser_kind)
}
pub fn startup_status() -> shell_integration::ShortcutState {
    shell_integration::startup_status()
}
pub fn set_startup(enabled: bool) -> Result<()> {
    shell_integration::set_startup(enabled)
}

fn owned_binding(
    selection: &BrowserSelection,
    roots: &KnownRoots,
) -> Result<(PathBuf, crate::model::BrowserProfile)> {
    let directory = roots.decode(&selection.profile_directory)?;
    let mut matches = owned_profiles::discover(selection.browser_kind, roots)
        .into_iter()
        .filter(|profile| paths::equal(&profile.directory, &directory));
    let profile = matches.next().ok_or(RouterError::ProfileNotOwned)?;
    if matches.next().is_some() {
        return Err(RouterError::ProfileNotOwned);
    }
    let boundary = roots
        .prototype_directory()?
        .join("BrowserProfiles")
        .join(selection.browser_kind.name());
    let name = profile
        .user_data
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or(RouterError::InvalidPath)?;
    if !profile_registry::valid_id(name)
        || profile.user_data.parent() != Some(boundary.as_path())
        || !paths::within(&profile.user_data, &boundary)
    {
        return Err(RouterError::ProfileNotOwned);
    }
    paths::no_redirected_ancestors(&profile.user_data)?;
    Ok((profile.user_data.clone(), profile))
}

fn selected(
    ids: &[String],
    delete_data: bool,
    roots: &KnownRoots,
) -> Result<Vec<profile_registry::NamedSetup>> {
    if ids.is_empty() || ids.len() > profile_registry::MAX_PROFILES {
        return Err(RouterError::InvalidSelection);
    }
    let mut seen = HashSet::new();
    for id in ids {
        if !profile_registry::valid_id(id) || !seen.insert(id) {
            return Err(RouterError::InvalidSelection);
        }
    }
    // Resolve the batch against one snapshot, never a mixture of successive
    // registry reads if another settings operation changes the selection.
    let registry = profile_registry::load(roots)?.ok_or(RouterError::InvalidSelection)?;
    let entries = ids
        .iter()
        .map(|id| {
            registry
                .entries
                .iter()
                .find(|entry| &entry.id == id)
                .cloned()
                .ok_or(RouterError::InvalidSelection)
        })
        .collect::<Result<Vec<_>>>()?;
    if delete_data {
        // Two installations can have different launch bindings for one profile.
        // Never strand an unselected setup by moving its shared data away.
        let mut selected_directories = HashSet::new();
        for entry in &entries {
            selected_directories.insert(
                roots
                    .decode(&entry.selection.profile_directory)?
                    .to_string_lossy()
                    .to_ascii_lowercase(),
            );
        }
        for entry in registry
            .entries
            .iter()
            .filter(|entry| !seen.contains(&entry.id))
        {
            if selected_directories.contains(
                &roots
                    .decode(&entry.selection.profile_directory)?
                    .to_string_lossy()
                    .to_ascii_lowercase(),
            ) {
                return Err(RouterError::ProfileShared);
            }
        }
    }
    Ok(entries)
}

pub fn remove(ids: &[String], delete_data: bool, roots: &KnownRoots) -> Result<()> {
    let entries = selected(ids, delete_data, roots)?;
    if delete_data {
        for entry in &entries {
            owned_binding(&entry.selection, roots)?;
            if native::browser_running(entry.selection.browser_kind)? {
                return Err(RouterError::ProfileInUse);
            }
        }
    }
    let prompt = if delete_data {
        format!(
            "Remove {} router-created profile(s) and their saved setups?\n\nTheir sign-ins, extensions and browser data will be moved to the router's RemovedProfiles recovery folder, not permanently erased. Close all windows for the affected browsers first. Linked profiles cannot be removed.\n\nContinue?",
            entries.len()
        )
    } else {
        format!(
            "Remove {} saved setup(s) and their router-owned launch shortcuts?\n\nThe browser profiles, sign-ins and extensions will remain on disk. Existing browser-created apps and taskbar pins are not removed.\n\nContinue?",
            entries.len()
        )
    };
    if !native::confirm_local_action(&prompt)? {
        return Ok(());
    }
    remove_confirmed(
        ids,
        delete_data,
        roots,
        native::browser_running,
        shell_integration::remove_owned_profile_shortcuts,
    )
}

fn remove_confirmed(
    ids: &[String],
    delete_data: bool,
    roots: &KnownRoots,
    mut running: impl FnMut(BrowserKind) -> Result<bool>,
    mut cleanup: impl FnMut(&str) -> Result<()>,
) -> Result<()> {
    let entries = selected(ids, delete_data, roots)?;
    let mut moves = Vec::new();
    if delete_data {
        let mut planned_sources = HashSet::new();
        // Validate the entire selection before changing any profile directory.
        for entry in &entries {
            let (source, _) = owned_binding(&entry.selection, roots)?;
            if !planned_sources.insert(source.clone()) {
                continue;
            }
            if running(entry.selection.browser_kind)? {
                return Err(RouterError::ProfileInUse);
            }
            let recovery = roots.prototype_directory()?.join("RemovedProfiles");
            paths::no_redirected_ancestors(&recovery)?;
            let target = recovery.join(format!("{}-{}", entry.id, native::random_identifier()?));
            if !paths::within(&target, &recovery) {
                return Err(RouterError::InvalidPath);
            }
            moves.push((source, target, entry.selection.browser_kind));
        }
    }
    let mut completed = 0;
    let operation = (|| -> Result<()> {
        for (source, target, kind) in &moves {
            // A browser may have started since the whole-batch preflight.
            if running(*kind)? {
                return Err(RouterError::ProfileInUse);
            }
            paths::no_redirected_ancestors(source)?;
            paths::no_redirected_ancestors(target)?;
            fs::create_dir_all(target.parent().ok_or(RouterError::InvalidPath)?)
                .map_err(|_| RouterError::StorageUnavailable)?;
            paths::no_redirected_ancestors(source)?;
            paths::no_redirected_ancestors(target)?;
            match fs::symlink_metadata(target) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                _ => return Err(RouterError::StorageUnavailable),
            }
            native::move_new(source, target).map_err(|_| RouterError::StorageUnavailable)?;
            completed += 1;
        }
        profile_registry::remove_many(ids, roots)?;
        Ok(())
    })();
    if let Err(error) = operation {
        let mut restored = true;
        for (source, target, _) in moves[..completed].iter().rev() {
            let absent = matches!(fs::symlink_metadata(source),Err(error) if error.kind()==std::io::ErrorKind::NotFound);
            if !absent
                || paths::no_redirected_ancestors(source).is_err()
                || paths::no_redirected_ancestors(target).is_err()
                || native::move_new(target, source).is_err()
            {
                restored = false;
            }
        }
        if !restored {
            return Err(RouterError::ProfileRemovalRecoveryNeeded);
        }
        return Err(error);
    }
    // Registry and recoverable data operation have committed. Foreign shortcuts
    // are never removed; a cleanup error must not roll back preserved profile data.
    let mut cleaned = true;
    for entry in &entries {
        if cleanup(&entry.id).is_err() {
            cleaned = false;
        }
    }
    if cleaned {
        Ok(())
    } else {
        Err(RouterError::ProfileRemovedShortcutCleanupFailed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, fs::OpenOptions, os::windows::fs::OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

    struct Fixture {
        folder: crate::test_support::FixtureDirectory,
        roots: KnownRoots,
        profile: crate::model::BrowserProfile,
        entry: profile_registry::NamedSetup,
    }
    impl Fixture {
        fn new() -> Self {
            let folder = crate::test_support::FixtureDirectory::new();
            fs::write(
                folder.0.join(".profile-management-fixture"),
                b"profile-management-fixture-v1",
            )
            .unwrap();
            let roots = KnownRoots(vec![("%LOCALAPPDATA%", folder.0.clone())]);
            let (profile, entry) = Self::add_owned(&roots, "Test setup");
            Self {
                folder,
                roots,
                profile,
                entry,
            }
        }
        fn add_owned(
            roots: &KnownRoots,
            name: &str,
        ) -> (crate::model::BrowserProfile, profile_registry::NamedSetup) {
            let profile = owned_profiles::create_blank(BrowserKind::Firefox, roots).unwrap();
            let selection = BrowserSelection {
                schema_version: 1,
                browser_kind: BrowserKind::Firefox,
                executable_path: "%LOCALAPPDATA%\\firefox.exe".into(),
                profile_directory: roots.encode(&profile.directory).unwrap(),
                web_app_id: None,
            };
            fs::write(
                profile.directory.join("fixture-data.bin"),
                b"owned fixture data",
            )
            .unwrap();
            let entry =
                profile_registry::upsert(&selection, Some(name), None, false, roots).unwrap();
            (profile, entry)
        }
        fn registry_bytes(&self) -> Vec<u8> {
            fs::read(profile_registry::path(&self.roots).unwrap()).unwrap()
        }
        fn recovery(&self) -> PathBuf {
            self.roots
                .prototype_directory()
                .unwrap()
                .join("RemovedProfiles")
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            // This is the exact generated test root, not a production profile.
            // Reject redirects anywhere in it before recursive fixture cleanup.
            fn unredirected(directory: &std::path::Path) -> bool {
                let Ok(mut entries) = fs::read_dir(directory) else {
                    return false;
                };
                entries.all(|entry| {
                    let Ok(entry) = entry else { return false };
                    if paths::no_redirected_ancestors(&entry.path()).is_err() {
                        return false;
                    }
                    entry
                        .file_type()
                        .is_ok_and(|kind| !kind.is_dir() || unredirected(&entry.path()))
                })
            }
            let expected = std::env::current_dir()
                .unwrap()
                .join(".build/test-fixtures");
            if paths::within(&self.folder.0, &expected)
                && paths::no_redirected_ancestors(&self.folder.0).is_ok()
                && fs::read(self.folder.0.join(".profile-management-fixture"))
                    .ok()
                    .as_deref()
                    == Some(b"profile-management-fixture-v1".as_slice())
                && unredirected(&self.folder.0)
            {
                let _ = fs::remove_dir_all(&self.folder.0);
            }
        }
    }
    #[test]
    fn linked_profiles_are_never_data_removal_targets() {
        let fixture = Fixture::new();
        let mut selection = fixture.entry.selection.clone();
        selection.profile_directory = "%LOCALAPPDATA%\\ordinary-profile".into();
        assert_eq!(
            owned_binding(&selection, &fixture.roots).unwrap_err(),
            RouterError::ProfileNotOwned
        );
    }
    #[test]
    fn bulk_selection_rejects_duplicates_and_unknown_ids_before_any_effect() {
        let fixture = Fixture::new();
        let id = fixture.entry.id.clone();
        let before = fixture.registry_bytes();
        let cleanups = Cell::new(0);
        for ids in [
            vec![],
            vec![id.clone(), id.clone()],
            vec!["..".into()],
            vec![id, "f".repeat(32)],
        ] {
            assert!(
                remove_confirmed(
                    &ids,
                    false,
                    &fixture.roots,
                    |_| Ok(false),
                    |_| {
                        cleanups.set(cleanups.get() + 1);
                        Ok(())
                    }
                )
                .is_err()
            );
            assert_eq!(fixture.registry_bytes(), before);
            assert!(fixture.profile.directory.is_dir());
        }
        assert_eq!(cleanups.get(), 0);
        assert!(!fixture.recovery().exists());
    }

    #[test]
    fn shared_profile_data_can_only_move_when_every_binding_is_selected() {
        let fixture = Fixture::new();
        let mut other = fixture.entry.selection.clone();
        other.executable_path = "%LOCALAPPDATA%\\Alternate\\firefox.exe".into();
        let second = profile_registry::upsert(
            &other,
            Some("Other installation"),
            None,
            false,
            &fixture.roots,
        )
        .unwrap();
        let before = fixture.registry_bytes();
        let ids = [fixture.entry.id.clone(), second.id];
        assert_eq!(
            remove_confirmed(
                &ids[..1],
                true,
                &fixture.roots,
                |_| Ok(false),
                |_| panic!("Shared data must be preserved")
            ),
            Err(RouterError::ProfileShared)
        );
        assert_eq!(fixture.registry_bytes(), before);
        assert!(!fixture.recovery().exists());
        remove_confirmed(&ids, true, &fixture.roots, |_| Ok(false), |_| Ok(())).unwrap();
        assert_eq!(fs::read_dir(fixture.recovery()).unwrap().count(), 1);
        assert!(profile_registry::list(&fixture.roots).unwrap().is_empty());
    }

    #[test]
    fn removing_only_a_setup_preserves_the_entire_owned_profile() {
        let fixture = Fixture::new();
        let mut cleaned = Vec::new();
        remove_confirmed(
            std::slice::from_ref(&fixture.entry.id),
            false,
            &fixture.roots,
            |_| panic!("Setup-only removal must not inspect or close a browser"),
            |id| {
                cleaned.push(id.to_owned());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(cleaned, std::slice::from_ref(&fixture.entry.id));
        assert!(profile_registry::list(&fixture.roots).unwrap().is_empty());
        assert_eq!(
            fs::read(fixture.profile.directory.join("fixture-data.bin")).unwrap(),
            b"owned fixture data"
        );
        assert!(
            fixture
                .profile
                .user_data
                .join(".router-profile.json")
                .is_file()
        );
        assert!(!fixture.recovery().exists());
    }

    #[test]
    fn confirmed_data_removal_moves_data_to_recovery_instead_of_erasing_it() {
        let fixture = Fixture::new();
        let mut cleaned = Vec::new();
        remove_confirmed(
            std::slice::from_ref(&fixture.entry.id),
            true,
            &fixture.roots,
            |_| Ok(false),
            |id| {
                cleaned.push(id.to_owned());
                Ok(())
            },
        )
        .unwrap();
        assert!(!fixture.profile.user_data.exists());
        let recovered: Vec<_> = fs::read_dir(fixture.recovery())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(recovered.len(), 1);
        assert!(paths::within(&recovered[0], &fixture.recovery()));
        assert!(
            recovered[0]
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(&fixture.entry.id)
        );
        assert_eq!(
            fs::read(recovered[0].join("fixture-data.bin")).unwrap(),
            b"owned fixture data"
        );
        assert!(recovered[0].join(".router-profile.json").is_file());
        assert!(profile_registry::list(&fixture.roots).unwrap().is_empty());
        assert_eq!(cleaned, std::slice::from_ref(&fixture.entry.id));
    }

    #[test]
    fn a_running_browser_blocks_data_removal_before_any_effect() {
        let fixture = Fixture::new();
        let before = fixture.registry_bytes();
        let cleanups = Cell::new(0);
        assert_eq!(
            remove_confirmed(
                std::slice::from_ref(&fixture.entry.id),
                true,
                &fixture.roots,
                |_| Ok(true),
                |_| {
                    cleanups.set(cleanups.get() + 1);
                    Ok(())
                }
            ),
            Err(RouterError::ProfileInUse)
        );
        assert_eq!(fixture.registry_bytes(), before);
        assert!(fixture.profile.directory.is_dir());
        assert!(!fixture.recovery().exists());
        assert_eq!(cleanups.get(), 0);
    }

    #[test]
    fn a_linked_profile_in_a_batch_blocks_the_whole_data_operation() {
        let fixture = Fixture::new();
        let linked = fixture.folder.0.join("linked-profile");
        fs::create_dir(&linked).unwrap();
        fs::write(linked.join("linked-data.bin"), b"linked fixture data").unwrap();
        let mut selection = fixture.entry.selection.clone();
        selection.profile_directory = fixture.roots.encode(&linked).unwrap();
        let entry =
            profile_registry::upsert(&selection, Some("Linked"), None, false, &fixture.roots)
                .unwrap();
        let before = fixture.registry_bytes();
        let cleanups = Cell::new(0);
        assert_eq!(
            remove_confirmed(
                &[fixture.entry.id.clone(), entry.id],
                true,
                &fixture.roots,
                |_| Ok(false),
                |_| {
                    cleanups.set(cleanups.get() + 1);
                    Ok(())
                }
            ),
            Err(RouterError::ProfileNotOwned)
        );
        assert_eq!(fixture.registry_bytes(), before);
        assert!(fixture.profile.directory.is_dir());
        assert_eq!(
            fs::read(linked.join("linked-data.bin")).unwrap(),
            b"linked fixture data"
        );
        assert!(!fixture.recovery().exists());
        assert_eq!(cleanups.get(), 0);
    }

    #[test]
    fn failed_atomic_registry_commit_restores_every_moved_profile() {
        let fixture = Fixture::new();
        let (second_profile, second) = Fixture::add_owned(&fixture.roots, "Second");
        let before = fixture.registry_bytes();
        // Deny write/delete sharing on this generated registry only. Reads and
        // profile moves still work; the final atomic replacement must fail.
        let lock = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(profile_registry::path(&fixture.roots).unwrap())
            .unwrap();
        let cleanups = Cell::new(0);
        let result = remove_confirmed(
            &[fixture.entry.id.clone(), second.id],
            true,
            &fixture.roots,
            |_| Ok(false),
            |_| {
                cleanups.set(cleanups.get() + 1);
                Ok(())
            },
        );
        drop(lock);
        assert_eq!(result, Err(RouterError::StorageUnavailable));
        assert_eq!(fixture.registry_bytes(), before);
        for profile in [&fixture.profile, &second_profile] {
            assert_eq!(
                fs::read(profile.directory.join("fixture-data.bin")).unwrap(),
                b"owned fixture data"
            );
            assert!(profile.user_data.join(".router-profile.json").is_file());
        }
        assert_eq!(fs::read_dir(fixture.recovery()).unwrap().count(), 0);
        assert_eq!(cleanups.get(), 0);
    }

    #[test]
    fn a_browser_starting_after_preflight_rolls_back_previously_moved_data() {
        let fixture = Fixture::new();
        let (second_profile, second) = Fixture::add_owned(&fixture.roots, "Second");
        let before = fixture.registry_bytes();
        let checks = Cell::new(0);
        let cleanups = Cell::new(0);
        let result = remove_confirmed(
            &[fixture.entry.id.clone(), second.id],
            true,
            &fixture.roots,
            |_| {
                let count = checks.get() + 1;
                checks.set(count);
                Ok(count == 4)
            },
            |_| {
                cleanups.set(cleanups.get() + 1);
                Ok(())
            },
        );
        assert_eq!(result, Err(RouterError::ProfileInUse));
        assert_eq!(checks.get(), 4);
        assert_eq!(fixture.registry_bytes(), before);
        for profile in [&fixture.profile, &second_profile] {
            assert_eq!(
                fs::read(profile.directory.join("fixture-data.bin")).unwrap(),
                b"owned fixture data"
            );
        }
        assert_eq!(fs::read_dir(fixture.recovery()).unwrap().count(), 0);
        assert_eq!(cleanups.get(), 0);
    }

    #[test]
    fn rollback_never_overwrites_a_recreated_source_and_reports_retained_recovery_data() {
        let fixture = Fixture::new();
        let (second_profile, second) = Fixture::add_owned(&fixture.roots, "Second");
        let before = fixture.registry_bytes();
        let checks = Cell::new(0);
        let cleanups = Cell::new(0);
        let result = remove_confirmed(
            &[fixture.entry.id.clone(), second.id],
            true,
            &fixture.roots,
            |_| {
                let count = checks.get() + 1;
                checks.set(count);
                if count == 4 {
                    // Simulate another owner recreating the first source after
                    // its move, before a later failure triggers rollback.
                    fs::create_dir(&fixture.profile.user_data).unwrap();
                    fs::write(
                        fixture.profile.user_data.join("replacement-data.bin"),
                        b"do not overwrite",
                    )
                    .unwrap();
                    Ok(true)
                } else {
                    Ok(false)
                }
            },
            |_| {
                cleanups.set(cleanups.get() + 1);
                Ok(())
            },
        );
        assert_eq!(result, Err(RouterError::ProfileRemovalRecoveryNeeded));
        assert_eq!(fixture.registry_bytes(), before);
        assert_eq!(
            fs::read(fixture.profile.user_data.join("replacement-data.bin")).unwrap(),
            b"do not overwrite"
        );
        assert!(!fixture.profile.user_data.join("fixture-data.bin").exists());
        let recovered: Vec<_> = fs::read_dir(fixture.recovery())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(recovered.len(), 1);
        assert_eq!(
            fs::read(recovered[0].join("fixture-data.bin")).unwrap(),
            b"owned fixture data"
        );
        assert_eq!(
            fs::read(second_profile.directory.join("fixture-data.bin")).unwrap(),
            b"owned fixture data"
        );
        assert_eq!(cleanups.get(), 0);
    }

    #[test]
    fn post_commit_shortcut_failure_is_distinct_and_does_not_restore_removed_data() {
        let fixture = Fixture::new();
        let (second_profile, second) = Fixture::add_owned(&fixture.roots, "Second");
        let mut cleaned = Vec::new();
        let result = remove_confirmed(
            &[fixture.entry.id.clone(), second.id.clone()],
            true,
            &fixture.roots,
            |_| Ok(false),
            |id| {
                cleaned.push(id.to_owned());
                Err(RouterError::ShellConflict)
            },
        );
        assert_eq!(
            result,
            Err(RouterError::ProfileRemovedShortcutCleanupFailed)
        );
        assert_eq!(cleaned, [fixture.entry.id.clone(), second.id]);
        assert!(profile_registry::list(&fixture.roots).unwrap().is_empty());
        assert!(!fixture.profile.directory.exists());
        assert!(!second_profile.directory.exists());
        assert_eq!(fs::read_dir(fixture.recovery()).unwrap().count(), 2);
    }
}
