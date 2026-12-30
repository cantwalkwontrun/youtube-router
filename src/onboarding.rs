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
    fn reset_addons(&mut self) {
        self.tampermonkey = TampermonkeyState::NotStarted;
        self.suite = SuiteState::NotStarted;
        self.sponsorblock = SponsorBlockState::NotStarted;
    }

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

mod backend;
use backend::*;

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
            record.reset_addons();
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
                    record.reset_addons();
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
            record.reset_addons();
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
            record.reset_addons();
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

mod storage;
use storage::*;

#[cfg(test)]
mod tests;
