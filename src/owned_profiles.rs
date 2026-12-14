//! Explicitly created profiles are owned by this prototype, never copied/imported.
use crate::{
    Result, RouterError,
    appearance::{self, AppearancePreset},
    discovery::read_bounded,
    model::{BrowserKind, BrowserProfile},
    native,
    paths::{self, KnownRoots},
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

const MARKER: &str = ".router-profile.json";
const MAX_PROFILES: usize = 64;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Ownership {
    schema_version: u32,
    browser_kind: BrowserKind,
    #[serde(default)]
    appearance_preset: AppearancePreset,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    zen_routing: bool,
}

fn root(kind: BrowserKind, roots: &KnownRoots) -> Result<PathBuf> {
    Ok(roots
        .prototype_directory()?
        .join("BrowserProfiles")
        .join(kind.name()))
}

fn identifier_valid(name: &str) -> bool {
    name.len() == 32
        && name
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn profile(kind: BrowserKind, directory: &Path) -> BrowserProfile {
    let identifier = directory
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    BrowserProfile {
        name: format!("YouTube profile — {}", identifier.get(..8).unwrap_or("")),
        directory: if kind.gecko() {
            directory.into()
        } else {
            directory.join("Default")
        },
        user_data: directory.into(),
        chromium_name: if kind.gecko() {
            None
        } else {
            Some("Default".into())
        },
    }
}

/// Returns a root only for this application's exact marked ownership layout.
/// A linked profile cannot acquire ownership merely by containing a marker.
pub fn owned_profile_root(
    kind: BrowserKind,
    profile: &BrowserProfile,
    roots: &KnownRoots,
) -> Result<PathBuf> {
    let expected_root = root(kind, roots)?;
    let identifier = profile
        .user_data
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| identifier_valid(name))
        .ok_or(RouterError::ProfileUnavailable)?;
    let directory = expected_root.join(identifier);
    let expected = self::profile(kind, &directory);
    if !paths::equal(&profile.user_data, &directory)
        || !paths::equal(&profile.directory, &expected.directory)
        || profile.chromium_name != expected.chromium_name
    {
        return Err(RouterError::ProfileUnavailable);
    }
    paths::no_redirected_ancestors(&directory)?;
    paths::no_redirected_ancestors(&profile.directory)?;
    let owner: Ownership = serde_json::from_slice(&read_bounded(&directory.join(MARKER), 1024)?)
        .map_err(|_| RouterError::MetadataInvalid)?;
    if owner.schema_version != 1
        || owner.browser_kind != kind
        || !profile.directory.is_dir()
        || (owner.appearance_preset == AppearancePreset::BlackCompact && kind != BrowserKind::Zen)
    {
        return Err(RouterError::ProfileUnavailable);
    }
    Ok(directory)
}

pub fn appearance_for(
    kind: BrowserKind,
    profile: &BrowserProfile,
    roots: &KnownRoots,
) -> AppearancePreset {
    let Ok(directory) = owned_profile_root(kind, profile, roots) else {
        return AppearancePreset::BrowserDefault;
    };
    read_bounded(&directory.join(MARKER), 1024)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Ownership>(&bytes).ok())
        .map(|owner| owner.appearance_preset)
        .unwrap_or_default()
}

