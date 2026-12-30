//! Windows implementation of the wizard backend.
use super::*;

pub(super) struct SystemBackend {
    pub(super) roots: KnownRoots,
}

impl SystemBackend {
    fn detect_extension(&self, selection: &BrowserSelection, id: &str) -> Detection {
        if !selection.browser_kind.gecko() {
            return Detection::Unknown;
        }
        let Ok(profile) = self.roots.decode(&selection.profile_directory) else {
            return Detection::Unknown;
        };
        let Ok(bytes) = read_bounded(&profile.join("extensions.json"), 4 * 1024 * 1024) else {
            return Detection::Unknown;
        };
        detect_gecko_extension(&bytes, id)
    }
}

impl Backend for SystemBackend {
    fn catalog(&self) -> Vec<BrowserInstallation> {
        discovery::discover(&self.roots)
    }
    fn load_selection(&self) -> Result<Option<BrowserSelection>> {
        store::load(&self.roots)
    }
    fn load_progress(&self) -> Result<Option<Progress>> {
        load_progress(&progress_path(&self.roots)?, &self.roots)
    }
    fn save_progress(&self, progress: &Progress) -> Result<()> {
        write_progress(progress, &progress_path(&self.roots)?, &self.roots)
    }
    fn reference(&self, browser: &BrowserInstallation) -> Result<BrowserReference> {
        Ok(BrowserReference {
            kind: browser.kind,
            executable: self.roots.encode(&browser.executable)?,
        })
    }
    fn selection_for(
        &self,
        browser: &BrowserInstallation,
        profile: &BrowserProfile,
    ) -> Result<BrowserSelection> {
        launch::selection_for(browser, profile, &self.roots)
    }
    fn validate(
        &self,
        selection: &BrowserSelection,
        catalog: &[BrowserInstallation],
    ) -> Result<()> {
        launch::validate_selection(selection, catalog, &self.roots).map(|_| ())
    }
    fn save_selection(
        &self,
        selection: &BrowserSelection,
        catalog: &[BrowserInstallation],
    ) -> Result<()> {
        // Do not overwrite malformed settings that appeared after setup opened.
        store::load(&self.roots)?;
        store::save(selection, catalog, &self.roots)
    }
    fn owned(&self, kind: BrowserKind) -> Vec<BrowserProfile> {
        owned_profiles::discover(kind, &self.roots)
    }
    fn create_blank(&self, kind: BrowserKind, mode: ProfileMode) -> Result<BrowserProfile> {
        match mode {
            ProfileMode::ZenRouting if kind == BrowserKind::Zen => {
                owned_profiles::create_routing_zen(&self.roots)
            }
            ProfileMode::Fresh => owned_profiles::create_blank(kind, &self.roots),
            _ => Err(RouterError::InvalidSelection),
        }
    }
    fn open(&self, selection: &BrowserSelection, action: SetupAction) -> Result<()> {
        launch::launch_setup(selection, &self.roots, action)
    }
    fn detect_tampermonkey(&self, selection: &BrowserSelection) -> Detection {
        self.detect_extension(selection, "firefox@tampermonkey.net")
    }
    fn detect_sponsorblock(&self, selection: &BrowserSelection) -> Detection {
        self.detect_extension(selection, "sponsorBlocker@ajay.app")
    }
    fn copy_sponsorblock_settings(&self) -> Result<()> {
        crate::sponsorblock::copy_settings()
    }
    fn copy_sponsorblock_recommended_settings(&self) -> Result<()> {
        crate::sponsorblock::copy_recommended_settings()
    }
    fn manager_initialise(&self) -> Result<()> {
        crate::profile_management::initialise(&self.roots)
    }
    fn manager_list(&self) -> Result<Vec<crate::profile_management::ManagedProfile>> {
        crate::profile_management::list(&self.roots)
    }
    fn manager_launch(&self, id: &str) -> Result<()> {
        crate::profile_management::launch(id, &self.roots)
    }
    fn manager_rename(&self, id: &str, name: &str) -> Result<()> {
        crate::profile_management::rename(id, name, &self.roots)
    }
    fn manager_default(&self, id: &str) -> Result<()> {
        crate::profile_management::set_default(id, &self.roots)
    }
    fn manager_remove(&self, ids: &[String], delete_data: bool) -> Result<()> {
        crate::profile_management::remove(ids, delete_data, &self.roots)
    }
    fn manager_shortcuts(&self, id: &str) -> Result<()> {
        crate::profile_management::shortcuts(id, &self.roots)
    }
    fn manager_startup_status(&self) -> crate::shell_integration::ShortcutState {
        crate::profile_management::startup_status()
    }
    fn manager_set_startup(&self, enabled: bool) -> Result<()> {
        crate::profile_management::set_startup(enabled)
    }
}

/// Detection is evidence of an enabled extension in this selected Gecko profile,
/// not evidence that a userscript has been installed or is running in a page.
pub(super) fn detect_gecko_extension(bytes: &[u8], id: &str) -> Detection {
    if bytes.len() > 4 * 1024 * 1024 {
        return Detection::Unknown;
    }
    let Ok(value) = strict_json(bytes) else {
        return Detection::Unknown;
    };
    let Some(addons) = value
        .get("addons")
        .and_then(|value| value.as_array())
        .filter(|addons| addons.len() <= 512)
    else {
        return Detection::Unknown;
    };
    let matching: Vec<_> = addons
        .iter()
        .filter(|addon| addon.get("id").and_then(|value| value.as_str()) == Some(id))
        .collect();
    if matching.len() > 1 {
        return Detection::Unknown;
    }
    if matching.first().is_some_and(|addon| {
        ["userDisabled", "appDisabled"]
            .iter()
            .any(|key| addon.get(*key).is_some_and(|value| !value.is_boolean()))
    }) {
        return Detection::Unknown;
    }
    if matching.first().is_some_and(|addon| {
        addon.get("type").and_then(|value| value.as_str()) == Some("extension")
            && addon.get("active").and_then(|value| value.as_bool()) == Some(true)
            && addon.get("userDisabled").and_then(|value| value.as_bool()) != Some(true)
            && addon.get("appDisabled").and_then(|value| value.as_bool()) != Some(true)
    }) {
        Detection::Active
    } else {
        Detection::Missing
    }
}
