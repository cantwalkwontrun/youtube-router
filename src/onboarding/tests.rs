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
    progress.tampermonkey = TampermonkeyState::Confirmed;
    progress.suite = SuiteState::Confirmed;
    progress.sponsorblock = SponsorBlockState::Confirmed;
    backend.0.borrow_mut().record = Some(progress);
    backend
        .create_blank(BrowserKind::Firefox, ProfileMode::Fresh)
        .unwrap(); // A crash happened here.
    let mut resumed = controller(&backend);
    assert!(!resumed.progress.creation_pending);
    assert!(resumed.progress.selection.is_some());
    assert_eq!(resumed.progress.tampermonkey, TampermonkeyState::NotStarted);
    assert_eq!(resumed.progress.suite, SuiteState::NotStarted);
    assert_eq!(resumed.progress.sponsorblock, SponsorBlockState::NotStarted);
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
fn recommended_settings_copy_is_distinct_ephemeral_and_never_changes_installation_or_profiles() {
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
        serde_json::to_vec(&serde_json::json!({"addons":vec![serde_json::json!({});513]})).unwrap();
    assert_eq!(detect_gecko_extension(&many, ID), Detection::Unknown);
}

#[test]
fn legacy_progress_keeps_completed_setup_complete_and_adds_the_optional_step_to_incomplete_ready() {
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
    crate::profile_registry::upsert(&zen, Some("Existing profile"), None, true, &roots).unwrap();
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
        assert!(Command::parse(format!(r#"{{"type":"{kind}","id":"{id}"}}"#).as_bytes()).is_ok());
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
                &serde_json::to_vec(&serde_json::json!({"type":"deleteManagedProfiles","ids":ids}))
                    .unwrap()
            )
            .is_err()
        );
    }
    assert!(Command::parse(br#"{"type":"setStartup","enabled":true}"#).is_ok());
    assert!(Command::parse(br#"{"type":"setStartup","enabled":"true"}"#).is_err());
    assert!(
        Command::parse(br#"{"type":"manageProfiles","url":"https://example.invalid"}"#).is_err()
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
fn completed_default_journal_failure_is_reported_and_refresh_retries_only_that_explicit_change() {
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
