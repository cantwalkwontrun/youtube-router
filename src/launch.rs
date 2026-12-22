use crate::{
    Result, RouterError,
    discovery::{self, identity_matches},
    model::*,
    native, native_app,
    paths::{self, KnownRoots},
    setup::SetupAction,
};
use std::{
    ffi::OsString,
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Command, Stdio},
};

#[derive(Debug, Clone)]
pub struct LaunchPlan {
    pub executable: PathBuf,
    pub arguments: Vec<OsString>,
}

pub fn selection_for(
    browser: &BrowserInstallation,
    profile: &BrowserProfile,
    roots: &KnownRoots,
) -> Result<BrowserSelection> {
    Ok(BrowserSelection {
        schema_version: 1,
        browser_kind: browser.kind,
        executable_path: roots.encode(&browser.executable)?,
        profile_directory: roots.encode(&profile.directory)?,
        web_app_id: None,
    })
}

pub fn validate_selection<'a>(
    selection: &BrowserSelection,
    catalog: &'a [BrowserInstallation],
    roots: &KnownRoots,
) -> Result<(&'a BrowserInstallation, &'a BrowserProfile)> {
    if selection.schema_version != 1 {
        return Err(RouterError::InvalidSelection);
    }
    if selection
        .web_app_id
        .as_ref()
        .is_some_and(|id| !selection.browser_kind.gecko() || !crate::extensions::uuid(id))
    {
        return Err(RouterError::NativeRegistrationInvalid);
    }
    let executable = roots.decode(&selection.executable_path)?;
    let directory = roots.decode(&selection.profile_directory)?;
    let matches: Vec<_> = catalog
        .iter()
        .filter(|browser| {
            browser.kind == selection.browser_kind && paths::equal(&browser.executable, &executable)
        })
        .collect();
    if matches.len() != 1 || !executable.is_file() {
        return Err(RouterError::BrowserUnavailable);
    }
    paths::no_redirected_ancestors(&executable)?;
    let identity =
        native::executable_identity(&executable).ok_or(RouterError::BrowserUnavailable)?;
    if !identity_matches(selection.browser_kind, &executable, &identity) {
        return Err(RouterError::BrowserUnavailable);
    }
    let browser = matches[0];
    let profiles: Vec<_> = browser
        .profiles
        .iter()
        .filter(|profile| paths::equal(&profile.directory, &directory))
        .collect();
    if profiles.len() != 1 || !directory.is_dir() {
        return Err(RouterError::ProfileUnavailable);
    }
    paths::no_redirected_ancestors(&directory)?;
    if browser.kind.opera() {
        crate::owned_profiles::owned_profile_root(browser.kind, profiles[0], roots)?;
    }
    if let Some(id) = &selection.web_app_id {
        native_app::validate(browser, profiles[0], id, roots)?;
    }
    Ok((browser, profiles[0]))
}

pub fn plan(browser: &BrowserInstallation, profile: &BrowserProfile) -> Result<LaunchPlan> {
    let arguments = if browser.kind.gecko() {
        vec![
            "-profile".into(),
            profile.directory.as_os_str().into(),
            "-new-window".into(),
            "https://www.youtube.com/".into(),
        ]
    } else {
        let name = profile
            .chromium_name
            .as_deref()
            .filter(|name| chromium_profile_name(name))
            .ok_or(RouterError::InvalidSelection)?;
        if !paths::equal(&profile.user_data.join(name), &profile.directory) {
            return Err(RouterError::InvalidSelection);
        }
        let mut args = vec![OsString::from(format!(
            "--user-data-dir={}",
            profile.user_data.display()
        ))];
        if browser.kind.opera() {
            if name != "Default" {
                return Err(RouterError::InvalidSelection);
            }
            args.push("--new-window".into());
            args.push("https://www.youtube.com/".into());
        } else {
            args.push(format!("--profile-directory={name}").into());
            args.push("--app=https://www.youtube.com/".into());
        }
        args
    };
    Ok(LaunchPlan {
        executable: browser.executable.clone(),
        arguments,
    })
}

pub fn launch(selection: &BrowserSelection, roots: &KnownRoots) -> Result<()> {
    launch_inner(selection, roots, None, false)
}

pub(crate) fn reopen(
    selection: &BrowserSelection,
    roots: &KnownRoots,
    video: Option<&(String, Option<u32>)>,
) -> Result<()> {
    launch_inner(selection, roots, video, true)
}

fn launch_inner(
    selection: &BrowserSelection,
    roots: &KnownRoots,
    video: Option<&(String, Option<u32>)>,
    restoring: bool,
) -> Result<()> {
    if native::legacy_router_running() {
        return Err(RouterError::ExistingRouterRunning);
    }
    let catalog = discovery::discover(roots);
    let (browser, profile) = validate_selection(selection, &catalog, roots)?;
    let mut plan = selected_plan(selection, browser, profile, roots)?;
    if let Some((id, time)) = video {
        resume_target(&mut plan, id, *time)?;
    }
    let watch = crate::owned_windows::Watch::before(selection, browser, profile);
    let child = spawn_plan(plan)?;
    watch.started(child, restoring);
    Ok(())
}