pub fn discover(kind: BrowserKind, roots: &KnownRoots) -> Vec<BrowserProfile> {
    let Ok(root) = root(kind, roots) else {
        return Vec::new();
    };
    if paths::no_redirected_ancestors(&root).is_err() {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut result = Vec::new();
    for entry in entries.flatten().take(MAX_PROFILES * 4) {
        let directory = entry.path();
        if !entry.file_name().to_str().is_some_and(identifier_valid)
            || paths::no_redirected_ancestors(&directory).is_err()
        {
            continue;
        }
        let Ok(bytes) = read_bounded(&directory.join(MARKER), 1024) else {
            continue;
        };
        let Ok(owner) = serde_json::from_slice::<Ownership>(&bytes) else {
            continue;
        };
        if owner.schema_version != 1 || owner.browser_kind != kind {
            continue;
        }
        if owner.appearance_preset == AppearancePreset::BlackCompact && kind != BrowserKind::Zen {
            continue;
        }
        let profile = profile(kind, &directory);
        if profile.directory.is_dir()
            && roots.encode(&profile.directory).is_ok()
            && paths::no_redirected_ancestors(&profile.directory).is_ok()
        {
            result.push(profile);
        }
        if result.len() == MAX_PROFILES {
            break;
        }
    }
    result.sort_by(|a, b| a.directory.cmp(&b.directory));
    result
}

pub fn create_blank(kind: BrowserKind, roots: &KnownRoots) -> Result<BrowserProfile> {
    create(kind, roots, false)
}

pub(crate) fn create_routing_zen(roots: &KnownRoots) -> Result<BrowserProfile> {
    create(BrowserKind::Zen, roots, true)
}

fn create(kind: BrowserKind, roots: &KnownRoots, zen_routing: bool) -> Result<BrowserProfile> {
    let root = root(kind, roots)?;
    paths::no_redirected_ancestors(&root)?;
    fs::create_dir_all(&root).map_err(|_| RouterError::StorageUnavailable)?;
    paths::no_redirected_ancestors(&root)?;
    let directory = root.join(native::random_identifier()?);
    // An existing profile is never reused or overwritten.
    fs::create_dir(&directory).map_err(|_| RouterError::StorageUnavailable)?;
    paths::no_redirected_ancestors(&directory)?;
    let profile = profile(kind, &directory);
    if !kind.gecko() {
        fs::create_dir(&profile.directory).map_err(|_| RouterError::StorageUnavailable)?;
    }
    let appearance_preset = appearance::default_for(kind);
    if appearance_preset == AppearancePreset::BlackCompact {
        appearance::create_fresh_zen_preset(&directory, zen_routing)?;
    }
    let bytes = serde_json::to_vec(&Ownership {
        schema_version: 1,
        browser_kind: kind,
        appearance_preset,
        zen_routing,
    })
    .map_err(|_| RouterError::InvalidSelection)?;
    let mut marker = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(directory.join(MARKER))
        .map_err(|_| RouterError::StorageUnavailable)?;
    marker
        .write_all(&bytes)
        .and_then(|_| marker.sync_all())
        .map_err(|_| RouterError::StorageUnavailable)?;
    // Browser initialisation and account sign-in occur only when the user launches it.
    Ok(profile)
}

/// A matching app ID alone must never arm the hooks for a linked or
/// pre-existing Zen profile. Require both the original preset and the
/// browser's saved preferences. Never execute JavaScript or rewrite settings.
pub(crate) fn zen_routing_ready(profile: &BrowserProfile, roots: &KnownRoots) -> bool {
    let Ok(dir) = owned_profile_root(BrowserKind::Zen, profile, roots) else {
        return false;
    };
    let opted_in = read_bounded(&dir.join(MARKER), 1024)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Ownership>(&bytes).ok())
        .is_some_and(|owner| {
            owner.zen_routing && owner.appearance_preset == AppearancePreset::BlackCompact
        });
    opted_in
        && read_bounded(&dir.join("user.js"), 4096)
            .is_ok_and(|bytes| bytes == appearance::zen_routing_preferences().as_bytes())
        && read_bounded(&dir.join("prefs.js"), 2 * 1024 * 1024)
            .is_ok_and(|bytes| std::str::from_utf8(&bytes).is_ok_and(zen_prefs_match))
}

