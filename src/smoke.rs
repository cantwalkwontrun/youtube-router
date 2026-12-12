//! Explicit live checks. Only generated profiles and retained child handles are owned.
use crate::{
    Result, RouterError, discovery, launch,
    model::{BrowserInstallation, BrowserKind, BrowserProfile},
    native, owned_profiles,
    paths::{self, KnownRoots},
    process_tree::ProcessTree,
    window_access::{self, Automation, WindowIdentity},
};
use serde::Serialize;
use std::{
    fs,
    io::Write,
    os::windows::{fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{System::Threading::CREATE_NO_WINDOW, UI::WindowsAndMessaging::*};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SmokeReport {
    browser: BrowserKind,
    status: &'static str,
    failure: Option<&'static str>,
    fresh_profile: bool,
    owned_window: bool,
    expected_origin: bool,
    app_chrome: Option<bool>,
    profile_initialised: bool,
    owned_process_closed: bool,
    profile_removed: bool,
    existing_profiles_used: bool,
    extensions_installed: bool,
    origin_evidence: Option<window_access::LaunchEvidence>,
}
impl SmokeReport {
    fn new(browser: BrowserKind) -> Self {
        Self {
            browser,
            status: "Failed",
            failure: None,
            fresh_profile: false,
            owned_window: false,
            expected_origin: false,
            app_chrome: None,
            profile_initialised: false,
            owned_process_closed: false,
            profile_removed: false,
            existing_profiles_used: false,
            extensions_installed: false,
            origin_evidence: None,
        }
    }
    pub fn success(&self) -> bool {
        matches!(self.status, "Passed" | "NotInstalled")
    }
}

fn generated_directory() -> Result<PathBuf> {
    let project = std::env::current_dir().map_err(|_| RouterError::StorageUnavailable)?;
    if !project.join("Cargo.toml").is_file() || !project.join("src/lib.rs").is_file() {
        return Err(RouterError::InvalidPath);
    };
    let parent = project.join(".build/smoke-runs");
    paths::no_redirected_ancestors(&parent)?;
    fs::create_dir_all(&parent).map_err(|_| RouterError::StorageUnavailable)?;
    paths::no_redirected_ancestors(&parent)?;
    let directory = parent.join(native::random_identifier()?);
    fs::create_dir(&directory).map_err(|_| RouterError::StorageUnavailable)?;
    let mut marker = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(directory.join(".smoke-owned"))
        .map_err(|_| RouterError::StorageUnavailable)?;
    marker
        .write_all(b"youtube-router-isolated-smoke-v1")
        .map_err(|_| RouterError::StorageUnavailable)?;
    Ok(directory)
}

fn prepare(browser: &BrowserInstallation, directory: &Path) -> Result<BrowserProfile> {
    let roots = KnownRoots(vec![("%LOCALAPPDATA%", directory.to_path_buf())]);
    let profile = owned_profiles::create_blank(browser.kind, &roots)?;
    fs::create_dir(directory.join("downloads")).map_err(|_| RouterError::StorageUnavailable)?;
    if browser.kind.gecko() {
        let preferences = "user_pref(\"browser.shell.checkDefaultBrowser\", false);\nuser_pref(\"browser.startup.homepage_override.mstone\", \"ignore\");\nuser_pref(\"browser.aboutwelcome.enabled\", false);\nuser_pref(\"datareporting.policy.firstRunURL\", \"\");\nuser_pref(\"browser.tabs.warnOnClose\", false);\nuser_pref(\"toolkit.telemetry.reportingpolicy.firstRun\", false);\n";
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(profile.directory.join("user.js"))
            .map_err(|_| RouterError::StorageUnavailable)?;
        file.write_all(preferences.as_bytes())
            .map_err(|_| RouterError::StorageUnavailable)?;
        file.write_all(b"user_pref(\"startup.homepage_welcome_url\", \"\");\nuser_pref(\"startup.homepage_welcome_url.additional\", \"\");\n")
            .map_err(|_| RouterError::StorageUnavailable)?;
        if browser.kind == BrowserKind::Zen {
            file.write_all(b"user_pref(\"zen.welcome-screen.seen\", true);\n")
                .map_err(|_| RouterError::StorageUnavailable)?;
        } else {
            // Test-only suppression of Firefox's first-run modal. Do not write
            // acceptedVersion/acceptedDate or change any real browser profile.
            file.write_all(b"user_pref(\"termsofuse.bypassNotification\", true);\n")
                .map_err(|_| RouterError::StorageUnavailable)?;
        }
    }
    Ok(profile)
}

fn child_windows(tree: &ProcessTree, executable: &Path) -> Vec<WindowIdentity> {
    window_access::windows(executable)
        .into_iter()
        .filter(|window| tree.owns(*window) && unsafe { IsWindowVisible(window.handle as _) } != 0)
        .collect()
}
fn close(tree: &mut ProcessTree, executable: &Path) -> bool {
    tree.refresh(executable);
    for window in child_windows(tree, executable) {
        if tree.owns(window) && window_access::matches(window, executable) {
            unsafe { PostMessageW(window.handle as _, WM_CLOSE, 0, 0) };
        }
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && !tree.exited() {
        tree.refresh(executable);
        thread::sleep(Duration::from_millis(100));
    }
    if !tree.exited() {
        tree.terminate();
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && !tree.exited() {
        thread::sleep(Duration::from_millis(50));
    }
    tree.exited()
}

fn canonical_local(path: &Path) -> Result<PathBuf> {
    let canonical = fs::canonicalize(path).map_err(|_| RouterError::InvalidPath)?;
    let value = canonical.to_string_lossy();
    // Only canonical paths returned by Windows are converted here. Public
    // selection paths still reject device/UNC syntax; no policy is relaxed.
    paths::normalise(value.strip_prefix(r"\\?\").unwrap_or(&value))
}
fn remove_owned(directory: &Path) -> Result<()> {
    let parent = std::env::current_dir()
        .map_err(|_| RouterError::InvalidPath)?
        .join(".build/smoke-runs");
    let resolved = canonical_local(directory)?;
    let expected = canonical_local(&parent)?;
    if !paths::within(&resolved, &expected)
        || directory.parent() != Some(parent.as_path())
        || directory
            .file_name()
            .and_then(|v| v.to_str())
            .is_none_or(|v| v.len() != 32 || !v.bytes().all(|c| c.is_ascii_hexdigit()))
        || fs::read(directory.join(".smoke-owned")).ok().as_deref()
            != Some(b"youtube-router-isolated-smoke-v1")
    {
        return Err(RouterError::InvalidPath);
    };
    // Reject every redirected descendant before the narrowly scoped delete.
    let mut pending = vec![directory.to_path_buf()];
    while let Some(current) = pending.pop() {
        paths::no_redirected_ancestors(&current)?;
        for entry in fs::read_dir(&current).map_err(|_| RouterError::StorageUnavailable)? {
            let entry = entry.map_err(|_| RouterError::StorageUnavailable)?;
            let metadata =
                fs::symlink_metadata(entry.path()).map_err(|_| RouterError::StorageUnavailable)?;
            if metadata.file_attributes() & 0x400 != 0 {
                return Err(RouterError::InvalidPath);
            };
            if metadata.is_dir() {
                pending.push(entry.path());
            }
        }
    }
    // Preserve the ownership marker if a browser/crash-reporter file is still
    // locked, so a bounded retry can safely finish the same generated tree.
    for entry in fs::read_dir(directory).map_err(|_| RouterError::StorageUnavailable)? {
        let entry = entry.map_err(|_| RouterError::StorageUnavailable)?;
        if entry.file_name() == ".smoke-owned" {
            continue;
        };
        let child = entry.path();
        let canonical = canonical_local(&child)?;
        if !paths::within(&canonical, &resolved) {
            return Err(RouterError::InvalidPath);
        };
        if entry
            .file_type()
            .map_err(|_| RouterError::StorageUnavailable)?
            .is_dir()
        {
            fs::remove_dir_all(child).map_err(|_| RouterError::StorageUnavailable)?;
        } else {
            fs::remove_file(child).map_err(|_| RouterError::StorageUnavailable)?;
        }
    }
    fs::remove_file(directory.join(".smoke-owned")).map_err(|_| RouterError::StorageUnavailable)?;
    fs::remove_dir(directory).map_err(|_| RouterError::StorageUnavailable)
}

pub fn run(kind: BrowserKind) -> SmokeReport {
    let mut report = SmokeReport::new(kind);
    let roots = match KnownRoots::system() {
        Ok(roots) => roots,
        Err(_) => {
            report.failure = Some("DiscoveryUnavailable");
            return report;
        }
    };
    let catalog = discovery::discover(&roots);
    let candidates: Vec<_> = catalog
        .into_iter()
        .filter(|browser| browser.kind == kind)
        .collect();
    if candidates.is_empty() {
        report.status = "NotInstalled";
        return report;
    };
    if candidates.len() != 1 || kind == BrowserKind::Opera {
        report.failure = Some("UnsupportedOrAmbiguousInstallation");
        return report;
    };
    let browser = &candidates[0];
    let directory = match generated_directory() {
        Ok(directory) => directory,
        Err(_) => {
            report.failure = Some("FixtureCreationFailed");
            return report;
        }
    };
    let mut child: Option<Child> = None;
    let mut tree: Option<ProcessTree> = None;
    let result = (|| -> Result<()> {
        let profile = prepare(browser, &directory)?;
        report.fresh_profile = true;
        let mut plan = launch::plan(browser, &profile)?;
        if kind.gecko() {
            plan.arguments.insert(0, "-no-remote".into());
        } else {
            plan.arguments.extend([
                "--no-first-run".into(),
                "--no-default-browser-check".into(),
                "--force-renderer-accessibility".into(),
            ]);
        }
        paths::no_redirected_ancestors(&plan.executable)?;
        let identity =
            native::executable_identity(&plan.executable).ok_or(RouterError::BrowserUnavailable)?;
        if !discovery::identity_matches(kind, &plan.executable, &identity) {
            return Err(RouterError::BrowserUnavailable);
        };
        child = Some(
            Command::new(&plan.executable)
                .args(&plan.arguments)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .map_err(|_| RouterError::BrowserUnavailable)?,
        );
        tree = Some(ProcessTree::new(
            child.as_ref().unwrap(),
            if kind.gecko() {
                &profile.directory
            } else {
                &profile.user_data
            },
            kind.gecko(),
        )?);
        let tree = tree.as_mut().unwrap();
        let automation = Automation::new()?;
        let deadline = Instant::now() + Duration::from_secs(45);
        while Instant::now() < deadline {
            tree.refresh(&browser.executable);
            for window in child_windows(tree, &browser.executable) {
                let class = window_access::class(window.handle);
                if class
                    != if kind.gecko() {
                        "MozillaWindowClass"
                    } else {
                        "Chrome_WidgetWin_1"
                    }
                {
                    continue;
                };
                if !tree.owns(window) || !window_access::matches(window, &browser.executable) {
                    continue;
                };
                report.owned_window = true;
                if let Ok(evidence) = automation.inspect_launch(window.handle, kind.gecko()) {
                    report.expected_origin = evidence.expected_origin;
                    report.origin_evidence = Some(evidence);
                    if report.expected_origin && !kind.gecko() {
                        report.app_chrome = automation.app_chrome(window.handle).ok();
                    }
                }
                report.profile_initialised = if kind.gecko() {
                    profile.directory.join("prefs.js").is_file()
                        && profile.directory.join("compatibility.ini").is_file()
                } else {
                    profile.directory.join("Preferences").is_file()
                        && profile.user_data.join("Local State").is_file()
                };
                if report.expected_origin
                    && report.profile_initialised
                    && (kind.gecko() || report.app_chrome == Some(true))
                {
                    report.status = "Passed";
                    return Ok(());
                };
            }
            thread::sleep(Duration::from_millis(250));
        }
        report.failure = Some(if !report.owned_window {
            "OwnedWindowNotVerified"
        } else if !report.expected_origin {
            "DocumentOriginNotVerified"
        } else if !report.profile_initialised {
            "ProfileNotInitialised"
        } else {
            "AppChromeNotVerified"
        });
        Err(RouterError::RoutingUnavailable)
    })();
    if result.is_err() && report.failure.is_none() {
        report.failure = Some("LiveCheckFailed")
    };
    report.owned_process_closed = match tree.as_mut() {
        Some(tree) => close(tree, &browser.executable),
        None => child.is_none(),
    };
    if report.owned_process_closed {
        for _ in 0..20 {
            if remove_owned(&directory).is_ok() {
                report.profile_removed = true;
                break;
            };
            thread::sleep(Duration::from_millis(250));
        }
    }
    if !report.owned_process_closed || !report.profile_removed {
        report.status = "Failed";
        report.failure = Some("CleanupIncomplete");
    }
    drop(tree); // Release descendant handles before the launcher's retained handle.
    if let Some(mut child) = child {
        let _ = child.try_wait();
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cleanup_rejects_non_fixture_directories() {
        let current = std::env::current_dir().unwrap();
        assert!(remove_owned(&current).is_err());
        assert!(remove_owned(&current.join("src")).is_err());
    }
    #[test]
    fn cleanup_accepts_only_the_marked_generated_tree() {
        let directory = generated_directory().unwrap();
        let child = directory.join("nested");
        fs::create_dir(&child).unwrap();
        fs::write(child.join("fixture.txt"), b"test-only").unwrap();
        assert!(canonical_local(&directory).is_ok());
        remove_owned(&directory).unwrap();
        assert!(!directory.exists());
    }
}