fn resume_target(plan: &mut LaunchPlan, id: &str, time: Option<u32>) -> Result<()> {
    if !crate::routing::valid_video(id) {
        return Err(RouterError::InvalidSelection);
    }
    let arg = plan
        .arguments
        .iter_mut()
        .find(|arg| {
            matches!(
                arg.to_str(),
                Some(
                    "https://www.youtube.com/"
                        | "https://www.youtube.com/?feature=ytca"
                        | "--app=https://www.youtube.com/"
                )
            )
        })
        .ok_or(RouterError::InvalidSelection)?;
    let prefix = if arg.to_string_lossy().starts_with("--app=") {
        "--app="
    } else {
        ""
    };
    let mut url = format!("{prefix}https://www.youtube.com/watch?v={id}");
    if let Some(s @ 1..=604800) = time {
        url.push_str(&format!("&t={s}s"));
    }
    *arg = url.into();
    Ok(())
}

pub fn setup_plan(
    browser: &BrowserInstallation,
    profile: &BrowserProfile,
    action: SetupAction,
) -> Result<LaunchPlan> {
    let mut plan = plan(browser, profile)?;
    let url = action.url(browser.kind)?;
    // Use an ordinary browser window for browser-owned installation prompts.
    // Never send setup through the OS default browser or inject app tabs.
    plan.arguments.pop();
    if browser.kind.app_window() {
        plan.arguments.push("--new-window".into());
    }
    plan.arguments.push(url.into());
    Ok(plan)
}

pub fn launch_setup(
    selection: &BrowserSelection,
    roots: &KnownRoots,
    action: SetupAction,
) -> Result<()> {
    if native::legacy_router_running() {
        return Err(RouterError::ExistingRouterRunning);
    }
    let catalog = discovery::discover(roots);
    let mut ordinary = selection.clone();
    ordinary.web_app_id = None;
    let (browser, profile) = validate_selection(&ordinary, &catalog, roots)?;
    spawn_plan(setup_plan(browser, profile, action)?).map(drop)
}

