//! Guided first-run state. Browser approvals stay in the selected browser.
//!
//! The web view sends bounded choices, never paths, URLs or executable arguments.
//! Progress is separate from the existing browser selection and contains only
//! portable path tokens. A failed/repeated Continue never creates a second profile.
use crate::{
    Result, RouterError,
    discovery::{self, read_bounded, strict_json},
    launch,
    model::{BrowserInstallation, BrowserKind, BrowserProfile, BrowserSelection, safe_label},
    native, owned_profiles,
    paths::{self, KnownRoots},
    setup::SetupAction,
    store,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

const MAX_COMMAND: usize = 8192;
const MAX_RECORD: usize = 16 * 1024;
const RECORD_NAME: &str = "onboarding.json";
const RECOVERY: &str = "Setup could not read its saved information. Nothing has been replaced. Open Troubleshooting to check the saved settings, then choose Try again. Do not delete browser profiles.";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Stage {
    #[default]
    #[serde(alias = "welcome")]
    Browser,
    Profile,
    Tampermonkey,
    Suite,
    #[serde(rename = "sponsorblock")]
    SponsorBlock,
    Ready,
    Recovery,
    Profiles,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProfileMode {
    Fresh,
    ZenRouting,
    Existing,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TampermonkeyState {
    #[default]
    NotStarted,
    Waiting,
    Detected,
    Confirmed,
    Skipped,
    Unknown,
}

impl TampermonkeyState {
    fn installed(self) -> bool {
        matches!(self, Self::Detected | Self::Confirmed)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SuiteState {
    #[default]
    NotStarted,
    Waiting,
    Confirmed,
    Skipped,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SponsorBlockState {
    #[default]
    NotStarted,
    Waiting,
    Detected,
    Confirmed,
    Skipped,
    Unknown,
}

impl SponsorBlockState {
    fn installed(self) -> bool {
        matches!(self, Self::Detected | Self::Confirmed)
    }

    fn complete(self) -> bool {
        self.installed() || self == Self::Skipped
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum Command {
    Ready,
    Next,
    Back,
    SelectBrowser { id: String },
    SelectProfileMode { mode: ProfileMode },
    SelectProfile { id: String },
    OpenTampermonkey,
    CheckTampermonkey,
    ConfirmTampermonkey,
    SkipTampermonkey,
    SkipAddons,
    OpenSuite,
    ConfirmSuite,
    SkipSuite,
    OpenSponsorBlock,
    CheckSponsorBlock,
    ConfirmSponsorBlock,
    SkipSponsorBlock,
    CopySponsorBlockSettings,
    CopySponsorBlockRecommendedSettings,
    Finish,
    Restart,
    Retry,
    Advanced,
    ManageProfiles,
    OpenManagedProfile { id: String },
    RenameManagedProfile { id: String, name: String },
    DefaultManagedProfile { id: String },
    RemoveManagedProfiles { ids: Vec<String> },
    DeleteManagedProfiles { ids: Vec<String> },
    CreateManagedProfileShortcuts { id: String },
    SetStartup { enabled: bool },
    NewManagedProfile,
    RestartSetup,
}

impl Command {
    pub fn parse(bytes: &[u8]) -> std::result::Result<Self, String> {
        if bytes.len() > MAX_COMMAND {
            return Err("The setup request exceeds its size limit.".into());
        }
        let value = strict_json(bytes).map_err(|_| "The setup request is invalid.".to_string())?;
        let object = value
            .as_object()
            .ok_or("The setup request must be an object.")?;
        let kind = object.get("type").and_then(|value| value.as_str());
        // serde's internally tagged unit variants do not consistently reject
        // extra fields. Check the exact boundary keys before deserialising.
        let allowed: &[&str] = match kind {
            Some(
                "selectBrowser"
                | "selectProfile"
                | "openManagedProfile"
                | "defaultManagedProfile"
                | "createManagedProfileShortcuts",
            ) => &["type", "id"],
            Some("renameManagedProfile") => &["type", "id", "name"],
            Some("removeManagedProfiles" | "deleteManagedProfiles") => &["type", "ids"],
            Some("setStartup") => &["type", "enabled"],
            Some("selectProfileMode") => &["type", "mode"],
            _ => &["type"],
        };
        if object.keys().any(|key| !allowed.contains(&key.as_str())) {
            return Err("The setup request contains an unsupported field.".into());
        }
        let command: Self = serde_json::from_slice(bytes)
            .map_err(|_| "The setup request is not recognised.".to_string())?;
        if !command.valid_manager_values() {
            return Err("The profile request contains an invalid identifier or name.".into());
        }
        Ok(command)
    }

    fn valid_manager_values(&self) -> bool {
        match self {
            Self::OpenManagedProfile { id }
            | Self::DefaultManagedProfile { id }
            | Self::CreateManagedProfileShortcuts { id } => managed_identifier(id),
            Self::RenameManagedProfile { id, name } => managed_identifier(id) && managed_name(name),
            Self::RemoveManagedProfiles { ids } | Self::DeleteManagedProfiles { ids } => {
                let mut seen = HashSet::new();
                !ids.is_empty()
                    && ids.len() <= 64
                    && ids
                        .iter()
                        .all(|id| managed_identifier(id) && seen.insert(id))
            }
            _ => true,
        }
    }
}

fn managed_identifier(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn managed_name(value: &str) -> bool {
    !value.is_empty() && value.len() <= 256 && value.chars().count() <= 80 && value.trim() == value
        && !value.chars().any(|character| character.is_control() || matches!(character, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    None,
    Finished,
    Advanced,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserChoice {
    pub id: String,
    pub name: String,
    pub description: String,
    pub experimental: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileChoice {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub stage: Stage,
    pub browsers: Vec<BrowserChoice>,
    pub profiles: Vec<ProfileChoice>,
    pub selected_browser: Option<String>,
    pub profile_mode: Option<ProfileMode>,
    pub selected_profile: Option<String>,
    pub browser_name: Option<String>,
    pub tampermonkey: TampermonkeyState,
    pub suite: SuiteState,
    pub sponsorblock: SponsorBlockState,
    pub sponsorblock_template_available: bool,
    pub sponsorblock_template_copied: bool,
    pub sponsorblock_recommended_settings_copied: bool,
    pub error: Option<String>,
    pub completed: bool,
    pub storage_blocked: bool,
    pub fresh_prepared: bool,
    pub can_back: bool,
    pub managed_profiles: Vec<crate::profile_management::ManagedProfile>,
    pub manager_error: Option<String>,
    pub startup_state: crate::shell_integration::ShortcutState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BrowserReference {
    kind: BrowserKind,
    executable: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Progress {
    schema_version: u32,
    stage: Stage,
    browser: Option<BrowserReference>,
    profile_mode: Option<ProfileMode>,
    selection: Option<BrowserSelection>,
    creation_pending: bool,
    creation_before: Vec<String>,
    tampermonkey: TampermonkeyState,
    suite: SuiteState,
    #[serde(default)]
    sponsorblock: SponsorBlockState,
    completed: bool,
}

impl Progress {
    fn initial() -> Self {
        Self {
            schema_version: 1,
            ..Self::default()
        }
    }

    // Never transfer evidence of extension installation to a different profile.
    fn existing_selection(selection: &BrowserSelection) -> Self {
        Self {
            stage: Stage::Ready,
            completed: true,
            browser: Some(BrowserReference {
                kind: selection.browser_kind,
                executable: selection.executable_path.clone(),
            }),
            selection: Some(selection.clone()),
            profile_mode: Some(ProfileMode::Existing),
            tampermonkey: TampermonkeyState::Skipped,
            suite: SuiteState::Skipped,
            sponsorblock: SponsorBlockState::Skipped,
            ..Self::initial()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Detection {
    Active,
    Missing,
    Unknown,
}

trait Backend {
    fn catalog(&self) -> Vec<BrowserInstallation>;
    fn load_selection(&self) -> Result<Option<BrowserSelection>>;
    fn load_progress(&self) -> Result<Option<Progress>>;
    fn save_progress(&self, progress: &Progress) -> Result<()>;
    fn reference(&self, browser: &BrowserInstallation) -> Result<BrowserReference>;
    fn selection_for(
        &self,
        browser: &BrowserInstallation,
        profile: &BrowserProfile,
    ) -> Result<BrowserSelection>;
    fn validate(&self, selection: &BrowserSelection, catalog: &[BrowserInstallation])
    -> Result<()>;
    fn save_selection(
        &self,
        selection: &BrowserSelection,
        catalog: &[BrowserInstallation],
    ) -> Result<()>;
    fn owned(&self, kind: BrowserKind) -> Vec<BrowserProfile>;
    fn create_blank(&self, kind: BrowserKind, mode: ProfileMode) -> Result<BrowserProfile>;
    fn open(&self, selection: &BrowserSelection, action: SetupAction) -> Result<()>;
    fn detect_tampermonkey(&self, selection: &BrowserSelection) -> Detection;
    fn detect_sponsorblock(&self, selection: &BrowserSelection) -> Detection;
    fn copy_sponsorblock_settings(&self) -> Result<()>;
    fn copy_sponsorblock_recommended_settings(&self) -> Result<()>;
    fn manager_initialise(&self) -> Result<()>;
    fn manager_list(&self) -> Result<Vec<crate::profile_management::ManagedProfile>>;
    fn manager_launch(&self, id: &str) -> Result<()>;
    fn manager_rename(&self, id: &str, name: &str) -> Result<()>;
    fn manager_default(&self, id: &str) -> Result<()>;
    fn manager_remove(&self, ids: &[String], delete_data: bool) -> Result<()>;
    fn manager_shortcuts(&self, id: &str) -> Result<()>;
    fn manager_startup_status(&self) -> crate::shell_integration::ShortcutState;
    fn manager_set_startup(&self, enabled: bool) -> Result<()>;
}

struct SystemBackend {
    roots: KnownRoots,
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
fn detect_gecko_extension(bytes: &[u8], id: &str) -> Detection {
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

/// Returns false only for an explicitly completed setup whose saved selection
/// still matches and passes the existing backend's browser/profile validation.
pub fn needs_setup(roots: &KnownRoots) -> bool {
    let backend = SystemBackend {
        roots: roots.clone(),
    };
    let (Ok(Some(progress)), Ok(Some(selection))) =
        (backend.load_progress(), backend.load_selection())
    else {
        return true;
    };
    !progress.completed
        || progress.stage != Stage::Ready
        || progress.selection.as_ref() != Some(&selection)
        || backend.validate(&selection, &backend.catalog()).is_err()
}

/// Save an explicit Advanced selection without completing an interrupted wizard.
pub fn save_explicit_selection(selection: &BrowserSelection, roots: &KnownRoots) -> Result<()> {
    let catalog = discovery::discover(roots);
    launch::validate_selection(selection, &catalog, roots)?;
    commit_selection(selection, roots, false)
}

/// The CLI link operation is allowed only when no wizard is in progress.
/// The caller holds the Rust instance mutex during discovery and commit.
pub fn link_native_profile(selection: &BrowserSelection, roots: &KnownRoots) -> Result<()> {
    if selection.browser_kind != BrowserKind::Firefox || selection.web_app_id.is_none() {
        return Err(RouterError::InvalidSelection);
    }
    launch::validate_selection(selection, &discovery::discover(roots), roots)?;
    commit_selection(selection, roots, true)
}

fn commit_selection(
    selection: &BrowserSelection,
    roots: &KnownRoots,
    importing: bool,
) -> Result<()> {
    let current = store::load(roots)?;
    let path = progress_path(roots)?;
    let previous = load_progress(&path, roots)?;
    if importing
        && previous
            .as_ref()
            .is_some_and(|record| !record.completed || record.selection != current)
    {
        return Err(RouterError::InvalidSelection);
    }
    let selection_changed =
        current.as_ref() != Some(selection) || crate::profile_registry::load(roots)?.is_none();
    let change_progress = previous
        .as_ref()
        .is_none_or(|record| record.completed && record.selection.as_ref() != Some(selection));
    // Write the journal first. A crash between these two writes leaves a
    // detectable mismatch, never an implicit launch of an unconfirmed profile.
    let next = Progress::existing_selection(selection);
    if change_progress {
        if previous.is_some() {
            load_progress(&path.with_file_name("onboarding.json.previous"), roots)?;
        }
        write_progress(&next, &path, roots)?;
    }
    if !selection_changed {
        return Ok(());
    }
    if let Err(error) = crate::profile_registry::upsert(selection, None, None, true, roots) {
        if change_progress {
            if load_progress(&path, roots)?.as_ref() != Some(&next) {
                return Err(RouterError::StorageUnavailable);
            }
            if let Some(previous) = &previous {
                if load_progress(&path.with_file_name("onboarding.json.previous"), roots)?.as_ref()
                    != Some(previous)
                {
                    return Err(RouterError::StorageUnavailable);
                }
                native::atomic_replace(&path.with_file_name("onboarding.json.previous"), &path)?;
            } else {
                fs::remove_file(&path).map_err(|_| RouterError::StorageUnavailable)?;
            }
        }
        return Err(error);
    }
    Ok(())
}

pub struct Controller {
    backend: Box<dyn Backend>,
    catalog: Vec<BrowserInstallation>,
    progress: Progress,
    selected_browser: Option<usize>,
    selected_profile: Option<usize>,
    profile_mode: Option<ProfileMode>,
    error: Option<String>,
    blocked_storage: bool,
    sponsorblock_template_copied: bool,
    sponsorblock_recommended_settings_copied: bool,
    manager_open: bool,
    manager_profiles: Vec<crate::profile_management::ManagedProfile>,
    manager_error: Option<String>,
    startup_state: crate::shell_integration::ShortcutState,
    manager_default_pending: bool,
}

impl Controller {
    pub fn new(roots: KnownRoots) -> Self {
        Self::with_backend(Box::new(SystemBackend { roots }))
    }

    /// Native IPC integration tests get an entirely in-memory backend. This is
    /// not compiled into the application and cannot select or launch a browser.
    #[cfg(test)]
    pub(crate) fn fixture() -> Self {
        Self::with_backend(Box::new(tests::fake()))
    }

    fn with_backend(backend: Box<dyn Backend>) -> Self {
        let catalog = backend.catalog().into_iter().take(64).collect();
        let mut controller = Self {
            backend,
            catalog,
            progress: Progress::initial(),
            selected_browser: None,
            selected_profile: None,
            profile_mode: None,
            error: None,
            blocked_storage: false,
            sponsorblock_template_copied: false,
            sponsorblock_recommended_settings_copied: false,
            manager_open: false,
            manager_profiles: Vec::new(),
            manager_error: None,
            startup_state: crate::shell_integration::ShortcutState::Unavailable,
            manager_default_pending: false,
        };
        controller.restore();
        controller
    }

    fn restore(&mut self) {
        let (saved, record) = (self.backend.load_selection(), self.backend.load_progress());
        let (Ok(saved), Ok(record)) = (saved, record) else {
            self.blocked_storage = true;
            self.progress.stage = Stage::Recovery;
            self.error = Some(RECOVERY.into());
            return;
        };
        self.blocked_storage = false;
        self.progress = record.unwrap_or_else(Progress::initial);
        // Older versions stopped on an unusable script installer after the
        // user skipped its prerequisite. Resume at the independent extension.
        if self.progress.stage == Stage::Suite
            && self.progress.tampermonkey == TampermonkeyState::Skipped
        {
            self.progress.suite = SuiteState::Skipped;
            self.progress.stage = Stage::SponsorBlock;
        }
        self.profile_mode = self.progress.profile_mode;
        self.selected_browser = self.progress.browser.as_ref().and_then(|reference| {
            self.catalog.iter().position(|browser| {
                self.backend.reference(browser).ok().as_ref() == Some(reference)
            })
        });
        self.selected_profile = None;
        if self.progress.browser.is_some() && self.selected_browser.is_none() {
            self.progress.stage = Stage::Recovery;
            self.error = Some("The selected browser is no longer available. Choose Change setup, or install the browser and try again.".into());
            return;
        }
        if let Some(selection) = &self.progress.selection {
            if self.backend.validate(selection, &self.catalog).is_err() {
                self.progress.stage = Stage::Recovery;
                self.error = Some("The selected profile is no longer available. Choose Change setup; no existing profile will be removed.".into());
                return;
            }
            if matches!(
                self.progress.stage,
                Stage::Tampermonkey | Stage::Suite | Stage::SponsorBlock | Stage::Ready
            ) && saved.as_ref() != Some(selection)
            {
                self.progress.stage = Stage::Recovery;
                self.error = Some("The saved browser selection has changed. Choose Change setup to confirm which profile to use.".into());
                return;
            }
            self.find_selected_profile();
        }
        if self.progress.creation_pending && self.progress.selection.is_none() {
            self.recover_creation();
        }
    }

    fn recover_creation(&mut self) {
        let Some(index) = self.selected_browser else {
            return;
        };
        let kind = self.catalog[index].kind;
        let additional: Vec<_> = self
            .backend
            .owned(kind)
            .into_iter()
            .filter(|profile| {
                profile_identifier(profile).is_some_and(|id| {
                    !self
                        .progress
                        .creation_before
                        .iter()
                        .any(|before| before == id)
                })
            })
            .collect();
        if additional.len() == 1
            && let Ok(selection) = self
                .backend
                .selection_for(&self.catalog[index], &additional[0])
        {
            let mut record = self.progress.clone();
            record.selection = Some(selection);
            record.creation_pending = false;
            self.add_profile(index, additional[0].clone());
            if self.persist(record) {
                self.find_selected_profile();
            }
            return;
        }
        self.error = Some("A previous profile creation was interrupted. Setup will not create another on retry. Choose Use an existing profile to select the created profile, or open Troubleshooting.".into());
    }

    fn find_selected_profile(&mut self) {
        self.selected_profile = self.selected_browser.and_then(|index| {
            self.catalog[index].profiles.iter().position(|profile| {
                self.backend
                    .selection_for(&self.catalog[index], profile)
                    .ok()
                    .is_some_and(|candidate| {
                        self.progress.selection.as_ref().is_some_and(|selection| {
                            candidate.browser_kind == selection.browser_kind
                                && candidate.executable_path == selection.executable_path
                                && candidate.profile_directory == selection.profile_directory
                        })
                    })
            })
        });
    }

    pub fn snapshot(&self) -> Snapshot {
        let browsers = self
            .catalog
            .iter()
            .enumerate()
            .map(|(index, browser)| {
                let description = match browser.kind {
                    BrowserKind::Firefox => "Optional native app routing",
                    BrowserKind::Zen => "Optional app routing (WIP)",
                    BrowserKind::Chrome | BrowserKind::Edge => "App window, no tab routing",
                    BrowserKind::Brave | BrowserKind::Vivaldi => "App window, no tab routing",
                    BrowserKind::Opera | BrowserKind::OperaGx => {
                        "Regular window, Router profiles only"
                    }
                };
                BrowserChoice {
                    id: format!("b{index}"),
                    name: browser.kind.name().into(),
                    description: description.into(),
                    experimental: browser.kind.experimental(),
                }
            })
            .collect();
        let browser = self
            .selected_browser
            .and_then(|index| self.catalog.get(index));
        let profiles = browser
            .map(|browser| {
                browser
                    .profiles
                    .iter()
                    .take(128)
                    .enumerate()
                    .map(|(index, profile)| ProfileChoice {
                        id: format!("p{index}"),
                        name: safe_label(&profile.name, "Browser profile"),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Snapshot {
            stage: if self.manager_open {
                Stage::Profiles
            } else {
                self.progress.stage
            },
            browsers,
            profiles,
            selected_browser: self.selected_browser.map(|index| format!("b{index}")),
            profile_mode: self.profile_mode,
            selected_profile: self.selected_profile.map(|index| format!("p{index}")),
            browser_name: browser.map(|browser| browser.kind.name().into()),
            tampermonkey: self.progress.tampermonkey,
            suite: self.progress.suite,
            sponsorblock: self.progress.sponsorblock,
            sponsorblock_template_available: true,
            sponsorblock_template_copied: self.sponsorblock_template_copied,
            sponsorblock_recommended_settings_copied: self.sponsorblock_recommended_settings_copied,
            error: self.error.clone(),
            completed: self.progress.completed,
            storage_blocked: self.blocked_storage,
            fresh_prepared: self.progress.profile_mode == self.profile_mode
                && matches!(
                    self.profile_mode,
                    Some(ProfileMode::Fresh | ProfileMode::ZenRouting)
                )
                && self.progress.selection.is_some(),
            can_back: self.manager_open
                || matches!(
                    self.progress.stage,
                    Stage::Profile | Stage::Tampermonkey | Stage::Suite | Stage::SponsorBlock
                )
                || (self.progress.stage == Stage::Ready && !self.progress.completed),
            managed_profiles: if self.manager_open {
                self.manager_profiles.clone()
            } else {
                Vec::new()
            },
            manager_error: self.manager_error.clone(),
            startup_state: self.startup_state,
        }
    }

    /// Errors are plain text in the trusted local view, never injected HTML.
    pub fn report_error(&mut self, error: String) {
        let error = Some(
            error
                .chars()
                .filter(|character| !character.is_control() || *character == '\n')
                .take(1000)
                .collect(),
        );
        if self.manager_open {
            self.manager_error = error;
        } else {
            self.error = error;
        }
    }

    fn persist(&mut self, progress: Progress) -> bool {
        match self.backend.save_progress(&progress) {
            Ok(()) => {
                self.progress = progress;
                true
            }
            Err(error) => {
                self.report_error(format!("Setup could not save this step. {} Choose Continue to retry; an existing profile will not be recreated.", error.message()));
                false
            }
        }
    }

    fn reject(&mut self) -> Outcome {
        self.report_error("That action is not available at this setup step.".into());
        Outcome::None
    }

    pub fn dispatch(&mut self, command: Command) -> Outcome {
        if matches!(command, Command::Ready) {
            return Outcome::None;
        }
        if matches!(command, Command::ManageProfiles) {
            return self.show_profiles();
        }
        if self.manager_open {
            return self.dispatch_manager(command);
        }
        self.sponsorblock_template_copied = false;
        self.sponsorblock_recommended_settings_copied = false;
        if matches!(command, Command::Advanced) {
            return Outcome::Advanced;
        }
        self.error = None;
        if matches!(command, Command::Retry) {
            self.catalog = self.backend.catalog().into_iter().take(64).collect();
            self.restore();
            return Outcome::None;
        }
        if self.blocked_storage {
            self.error = Some(RECOVERY.into());
            return Outcome::None;
        }
        if matches!(
            self.progress.stage,
            Stage::Tampermonkey | Stage::Suite | Stage::SponsorBlock
        ) && !matches!(command, Command::Back | Command::Restart)
            && !self.selection_current()
        {
            self.report_error(
                "The profile changed. Go back to Profile and select it again.".into(),
            );
            return Outcome::None;
        }
        match command {
            Command::Restart => {
                if self.persist(Progress::initial()) {
                    self.selected_browser = None;
                    self.selected_profile = None;
                    self.profile_mode = None;
                }
            }
            Command::Next => self.next(),
            Command::Back => self.back(),
            Command::SelectBrowser { id } if self.progress.stage == Stage::Browser => {
                let Some(index) = choice_index(&id, 'b', self.catalog.len()) else {
                    return self.reject();
                };
                if self.selected_browser != Some(index) {
                    self.selected_browser = Some(index);
                    self.selected_profile = None;
                    // Changing the highlighted browser and then returning to it
                    // is not a request to discard its already-created profile.
                    if self.backend.reference(&self.catalog[index]).ok().as_ref()
                        == self.progress.browser.as_ref()
                    {
                        self.profile_mode = self.progress.profile_mode;
                        self.find_selected_profile();
                    } else {
                        self.profile_mode = None;
                    }
                }
            }
            Command::SelectProfileMode { mode } if self.progress.stage == Stage::Profile => {
                if mode == ProfileMode::ZenRouting
                    && !self
                        .selected_browser
                        .is_some_and(|index| self.catalog[index].kind == BrowserKind::Zen)
                {
                    return self.reject();
                }
                self.profile_mode = Some(mode);
            }
            Command::SelectProfile { id }
                if self.progress.stage == Stage::Profile
                    && self.profile_mode == Some(ProfileMode::Existing) =>
            {
                let Some(browser) = self
                    .selected_browser
                    .and_then(|index| self.catalog.get(index))
                else {
                    return self.reject();
                };
                let Some(index) = choice_index(&id, 'p', browser.profiles.len().min(128)) else {
                    return self.reject();
                };
                self.selected_profile = Some(index);
            }
            Command::OpenTampermonkey if self.progress.stage == Stage::Tampermonkey => {
                self.open_tampermonkey()
            }
            Command::CheckTampermonkey if self.progress.stage == Stage::Tampermonkey => {
                self.check_tampermonkey()
            }
            Command::ConfirmTampermonkey
                if self.progress.stage == Stage::Tampermonkey
                    && matches!(
                        self.progress.tampermonkey,
                        TampermonkeyState::Waiting | TampermonkeyState::Unknown
                    ) =>
            {
                let mut record = self.progress.clone();
                record.tampermonkey = TampermonkeyState::Confirmed;
                record.stage = Stage::Suite;
                self.persist(record);
            }
            Command::SkipTampermonkey if self.progress.stage == Stage::Tampermonkey => {
                let mut record = self.progress.clone();
                record.tampermonkey = TampermonkeyState::Skipped;
                record.suite = SuiteState::Skipped;
                self.enter_sponsorblock(record);
            }
            Command::SkipAddons if self.progress.stage == Stage::Tampermonkey => {
                let mut record = self.progress.clone();
                record.tampermonkey = TampermonkeyState::Skipped;
                record.suite = SuiteState::Skipped;
                record.sponsorblock = SponsorBlockState::Skipped;
                record.stage = Stage::Ready;
                self.persist(record);
            }
            Command::OpenSuite
                if self.progress.stage == Stage::Suite
                    && self.progress.tampermonkey.installed() =>
            {
                self.open_suite()
            }
            Command::ConfirmSuite
                if self.progress.stage == Stage::Suite
                    && self.progress.suite == SuiteState::Waiting
                    && self.progress.tampermonkey.installed() =>
            {
                let mut record = self.progress.clone();
                record.suite = SuiteState::Confirmed;
                self.enter_sponsorblock(record);
            }
            Command::SkipSuite if self.progress.stage == Stage::Suite => {
                let mut record = self.progress.clone();
                record.suite = SuiteState::Skipped;
                self.enter_sponsorblock(record);
            }
            Command::OpenSponsorBlock if self.progress.stage == Stage::SponsorBlock => {
                self.open_sponsorblock()
            }
            Command::CheckSponsorBlock if self.progress.stage == Stage::SponsorBlock => {
                self.check_sponsorblock()
            }
            Command::ConfirmSponsorBlock
                if self.progress.stage == Stage::SponsorBlock
                    && matches!(
                        self.progress.sponsorblock,
                        SponsorBlockState::Waiting | SponsorBlockState::Unknown
                    ) =>
            {
                let mut record = self.progress.clone();
                record.sponsorblock = SponsorBlockState::Confirmed;
                self.persist(record);
            }
            Command::SkipSponsorBlock if self.progress.stage == Stage::SponsorBlock => {
                let mut record = self.progress.clone();
                record.sponsorblock = SponsorBlockState::Skipped;
                record.stage = Stage::Ready;
                self.persist(record);
            }
            Command::CopySponsorBlockSettings if self.progress.stage == Stage::SponsorBlock => {
                match self.backend.copy_sponsorblock_settings() {
                    Ok(()) => self.sponsorblock_template_copied = true,
                    Err(_) => self.report_error(
                        "The clipboard is busy. Nothing was copied. Try again.".into(),
                    ),
                }
            }
            Command::CopySponsorBlockRecommendedSettings
                if self.progress.stage == Stage::SponsorBlock =>
            {
                match self.backend.copy_sponsorblock_recommended_settings() {
                    Ok(()) => self.sponsorblock_recommended_settings_copied = true,
                    Err(_) => self.report_error(
                        "The clipboard is busy. Nothing was copied. Try again.".into(),
                    ),
                }
            }
            Command::Finish if self.progress.stage == Stage::Ready => {
                let Some(selection) = &self.progress.selection else {
                    return self.reject();
                };
                if self.backend.load_selection().ok().flatten().as_ref() != Some(selection)
                    || self.backend.validate(selection, &self.catalog).is_err()
                {
                    self.report_error("The saved browser or profile has changed. Choose Change setup before opening YouTube.".into());
                    return Outcome::None;
                }
                let mut record = self.progress.clone();
                record.completed = true;
                if self.persist(record) {
                    return Outcome::Finished;
                }
            }
            _ => return self.reject(),
        }
        Outcome::None
    }

    /// Allows the native host to scope default-selection synchronisation.
    pub fn showing_profiles(&self) -> bool {
        self.manager_open
    }

    /// Opens the profile manager without changing the wizard journal or stage.
    pub fn show_profiles(&mut self) -> Outcome {
        if self.blocked_storage {
            self.error = Some(RECOVERY.into());
            return Outcome::None;
        }
        self.manager_open = true;
        self.manager_error = None;
        self.manager_profiles.clear();
        self.startup_state = crate::shell_integration::ShortcutState::Unavailable;
        if let Err(error) = self.backend.manager_initialise() {
            self.report_error(error.message().into());
        } else {
            self.refresh_manager();
        }
        Outcome::None
    }

    fn refresh_manager(&mut self) {
        self.startup_state = self.backend.manager_startup_status();
        match self.backend.manager_list() {
            Ok(profiles) => self.manager_profiles = profiles,
            Err(error) => {
                self.manager_profiles.clear();
                self.report_error(error.message().into());
            }
        }
    }

    fn reconcile_completed_default(&mut self) -> Result<()> {
        if !self.progress.completed || self.progress.stage != Stage::Ready {
            return Ok(());
        }
        let selection = self
            .backend
            .load_selection()?
            .ok_or(RouterError::InvalidSelection)?;
        if self.progress.selection.as_ref() == Some(&selection) {
            return Ok(());
        }
        self.backend.validate(&selection, &self.catalog)?;
        let record = Progress::existing_selection(&selection);
        self.backend.save_progress(&record)?;
        self.progress = record;
        self.profile_mode = Some(ProfileMode::Existing);
        self.selected_browser = self.catalog.iter().position(|browser| {
            self.backend.reference(browser).ok().as_ref() == self.progress.browser.as_ref()
        });
        self.find_selected_profile();
        Ok(())
    }

    fn dispatch_manager(&mut self, command: Command) -> Outcome {
        self.manager_error = None;
        if self.blocked_storage || !command.valid_manager_values() {
            self.report_error("The profile action is unavailable or invalid.".into());
            return Outcome::None;
        }
        let changing_default = matches!(&command, Command::DefaultManagedProfile { .. });
        let result = match command {
            Command::Back => {
                self.manager_open = false;
                return Outcome::None;
            }
            Command::Retry => {
                if self.manager_default_pending {
                    if self.reconcile_completed_default().is_err() {
                        self.report_error("The default profile changed, but its completed setup record could not be updated. Choose Refresh to retry; browser data has not been removed.".into());
                    } else {
                        self.manager_default_pending = false;
                    }
                }
                self.refresh_manager();
                return Outcome::None;
            }
            Command::NewManagedProfile | Command::RestartSetup => {
                if self.persist(Progress::initial()) {
                    self.selected_browser = None;
                    self.selected_profile = None;
                    self.profile_mode = None;
                    self.error = None;
                    self.manager_open = false;
                    self.manager_default_pending = false;
                }
                return Outcome::None;
            }
            Command::OpenManagedProfile { id } => self.backend.manager_launch(&id),
            Command::RenameManagedProfile { id, name } => self.backend.manager_rename(&id, &name),
            Command::DefaultManagedProfile { id } => self.backend.manager_default(&id),
            Command::RemoveManagedProfiles { ids } => self.backend.manager_remove(&ids, false),
            Command::DeleteManagedProfiles { ids } => self.backend.manager_remove(&ids, true),
            Command::CreateManagedProfileShortcuts { id } => self.backend.manager_shortcuts(&id),
            Command::SetStartup { enabled } => self.backend.manager_set_startup(enabled),
            _ => {
                self.report_error("That action is not available in the profile manager.".into());
                return Outcome::None;
            }
        };
        match result {
            Err(error) => self.report_error(error.message().into()),
            Ok(()) if changing_default => {
                self.manager_default_pending = true;
                if self.reconcile_completed_default().is_err() {
                    self.report_error("The default profile changed, but its completed setup record could not be updated. Choose Refresh to retry; browser data has not been removed.".into());
                } else {
                    self.manager_default_pending = false;
                }
            }
            Ok(()) => (),
        }
        self.refresh_manager();
        Outcome::None
    }

    fn next(&mut self) {
        let mut record = self.progress.clone();
        match record.stage {
            Stage::Browser => {
                let Some(index) = self.selected_browser else {
                    self.report_error("Choose an installed browser to continue.".into());
                    return;
                };
                let Ok(reference) = self.backend.reference(&self.catalog[index]) else {
                    self.report_error("This browser's installation cannot be saved safely.".into());
                    return;
                };
                if record.browser.as_ref() != Some(&reference) {
                    record.selection = None;
                    record.creation_pending = false;
                    record.creation_before.clear();
                    record.tampermonkey = TampermonkeyState::NotStarted;
                    record.suite = SuiteState::NotStarted;
                    record.sponsorblock = SponsorBlockState::NotStarted;
                }
                record.browser = Some(reference);
                // A highlighted radio is not a committed profile change. Never
                // relabel an existing selection as a freshly created profile.
                if record.selection.is_none() && !record.creation_pending {
                    record.profile_mode = self.profile_mode;
                }
                record.completed = false;
                record.stage = Stage::Profile;
            }
            Stage::Profile => {
                self.prepare_profile();
                return;
            }
            Stage::Tampermonkey if record.tampermonkey.installed() => record.stage = Stage::Suite,
            Stage::Suite if matches!(record.suite, SuiteState::Confirmed | SuiteState::Skipped) => {
                self.enter_sponsorblock(record);
                return;
            }
            Stage::SponsorBlock if record.sponsorblock.complete() => record.stage = Stage::Ready,
            _ => {
                self.reject();
                return;
            }
        }
        self.persist(record);
    }

    fn back(&mut self) {
        let mut record = self.progress.clone();
        record.stage = match record.stage {
            Stage::Profile => Stage::Browser,
            Stage::Tampermonkey => Stage::Profile,
            Stage::Suite => Stage::Tampermonkey,
            Stage::SponsorBlock if record.tampermonkey == TampermonkeyState::Skipped => {
                Stage::Tampermonkey
            }
            Stage::SponsorBlock => Stage::Suite,
            Stage::Ready if !record.completed => Stage::SponsorBlock,
            _ => {
                self.reject();
                return;
            }
        };
        self.persist(record);
    }

    fn add_profile(&mut self, browser: usize, profile: BrowserProfile) {
        if !self.catalog[browser]
            .profiles
            .iter()
            .any(|existing| paths::equal(&existing.directory, &profile.directory))
        {
            self.catalog[browser].profiles.push(profile);
        }
    }

    fn prepare_profile(&mut self) {
        let (Some(index), Some(mode)) = (self.selected_browser, self.profile_mode) else {
            self.report_error(
                "Choose a fresh YouTube profile or an existing profile to continue.".into(),
            );
            return;
        };
        // Re-read before any profile creation so malformed current settings block
        // every mutation, even if another process changed them after opening setup.
        if self.backend.load_selection().is_err() {
            self.blocked_storage = true;
            self.progress.stage = Stage::Recovery;
            self.report_error(RECOVERY.into());
            return;
        }
        let mut record = self.progress.clone();
        let candidate = if mode == ProfileMode::Existing {
            let Some(profile) = self
                .selected_profile
                .and_then(|profile| self.catalog[index].profiles.get(profile))
            else {
                self.report_error("Choose the existing profile you want to use.".into());
                return;
            };
            self.backend.selection_for(&self.catalog[index], profile)
        } else if record.profile_mode == Some(mode) && record.selection.is_some() {
            Ok(record.selection.clone().unwrap())
        } else {
            if record.creation_pending {
                self.recover_creation();
                if self.progress.creation_pending {
                    return;
                }
                self.prepare_profile();
                return;
            }
            record.profile_mode = Some(mode);
            record.selection = None;
            record.creation_pending = true;
            record.creation_before = self
                .backend
                .owned(self.catalog[index].kind)
                .iter()
                .filter_map(|profile| profile_identifier(profile).map(str::to_owned))
                .take(64)
                .collect();
            if !self.persist(record.clone()) {
                return;
            }
            match self.backend.create_blank(self.catalog[index].kind, mode) {
                Ok(profile) => {
                    let selection = self.backend.selection_for(&self.catalog[index], &profile);
                    self.add_profile(index, profile);
                    selection
                }
                Err(error) => {
                    self.report_error(format!("The fresh profile could not be created. {} Setup will not create another automatically; choose Try again to check the interrupted step.", error.message()));
                    return;
                }
            }
        };
        let selection = match candidate {
            Ok(selection) => selection,
            Err(error) => {
                self.report_error(error.message().into());
                return;
            }
        };
        // Save the exact created candidate before saving browser-selection.json.
        // A storage failure or app restart therefore reuses it rather than creating
        // another profile. Ownership-marker recovery covers the small crash gap.
        let same = self.progress.selection.as_ref() == Some(&selection);
        record = self.progress.clone();
        record.profile_mode = Some(mode);
        record.selection = Some(selection.clone());
        record.creation_pending = false;
        record.creation_before.clear();
        if !same {
            record.tampermonkey = TampermonkeyState::NotStarted;
            record.suite = SuiteState::NotStarted;
            record.sponsorblock = SponsorBlockState::NotStarted;
        }
        if !self.persist(record.clone()) {
            // Keep the candidate in memory even when the journal cannot be saved.
            // It is not reported as complete or as the selected profile yet.
            self.progress = record;
            return;
        }
        if let Err(error) = self.backend.save_selection(&selection, &self.catalog) {
            self.report_error(format!("The profile is ready, but the selection could not be saved. {} Continue retries the same profile.", error.message()));
            return;
        }
        self.find_selected_profile();
        record.stage = Stage::Tampermonkey;
        record.completed = false;
        if !record.tampermonkey.installed()
            && self.backend.detect_tampermonkey(&selection) == Detection::Active
        {
            record.tampermonkey = TampermonkeyState::Detected;
        }
        self.persist(record);
    }

    fn open_installer(
        &mut self,
        waiting: Progress,
        selection: &BrowserSelection,
        action: SetupAction,
    ) {
        let previous = self.progress.clone();
        if self.persist(waiting)
            && let Err(error) = self.backend.open(selection, action)
        {
            // The browser never opened. Offer the install action again instead
            // of asking the user to confirm a page they could not have seen.
            if self.persist(previous) {
                self.report_error(error.message().into());
            }
        }
    }

    fn open_tampermonkey(&mut self) {
        let Some(selection) = self.progress.selection.clone() else {
            self.reject();
            return;
        };
        if self.backend.detect_tampermonkey(&selection) == Detection::Active {
            let mut record = self.progress.clone();
            record.tampermonkey = TampermonkeyState::Detected;
            record.stage = Stage::Suite;
            self.persist(record);
            return;
        }
        let mut record = self.progress.clone();
        record.tampermonkey = TampermonkeyState::Waiting;
        record.suite = SuiteState::NotStarted;
        // Journal before opening an external browser-owned flow. Failure never
        // causes a claimed installation or a silent rerun on the next launch.
        self.open_installer(record, &selection, SetupAction::Tampermonkey);
    }

    fn check_tampermonkey(&mut self) {
        let Some(selection) = &self.progress.selection else {
            self.reject();
            return;
        };
        let mut record = self.progress.clone();
        match self.backend.detect_tampermonkey(selection) {
            Detection::Active => {
                record.tampermonkey = TampermonkeyState::Detected;
                record.stage = Stage::Suite;
            }
            Detection::Missing | Detection::Unknown => {
                record.tampermonkey = TampermonkeyState::Unknown;
                record.suite = SuiteState::NotStarted;
                self.report_error("Setup cannot verify an enabled Tampermonkey installation in this profile. Finish the browser's approval, then check again, or confirm it yourself if it is installed.".into());
            }
        }
        self.persist(record);
    }

    fn open_suite(&mut self) {
        let Some(selection) = self.progress.selection.clone() else {
            self.reject();
            return;
        };
        let mut record = self.progress.clone();
        record.suite = SuiteState::Waiting;
        self.open_installer(record, &selection, SetupAction::MasterSuite);
    }

    fn enter_sponsorblock(&mut self, mut record: Progress) {
        record.stage = Stage::SponsorBlock;
        if !record.sponsorblock.complete()
            && record.selection.as_ref().is_some_and(|selection| {
                self.backend.detect_sponsorblock(selection) == Detection::Active
            })
        {
            record.sponsorblock = SponsorBlockState::Detected;
        }
        self.persist(record);
    }

    fn open_sponsorblock(&mut self) {
        let Some(selection) = self.progress.selection.clone() else {
            return;
        };
        let mut record = self.progress.clone();
        if self.backend.detect_sponsorblock(&selection) == Detection::Active {
            record.sponsorblock = SponsorBlockState::Detected;
            self.persist(record);
            return;
        }
        record.sponsorblock = SponsorBlockState::Waiting;
        // Save intent before an external launch. This is not installation proof.
        self.open_installer(record, &selection, SetupAction::SponsorBlock);
    }

    fn check_sponsorblock(&mut self) {
        let Some(selection) = self.progress.selection.clone() else {
            return;
        };
        let mut record = self.progress.clone();
        record.sponsorblock = match self.backend.detect_sponsorblock(&selection) {
            Detection::Active => SponsorBlockState::Detected,
            Detection::Missing | Detection::Unknown => {
                self.report_error("Setup cannot verify an enabled SponsorBlock installation in this profile. Finish the browser's approval, then check again, or confirm it yourself if it is installed.".into());
                SponsorBlockState::Unknown
            }
        };
        self.persist(record);
    }

    fn selection_current(&self) -> bool {
        self.progress.selection.as_ref().is_some_and(|selection| {
            self.backend.load_selection().ok().flatten().as_ref() == Some(selection)
                && self.backend.validate(selection, &self.catalog).is_ok()
        })
    }
}

fn choice_index(value: &str, prefix: char, maximum: usize) -> Option<usize> {
    let digits = value.strip_prefix(prefix)?;
    if digits.is_empty()
        || digits.len() > 3
        || !digits.bytes().all(|byte| byte.is_ascii_digit())
        || (digits.len() > 1 && digits.starts_with('0'))
    {
        return None;
    }
    digits
        .parse::<usize>()
        .ok()
        .filter(|index| *index < maximum)
}

fn profile_identifier(profile: &BrowserProfile) -> Option<&str> {
    profile
        .user_data
        .file_name()
        .and_then(|value| value.to_str())
        .filter(|identifier| {
            identifier.len() == 32
                && identifier
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
}

fn progress_path(roots: &KnownRoots) -> Result<PathBuf> {
    Ok(roots.prototype_directory()?.join(RECORD_NAME))
}

fn parse_progress(bytes: &[u8], roots: &KnownRoots) -> Result<Progress> {
    if bytes.len() > MAX_RECORD {
        return Err(RouterError::MetadataInvalid);
    }
    let value = strict_json(bytes)?;
    let legacy = value
        .as_object()
        .is_some_and(|record| !record.contains_key("sponsorblock"));
    let mut record: Progress =
        serde_json::from_slice(bytes).map_err(|_| RouterError::MetadataInvalid)?;
    if legacy {
        match record.stage {
            Stage::Ready if record.completed => record.sponsorblock = SponsorBlockState::Skipped,
            Stage::Ready => record.stage = Stage::SponsorBlock,
            // A record from before this step existed cannot already name it.
            Stage::SponsorBlock => return Err(RouterError::MetadataInvalid),
            _ => (),
        }
    }
    if record.schema_version != 1
        || matches!(record.stage, Stage::Recovery | Stage::Profiles)
        || record.creation_before.len() > 64
        || (record.completed && (record.stage != Stage::Ready || record.creation_pending))
        || (record.profile_mode == Some(ProfileMode::ZenRouting)
            && record
                .browser
                .as_ref()
                .is_none_or(|browser| browser.kind != BrowserKind::Zen))
        || (record.creation_pending
            && (!matches!(
                record.profile_mode,
                Some(ProfileMode::Fresh | ProfileMode::ZenRouting)
            ) || record.selection.is_some()))
    {
        return Err(RouterError::MetadataInvalid);
    }
    let mut seen = HashSet::new();
    for id in &record.creation_before {
        if id.len() != 32
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            || !seen.insert(id)
        {
            return Err(RouterError::MetadataInvalid);
        }
    }
    if let Some(browser) = &record.browser {
        roots.decode(&browser.executable)?;
    }
    if let Some(selection) = &record.selection {
        store::parse(
            &serde_json::to_vec(selection).map_err(|_| RouterError::MetadataInvalid)?,
            roots,
        )?;
        let Some(browser) = &record.browser else {
            return Err(RouterError::MetadataInvalid);
        };
        if selection.browser_kind != browser.kind
            || selection.executable_path != browser.executable
            || record.profile_mode.is_none()
        {
            return Err(RouterError::MetadataInvalid);
        }
    }
    if matches!(
        record.stage,
        Stage::Profile | Stage::Tampermonkey | Stage::Suite | Stage::SponsorBlock | Stage::Ready
    ) && record.browser.is_none()
        || matches!(
            record.stage,
            Stage::Tampermonkey | Stage::Suite | Stage::SponsorBlock | Stage::Ready
        ) && record.selection.is_none()
        || (record.suite == SuiteState::Confirmed && !record.tampermonkey.installed())
        || (matches!(
            record.stage,
            Stage::Suite | Stage::SponsorBlock | Stage::Ready
        ) && !record.tampermonkey.installed()
            && record.tampermonkey != TampermonkeyState::Skipped)
        || (matches!(record.stage, Stage::SponsorBlock | Stage::Ready)
            && !matches!(record.suite, SuiteState::Confirmed | SuiteState::Skipped))
        || (record.stage == Stage::Ready && !record.sponsorblock.complete())
    {
        return Err(RouterError::MetadataInvalid);
    }
    Ok(record)
}

fn load_progress(destination: &Path, roots: &KnownRoots) -> Result<Option<Progress>> {
    match fs::symlink_metadata(destination) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(RouterError::StorageUnavailable),
        _ => (),
    }
    paths::no_redirected_ancestors(destination)?;
    parse_progress(&read_bounded(destination, MAX_RECORD)?, roots).map(Some)
}

fn write_progress(record: &Progress, destination: &Path, roots: &KnownRoots) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(record).map_err(|_| RouterError::MetadataInvalid)?;
    parse_progress(&bytes, roots)?;
    let directory = destination.parent().ok_or(RouterError::InvalidPath)?;
    paths::no_redirected_ancestors(destination)?;
    fs::create_dir_all(directory).map_err(|_| RouterError::StorageUnavailable)?;
    paths::no_redirected_ancestors(destination)?;
    let previous = load_progress(destination, roots)?;
    let backup = directory.join("onboarding.json.previous");
    paths::no_redirected_ancestors(&backup)?;
    let temporary = directory.join(format!(".onboarding-{}.tmp", native::random_identifier()?));
    let mut stream = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|_| RouterError::StorageUnavailable)?;
    let result = (|| {
        stream
            .write_all(&bytes)
            .and_then(|_| stream.sync_all())
            .map_err(|_| RouterError::StorageUnavailable)?;
        drop(stream);
        if let Some(previous) = previous {
            let bytes =
                serde_json::to_vec_pretty(&previous).map_err(|_| RouterError::MetadataInvalid)?;
            fs::write(&backup, bytes).map_err(|_| RouterError::StorageUnavailable)?;
        }
        native::atomic_replace(&temporary, destination)
    })();
    let _ = fs::remove_file(&temporary);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, rc::Rc};

    struct FakeState {
        roots: KnownRoots,
        catalog: Vec<BrowserInstallation>,
        saved: Option<BrowserSelection>,
        record: Option<Progress>,
        created: usize,
        opened: Vec<&'static str>,
        detection: Detection,
        sponsorblock_detection: Detection,
        copied: usize,
        recommended_copied: usize,
        fail_copy: bool,
        fail_selection: bool,
        fail_progress: bool,
        corrupt_selection: bool,
        corrupt_progress: bool,
        fail_open: bool,
        managed: Vec<crate::profile_management::ManagedProfile>,
        manager_actions: Vec<&'static str>,
        startup: crate::shell_integration::ShortcutState,
        fail_manager: bool,
    }

    #[derive(Clone)]
    pub(super) struct FakeBackend(Rc<RefCell<FakeState>>);

    fn fake_profile(kind: BrowserKind, index: usize) -> BrowserProfile {
        let user_data = PathBuf::from(format!(
            r"C:\Fixtures\Local\Owned\{}\{index:032x}",
            kind.name()
        ));
        BrowserProfile {
            name: format!("Test profile {index}"),
            directory: if kind.gecko() {
                user_data.clone()
            } else {
                user_data.join("Default")
            },
            user_data,
            chromium_name: (!kind.gecko()).then(|| "Default".into()),
        }
    }

    pub(super) fn fake() -> FakeBackend {
        FakeBackend(Rc::new(RefCell::new(FakeState {
            roots: KnownRoots(vec![
                ("%LOCALAPPDATA%", PathBuf::from(r"C:\Fixtures\Local")),
                ("%APPDATA%", PathBuf::from(r"C:\Fixtures\Roaming")),
                ("%ProgramFiles%", PathBuf::from(r"C:\Fixtures\Programs")),
            ]),
            catalog: [
                BrowserKind::Firefox,
                BrowserKind::Chrome,
                BrowserKind::Opera,
            ]
            .into_iter()
            .map(|kind| BrowserInstallation {
                kind,
                executable: PathBuf::from(format!(
                    r"C:\Fixtures\Programs\{}\{}",
                    kind.name(),
                    kind.executables()[0]
                )),
                profiles: vec![fake_profile(kind, 0)],
            })
            .collect(),
            saved: None,
            record: None,
            created: 0,
            opened: Vec::new(),
            detection: Detection::Missing,
            sponsorblock_detection: Detection::Missing,
            copied: 0,
            recommended_copied: 0,
            fail_copy: false,
            fail_selection: false,
            fail_progress: false,
            corrupt_selection: false,
            corrupt_progress: false,
            fail_open: false,
            managed: vec![
                crate::profile_management::ManagedProfile {
                    id: format!("{:032x}", 1),
                    name: "YouTube Firefox".into(),
                    browser: BrowserKind::Firefox,
                    profile_name: "Fresh profile".into(),
                    is_default: true,
                    owned: true,
                    available: true,
                    appearance: crate::appearance::AppearancePreset::BrowserDefault,
                },
                crate::profile_management::ManagedProfile {
                    id: format!("{:032x}", 2),
                    name: "YouTube Chrome".into(),
                    browser: BrowserKind::Chrome,
                    profile_name: "Linked profile".into(),
                    is_default: false,
                    owned: false,
                    available: true,
                    appearance: crate::appearance::AppearancePreset::BrowserDefault,
                },
            ],
            manager_actions: Vec::new(),
            startup: crate::shell_integration::ShortcutState::Absent,
            fail_manager: false,
        })))
    }

    impl Backend for FakeBackend {
        fn catalog(&self) -> Vec<BrowserInstallation> {
            self.0.borrow().catalog.clone()
        }
        fn load_selection(&self) -> Result<Option<BrowserSelection>> {
            let state = self.0.borrow();
            if state.corrupt_selection {
                Err(RouterError::InvalidSelection)
            } else {
                Ok(state.saved.clone())
            }
        }
        fn load_progress(&self) -> Result<Option<Progress>> {
            let state = self.0.borrow();
            if state.corrupt_progress {
                Err(RouterError::MetadataInvalid)
            } else {
                Ok(state.record.clone())
            }
        }
        fn save_progress(&self, record: &Progress) -> Result<()> {
            let mut state = self.0.borrow_mut();
            if state.fail_progress || state.corrupt_progress {
                return Err(RouterError::StorageUnavailable);
            }
            let bytes = serde_json::to_vec(record).unwrap();
            parse_progress(&bytes, &state.roots)?;
            state.record = Some(record.clone());
            Ok(())
        }
        fn reference(&self, browser: &BrowserInstallation) -> Result<BrowserReference> {
            Ok(BrowserReference {
                kind: browser.kind,
                executable: self.0.borrow().roots.encode(&browser.executable)?,
            })
        }
        fn selection_for(
            &self,
            browser: &BrowserInstallation,
            profile: &BrowserProfile,
        ) -> Result<BrowserSelection> {
            launch::selection_for(browser, profile, &self.0.borrow().roots)
        }
        fn validate(
            &self,
            selection: &BrowserSelection,
            catalog: &[BrowserInstallation],
        ) -> Result<()> {
            let roots = &self.0.borrow().roots;
            catalog
                .iter()
                .any(|browser| {
                    browser.kind == selection.browser_kind
                        && roots.encode(&browser.executable).ok().as_ref()
                            == Some(&selection.executable_path)
                        && browser.profiles.iter().any(|profile| {
                            roots.encode(&profile.directory).ok().as_ref()
                                == Some(&selection.profile_directory)
                        })
                })
                .then_some(())
                .ok_or(RouterError::ProfileUnavailable)
        }
        fn save_selection(
            &self,
            selection: &BrowserSelection,
            catalog: &[BrowserInstallation],
        ) -> Result<()> {
            self.validate(selection, catalog)?;
            let mut state = self.0.borrow_mut();
            if state.fail_selection || state.corrupt_selection {
                return Err(RouterError::StorageUnavailable);
            }
            state.saved = Some(selection.clone());
            Ok(())
        }
        fn owned(&self, kind: BrowserKind) -> Vec<BrowserProfile> {
            self.0
                .borrow()
                .catalog
                .iter()
                .find(|browser| browser.kind == kind)
                .map(|browser| {
                    browser
                        .profiles
                        .iter()
                        .filter(|profile| profile.name != "Test profile 0")
                        .cloned()
                        .collect()
                })
                .unwrap_or_default()
        }
        fn create_blank(&self, kind: BrowserKind, mode: ProfileMode) -> Result<BrowserProfile> {
            let mut state = self.0.borrow_mut();
            assert!(
                mode == ProfileMode::Fresh
                    || (mode == ProfileMode::ZenRouting && kind == BrowserKind::Zen)
            );
            state.created += 1;
            let profile = fake_profile(kind, state.created);
            state
                .catalog
                .iter_mut()
                .find(|browser| browser.kind == kind)
                .unwrap()
                .profiles
                .push(profile.clone());
            Ok(profile)
        }
        fn open(&self, _: &BrowserSelection, action: SetupAction) -> Result<()> {
            let mut state = self.0.borrow_mut();
            if matches!(action, SetupAction::SponsorBlock) {
                assert_eq!(
                    state.record.as_ref().unwrap().sponsorblock,
                    SponsorBlockState::Waiting
                );
            }
            if state.fail_open {
                return Err(RouterError::ExistingRouterRunning);
            }
            state.opened.push(match action {
                SetupAction::Tampermonkey => "tampermonkey",
                SetupAction::MasterSuite => "suite",
                SetupAction::SponsorBlock => "sponsorblock",
                SetupAction::ManageExtensions => "extensions",
            });
            Ok(())
        }
        fn detect_tampermonkey(&self, _: &BrowserSelection) -> Detection {
            self.0.borrow().detection
        }
        fn detect_sponsorblock(&self, selection: &BrowserSelection) -> Detection {
            if selection.browser_kind.gecko() {
                self.0.borrow().sponsorblock_detection
            } else {
                Detection::Unknown
            }
        }
        fn copy_sponsorblock_settings(&self) -> Result<()> {
            let mut state = self.0.borrow_mut();
            if state.fail_copy {
                return Err(RouterError::StorageUnavailable);
            }
            state.copied += 1;
            Ok(())
        }
        fn copy_sponsorblock_recommended_settings(&self) -> Result<()> {
            let mut state = self.0.borrow_mut();
            if state.fail_copy {
                return Err(RouterError::StorageUnavailable);
            }
            state.recommended_copied += 1;
            Ok(())
        }
        fn manager_initialise(&self) -> Result<()> {
            let mut state = self.0.borrow_mut();
            if state.fail_manager {
                return Err(RouterError::StorageUnavailable);
            }
            state.manager_actions.push("initialise");
            Ok(())
        }
        fn manager_list(&self) -> Result<Vec<crate::profile_management::ManagedProfile>> {
            let state = self.0.borrow();
            if state.fail_manager {
                return Err(RouterError::StorageUnavailable);
            }
            Ok(state.managed.clone())
        }
        fn manager_launch(&self, id: &str) -> Result<()> {
            let mut state = self.0.borrow_mut();
            if !state
                .managed
                .iter()
                .any(|profile| profile.id == id && profile.available)
            {
                return Err(RouterError::ProfileUnavailable);
            }
            state.manager_actions.push("launch");
            Ok(())
        }
        fn manager_rename(&self, id: &str, name: &str) -> Result<()> {
            let mut state = self.0.borrow_mut();
            let profile = state
                .managed
                .iter_mut()
                .find(|profile| profile.id == id)
                .ok_or(RouterError::ProfileUnavailable)?;
            profile.name = name.into();
            state.manager_actions.push("rename");
            Ok(())
        }
        fn manager_default(&self, id: &str) -> Result<()> {
            let mut state = self.0.borrow_mut();
            if !state.managed.iter().any(|profile| profile.id == id) {
                return Err(RouterError::ProfileUnavailable);
            }
            let kind = state
                .managed
                .iter()
                .find(|profile| profile.id == id)
                .unwrap()
                .browser;
            let browser = state
                .catalog
                .iter()
                .find(|browser| browser.kind == kind)
                .unwrap();
            let selection = launch::selection_for(browser, &browser.profiles[0], &state.roots)?;
            for profile in &mut state.managed {
                profile.is_default = profile.id == id;
            }
            state.saved = Some(selection);
            state.manager_actions.push("default");
            Ok(())
        }
        fn manager_remove(&self, ids: &[String], delete_data: bool) -> Result<()> {
            let mut state = self.0.borrow_mut();
            if delete_data
                && state
                    .managed
                    .iter()
                    .any(|profile| ids.contains(&profile.id) && !profile.owned)
            {
                return Err(RouterError::InvalidSelection);
            }
            state.managed.retain(|profile| !ids.contains(&profile.id));
            state
                .manager_actions
                .push(if delete_data { "delete" } else { "remove" });
            Ok(())
        }
        fn manager_shortcuts(&self, id: &str) -> Result<()> {
            let mut state = self.0.borrow_mut();
            if !state.managed.iter().any(|profile| profile.id == id) {
                return Err(RouterError::ProfileUnavailable);
            }
            state.manager_actions.push("shortcuts");
            Ok(())
        }
        fn manager_startup_status(&self) -> crate::shell_integration::ShortcutState {
            self.0.borrow().startup
        }
        fn manager_set_startup(&self, enabled: bool) -> Result<()> {
            let mut state = self.0.borrow_mut();
            if matches!(
                state.startup,
                crate::shell_integration::ShortcutState::Foreign
                    | crate::shell_integration::ShortcutState::Unavailable
            ) {
                return Err(RouterError::StorageUnavailable);
            }
            state.startup = if enabled {
                crate::shell_integration::ShortcutState::Owned
            } else {
                crate::shell_integration::ShortcutState::Absent
            };
            state.manager_actions.push("startup");
            Ok(())
        }
    }

    fn controller(backend: &FakeBackend) -> Controller {
        Controller::with_backend(Box::new(backend.clone()))
    }

    fn choose_browser(controller: &mut Controller) {
        controller.dispatch(Command::SelectBrowser { id: "b0".into() });
        controller.dispatch(Command::Next);
        assert_eq!(controller.snapshot().stage, Stage::Profile);
    }

    fn choose_fresh(controller: &mut Controller) {
        choose_browser(controller);
        controller.dispatch(Command::SelectProfileMode {
            mode: ProfileMode::Fresh,
        });
        controller.dispatch(Command::Next);
        assert_eq!(
            controller.snapshot().stage,
            Stage::Tampermonkey,
            "{:?}",
            controller.snapshot()
        );
    }

    #[test]
    fn zen_routing_is_explicit_and_reuses_the_profile_on_resume() {
        let backend = fake();
        let mut firefox = controller(&backend);
        choose_browser(&mut firefox);
        firefox.dispatch(Command::SelectProfileMode {
            mode: ProfileMode::ZenRouting,
        });
        assert_ne!(
            firefox.snapshot().profile_mode,
            Some(ProfileMode::ZenRouting)
        );
        assert_eq!(backend.0.borrow().created, 0);

        let backend = fake();
        {
            let mut state = backend.0.borrow_mut();
            state.catalog[0].kind = BrowserKind::Zen;
            state.catalog[0].executable = PathBuf::from(r"C:\Fixtures\Programs\Zen\zen.exe");
            state.catalog[0].profiles.clear();
        }
        let mut wizard = controller(&backend);
        choose_browser(&mut wizard);
        wizard.dispatch(Command::SelectProfileMode {
            mode: ProfileMode::ZenRouting,
        });
        wizard.dispatch(Command::Next);
        assert_eq!(wizard.snapshot().stage, Stage::Tampermonkey);
        let initial = backend.0.borrow().saved.clone().unwrap();
        assert_eq!(initial.browser_kind, BrowserKind::Zen);
        assert!(initial.web_app_id.is_none());
        let mut resumed = controller(&backend);
        resumed.dispatch(Command::Back);
        assert_eq!(
            resumed.snapshot().profile_mode,
            Some(ProfileMode::ZenRouting)
        );
        assert!(resumed.snapshot().fresh_prepared);
        resumed.dispatch(Command::Next);
        assert_eq!(backend.0.borrow().created, 1);
        assert_eq!(backend.0.borrow().saved, Some(initial));
    }

    fn choose_sponsorblock(controller: &mut Controller) {
        choose_fresh(controller);
        controller.dispatch(Command::SkipTampermonkey);
        assert_eq!(controller.snapshot().stage, Stage::SponsorBlock);
    }

    #[test]
    fn wip_browser_choices_survive_setup_and_resume_with_distinct_profiles() {
        for kind in BrowserKind::ALL
            .into_iter()
            .filter(|kind| kind.experimental())
        {
            let backend = fake();
            {
                let mut state = backend.0.borrow_mut();
                let browser = &mut state.catalog[2];
                browser.kind = kind;
                browser.executable = PathBuf::from(format!(
                    r"C:\Fixtures\Programs\{}\{}",
                    kind.name(),
                    kind.executables()[0]
                ));
                browser.profiles.clear();
            }
            let mut wizard = controller(&backend);
            assert_eq!(wizard.snapshot().browsers[2].name, kind.name());
            assert!(wizard.snapshot().browsers[2].experimental);
            wizard.dispatch(Command::SelectBrowser { id: "b2".into() });
            wizard.dispatch(Command::Next);
            wizard.dispatch(Command::SelectProfileMode {
                mode: ProfileMode::Fresh,
            });
            wizard.dispatch(Command::Next);
            wizard.dispatch(Command::SkipAddons);
            let roots = backend.0.borrow().roots.clone();
            let progress =
                parse_progress(&serde_json::to_vec(&wizard.progress).unwrap(), &roots).unwrap();
            assert_eq!(progress.selection.unwrap().browser_kind, kind);
            let mut resumed = controller(&backend);
            assert_eq!(resumed.snapshot().stage, Stage::Ready);
            assert_eq!(resumed.dispatch(Command::Finish), Outcome::Finished);
            assert_eq!(backend.0.borrow().created, 1);
        }
    }
    #[test]
    fn first_run_is_read_only_until_explicit_continue_and_choices_are_required() {
        let backend = fake();
        let mut controller = controller(&backend);
        assert_eq!(controller.snapshot().stage, Stage::Browser);
        assert!(backend.0.borrow().record.is_none());
        assert!(backend.0.borrow().saved.is_none());
        assert_eq!(controller.snapshot().browsers.len(), 3);
        assert!(controller.snapshot().browsers[2].experimental);
        controller.dispatch(Command::Next);
        assert_eq!(controller.snapshot().stage, Stage::Browser);
        assert!(controller.snapshot().error.is_some());
        controller.dispatch(Command::SelectBrowser { id: "b0".into() });
        controller.dispatch(Command::Next);
        controller.dispatch(Command::Next);
        assert_eq!(controller.snapshot().stage, Stage::Profile);
        assert_eq!(backend.0.borrow().created, 0);
        assert!(backend.0.borrow().saved.is_none());
    }

    #[test]
    fn skip_all_is_persistent_and_legacy_blocked_installs_resume_at_sponsorblock() {
        let backend = fake();
        let mut wizard = controller(&backend);
        choose_fresh(&mut wizard);
        wizard.dispatch(Command::SkipAddons);
        assert_eq!(controller(&backend).snapshot().stage, Stage::Ready);
        assert!(backend.0.borrow().opened.is_empty());
        let mut old = wizard.progress.clone();
        old.stage = Stage::Suite;
        old.suite = SuiteState::NotStarted;
        backend.save_progress(&old).unwrap();
        let mut resumed = controller(&backend);
        assert_eq!(resumed.snapshot().stage, Stage::SponsorBlock);
        resumed.dispatch(Command::Back);
        assert_eq!(resumed.snapshot().stage, Stage::Tampermonkey);
    }

    #[test]
    fn back_does_not_relabel_an_existing_profile_as_fresh() {
        let backend = fake();
        let mut wizard = controller(&backend);
        choose_browser(&mut wizard);
        wizard.dispatch(Command::SelectProfileMode {
            mode: ProfileMode::Existing,
        });
        wizard.dispatch(Command::SelectProfile { id: "p0".into() });
        wizard.dispatch(Command::Next);
        let original = backend.0.borrow().saved.clone();
        wizard.dispatch(Command::Back);
        wizard.dispatch(Command::SelectProfileMode {
            mode: ProfileMode::Fresh,
        });
        wizard.dispatch(Command::Back);
        wizard.dispatch(Command::Next);
        assert!(!wizard.snapshot().fresh_prepared);
        wizard.dispatch(Command::Next);
        assert_ne!(backend.0.borrow().saved, original);
        assert_eq!(backend.0.borrow().created, 1);
    }

    #[test]
    fn changed_selection_cannot_open_or_confirm_addons_in_the_wrong_profile() {
        let backend = fake();
        let mut wizard = controller(&backend);
        choose_fresh(&mut wizard);
        let saved = backend.0.borrow_mut().saved.take();
        wizard.dispatch(Command::OpenTampermonkey);
        assert!(backend.0.borrow().opened.is_empty());
        backend.0.borrow_mut().saved = saved;
        wizard.dispatch(Command::OpenTampermonkey);
        wizard.dispatch(Command::ConfirmTampermonkey);
        backend.0.borrow_mut().saved = None;
        wizard.dispatch(Command::OpenSuite);
        assert!(wizard.snapshot().error.is_some());
        assert_eq!(backend.0.borrow().opened, ["tampermonkey"]);
    }

    #[test]
    fn fresh_profile_is_saved_automatically_and_all_addons_can_be_skipped() {
        let backend = fake();
        let mut controller = controller(&backend);
        choose_fresh(&mut controller);
        assert_eq!(backend.0.borrow().created, 1);
        assert!(backend.0.borrow().saved.is_some());
        controller.dispatch(Command::SkipTampermonkey);
        assert_eq!(controller.snapshot().stage, Stage::SponsorBlock);
        controller.dispatch(Command::SkipSponsorBlock);
        assert_eq!(controller.snapshot().stage, Stage::Ready);
        assert!(!controller.snapshot().completed);
        assert_eq!(controller.dispatch(Command::Finish), Outcome::Finished);
        assert!(controller.snapshot().completed);
        assert!(backend.0.borrow().opened.is_empty()); // Finish does not launch anything.
        assert_eq!(controller.dispatch(Command::Finish), Outcome::Finished);
        assert_eq!(backend.0.borrow().created, 1);
    }

    #[test]
    fn back_and_retry_do_not_duplicate_profiles_after_save_failure() {
        let backend = fake();
        let mut wizard = controller(&backend);
        choose_browser(&mut wizard);
        wizard.dispatch(Command::SelectProfileMode {
            mode: ProfileMode::Fresh,
        });
        backend.0.borrow_mut().fail_selection = true;
        wizard.dispatch(Command::Next);
        assert_eq!(wizard.snapshot().stage, Stage::Profile);
        assert_eq!(backend.0.borrow().created, 1);
        assert!(wizard.snapshot().error.is_some());
        wizard.dispatch(Command::Next);
        assert_eq!(backend.0.borrow().created, 1);
        backend.0.borrow_mut().fail_selection = false;
        let mut resumed = controller(&backend);
        resumed.dispatch(Command::Next);
        assert_eq!(resumed.snapshot().stage, Stage::Tampermonkey);
        resumed.dispatch(Command::Back);
        resumed.dispatch(Command::Next);
        assert_eq!(backend.0.borrow().created, 1);
    }

    #[test]
    fn browsing_other_browser_choices_then_returning_preserves_the_created_profile() {
        let backend = fake();
        let mut wizard = controller(&backend);
        choose_fresh(&mut wizard);
        wizard.dispatch(Command::Back);
        wizard.dispatch(Command::Back);
        wizard.dispatch(Command::SelectBrowser { id: "b1".into() });
        wizard.dispatch(Command::SelectBrowser { id: "b0".into() });
        wizard.dispatch(Command::Next);
        assert_eq!(wizard.snapshot().stage, Stage::Profile);
        assert_eq!(wizard.snapshot().profile_mode, Some(ProfileMode::Fresh));
        wizard.dispatch(Command::Next);
        assert_eq!(wizard.snapshot().stage, Stage::Tampermonkey);
        assert_eq!(backend.0.borrow().created, 1);
    }

    #[test]
    fn interrupted_creation_is_recovered_only_when_one_new_owned_profile_exists() {
        let backend = fake();
        let mut wizard = controller(&backend);
        choose_browser(&mut wizard);
        let mut progress = backend.0.borrow().record.clone().unwrap();
        progress.profile_mode = Some(ProfileMode::Fresh);
        progress.creation_pending = true;
        backend.0.borrow_mut().record = Some(progress);
        backend
            .create_blank(BrowserKind::Firefox, ProfileMode::Fresh)
            .unwrap(); // A crash happened here.
        let mut resumed = controller(&backend);
        assert!(!resumed.progress.creation_pending);
        assert!(resumed.progress.selection.is_some());
        resumed.dispatch(Command::Next);
        assert_eq!(backend.0.borrow().created, 1);
        assert_eq!(resumed.snapshot().stage, Stage::Tampermonkey);
    }

    #[test]
    fn ambiguous_or_incomplete_creation_never_creates_another_on_retry() {
        for additional in [0, 2] {
            let backend = fake();
            let mut wizard = controller(&backend);
            choose_browser(&mut wizard);
            let mut progress = backend.0.borrow().record.clone().unwrap();
            progress.profile_mode = Some(ProfileMode::Fresh);
            progress.creation_pending = true;
            backend.0.borrow_mut().record = Some(progress);
            for _ in 0..additional {
                backend
                    .create_blank(BrowserKind::Firefox, ProfileMode::Fresh)
                    .unwrap();
            }
            let mut resumed = controller(&backend);
            resumed.dispatch(Command::Next);
            resumed.dispatch(Command::Retry);
            resumed.dispatch(Command::Next);
            assert_eq!(backend.0.borrow().created, additional);
            assert!(resumed.snapshot().error.is_some());
        }
    }

    #[test]
    fn an_existing_selection_is_preserved_until_profile_continue() {
        let backend = fake();
        let original = {
            let catalog = backend.catalog();
            backend
                .selection_for(&catalog[1], &catalog[1].profiles[0])
                .unwrap()
        };
        backend.0.borrow_mut().saved = Some(original.clone());
        let mut wizard = controller(&backend);
        choose_browser(&mut wizard);
        wizard.dispatch(Command::SelectProfileMode {
            mode: ProfileMode::Existing,
        });
        wizard.dispatch(Command::Next);
        assert_eq!(backend.0.borrow().saved.as_ref(), Some(&original));
        wizard.dispatch(Command::SelectProfile { id: "p0".into() });
        assert_eq!(backend.0.borrow().saved.as_ref(), Some(&original));
        wizard.dispatch(Command::Next);
        assert_eq!(
            backend.0.borrow().saved.as_ref().unwrap().browser_kind,
            BrowserKind::Firefox
        );
        assert_eq!(backend.0.borrow().created, 0);
        wizard.dispatch(Command::Restart);
        assert_eq!(
            backend.0.borrow().saved.as_ref().unwrap().browser_kind,
            BrowserKind::Firefox
        );
        assert_eq!(wizard.snapshot().stage, Stage::Browser);
    }

    #[test]
    fn malformed_selection_or_progress_prevents_all_writes_and_opening() {
        for invalid_selection in [true, false] {
            let backend = fake();
            backend.0.borrow_mut().corrupt_selection = invalid_selection;
            backend.0.borrow_mut().corrupt_progress = !invalid_selection;
            let mut wizard = controller(&backend);
            assert_eq!(wizard.snapshot().stage, Stage::Recovery);
            for command in [
                Command::Next,
                Command::Restart,
                Command::OpenTampermonkey,
                Command::OpenSponsorBlock,
                Command::CopySponsorBlockSettings,
                Command::CopySponsorBlockRecommendedSettings,
                Command::Finish,
            ] {
                assert_eq!(wizard.dispatch(command), Outcome::None);
            }
            assert_eq!(wizard.dispatch(Command::Advanced), Outcome::Advanced);
            assert!(backend.0.borrow().saved.is_none());
            assert!(backend.0.borrow().record.is_none());
            assert_eq!(backend.0.borrow().created, 0);
            assert!(backend.0.borrow().opened.is_empty());
        }
    }

    #[test]
    fn settings_that_become_malformed_before_continue_prevent_profile_creation() {
        let backend = fake();
        let mut wizard = controller(&backend);
        choose_browser(&mut wizard);
        wizard.dispatch(Command::SelectProfileMode {
            mode: ProfileMode::Fresh,
        });
        backend.0.borrow_mut().corrupt_selection = true;
        wizard.dispatch(Command::Next);
        assert_eq!(backend.0.borrow().created, 0);
        assert!(wizard.snapshot().error.is_some());
    }

    #[test]
    fn install_flows_do_not_claim_success_from_opening_a_page() {
        let backend = fake();
        let mut wizard = controller(&backend);
        choose_fresh(&mut wizard);
        wizard.dispatch(Command::OpenTampermonkey);
        assert_eq!(wizard.snapshot().tampermonkey, TampermonkeyState::Waiting);
        assert_eq!(wizard.snapshot().stage, Stage::Tampermonkey);
        wizard.dispatch(Command::CheckTampermonkey);
        assert_eq!(wizard.snapshot().tampermonkey, TampermonkeyState::Unknown);
        assert_eq!(wizard.snapshot().stage, Stage::Tampermonkey);
        wizard.dispatch(Command::ConfirmTampermonkey);
        assert_eq!(wizard.snapshot().tampermonkey, TampermonkeyState::Confirmed);
        assert_eq!(wizard.snapshot().stage, Stage::Suite);
        wizard.dispatch(Command::OpenSuite);
        assert_eq!(wizard.snapshot().suite, SuiteState::Waiting);
        assert_eq!(wizard.snapshot().stage, Stage::Suite);
        wizard.dispatch(Command::ConfirmSuite);
        assert_eq!(wizard.snapshot().suite, SuiteState::Confirmed);
        assert_eq!(wizard.snapshot().stage, Stage::SponsorBlock);
        wizard.dispatch(Command::OpenSponsorBlock);
        assert_eq!(wizard.snapshot().sponsorblock, SponsorBlockState::Waiting);
        assert_eq!(wizard.snapshot().stage, Stage::SponsorBlock);
        wizard.dispatch(Command::CheckSponsorBlock);
        assert_eq!(wizard.snapshot().sponsorblock, SponsorBlockState::Unknown);
        wizard.dispatch(Command::ConfirmSponsorBlock);
        assert_eq!(wizard.snapshot().stage, Stage::SponsorBlock);
        wizard.dispatch(Command::Next);
        assert_eq!(wizard.snapshot().stage, Stage::Ready);
        assert_eq!(
            backend.0.borrow().opened,
            ["tampermonkey", "suite", "sponsorblock"]
        );
    }

    #[test]
    fn disabled_or_absent_tampermonkey_does_not_allow_suite_install() {
        let backend = fake();
        let mut wizard = controller(&backend);
        choose_fresh(&mut wizard);
        wizard.dispatch(Command::SkipTampermonkey);
        wizard.dispatch(Command::OpenSuite);
        assert!(wizard.snapshot().error.is_some());
        assert!(backend.0.borrow().opened.is_empty());
        wizard.dispatch(Command::ConfirmSuite);
        assert_eq!(wizard.snapshot().stage, Stage::SponsorBlock);
    }

    #[test]
    fn real_detection_is_distinct_from_user_confirmation() {
        let backend = fake();
        backend.0.borrow_mut().detection = Detection::Active;
        let mut wizard = controller(&backend);
        choose_fresh(&mut wizard);
        assert_eq!(wizard.snapshot().tampermonkey, TampermonkeyState::Detected);
        wizard.dispatch(Command::Next);
        assert_eq!(wizard.snapshot().stage, Stage::Suite);
        assert!(backend.0.borrow().opened.is_empty());
    }

    #[test]
    fn backend_launch_failure_remains_inline_and_does_not_mark_installation() {
        let backend = fake();
        let mut wizard = controller(&backend);
        choose_fresh(&mut wizard);
        backend.0.borrow_mut().fail_open = true;
        wizard.dispatch(Command::OpenTampermonkey);
        assert!(
            wizard
                .snapshot()
                .error
                .as_deref()
                .unwrap()
                .contains("existing router")
        );
        assert_eq!(
            wizard.snapshot().tampermonkey,
            TampermonkeyState::NotStarted
        );
        assert!(backend.0.borrow().opened.is_empty());
        backend.0.borrow_mut().fail_open = false;
        wizard.dispatch(Command::OpenTampermonkey);
        wizard.dispatch(Command::ConfirmTampermonkey);
        backend.0.borrow_mut().fail_open = true;
        wizard.dispatch(Command::OpenSuite);
        assert_eq!(
            controller(&backend).snapshot().suite,
            SuiteState::NotStarted
        );
        wizard.dispatch(Command::ConfirmSuite);
        assert_eq!(wizard.snapshot().stage, Stage::Suite);
    }

    #[test]
    fn completed_setup_resumes_at_ready_and_external_selection_change_blocks_finish() {
        let backend = fake();
        let mut wizard = controller(&backend);
        choose_fresh(&mut wizard);
        wizard.dispatch(Command::SkipTampermonkey);
        wizard.dispatch(Command::SkipSponsorBlock);
        wizard.dispatch(Command::Finish);
        let mut resumed = controller(&backend);
        assert!(resumed.snapshot().completed);
        assert_eq!(resumed.snapshot().stage, Stage::Ready);
        backend.0.borrow_mut().saved = None;
        assert_eq!(resumed.dispatch(Command::Finish), Outcome::None);
        assert!(resumed.snapshot().error.is_some());
        let mut changed = controller(&backend);
        assert_eq!(changed.snapshot().stage, Stage::Recovery);
        changed.dispatch(Command::Restart);
        assert_eq!(changed.snapshot().stage, Stage::Browser);
    }

    #[test]
    fn sponsorblock_is_independent_of_the_suite_and_requires_explicit_completion() {
        let backend = fake();
        let mut wizard = controller(&backend);
        choose_sponsorblock(&mut wizard);
        wizard.dispatch(Command::ConfirmSponsorBlock);
        assert_eq!(wizard.snapshot().stage, Stage::SponsorBlock);
        assert!(wizard.snapshot().error.is_some());
        wizard.dispatch(Command::Next);
        assert_eq!(wizard.snapshot().stage, Stage::SponsorBlock);
        wizard.dispatch(Command::OpenSponsorBlock);
        assert_eq!(backend.0.borrow().opened, ["sponsorblock"]);
        assert_eq!(wizard.snapshot().sponsorblock, SponsorBlockState::Waiting);
        assert_eq!(wizard.dispatch(Command::Finish), Outcome::None);
        let mut resumed = controller(&backend);
        assert_eq!(resumed.snapshot().stage, Stage::SponsorBlock);
        assert_eq!(resumed.snapshot().sponsorblock, SponsorBlockState::Waiting);
        resumed.dispatch(Command::CheckSponsorBlock);
        assert_eq!(resumed.snapshot().sponsorblock, SponsorBlockState::Unknown);
        resumed.dispatch(Command::ConfirmSponsorBlock);
        assert_eq!(resumed.snapshot().stage, Stage::SponsorBlock);
        assert_eq!(
            resumed.snapshot().sponsorblock,
            SponsorBlockState::Confirmed
        );
        resumed.dispatch(Command::Next);
        assert_eq!(resumed.snapshot().stage, Stage::Ready);
        assert_eq!(resumed.dispatch(Command::Finish), Outcome::Finished);
        assert_eq!(backend.0.borrow().created, 1);
    }

    #[test]
    fn sponsorblock_detection_preserves_its_settings_step_and_is_not_browser_guessing() {
        let backend = fake();
        backend.0.borrow_mut().sponsorblock_detection = Detection::Active;
        let mut wizard = controller(&backend);
        choose_sponsorblock(&mut wizard);
        assert_eq!(wizard.snapshot().sponsorblock, SponsorBlockState::Detected);
        assert_eq!(wizard.snapshot().stage, Stage::SponsorBlock);
        wizard.dispatch(Command::OpenSponsorBlock);
        assert!(backend.0.borrow().opened.is_empty());
        assert_eq!(wizard.snapshot().stage, Stage::SponsorBlock);
        wizard.dispatch(Command::Next);
        assert_eq!(wizard.snapshot().stage, Stage::Ready);
        wizard.dispatch(Command::Back);
        backend.0.borrow_mut().sponsorblock_detection = Detection::Missing;
        wizard.dispatch(Command::CheckSponsorBlock);
        assert_eq!(wizard.snapshot().sponsorblock, SponsorBlockState::Unknown);
        assert_eq!(wizard.snapshot().stage, Stage::SponsorBlock);
        assert!(wizard.snapshot().error.is_some());
        let catalog = backend.catalog();
        let chromium = backend
            .selection_for(&catalog[1], &catalog[1].profiles[0])
            .unwrap();
        backend.0.borrow_mut().sponsorblock_detection = Detection::Active;
        assert_eq!(backend.detect_sponsorblock(&chromium), Detection::Unknown);
    }

    #[test]
    fn sponsorblock_failure_cannot_claim_installation_or_launch_before_journalling() {
        let backend = fake();
        let mut wizard = controller(&backend);
        choose_sponsorblock(&mut wizard);
        backend.0.borrow_mut().fail_progress = true;
        wizard.dispatch(Command::OpenSponsorBlock);
        assert_eq!(
            wizard.snapshot().sponsorblock,
            SponsorBlockState::NotStarted
        );
        assert!(backend.0.borrow().opened.is_empty());
        backend.0.borrow_mut().fail_progress = false;
        backend.0.borrow_mut().fail_open = true;
        wizard.dispatch(Command::OpenSponsorBlock);
        assert_eq!(wizard.snapshot().stage, Stage::SponsorBlock);
        assert_eq!(
            wizard.snapshot().sponsorblock,
            SponsorBlockState::NotStarted
        );
        assert!(wizard.snapshot().error.is_some());
        assert!(backend.0.borrow().opened.is_empty());
    }

    #[test]
    fn sponsorblock_back_navigation_retains_the_choice_but_committed_selection_changes_reset_it() {
        let backend = fake();
        let mut wizard = controller(&backend);
        choose_sponsorblock(&mut wizard);
        wizard.dispatch(Command::SkipSponsorBlock);
        wizard.dispatch(Command::Back);
        assert_eq!(wizard.snapshot().stage, Stage::SponsorBlock);
        wizard.dispatch(Command::Back);
        assert_eq!(wizard.snapshot().stage, Stage::Tampermonkey);
        wizard.dispatch(Command::SkipTampermonkey);
        assert_eq!(wizard.snapshot().sponsorblock, SponsorBlockState::Skipped);
        for _ in 0..3 {
            wizard.dispatch(Command::Back);
        }
        assert_eq!(wizard.snapshot().stage, Stage::Browser);
        wizard.dispatch(Command::SelectBrowser { id: "b1".into() });
        wizard.dispatch(Command::SelectBrowser { id: "b0".into() });
        wizard.dispatch(Command::Next);
        wizard.dispatch(Command::Next);
        wizard.dispatch(Command::SkipTampermonkey);
        assert_eq!(wizard.snapshot().sponsorblock, SponsorBlockState::Skipped);
        for _ in 0..3 {
            wizard.dispatch(Command::Back);
        }
        wizard.dispatch(Command::SelectBrowser { id: "b1".into() });
        wizard.dispatch(Command::Next);
        assert_eq!(
            wizard.snapshot().sponsorblock,
            SponsorBlockState::NotStarted
        );
        wizard.dispatch(Command::Restart);
        assert_eq!(
            wizard.snapshot().sponsorblock,
            SponsorBlockState::NotStarted
        );
        assert_eq!(wizard.snapshot().stage, Stage::Browser);
        assert_eq!(backend.0.borrow().created, 1);
    }

    #[test]
    fn changing_profile_resets_sponsorblock_but_retry_does_not_reopen_its_store() {
        let backend = fake();
        let mut wizard = controller(&backend);
        choose_sponsorblock(&mut wizard);
        wizard.dispatch(Command::OpenSponsorBlock);
        wizard.dispatch(Command::Retry);
        assert_eq!(backend.0.borrow().opened, ["sponsorblock"]);
        assert_eq!(wizard.snapshot().sponsorblock, SponsorBlockState::Waiting);
        for _ in 0..2 {
            wizard.dispatch(Command::Back);
        }
        assert_eq!(wizard.snapshot().stage, Stage::Profile);
        wizard.dispatch(Command::SelectProfileMode {
            mode: ProfileMode::Existing,
        });
        wizard.dispatch(Command::SelectProfile { id: "p0".into() });
        wizard.dispatch(Command::Next);
        assert_eq!(
            wizard.snapshot().sponsorblock,
            SponsorBlockState::NotStarted
        );
        assert_eq!(backend.0.borrow().created, 1);
    }

    #[test]
    fn template_copy_uses_the_fake_backend_and_never_claims_installation_or_persists_feedback() {
        let backend = fake();
        let mut wizard = controller(&backend);
        wizard.dispatch(Command::CopySponsorBlockSettings);
        assert_eq!(backend.0.borrow().copied, 0);
        choose_sponsorblock(&mut wizard);
        let saved = backend.0.borrow().record.clone();
        wizard.dispatch(Command::CopySponsorBlockSettings);
        assert!(wizard.snapshot().sponsorblock_template_available);
        assert!(wizard.snapshot().sponsorblock_template_copied);
        assert_eq!(
            wizard.snapshot().sponsorblock,
            SponsorBlockState::NotStarted
        );
        assert_eq!(wizard.snapshot().stage, Stage::SponsorBlock);
        assert_eq!(backend.0.borrow().copied, 1);
        assert_eq!(backend.0.borrow().record, saved);
        assert!(backend.0.borrow().opened.is_empty());
        backend.0.borrow_mut().fail_copy = true;
        wizard.dispatch(Command::CopySponsorBlockSettings);
        assert!(!wizard.snapshot().sponsorblock_template_copied);
        assert!(
            wizard
                .snapshot()
                .error
                .as_deref()
                .unwrap()
                .contains("clipboard")
        );
        assert_eq!(backend.0.borrow().copied, 1);
        let resumed = controller(&backend);
        assert!(!resumed.snapshot().sponsorblock_template_copied);
        assert_eq!(
            resumed.snapshot().sponsorblock,
            SponsorBlockState::NotStarted
        );
    }

    #[test]
    fn sponsorblock_step_detects_an_external_selection_change_on_resume() {
        let backend = fake();
        let mut wizard = controller(&backend);
        choose_sponsorblock(&mut wizard);
        backend.0.borrow_mut().saved = None;
        let mut resumed = controller(&backend);
        assert_eq!(resumed.snapshot().stage, Stage::Recovery);
        resumed.dispatch(Command::CopySponsorBlockSettings);
        assert_eq!(backend.0.borrow().copied, 0);
        assert!(backend.0.borrow().opened.is_empty());
    }

    #[test]
    fn recommended_settings_copy_is_distinct_ephemeral_and_never_changes_installation_or_profiles()
    {
        let backend = fake();
        let mut wizard = controller(&backend);
        wizard.dispatch(Command::CopySponsorBlockRecommendedSettings);
        assert_eq!(backend.0.borrow().recommended_copied, 0);
        choose_sponsorblock(&mut wizard);
        let journal = backend.0.borrow().record.clone();
        let selection = backend.0.borrow().saved.clone();
        wizard.dispatch(Command::CopySponsorBlockRecommendedSettings);
        assert!(wizard.snapshot().sponsorblock_recommended_settings_copied);
        assert!(!wizard.snapshot().sponsorblock_template_copied);
        assert_eq!(backend.0.borrow().recommended_copied, 1);
        assert_eq!(backend.0.borrow().copied, 0);
        assert_eq!(wizard.snapshot().stage, Stage::SponsorBlock);
        assert_eq!(
            wizard.snapshot().sponsorblock,
            SponsorBlockState::NotStarted
        );
        wizard.dispatch(Command::Ready);
        assert!(wizard.snapshot().sponsorblock_recommended_settings_copied);
        wizard.dispatch(Command::CopySponsorBlockSettings);
        assert!(!wizard.snapshot().sponsorblock_recommended_settings_copied);
        assert!(wizard.snapshot().sponsorblock_template_copied);
        wizard.dispatch(Command::CopySponsorBlockRecommendedSettings);
        assert!(wizard.snapshot().sponsorblock_recommended_settings_copied);
        assert!(!wizard.snapshot().sponsorblock_template_copied);
        assert_eq!(backend.0.borrow().recommended_copied, 2);
        assert_eq!(backend.0.borrow().copied, 1);
        backend.0.borrow_mut().fail_copy = true;
        wizard.dispatch(Command::CopySponsorBlockRecommendedSettings);
        assert!(!wizard.snapshot().sponsorblock_recommended_settings_copied);
        assert!(!wizard.snapshot().sponsorblock_template_copied);
        assert!(
            wizard
                .snapshot()
                .error
                .as_deref()
                .unwrap()
                .contains("clipboard")
        );
        assert_eq!(backend.0.borrow().recommended_copied, 2);
        assert_eq!(backend.0.borrow().record, journal);
        assert_eq!(backend.0.borrow().saved, selection);
        assert_eq!(backend.0.borrow().created, 1);
        assert!(backend.0.borrow().opened.is_empty());
        let resumed = controller(&backend);
        assert!(!resumed.snapshot().sponsorblock_recommended_settings_copied);
        assert!(!resumed.snapshot().sponsorblock_template_copied);
    }

    #[test]
    fn sponsorblock_open_check_and_copy_revalidate_current_selection_before_effects() {
        for corrupt in [false, true] {
            let backend = fake();
            let mut wizard = controller(&backend);
            choose_sponsorblock(&mut wizard);
            let journal = backend.0.borrow().record.clone();
            if corrupt {
                backend.0.borrow_mut().corrupt_selection = true;
            } else {
                backend.0.borrow_mut().saved = None;
            }
            for command in [
                Command::OpenSponsorBlock,
                Command::CheckSponsorBlock,
                Command::CopySponsorBlockSettings,
                Command::CopySponsorBlockRecommendedSettings,
            ] {
                wizard.dispatch(command);
                assert_eq!(wizard.snapshot().stage, Stage::SponsorBlock);
                assert_eq!(
                    wizard.snapshot().sponsorblock,
                    SponsorBlockState::NotStarted
                );
                assert!(wizard.snapshot().error.is_some());
                assert!(!wizard.snapshot().sponsorblock_template_copied);
                assert!(!wizard.snapshot().sponsorblock_recommended_settings_copied);
            }
            assert_eq!(backend.0.borrow().record, journal);
            assert_eq!(backend.0.borrow().copied, 0);
            assert_eq!(backend.0.borrow().recommended_copied, 0);
            assert!(backend.0.borrow().opened.is_empty());
        }
    }

    #[test]
    fn forged_out_of_order_duplicate_and_oversized_commands_are_rejected() {
        for bytes in [
            br#"{"type":"finish","url":"https://example.org"}"#.as_slice(),
            br#"{"type":"next","type":"finish"}"#.as_slice(),
            br#"{"type":"selectBrowser","id":"b0","path":"C:\\other.exe"}"#.as_slice(),
            br#"{"type":"selectProfileMode","mode":"automatic"}"#.as_slice(),
            br#"{"type":"ready","extra":{"a":1,"a":2}}"#.as_slice(),
            br#"{"type":"run","args":[]}"#.as_slice(),
            br#"{"type":"openSponsorBlock","url":"https://example.org"}"#.as_slice(),
            br#"{"type":"copySponsorBlockSettings","settings":{"userID":"private"}}"#.as_slice(),
            br#"{"type":"copySponsorBlockRecommendedSettings","settings":{"userID":"private"}}"#
                .as_slice(),
        ] {
            assert!(Command::parse(bytes).is_err(), "{bytes:?}");
        }
        assert!(Command::parse(&vec![b' '; MAX_COMMAND + 1]).is_err());
        assert!(Command::parse(br#"{"type":"next"}"#).is_ok());
        assert!(Command::parse(br#"{"type":"copySponsorBlockRecommendedSettings"}"#).is_ok());
        let backend = fake();
        let mut wizard = controller(&backend);
        for command in [
            Command::Finish,
            Command::OpenSuite,
            Command::ConfirmSuite,
            Command::OpenSponsorBlock,
            Command::CheckSponsorBlock,
            Command::ConfirmSponsorBlock,
            Command::SkipSponsorBlock,
            Command::CopySponsorBlockSettings,
            Command::CopySponsorBlockRecommendedSettings,
            Command::SkipAddons,
            Command::SelectProfile { id: "p0".into() },
        ] {
            assert_eq!(wizard.dispatch(command), Outcome::None);
            assert_eq!(wizard.snapshot().stage, Stage::Browser);
        }
        for bad in ["b-1", "b9999", "b00", "b١", "p0", "b0\0", "b0;cmd"] {
            assert!(choice_index(bad, 'b', 5).is_none());
        }
        assert!(backend.0.borrow().record.is_none());
    }

    #[test]
    fn gecko_detection_requires_known_id_enabled_extension_and_unambiguous_metadata() {
        let active =
            br#"{"addons":[{"id":"firefox@tampermonkey.net","type":"extension","active":true}]}"#;
        assert_eq!(
            detect_gecko_extension(active, "firefox@tampermonkey.net"),
            Detection::Active
        );
        for value in [
            r#"{"addons":[{"id":"firefox@tampermonkey.net","type":"extension","active":false}]}"#,
            r#"{"addons":[{"id":"firefox@tampermonkey.net","type":"extension","active":true,"userDisabled":true}]}"#,
            r#"{"addons":[{"id":"firefox@tampermonkey.net","type":"extension","active":true,"appDisabled":true}]}"#,
            r#"{"addons":[{"id":"firefox@tampermonkey.net","type":"theme","active":true}]}"#,
            r#"{"addons":[{"id":"lookalike","type":"extension","active":true,"name":"Tampermonkey"}]}"#,
        ] {
            assert_eq!(
                detect_gecko_extension(value.as_bytes(), "firefox@tampermonkey.net"),
                Detection::Missing
            );
        }
        for value in [
            r#"{"addons":[],"addons":[]}"#,
            r#"{"addons":[{"id":"firefox@tampermonkey.net"},{"id":"firefox@tampermonkey.net"}]}"#,
            r#"{"addons":{}}"#,
            "garbage",
        ] {
            assert_eq!(
                detect_gecko_extension(value.as_bytes(), "firefox@tampermonkey.net"),
                Detection::Unknown
            );
        }
    }

    #[test]
    fn sponsorblock_metadata_detection_requires_its_exact_id_and_enabled_unambiguous_state() {
        const ID: &str = "sponsorBlocker@ajay.app";
        let active =
            br#"{"addons":[{"id":"sponsorBlocker@ajay.app","type":"extension","active":true}]}"#;
        assert_eq!(detect_gecko_extension(active, ID), Detection::Active);
        assert_eq!(
            detect_gecko_extension(active, "firefox@tampermonkey.net"),
            Detection::Missing
        );
        for value in [
            r#"{"addons":[{"id":"SponsorBlocker@ajay.app","type":"extension","active":true}]}"#,
            r#"{"addons":[{"id":"lookalike","name":"SponsorBlock","type":"extension","active":true}]}"#,
            r#"{"addons":[{"id":"sponsorBlocker@ajay.app","type":"extension","active":false}]}"#,
            r#"{"addons":[{"id":"sponsorBlocker@ajay.app","type":"extension","active":true,"userDisabled":true}]}"#,
            r#"{"addons":[{"id":"sponsorBlocker@ajay.app","type":"extension","active":true,"appDisabled":true}]}"#,
            r#"{"addons":[{"id":"sponsorBlocker@ajay.app","type":"theme","active":true}]}"#,
        ] {
            assert_eq!(
                detect_gecko_extension(value.as_bytes(), ID),
                Detection::Missing
            );
        }
        for value in [
            r#"{"addons":[{"id":"sponsorBlocker@ajay.app","type":"extension","active":true,"userDisabled":"false"}]}"#,
            r#"{"addons":[{"id":"sponsorBlocker@ajay.app"},{"id":"sponsorBlocker@ajay.app"}]}"#,
            r#"{"addons":[],"addons":[]}"#,
            r#"{"addons":null}"#,
        ] {
            assert_eq!(
                detect_gecko_extension(value.as_bytes(), ID),
                Detection::Unknown
            );
        }
        let oversized = vec![b' '; 4 * 1024 * 1024 + 1];
        assert_eq!(detect_gecko_extension(&oversized, ID), Detection::Unknown);
        let many =
            serde_json::to_vec(&serde_json::json!({"addons":vec![serde_json::json!({});513]}))
                .unwrap();
        assert_eq!(detect_gecko_extension(&many, ID), Detection::Unknown);
    }

    #[test]
    fn legacy_progress_keeps_completed_setup_complete_and_adds_the_optional_step_to_incomplete_ready()
     {
        let backend = fake();
        let mut wizard = controller(&backend);
        choose_sponsorblock(&mut wizard);
        wizard.dispatch(Command::SkipSponsorBlock);
        let roots = backend.0.borrow().roots.clone();
        let mut legacy = serde_json::to_value(&wizard.progress).unwrap();
        legacy.as_object_mut().unwrap().remove("sponsorblock");
        let resumed = parse_progress(&serde_json::to_vec(&legacy).unwrap(), &roots).unwrap();
        assert_eq!(resumed.stage, Stage::SponsorBlock);
        assert_eq!(resumed.sponsorblock, SponsorBlockState::NotStarted);
        assert!(!resumed.completed);
        legacy["completed"] = true.into();
        let completed = parse_progress(&serde_json::to_vec(&legacy).unwrap(), &roots).unwrap();
        assert_eq!(completed.stage, Stage::Ready);
        assert_eq!(completed.sponsorblock, SponsorBlockState::Skipped);
        assert!(completed.completed);
        let mut initial = serde_json::to_value(Progress::initial()).unwrap();
        initial["stage"] = "welcome".into();
        initial.as_object_mut().unwrap().remove("sponsorblock");
        assert_eq!(
            parse_progress(&serde_json::to_vec(&initial).unwrap(), &roots).unwrap(),
            Progress::initial()
        );
    }

    #[test]
    fn new_progress_cannot_disguise_invalid_sponsorblock_state_as_legacy() {
        let backend = fake();
        let mut wizard = controller(&backend);
        choose_sponsorblock(&mut wizard);
        let roots = backend.0.borrow().roots.clone();
        let mut value = serde_json::to_value(&wizard.progress).unwrap();
        value["stage"] = "ready".into();
        for completed in [false, true] {
            value["completed"] = completed.into();
            assert!(parse_progress(&serde_json::to_vec(&value).unwrap(), &roots).is_err());
        }
        value["stage"] = "sponsorblock".into();
        value["completed"] = false.into();
        value.as_object_mut().unwrap().remove("sponsorblock");
        assert!(parse_progress(&serde_json::to_vec(&value).unwrap(), &roots).is_err());
        value["sponsorblock"] = "automatic".into();
        assert!(parse_progress(&serde_json::to_vec(&value).unwrap(), &roots).is_err());
        value["sponsorblock"] = "notStarted".into();
        let valid = serde_json::to_string(&value).unwrap();
        let duplicate = valid.replace(
            "\"sponsorblock\":\"notStarted\"",
            "\"sponsorblock\":\"notStarted\",\"sponsorblock\":\"skipped\"",
        );
        assert!(parse_progress(duplicate.as_bytes(), &roots).is_err());
        value["sponsorBlock"] = "skipped".into();
        assert!(parse_progress(&serde_json::to_vec(&value).unwrap(), &roots).is_err());
    }

    #[test]
    fn progress_is_bounded_strict_and_cannot_contain_absolute_or_escaped_paths() {
        let backend = fake();
        let roots = backend.0.borrow().roots.clone();
        let initial = serde_json::to_vec(&Progress::initial()).unwrap();
        assert_eq!(
            parse_progress(&initial, &roots).unwrap(),
            Progress::initial()
        );
        for bytes in [
            String::from_utf8(initial.clone()).unwrap().replace(
                "\"schemaVersion\":1",
                "\"schemaVersion\":1,\"schemaVersion\":1",
            ),
            String::from_utf8(initial.clone())
                .unwrap()
                .replace("\"schemaVersion\":1", "\"schemaVersion\":2"),
            String::from_utf8(initial.clone()).unwrap().replace(
                "\"schemaVersion\":1",
                "\"schemaVersion\":1,\"unexpected\":true",
            ),
            " ".repeat(MAX_RECORD + 1),
        ] {
            assert!(parse_progress(bytes.as_bytes(), &roots).is_err());
        }
        let mut record = Progress::initial();
        record.browser = Some(BrowserReference {
            kind: BrowserKind::Firefox,
            executable: r"C:\Private\firefox.exe".into(),
        });
        assert!(parse_progress(&serde_json::to_vec(&record).unwrap(), &roots).is_err());
        record.browser.as_mut().unwrap().executable = r"%LOCALAPPDATA%\..\Outside.exe".into();
        assert!(parse_progress(&serde_json::to_vec(&record).unwrap(), &roots).is_err());
        record.browser = None;
        record.completed = true;
        assert!(parse_progress(&serde_json::to_vec(&record).unwrap(), &roots).is_err());
    }

    #[test]
    fn progress_round_trip_is_atomic_and_malformed_old_record_is_preserved() {
        let fixture = crate::test_support::FixtureDirectory::new();
        let roots = KnownRoots(vec![("%LOCALAPPDATA%", fixture.0.clone())]);
        let path = fixture.0.join(RECORD_NAME);
        assert!(load_progress(&path, &roots).unwrap().is_none());
        assert!(!path.exists());
        let first = Progress::initial();
        write_progress(&first, &path, &roots).unwrap();
        let mut second = first.clone();
        second.profile_mode = Some(ProfileMode::Existing);
        write_progress(&second, &path, &roots).unwrap();
        assert_eq!(load_progress(&path, &roots).unwrap(), Some(second));
        let backup = fixture.0.join("onboarding.json.previous");
        assert_eq!(load_progress(&backup, &roots).unwrap(), Some(first.clone()));
        fs::write(&path, b"malformed old record").unwrap();
        assert!(write_progress(&first, &path, &roots).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"malformed old record");
        assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 2);
        fs::remove_file(path).unwrap();
        fs::remove_file(backup).unwrap();
    }

    #[test]
    fn linking_updates_only_the_default_and_does_not_transfer_install_proof() {
        let (_fixture, roots, zen, firefox) = migration_fixture();
        let old_registry = crate::profile_registry::load(&roots).unwrap().unwrap();
        let path = progress_path(&roots).unwrap();
        let mut old_journal = Progress::existing_selection(&zen);
        old_journal.tampermonkey = TampermonkeyState::Confirmed;
        old_journal.suite = SuiteState::Confirmed;
        old_journal.sponsorblock = SponsorBlockState::Detected;
        write_progress(&old_journal, &path, &roots).unwrap();
        commit_selection(&firefox, &roots, true).unwrap();
        let linked = crate::profile_registry::load(&roots).unwrap().unwrap();
        assert_eq!(linked.entries.len(), 2);
        assert_eq!(linked.entries[0], old_registry.entries[0]);
        assert_eq!(linked.default_entry().unwrap().selection, firefox);
        assert_eq!(
            load_progress(&path, &roots).unwrap().unwrap(),
            Progress::existing_selection(&firefox)
        );
        commit_selection(&firefox, &roots, true).unwrap();
        assert_eq!(
            crate::profile_registry::load(&roots).unwrap().unwrap(),
            linked
        );
        assert_eq!(
            load_progress(&path.with_file_name("onboarding.json.previous"), &roots).unwrap(),
            Some(old_journal)
        );
        remove_migration_files(&roots);
    }

    fn migration_fixture() -> (
        crate::test_support::FixtureDirectory,
        KnownRoots,
        BrowserSelection,
        BrowserSelection,
    ) {
        let fixture = crate::test_support::FixtureDirectory::new();
        let roots = KnownRoots(vec![("%LOCALAPPDATA%", fixture.0.clone())]);
        let zen = BrowserSelection {
            schema_version: 1,
            browser_kind: BrowserKind::Zen,
            executable_path: r"%LOCALAPPDATA%\zen.exe".into(),
            profile_directory: r"%LOCALAPPDATA%\zen".into(),
            web_app_id: None,
        };
        let firefox = BrowserSelection {
            schema_version: 1,
            browser_kind: BrowserKind::Firefox,
            executable_path: r"%LOCALAPPDATA%\firefox.exe".into(),
            profile_directory: r"%LOCALAPPDATA%\firefox".into(),
            web_app_id: Some("01234567-89ab-cdef-0123-456789abcdef".into()),
        };
        crate::profile_registry::upsert(&zen, Some("Existing profile"), None, true, &roots)
            .unwrap();
        (fixture, roots, zen, firefox)
    }

    fn remove_migration_files(roots: &KnownRoots) {
        let root = roots.prototype_directory().unwrap();
        for name in [
            "onboarding.json",
            "onboarding.json.previous",
            "profile-registry.json",
            "profile-registry.json.previous",
        ] {
            let _ = fs::remove_file(root.join(name));
        }
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn interrupted_setup_blocks_import_and_advanced_save_keeps_progress() {
        let (_fixture, roots, zen, firefox) = migration_fixture();
        let path = progress_path(&roots).unwrap();
        write_progress(&Progress::initial(), &path, &roots).unwrap();
        let journal = fs::read(&path).unwrap();
        assert_eq!(
            commit_selection(&firefox, &roots, true),
            Err(RouterError::InvalidSelection)
        );
        assert_eq!(store::load(&roots).unwrap(), Some(zen));
        commit_selection(&firefox, &roots, false).unwrap();
        assert_eq!(store::load(&roots).unwrap(), Some(firefox));
        assert_eq!(fs::read(&path).unwrap(), journal);
        remove_migration_files(&roots);
    }

    #[test]
    fn registry_failure_rolls_back_the_previous_journal_or_removes_the_new_one() {
        let (_fixture, roots, zen, firefox) = migration_fixture();
        let path = progress_path(&roots).unwrap();
        let backup = path.with_file_name("profile-registry.json.previous");
        fs::write(&backup, b"invalid backup").unwrap();
        assert!(commit_selection(&firefox, &roots, true).is_err());
        assert!(!path.exists());
        let journal = Progress::existing_selection(&zen);
        write_progress(&journal, &path, &roots).unwrap();
        assert!(commit_selection(&firefox, &roots, true).is_err());
        assert_eq!(store::load(&roots).unwrap(), Some(zen));
        assert_eq!(load_progress(&path, &roots).unwrap(), Some(journal));
        assert_eq!(fs::read(&backup).unwrap(), b"invalid backup");
        remove_migration_files(&roots);
    }

    #[test]
    fn manager_commands_are_strict_bounded_and_do_not_accept_paths_or_hidden_names() {
        let id = format!("{:032x}", 1);
        for kind in [
            "openManagedProfile",
            "defaultManagedProfile",
            "createManagedProfileShortcuts",
        ] {
            assert!(
                Command::parse(format!(r#"{{"type":"{kind}","id":"{id}"}}"#).as_bytes()).is_ok()
            );
            assert!(
                Command::parse(
                    format!(r#"{{"type":"{kind}","id":"{id}","path":"C:\\Private"}}"#).as_bytes()
                )
                .is_err()
            );
        }
        for name in ["YouTube Firefox", "A name with spaces", "Café"] {
            assert!(
                Command::parse(
                    &serde_json::to_vec(
                        &serde_json::json!({"type":"renameManagedProfile","id":id,"name":name})
                    )
                    .unwrap()
                )
                .is_ok()
            );
        }
        for name in [
            "",
            " leading",
            "trailing ",
            "a/b",
            "a\\b",
            "a:b",
            "a\u{202e}b",
            "a\nb",
        ] {
            assert!(
                Command::parse(
                    &serde_json::to_vec(
                        &serde_json::json!({"type":"renameManagedProfile","id":id,"name":name})
                    )
                    .unwrap()
                )
                .is_err()
            );
        }
        let ids: Vec<_> = (0..64).map(|index| format!("{index:032x}")).collect();
        assert!(
            Command::parse(
                &serde_json::to_vec(&serde_json::json!({"type":"removeManagedProfiles","ids":ids}))
                    .unwrap()
            )
            .is_ok()
        );
        for ids in [
            Vec::<String>::new(),
            vec![id.clone(), id.clone()],
            vec!["../private".into()],
            (0..65).map(|index| format!("{index:032x}")).collect(),
        ] {
            assert!(
                Command::parse(
                    &serde_json::to_vec(
                        &serde_json::json!({"type":"deleteManagedProfiles","ids":ids})
                    )
                    .unwrap()
                )
                .is_err()
            );
        }
        assert!(Command::parse(br#"{"type":"setStartup","enabled":true}"#).is_ok());
        assert!(Command::parse(br#"{"type":"setStartup","enabled":"true"}"#).is_err());
        assert!(
            Command::parse(br#"{"type":"manageProfiles","url":"https://example.invalid"}"#)
                .is_err()
        );
        assert!(Command::parse(&vec![b' '; MAX_COMMAND + 1]).is_err());
    }

    #[test]
    fn manager_is_ephemeral_and_back_keeps_the_wizard_journal() {
        let backend = fake();
        let mut wizard = controller(&backend);
        choose_fresh(&mut wizard);
        let before = backend.0.borrow().record.clone();
        wizard.show_profiles();
        assert_eq!(wizard.snapshot().stage, Stage::Profiles);
        assert_eq!(wizard.snapshot().managed_profiles.len(), 2);
        assert_eq!(backend.0.borrow().record, before);
        wizard.dispatch(Command::RenameManagedProfile {
            id: format!("{:032x}", 1),
            name: "My YouTube".into(),
        });
        assert_eq!(wizard.snapshot().managed_profiles[0].name, "My YouTube");
        wizard.dispatch(Command::DefaultManagedProfile {
            id: format!("{:032x}", 2),
        });
        assert!(wizard.snapshot().managed_profiles[1].is_default);
        wizard.dispatch(Command::SetStartup { enabled: true });
        assert_eq!(
            wizard.snapshot().startup_state,
            crate::shell_integration::ShortcutState::Owned
        );
        wizard.dispatch(Command::CreateManagedProfileShortcuts {
            id: format!("{:032x}", 1),
        });
        wizard.dispatch(Command::OpenManagedProfile {
            id: format!("{:032x}", 1),
        });
        assert_eq!(backend.0.borrow().record, before);
        wizard.dispatch(Command::Back);
        assert_eq!(wizard.snapshot().stage, Stage::Tampermonkey);
        assert_eq!(backend.0.borrow().record, before);
        assert_eq!(backend.0.borrow().created, 1);
        assert!(backend.0.borrow().opened.is_empty());
        let mut invalid = Progress::initial();
        invalid.stage = Stage::Profiles;
        assert!(
            parse_progress(
                &serde_json::to_vec(&invalid).unwrap(),
                &backend.0.borrow().roots
            )
            .is_err()
        );
    }

    #[test]
    fn manager_actions_are_guarded_and_new_setup_preserves_registry_profiles() {
        let backend = fake();
        let mut wizard = controller(&backend);
        wizard.dispatch(Command::RemoveManagedProfiles {
            ids: vec![format!("{:032x}", 1)],
        });
        assert!(backend.0.borrow().manager_actions.is_empty());
        wizard.show_profiles();
        wizard.dispatch(Command::Next);
        assert_eq!(wizard.snapshot().stage, Stage::Profiles);
        assert!(wizard.snapshot().manager_error.is_some());
        wizard.dispatch(Command::DeleteManagedProfiles {
            ids: vec![format!("{:032x}", 2)],
        });
        assert_eq!(wizard.snapshot().managed_profiles.len(), 2);
        assert!(wizard.snapshot().manager_error.is_some());
        wizard.dispatch(Command::RemoveManagedProfiles {
            ids: vec![format!("{:032x}", 2)],
        });
        assert_eq!(wizard.snapshot().managed_profiles.len(), 1);
        wizard.dispatch(Command::NewManagedProfile);
        assert_eq!(wizard.snapshot().stage, Stage::Browser);
        assert_eq!(backend.0.borrow().managed.len(), 1);
        assert_eq!(backend.0.borrow().created, 0);
        wizard.show_profiles();
        wizard.dispatch(Command::RestartSetup);
        assert_eq!(wizard.snapshot().stage, Stage::Browser);
        assert_eq!(backend.0.borrow().managed.len(), 1);
        assert!(backend.0.borrow().opened.is_empty());
    }

    #[test]
    fn malformed_storage_blocks_manager_and_manager_failures_are_not_claimed_successful() {
        let backend = fake();
        backend.0.borrow_mut().corrupt_progress = true;
        let mut wizard = controller(&backend);
        wizard.show_profiles();
        assert_eq!(wizard.snapshot().stage, Stage::Recovery);
        assert!(backend.0.borrow().manager_actions.is_empty());
        backend.0.borrow_mut().corrupt_progress = false;
        let mut wizard = controller(&backend);
        backend.0.borrow_mut().fail_manager = true;
        wizard.show_profiles();
        assert!(wizard.snapshot().managed_profiles.is_empty());
        assert!(wizard.snapshot().manager_error.is_some());
        backend.0.borrow_mut().fail_manager = false;
        wizard.dispatch(Command::Retry);
        assert_eq!(wizard.snapshot().managed_profiles.len(), 2);
    }

    #[test]
    fn explicit_default_switch_reconciles_only_completed_setup_without_reusing_install_proof() {
        let backend = fake();
        let mut wizard = controller(&backend);
        choose_sponsorblock(&mut wizard);
        wizard.dispatch(Command::SkipSponsorBlock);
        assert_eq!(wizard.dispatch(Command::Finish), Outcome::Finished);
        wizard.show_profiles();
        wizard.dispatch(Command::DefaultManagedProfile {
            id: format!("{:032x}", 2),
        });
        let snapshot = wizard.snapshot();
        assert!(snapshot.completed);
        assert_eq!(snapshot.tampermonkey, TampermonkeyState::Skipped);
        assert_eq!(snapshot.suite, SuiteState::Skipped);
        assert_eq!(snapshot.sponsorblock, SponsorBlockState::Skipped);
        assert_eq!(
            backend.0.borrow().record.as_ref().unwrap().selection,
            backend.0.borrow().saved
        );
        wizard.dispatch(Command::Back);
        assert_eq!(wizard.snapshot().stage, Stage::Ready);
        assert_eq!(wizard.snapshot().browser_name.as_deref(), Some("Chrome"));
        let resumed = controller(&backend);
        assert_eq!(resumed.snapshot().stage, Stage::Ready);
        assert!(resumed.snapshot().completed);
        assert!(resumed.snapshot().error.is_none());

        let backend = fake();
        let mut wizard = controller(&backend);
        choose_fresh(&mut wizard);
        let before = backend.0.borrow().record.clone();
        wizard.show_profiles();
        wizard.dispatch(Command::DefaultManagedProfile {
            id: format!("{:032x}", 2),
        });
        assert_eq!(
            backend.0.borrow().record,
            before,
            "interrupted journal must not be rewritten"
        );
        assert!(!wizard.snapshot().completed);
    }

    #[test]
    fn completed_default_journal_failure_is_reported_and_refresh_retries_only_that_explicit_change()
    {
        let backend = fake();
        let mut wizard = controller(&backend);
        choose_sponsorblock(&mut wizard);
        wizard.dispatch(Command::SkipSponsorBlock);
        wizard.dispatch(Command::Finish);
        let before = backend.0.borrow().record.clone();
        wizard.show_profiles();
        backend.0.borrow_mut().fail_progress = true;
        wizard.dispatch(Command::DefaultManagedProfile {
            id: format!("{:032x}", 2),
        });
        assert!(
            wizard
                .snapshot()
                .manager_error
                .as_deref()
                .unwrap()
                .contains("default profile changed")
        );
        assert_eq!(backend.0.borrow().record, before);
        backend.0.borrow_mut().fail_progress = false;
        wizard.dispatch(Command::Retry);
        assert!(wizard.snapshot().manager_error.is_none());
        assert_eq!(
            backend.0.borrow().record.as_ref().unwrap().selection,
            backend.0.borrow().saved
        );
        assert!(wizard.snapshot().completed);
    }
}