fn zen_prefs_match(prefs: &str) -> bool {
    [
        ("browser.taskbarTabs.enabled", true),
        ("zen.window-sync.enabled", false),
    ]
    .into_iter()
    .all(|(key, expected)| {
        let mut entries = prefs.lines().filter(|line| line.contains(key));
        entries.next() == Some(format!("user_pref(\"{key}\", {expected});").as_str())
            && entries.next().is_none()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn cleanup(profile: &BrowserProfile, fixture: &Path) {
        assert!(profile.user_data.starts_with(fixture));
        fs::remove_file(profile.user_data.join(MARKER)).unwrap();
        if profile.user_data.join("chrome/userChrome.css").is_file() {
            fs::remove_file(profile.user_data.join("chrome/userChrome.css")).unwrap();
            fs::remove_dir(profile.user_data.join("chrome")).unwrap();
            fs::remove_file(profile.user_data.join("user.js")).unwrap();
        }
        if profile.directory != profile.user_data {
            fs::remove_dir(&profile.directory).unwrap();
        }
        fs::remove_dir(&profile.user_data).unwrap();
    }
    fn clean_parents(kind: BrowserKind, roots: &KnownRoots) {
        let root = root(kind, roots).unwrap();
        fs::remove_dir(&root).unwrap();
        fs::remove_dir(root.parent().unwrap()).unwrap();
        fs::remove_dir(roots.prototype_directory().unwrap()).unwrap();
    }
    #[test]
    fn blank_profiles_are_isolated_and_copy_no_browser_data() {
        for kind in BrowserKind::ALL {
            let fixture = crate::test_support::FixtureDirectory::new();
            let roots = KnownRoots(vec![("%LOCALAPPDATA%", fixture.0.clone())]);
            let profile = create_blank(kind, &roots).unwrap();
            assert_eq!(discover(kind, &roots).len(), 1);
            if !kind.gecko() {
                assert_eq!(fs::read_dir(&profile.directory).unwrap().count(), 0);
            }
            assert_eq!(
                fs::read_dir(&profile.user_data).unwrap().count(),
                if kind == BrowserKind::Zen {
                    3
                } else if kind.gecko() {
                    1
                } else {
                    2
                }
            );
            assert_eq!(
                appearance_for(kind, &profile, &roots),
                appearance::default_for(kind)
            );
            assert!(owned_profile_root(kind, &profile, &roots).is_ok());
            assert_eq!(profile.chromium_name.is_some(), !kind.gecko());
            assert!(!profile.directory.join("cookies.sqlite").exists());
            assert!(!profile.directory.join("Login Data").exists());
            cleanup(&profile, &fixture.0);
            clean_parents(kind, &roots);
        }
    }
    #[test]
    fn zen_routing_requires_an_opt_in_and_both_saved_preferences() {
        let fixture = crate::test_support::FixtureDirectory::new();
        let roots = KnownRoots(vec![("%LOCALAPPDATA%", fixture.0.clone())]);
        let regular = create_blank(BrowserKind::Zen, &roots).unwrap();
        let profile = create_routing_zen(&roots).unwrap();
        let ready = |p| crate::runtime::routing_profile(BrowserKind::Zen, p, &roots);
        let prefs = profile.directory.join("prefs.js");
        let valid = "user_pref(\"browser.taskbarTabs.enabled\", true);\r\nuser_pref(\"zen.window-sync.enabled\", false);\r\n";
        assert!(!ready(&profile));
        fs::write(&prefs, valid).unwrap();
        assert!(ready(&profile));
        assert!(!crate::runtime::routing_profile(
            BrowserKind::Chrome,
            &profile,
            &roots
        ));
        for invalid in [
            valid.replace("false", "true"),
            valid.replace("true", "false"),
            valid.repeat(2),
            valid.replace("zen.window-sync.enabled", "zen.window-sync.log"),
        ] {
            fs::write(&prefs, invalid).unwrap();
            assert!(!ready(&profile));
        }
        fs::write(&prefs, valid).unwrap();
        fs::copy(&prefs, regular.directory.join("prefs.js")).unwrap();
        fs::copy(
            profile.directory.join("user.js"),
            regular.directory.join("user.js"),
        )
        .unwrap();
        assert!(!ready(&regular));
        fs::write(profile.directory.join("user.js"), valid).unwrap();
        assert!(!ready(&profile));
        for entry in [&regular, &profile] {
            fs::remove_file(entry.directory.join("prefs.js")).unwrap();
            cleanup(entry, &fixture.0);
        }
        clean_parents(BrowserKind::Zen, &roots);
    }
    #[test]
    fn opera_profile_markers_never_cross_editions() {
        let fixture = crate::test_support::FixtureDirectory::new();
        let roots = KnownRoots(vec![("%LOCALAPPDATA%", fixture.0.clone())]);
        let regular = create_blank(BrowserKind::Opera, &roots).unwrap();
        assert!(discover(BrowserKind::OperaGx, &roots).is_empty());
        assert!(owned_profile_root(BrowserKind::OperaGx, &regular, &roots).is_err());
        let gx = create_blank(BrowserKind::OperaGx, &roots).unwrap();
        assert!(owned_profile_root(BrowserKind::Opera, &gx, &roots).is_err());
        assert_ne!(regular.user_data.parent(), gx.user_data.parent());
        cleanup(&regular, &fixture.0);
        cleanup(&gx, &fixture.0);
        fs::remove_dir(root(BrowserKind::OperaGx, &roots).unwrap()).unwrap();
        clean_parents(BrowserKind::Opera, &roots);
    }
    #[test]
    fn creating_again_does_not_reuse_or_touch_the_first_profile() {
        let fixture = crate::test_support::FixtureDirectory::new();
        let roots = KnownRoots(vec![("%LOCALAPPDATA%", fixture.0.clone())]);
        let first = create_blank(BrowserKind::Firefox, &roots).unwrap();
        let second = create_blank(BrowserKind::Firefox, &roots).unwrap();
        assert_ne!(first.directory, second.directory);
        assert_eq!(discover(BrowserKind::Firefox, &roots).len(), 2);
        cleanup(&first, &fixture.0);
        cleanup(&second, &fixture.0);
        clean_parents(BrowserKind::Firefox, &roots);
    }
    #[test]
    fn invalid_and_ambiguous_ownership_records_are_ignored() {
        let fixture = crate::test_support::FixtureDirectory::new();
        let roots = KnownRoots(vec![("%LOCALAPPDATA%", fixture.0.clone())]);
        let profile = create_blank(BrowserKind::Firefox, &roots).unwrap();
        for value in [
            r#"{"schemaVersion":2,"browserKind":"Firefox"}"#,
            r#"{"schemaVersion":1,"browserKind":"Chrome"}"#,
            r#"{"schemaVersion":1,"browserKind":"Firefox","schemaVersion":1}"#,
            r#"{"schemaVersion":1,"browserKind":"Firefox","path":"elsewhere"}"#,
        ] {
            fs::write(profile.user_data.join(MARKER), value).unwrap();
            assert!(discover(BrowserKind::Firefox, &roots).is_empty());
        }
        cleanup(&profile, &fixture.0);
        clean_parents(BrowserKind::Firefox, &roots);
    }
    #[test]
    fn missing_roots_and_invalid_profile_identifiers_are_rejected() {
        assert!(root(BrowserKind::Opera, &KnownRoots(vec![])).is_err());
        for name in [
            "..",
            "Default",
            "ABCDEF0123456789ABCDEF0123456789",
            "0123456789abcdef0123456789abcde/",
            "0000000000000000000000000000000",
        ] {
            assert!(!identifier_valid(name));
        }
    }

    #[test]
    fn legacy_zen_ownership_retains_browser_default_and_linked_profiles_are_not_owned() {
        let fixture = crate::test_support::FixtureDirectory::new();
        let roots = KnownRoots(vec![("%LOCALAPPDATA%", fixture.0.clone())]);
        let profile = create_blank(BrowserKind::Zen, &roots).unwrap();
        fs::write(
            profile.user_data.join(MARKER),
            r#"{"schemaVersion":1,"browserKind":"Zen"}"#,
        )
        .unwrap();
        assert_eq!(
            appearance_for(BrowserKind::Zen, &profile, &roots),
            AppearancePreset::BrowserDefault
        );
        let mut linked = profile.clone();
        linked.directory = fixture.0.join("linked-profile");
        linked.user_data = linked.directory.clone();
        fs::create_dir(&linked.directory).unwrap();
        fs::write(
            linked.directory.join(MARKER),
            r#"{"schemaVersion":1,"browserKind":"Zen","appearancePreset":"blackCompact"}"#,
        )
        .unwrap();
        assert!(owned_profile_root(BrowserKind::Zen, &linked, &roots).is_err());
        assert_eq!(
            appearance_for(BrowserKind::Zen, &linked, &roots),
            AppearancePreset::BrowserDefault
        );
        fs::remove_file(linked.directory.join(MARKER)).unwrap();
        fs::remove_dir(linked.directory).unwrap();
        cleanup(&profile, &fixture.0);
        clean_parents(BrowserKind::Zen, &roots);
    }
}