fn spawn_plan(plan: LaunchPlan) -> Result<std::process::Child> {
    Command::new(plan.executable)
        .args(plan.arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
        .spawn()
        .map_err(|_| RouterError::BrowserUnavailable)
}

pub fn selected_plan(
    selection: &BrowserSelection,
    browser: &BrowserInstallation,
    profile: &BrowserProfile,
    roots: &KnownRoots,
) -> Result<LaunchPlan> {
    if let Some(id) = &selection.web_app_id {
        let app = native_app::validate(browser, profile, id, roots)?;
        Ok(LaunchPlan {
            executable: browser.executable.clone(),
            arguments: native_app::arguments(&app, profile),
        })
    } else {
        plan(browser, profile)
    }
}

pub fn launch_extension(
    selection: &BrowserSelection,
    roots: &KnownRoots,
    id: Option<&str>,
) -> Result<()> {
    if native::legacy_router_running() {
        return Err(RouterError::ExistingRouterRunning);
    };
    let catalog = discovery::discover(roots);
    let mut ordinary = selection.clone();
    ordinary.web_app_id = None;
    let (browser, profile) = validate_selection(&ordinary, &catalog, roots)?;
    let mut launch = setup_plan(browser, profile, SetupAction::ManageExtensions)?;
    if browser.kind.gecko() {
        let page = id.and_then(|id| {
            crate::extensions::load(&profile.directory)
                .ok()?
                .into_iter()
                .find(|entry| entry.id == id)?
                .settings_url
        });
        if let Some(page) = page {
            launch.arguments.pop();
            launch.arguments.push(page.into());
        }
    }
    spawn_plan(launch).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_resume_preserves_taskbar_binding_and_profile() {
        let (browser, profile) = fixture(BrowserKind::Firefox);
        for url in [
            "https://www.youtube.com/",
            "https://www.youtube.com/?feature=ytca",
        ] {
            let app = native_app::NativeApp {
                id: "test".into(),
                start_url: url.into(),
                shortcut: PathBuf::new(),
            };
            let mut arguments = native_app::arguments(&app, &profile);
            let mut target = LaunchPlan {
                executable: browser.executable.clone(),
                arguments: arguments.clone(),
            };
            resume_target(&mut target, "aBc-123_456", None).unwrap();
            arguments[3] = "https://www.youtube.com/watch?v=aBc-123_456".into();
            assert_eq!(target.arguments, arguments);
        }
    }

    #[test]
    fn update_restores_only_a_valid_video_in_the_original_launch_mode() {
        for kind in [
            BrowserKind::Chrome,
            BrowserKind::Firefox,
            BrowserKind::Opera,
        ] {
            let (browser, profile) = fixture(kind);
            let mut target = plan(&browser, &profile).unwrap();
            let before = target.arguments.clone();
            assert!(resume_target(&mut target, "--bad&url=1", None).is_err());
            resume_target(&mut target, "aBc-123_456", Some(123)).unwrap();
            let last = before.len() - 1;
            assert_eq!(&target.arguments[..last], &before[..last]);
            let prefix = if kind.app_window() { "--app=" } else { "" };
            assert_eq!(
                target.arguments[last].to_str().unwrap(),
                format!("{prefix}https://www.youtube.com/watch?v=aBc-123_456&t=123s")
            );
        }
    }
    fn fixture(kind: BrowserKind) -> (BrowserInstallation, BrowserProfile) {
        let profile = BrowserProfile {
            name: "Private profile".into(),
            directory: PathBuf::from(r"C:\Browser Data\Default"),
            user_data: PathBuf::from(r"C:\Browser Data"),
            chromium_name: Some("Default".into()),
        };
        (
            BrowserInstallation {
                kind,
                executable: PathBuf::from(r"C:\Program Files\Browser\browser.exe"),
                profiles: vec![profile.clone()],
            },
            profile,
        )
    }
    #[test]
    fn gecko_arguments_preserve_the_explicit_profile_as_one_argument() {
        for kind in [BrowserKind::Firefox, BrowserKind::Zen] {
            let (browser, profile) = fixture(kind);
            let plan = plan(&browser, &profile).unwrap();
            assert_eq!(
                plan.arguments,
                vec![
                    OsString::from("-profile"),
                    profile.directory.into_os_string(),
                    "-new-window".into(),
                    "https://www.youtube.com/".into()
                ]
            );
            assert!(
                !plan
                    .arguments
                    .iter()
                    .any(|arg| arg == "-taskbar-tab" || arg == "-no-remote")
            );
        }
    }
    #[test]
    fn chromium_profile_and_user_data_must_correspond() {
        for kind in BrowserKind::ALL
            .into_iter()
            .filter(|kind| kind.app_window())
        {
            let (browser, mut profile) = fixture(kind);
            assert_eq!(
                plan(&browser, &profile).unwrap().arguments[2],
                "--app=https://www.youtube.com/"
            );
            profile.chromium_name = Some("--app=elsewhere".into());
            assert!(plan(&browser, &profile).is_err());
            profile.chromium_name = Some("Default".into());
            profile.directory = PathBuf::from(r"C:\Elsewhere\Default");
            assert!(plan(&browser, &profile).is_err());
        }
    }
    #[test]
    fn opera_windows_use_a_dedicated_data_directory_without_app_or_side_profile_flags() {
        for kind in [BrowserKind::Opera, BrowserKind::OperaGx] {
            let (browser, mut profile) = fixture(kind);
            let args = plan(&browser, &profile).unwrap().arguments;
            assert_eq!(
                args,
                [
                    r"--user-data-dir=C:\Browser Data",
                    "--new-window",
                    "https://www.youtube.com/"
                ]
            );
            profile.chromium_name = Some("Profile 1".into());
            profile.directory = profile.user_data.join("Profile 1");
            assert!(plan(&browser, &profile).is_err());
        }
    }
    #[test]
    fn invalid_native_selections_are_explicitly_blocked() {
        let selection = BrowserSelection {
            schema_version: 1,
            browser_kind: BrowserKind::Firefox,
            executable_path: "%ProgramFiles%\\Browser\\firefox.exe".into(),
            profile_directory: "%APPDATA%\\Profile".into(),
            web_app_id: Some("not-used".into()),
        };
        assert_eq!(
            validate_selection(&selection, &[], &KnownRoots(vec![])).unwrap_err(),
            RouterError::NativeRegistrationInvalid
        );
    }

    #[test]
    fn setup_uses_the_same_profile_without_app_mode_or_shell_navigation() {
        for kind in BrowserKind::ALL {
            let (browser, profile) = fixture(kind);
            for action in [
                SetupAction::Tampermonkey,
                SetupAction::MasterSuite,
                SetupAction::SponsorBlock,
                SetupAction::ManageExtensions,
            ] {
                let plan = setup_plan(&browser, &profile, action).unwrap();
                assert_eq!(plan.arguments.last().unwrap(), action.url(kind).unwrap());
                assert!(
                    !plan
                        .arguments
                        .iter()
                        .any(|value| value.to_string_lossy().starts_with("--app="))
                );
                if kind.gecko() {
                    assert_eq!(plan.arguments[1], profile.directory.as_os_str());
                } else if kind.opera() {
                    assert_eq!(plan.arguments.len(), 3);
                    assert_eq!(plan.arguments[0], r"--user-data-dir=C:\Browser Data");
                    assert_eq!(plan.arguments[1], "--new-window");
                } else {
                    assert_eq!(plan.arguments[1], "--profile-directory=Default");
                    assert!(plan.arguments[0].to_string_lossy().contains("Browser Data"));
                }
            }
        }
    }
}
