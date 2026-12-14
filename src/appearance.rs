//! App-authored, profile-local appearance. Never imports a user's browser files.
use crate::{Result, RouterError, model::BrowserKind, paths};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AppearancePreset {
    #[default]
    BrowserDefault,
    BlackCompact,
}

pub fn default_for(kind: BrowserKind) -> AppearancePreset {
    if kind == BrowserKind::Zen {
        AppearancePreset::BlackCompact
    } else {
        AppearancePreset::BrowserDefault
    }
}

// Verified against Zen 1.23.3b. Keep navigation/window controls available. No
// extension installation, debugging, remote control or security preferences.
const ZEN_PREFERENCES: &str = "// YouTube Router Rust appearance only. Language: en-GB.\n\
user_pref(\"zen.theme.content-element-separation\", 0);\n\
user_pref(\"zen.view.compact.enable-at-startup\", true);\n\
user_pref(\"zen.view.use-single-toolbar\", false);\n\
user_pref(\"zen.view.show-newtab-button-top\", false);\n\
user_pref(\"zen.view.compact.hide-tabbar\", true);\n\
user_pref(\"zen.view.compact.hide-toolbar\", false);\n\
user_pref(\"zen.view.window.scheme\", 0);\n\
user_pref(\"toolkit.legacyUserProfileCustomizations.stylesheets\", true);\n";

// Opt-in only. Zen 1.26b ships the Gecko taskbar action disabled and
// otherwise mirrors ordinary tabs between windows in the same profile.
const ZEN_ROUTING: &str = "user_pref(\"browser.taskbarTabs.enabled\", true);\n\
user_pref(\"zen.window-sync.enabled\", false);\n";

pub(crate) fn zen_routing_preferences() -> String {
    [ZEN_PREFERENCES, ZEN_ROUTING].concat()
}

// CSS is deliberately colour-only. Zen owns toolbar hiding via its Compact
// Mode preferences; hiding chrome containers can also hide window controls.
const ZEN_CHROME: &str = "/* YouTube Router Rust Black Compact. Language: en-GB.\n\
   Profile-local and optional; browser updates may change chrome selectors. */\n\
@-moz-document url(\"chrome://browser/content/browser.xhtml\") {\n\
  :root {\n\
    --zen-main-browser-background: #000000 !important;\n\
    --toolbar-bgcolor: #000000 !important;\n\
    --toolbar-color: #f5f5f5 !important;\n\
    --lwt-accent-color: #000000 !important;\n\
    --lwt-text-color: #f5f5f5 !important;\n\
    color-scheme: dark;\n\
  }\n\
  #navigator-toolbox, #nav-bar { background-color: #000000 !important; }\n\
}\n";

fn create_file(path: &Path, content: &str) -> Result<()> {
    paths::no_redirected_ancestors(path)?;
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .map_err(|_| RouterError::StorageUnavailable)?;
    file.write_all(content.as_bytes())
        .and_then(|_| file.sync_all())
        .map_err(|_| RouterError::StorageUnavailable)
}

/// Called only while creating a new, still-empty router-owned Zen profile.
/// Refuses any initialised profile; it never replaces prefs.js/user.js/CSS.
pub(crate) fn create_fresh_zen_preset(directory: &Path, routing: bool) -> Result<()> {
    paths::no_redirected_ancestors(directory)?;
    if !directory.is_dir()
        || fs::read_dir(directory)
            .map_err(|_| RouterError::StorageUnavailable)?
            .next()
            .is_some()
    {
        return Err(RouterError::ProfileUnavailable);
    }
    let chrome = directory.join("chrome");
    fs::create_dir(&chrome).map_err(|_| RouterError::StorageUnavailable)?;
    paths::no_redirected_ancestors(&chrome)?;
    create_file(&chrome.join("userChrome.css"), ZEN_CHROME)?;
    if routing {
        create_file(&directory.join("user.js"), &zen_routing_preferences())
    } else {
        create_file(&directory.join("user.js"), ZEN_PREFERENCES)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_new_zen_profiles_default_to_black_compact() {
        for kind in BrowserKind::ALL {
            assert_eq!(
                default_for(kind) == AppearancePreset::BlackCompact,
                kind == BrowserKind::Zen
            );
        }
        assert_eq!(
            serde_json::to_string(&AppearancePreset::BlackCompact).unwrap(),
            "\"blackCompact\""
        );
    }

    #[test]
    fn fresh_preset_contains_only_the_reviewed_appearance_preferences() {
        let fixture = crate::test_support::FixtureDirectory::new();
        create_fresh_zen_preset(&fixture.0, false).unwrap();
        assert_eq!(
            fs::read_to_string(fixture.0.join("user.js")).unwrap(),
            ZEN_PREFERENCES
        );
        assert_eq!(
            fs::read_to_string(fixture.0.join("chrome/userChrome.css")).unwrap(),
            ZEN_CHROME
        );
        let names: Vec<_> = ZEN_PREFERENCES
            .lines()
            .filter_map(|line| {
                line.strip_prefix("user_pref(\"")
                    .and_then(|line| line.split('"').next())
            })
            .collect();
        assert_eq!(
            names,
            [
                "zen.theme.content-element-separation",
                "zen.view.compact.enable-at-startup",
                "zen.view.use-single-toolbar",
                "zen.view.show-newtab-button-top",
                "zen.view.compact.hide-tabbar",
                "zen.view.compact.hide-toolbar",
                "zen.view.window.scheme",
                "toolkit.legacyUserProfileCustomizations.stylesheets"
            ]
        );
        assert!(!ZEN_CHROME.contains("display: none"));
        assert!(create_fresh_zen_preset(&fixture.0, false).is_err());
        fs::remove_file(fixture.0.join("chrome/userChrome.css")).unwrap();
        fs::remove_dir(fixture.0.join("chrome")).unwrap();
        fs::remove_file(fixture.0.join("user.js")).unwrap();
    }

    #[test]
    fn initialised_or_existing_profiles_are_never_modified() {
        let fixture = crate::test_support::FixtureDirectory::new();
        fs::write(fixture.0.join("prefs.js"), b"existing settings").unwrap();
        assert!(create_fresh_zen_preset(&fixture.0, false).is_err());
        assert_eq!(
            fs::read(fixture.0.join("prefs.js")).unwrap(),
            b"existing settings"
        );
        assert!(!fixture.0.join("user.js").exists());
        assert!(!fixture.0.join("chrome").exists());
        fs::remove_file(fixture.0.join("prefs.js")).unwrap();
    }
}
