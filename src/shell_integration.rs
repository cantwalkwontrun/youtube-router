//! Current-user shell links owned by this Rust manager, not by a browser.
//! No taskbar pinning, browser-window identity changes, policies or elevation.
use crate::{
    Result, RouterError,
    discovery::read_bounded,
    model::BrowserKind,
    native,
    native_app::{ComApartment, split_arguments},
    paths,
};
use serde::Serialize;
use std::{
    fs,
    path::{Path, PathBuf},
    ptr,
};
use windows::{
    Win32::{
        Storage::EnhancedStorage::PKEY_AppUserModel_ID,
        System::{
            Com::StructuredStorage::{
                PROPVARIANT, PVCHF_DEFAULT, PropVariantChangeType, PropVariantToString,
            },
            Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IPersistFile, STGM_READ},
            Variant::VT_LPWSTR,
        },
        UI::Shell::{
            FOLDERID_Desktop, FOLDERID_Programs, FOLDERID_Startup, IShellLinkW,
            KF_FLAG_DONT_VERIFY, PropertiesSystem::IPropertyStore, SHGetKnownFolderPath,
            SLGP_RAWPATH, SetCurrentProcessExplicitAppUserModelID, ShellLink,
        },
    },
    core::{GUID, Interface, PCWSTR},
};

pub const MANAGER_APP_ID: &str = "YouTube.MasterSuite.RouterRust";
const PREFIX: &str = "YouTube — ";
const OWNED_DIRECTORY: &str = "YouTube Router Rust";
const STARTUP_NAME: &str = "YouTube Router Rust.lnk";
const MAX_LINK_BYTES: usize = 128 * 1024;
const MAX_DIRECTORY_ENTRIES: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ShortcutState {
    Absent,
    Owned,
    Foreign,
    Unavailable,
}

/// Identifies this manager only. Never call on or modify a browser window.
pub fn identify_manager() -> Result<()> {
    unsafe {
        SetCurrentProcessExplicitAppUserModelID(PCWSTR(native::wide(MANAGER_APP_ID).as_ptr()))
    }
    .map_err(|_| RouterError::WindowsFailure)
}

#[derive(Clone)]
struct ShellPaths {
    executable: PathBuf,
    desktop: PathBuf,
    programs: PathBuf,
    startup: PathBuf,
    staging: PathBuf,
}

fn known_folder(id: &GUID) -> Result<PathBuf> {
    let allocated = unsafe { SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY, None) }
        .map_err(|_| RouterError::WindowsFailure)?;
    let text = unsafe { allocated.to_string() };
    unsafe { CoTaskMemFree(Some(allocated.0.cast())) };
    let path = paths::normalise(&text.map_err(|_| RouterError::InvalidPath)?)?;
    // Validate redirection at each operation's actual target. A redirected
    // Desktop must not make an otherwise safe Startup operation unavailable.
    Ok(path)
}

impl ShellPaths {
    fn system() -> Result<Self> {
        let executable = paths::normalise(
            &std::env::current_exe()
                .map_err(|_| RouterError::WindowsFailure)?
                .to_string_lossy(),
        )?;
        paths::no_redirected_ancestors(&executable)?;
        if !executable.is_file() {
            return Err(RouterError::WindowsFailure);
        }
        Ok(Self {
            executable,
            desktop: known_folder(&FOLDERID_Desktop)?,
            programs: known_folder(&FOLDERID_Programs)?.join(OWNED_DIRECTORY),
            startup: known_folder(&FOLDERID_Startup)?,
            staging: crate::paths::KnownRoots::system()?
                .prototype_directory()?
                .join("ShortcutStaging"),
        })
    }
    fn icon(&self, kind: Option<BrowserKind>) -> Result<PathBuf> {
        let directory = self.executable.parent().ok_or(RouterError::InvalidPath)?;
        if let Some(kind) = kind {
            let badge = directory
                .join("assets")
                .join(format!("youTube-{}.ico", kind.name().to_ascii_lowercase()));
            paths::no_redirected_ancestors(&badge)?;
            if badge.is_file() {
                return Ok(badge);
            }
        }
        let icon = directory.join("youtube.ico");
        paths::no_redirected_ancestors(&icon)?;
        Ok(if icon.is_file() {
            icon
        } else {
            self.executable.clone()
        })
    }
}

#[derive(Clone, Debug)]
struct LinkSpec {
    arguments: Vec<String>,
    description: String,
    app_id: String,
    icon: PathBuf,
}

fn id_valid(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn safe_name(name: &str) -> String {
    let filtered: String = name
        .chars()
        .map(|character| {
            if character.is_control()
                || matches!(character, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'
            | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            {
                ' '
            } else {
                character
            }
        })
        .collect();
    let compact = filtered.split_whitespace().collect::<Vec<_>>().join(" ");
    let value: String = compact.chars().take(48).collect();
    let value = value.trim().trim_matches('.').trim();
    if value.is_empty() {
        "Profile".into()
    } else {
        value.into()
    }
}

fn profile_name(id: &str, name: &str, kind: BrowserKind) -> Result<String> {
    if !id_valid(id) {
        return Err(RouterError::InvalidSelection);
    }
    Ok(format!(
        "{PREFIX}{} — {} [{}].lnk",
        kind.name(),
        safe_name(name),
        &id[..8]
    ))
}

fn profile_spec(paths: &ShellPaths, id: &str, kind: BrowserKind) -> Result<LinkSpec> {
    if !id_valid(id) {
        return Err(RouterError::InvalidSelection);
    }
    Ok(LinkSpec {
        arguments: vec!["--profile".into(), id.into()],
        description: format!("YouTube Router Rust; profile={id}; schema=1"),
        app_id: format!("{MANAGER_APP_ID}.Profile.{id}"),
        icon: paths.icon(Some(kind))?,
    })
}

fn startup_spec(paths: &ShellPaths) -> Result<LinkSpec> {
    Ok(LinkSpec {
        arguments: vec!["--background".into()],
        description: "YouTube Router Rust; startup; schema=1".into(),
        app_id: MANAGER_APP_ID.into(),
        icon: paths.icon(None)?,
    })
}

fn read_text(buffer: &[u16]) -> Result<String> {
    let end = buffer
        .iter()
        .position(|character| *character == 0)
        .ok_or(RouterError::MetadataInvalid)?;
    String::from_utf16(&buffer[..end]).map_err(|_| RouterError::MetadataInvalid)
}

#[derive(Debug)]
struct LinkDetails {
    target: PathBuf,
    arguments: Vec<String>,
    description: String,
    app_id: String,
    working_directory: PathBuf,
    icon: PathBuf,
    icon_index: i32,
}

fn read_link(path: &Path) -> Result<LinkDetails> {
    // Bound the file before passing it to Shell COM. Resolve is never called.
    let _bytes = read_bounded(path, MAX_LINK_BYTES)?;
    let _com = ComApartment::new()?;
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .map_err(|_| RouterError::WindowsFailure)?;
        let persist: IPersistFile = link.cast().map_err(|_| RouterError::WindowsFailure)?;
        persist
            .Load(PCWSTR(native::wide(path).as_ptr()), STGM_READ)
            .map_err(|_| RouterError::MetadataInvalid)?;
        let mut target = [0u16; 4096];
        let mut arguments = [0u16; 512];
        let mut description = [0u16; 256];
        let mut working = [0u16; 4096];
        let mut icon = [0u16; 4096];
        let mut icon_index = 0;
        link.GetPath(&mut target, ptr::null_mut(), SLGP_RAWPATH.0 as u32)
            .and_then(|_| link.GetArguments(&mut arguments))
            .and_then(|_| link.GetDescription(&mut description))
            .and_then(|_| link.GetWorkingDirectory(&mut working))
            .and_then(|_| link.GetIconLocation(&mut icon, &mut icon_index))
            .map_err(|_| RouterError::MetadataInvalid)?;
        let properties: IPropertyStore = link.cast().map_err(|_| RouterError::MetadataInvalid)?;
        let value = properties
            .GetValue(&PKEY_AppUserModel_ID)
            .map_err(|_| RouterError::MetadataInvalid)?;
        let mut app_id = [0u16; 4096];
        PropVariantToString(&value, &mut app_id).map_err(|_| RouterError::MetadataInvalid)?;
        Ok(LinkDetails {
            target: paths::normalise(&read_text(&target)?)?,
            arguments: split_arguments(&read_text(&arguments)?)?
                .into_iter()
                .map(|argument| {
                    argument
                        .into_string()
                        .map_err(|_| RouterError::MetadataInvalid)
                })
                .collect::<Result<Vec<_>>>()?,
            description: read_text(&description)?,
            app_id: read_text(&app_id)?,
            working_directory: paths::normalise(&read_text(&working)?)?,
            icon: paths::normalise(&read_text(&icon)?)?,
            icon_index,
        })
    }
}

fn owned(details: &LinkDetails, paths: &ShellPaths, spec: &LinkSpec) -> bool {
    paths::equal(&details.target, &paths.executable)
        && details.arguments == spec.arguments
        && details.description == spec.description
        && details.app_id == spec.app_id
}

fn complete(details: &LinkDetails, paths: &ShellPaths, spec: &LinkSpec) -> bool {
    owned(details, paths, spec)
        && paths
            .executable
            .parent()
            .is_some_and(|parent| paths::equal(parent, &details.working_directory))
        && paths::equal(&details.icon, &spec.icon)
        && details.icon_index == 0
}

fn status(path: &Path, paths: &ShellPaths, spec: &LinkSpec) -> ShortcutState {
    if paths::no_redirected_ancestors(path).is_err() {
        return ShortcutState::Unavailable;
    }
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => ShortcutState::Absent,
        Err(_) => ShortcutState::Unavailable,
        Ok(metadata) if !metadata.is_file() => ShortcutState::Foreign,
        Ok(_) => match read_link(path) {
            Ok(details) if owned(&details, paths, spec) => ShortcutState::Owned,
            Ok(_) => ShortcutState::Foreign,
            Err(_) => ShortcutState::Unavailable,
        },
    }
}

fn write_link(path: &Path, paths: &ShellPaths, spec: &LinkSpec) -> Result<()> {
    paths::no_redirected_ancestors(path)?;
    // Reserve an unpredictable new staging file; never overwrite a foreign link.
    fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .map_err(|_| RouterError::StorageUnavailable)?;
    let result = (|| {
        let _com = ComApartment::new()?;
        unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
                .map_err(|_| RouterError::WindowsFailure)?;
            let argument_text = spec.arguments.join(" "); // Fixed switch plus strictly validated hex ID only.
            let working = paths.executable.parent().ok_or(RouterError::InvalidPath)?;
            link.SetPath(PCWSTR(native::wide(&paths.executable).as_ptr()))
                .and_then(|_| link.SetArguments(PCWSTR(native::wide(argument_text).as_ptr())))
                .and_then(|_| link.SetDescription(PCWSTR(native::wide(&spec.description).as_ptr())))
                .and_then(|_| link.SetWorkingDirectory(PCWSTR(native::wide(working).as_ptr())))
                .and_then(|_| link.SetIconLocation(PCWSTR(native::wide(&spec.icon).as_ptr()), 0))
                .map_err(|_| RouterError::WindowsFailure)?;
            let properties: IPropertyStore =
                link.cast().map_err(|_| RouterError::WindowsFailure)?;
            // PKEY_AppUserModel_ID requires VT_LPWSTR, not the BSTR conversion default.
            let source = PROPVARIANT::from(spec.app_id.as_str());
            let mut value = PROPVARIANT::default();
            PropVariantChangeType(&mut value, &source, PVCHF_DEFAULT, VT_LPWSTR)
                .and_then(|_| properties.SetValue(&PKEY_AppUserModel_ID, &value))
                .and_then(|_| properties.Commit())
                .map_err(|_| RouterError::WindowsFailure)?;
            let persist: IPersistFile = link.cast().map_err(|_| RouterError::WindowsFailure)?;
            persist
                .Save(PCWSTR(native::wide(path).as_ptr()), true)
                .map_err(|_| RouterError::StorageUnavailable)?;
        }
        if !complete(&read_link(path)?, paths, spec) {
            return Err(RouterError::MetadataInvalid);
        }
        Ok(())
    })();
    if result.is_err() && paths::no_redirected_ancestors(path).is_ok() {
        // Only reached after our create_new reservation succeeded.
        let _ = fs::remove_file(path);
    }
    result
}

fn same_volume(first: &Path, second: &Path) -> bool {
    let first = first.components().next();
    let second = second.components().next();
    first == second && first.is_some()
}

fn move_exclusive(source: &Path, destination: &Path) -> Result<()> {
    paths::no_redirected_ancestors(source)?;
    paths::no_redirected_ancestors(destination)?;
    if !same_volume(source, destination) {
        return Err(RouterError::StorageUnavailable);
    }
    native::move_new(source, destination).map_err(|error| match error.kind() {
        std::io::ErrorKind::AlreadyExists => RouterError::ShellConflict,
        _ => RouterError::StorageUnavailable,
    })
}

fn ensure_link(path: &Path, paths: &ShellPaths, spec: &LinkSpec) -> Result<()> {
    update_link(path, paths, spec, None)
}

fn update_link(
    path: &Path,
    paths: &ShellPaths,
    spec: &LinkSpec,
    prior: Option<&LinkSpec>,
) -> Result<()> {
    let expected = prior.unwrap_or(spec);
    let initial = status(path, paths, expected);
    if prior.is_some() && initial != ShortcutState::Owned {
        return Err(RouterError::ShellConflict);
    }
    if !matches!(initial, ShortcutState::Absent | ShortcutState::Owned) {
        return Err(if initial == ShortcutState::Foreign {
            RouterError::ShellConflict
        } else {
            RouterError::StorageUnavailable
        });
    }
    if initial == ShortcutState::Owned && complete(&read_link(path)?, paths, spec) {
        return Ok(());
    }
    let original = if initial == ShortcutState::Owned {
        Some(read_bounded(path, MAX_LINK_BYTES)?)
    } else {
        None
    };
    paths::no_redirected_ancestors(&paths.staging)?;
    if !same_volume(path, &paths.staging) {
        return Err(RouterError::StorageUnavailable);
    }
    let parent = path.parent().ok_or(RouterError::InvalidPath)?;
    paths::no_redirected_ancestors(parent)?;
    fs::create_dir_all(parent).map_err(|_| RouterError::StorageUnavailable)?;
    fs::create_dir_all(&paths.staging).map_err(|_| RouterError::StorageUnavailable)?;
    paths::no_redirected_ancestors(parent)?;
    paths::no_redirected_ancestors(&paths.staging)?;
    let nonce = native::random_identifier()?;
    let temporary = paths.staging.join(format!("{nonce}.tmp.lnk"));
    let backup = paths.staging.join(format!("{nonce}.backup.lnk"));
    let mut replaced = false;
    let mut prepared = false;
    let mut prepared_bytes = None;
    let result = (|| {
        write_link(&temporary, paths, spec)?;
        prepared = true;
        prepared_bytes = Some(read_bounded(&temporary, MAX_LINK_BYTES)?);
        paths::no_redirected_ancestors(path)?;
        if status(path, paths, expected) != initial {
            return Err(RouterError::StorageUnavailable);
        }
        if initial == ShortcutState::Owned {
            if backup.exists() {
                return Err(RouterError::StorageUnavailable);
            }
            if !owned(&read_link(path)?, paths, expected)
                || Some(read_bounded(path, MAX_LINK_BYTES)?) != original
            {
                return Err(RouterError::StorageUnavailable);
            }
            let success = unsafe {
                windows_sys::Win32::Storage::FileSystem::ReplaceFileW(
                    native::wide(path).as_ptr(),
                    native::wide(&temporary).as_ptr(),
                    native::wide(&backup).as_ptr(),
                    0,
                    ptr::null(),
                    ptr::null(),
                )
            };
            if success == 0 {
                return Err(RouterError::StorageUnavailable);
            }
        } else {
            move_exclusive(&temporary, path)?;
        }
        replaced = true;
        if !complete(&read_link(path)?, paths, spec) {
            return Err(RouterError::MetadataInvalid);
        }
        Ok(())
    })();
    let backup_is_original = original
        .as_ref()
        .is_some_and(|bytes| read_bounded(&backup, MAX_LINK_BYTES).ok().as_ref() == Some(bytes));
    if result.is_err() && (replaced || backup_is_original) {
        // Recover only our newly installed link. A foreign replacement stays untouched.
        let current = status(path, paths, spec);
        let current_is_prepared = prepared_bytes
            .as_ref()
            .is_some_and(|bytes| read_bounded(path, MAX_LINK_BYTES).ok().as_ref() == Some(bytes));
        if initial == ShortcutState::Owned
            && backup_is_original
            && (matches!(current, ShortcutState::Owned | ShortcutState::Absent)
                || current_is_prepared)
        {
            if path.exists() {
                unsafe {
                    windows_sys::Win32::Storage::FileSystem::ReplaceFileW(
                        native::wide(path).as_ptr(),
                        native::wide(&backup).as_ptr(),
                        ptr::null(),
                        0,
                        ptr::null(),
                        ptr::null(),
                    );
                }
            } else {
                let _ = move_exclusive(&backup, path);
            }
        } else if initial == ShortcutState::Absent
            && status(path, paths, spec) == ShortcutState::Owned
        {
            let _ = fs::remove_file(path);
        }
    }
    if prepared && temporary.exists() && paths::no_redirected_ancestors(&temporary).is_ok() {
        let _ = fs::remove_file(&temporary);
    }
    // On any failure retain the exact old recovery copy, outside shell folders.
    if result.is_ok() && backup_is_original && prior.is_none() {
        let _ = fs::remove_file(&backup);
    }
    result
}

pub fn startup_status() -> ShortcutState {
    let Ok(paths) = ShellPaths::system() else {
        return ShortcutState::Unavailable;
    };
    let Ok(spec) = startup_spec(&paths) else {
        return ShortcutState::Unavailable;
    };
    status(&paths.startup.join(STARTUP_NAME), &paths, &spec)
}

pub fn set_startup(enabled: bool) -> Result<()> {
    let paths = ShellPaths::system()?;
    let spec = startup_spec(&paths)?;
    let path = paths.startup.join(STARTUP_NAME);
    if enabled {
        return ensure_link(&path, &paths, &spec);
    }
    match status(&path, &paths, &spec) {
        ShortcutState::Absent => Ok(()),
        ShortcutState::Owned => fs::remove_file(path).map_err(|_| RouterError::StorageUnavailable),
        ShortcutState::Foreign => Err(RouterError::ShellConflict),
        _ => Err(RouterError::StorageUnavailable),
    }
}

fn create_profiles_in(paths: &ShellPaths, id: &str, name: &str, kind: BrowserKind) -> Result<()> {
    let filename = profile_name(id, name, kind)?;
    let spec = profile_spec(paths, id, kind)?;
    let targets = [
        paths.desktop.join(&filename),
        paths.programs.join(&filename),
    ];
    // Preflight both destinations before writing either. An eight-character
    // filename collision is foreign unless the full opaque identity matches.
    for path in &targets {
        match status(path, paths, &spec) {
            ShortcutState::Absent | ShortcutState::Owned => (),
            ShortcutState::Foreign => return Err(RouterError::ShellConflict),
            ShortcutState::Unavailable => return Err(RouterError::StorageUnavailable),
        }
    }
    for path in &targets {
        ensure_link(path, paths, &spec)?;
    }
    // A profile rename may have left differently labelled owned launchers.
    // Remove those only after both new links have passed complete readback.
    remove_profiles_except(paths, id, &targets, false)
}

pub fn create_profile_shortcuts(id: &str, name: &str, kind: BrowserKind) -> Result<()> {
    create_profiles_in(&ShellPaths::system()?, id, name, kind)
}

fn remove_profiles_except(
    paths: &ShellPaths,
    id: &str,
    keep: &[PathBuf],
    strict: bool,
) -> Result<()> {
    if !id_valid(id) {
        return Err(RouterError::InvalidSelection);
    }
    let suffix = format!("[{}].lnk", &id[..8]);
    let mut candidates = Vec::new();
    for directory in [&paths.desktop, &paths.programs] {
        paths::no_redirected_ancestors(directory)?;
        if !directory.exists() {
            continue;
        }
        for (count, entry) in fs::read_dir(directory)
            .map_err(|_| RouterError::StorageUnavailable)?
            .enumerate()
        {
            if count >= MAX_DIRECTORY_ENTRIES {
                return Err(RouterError::MetadataInvalid);
            }
            let entry = entry.map_err(|_| RouterError::StorageUnavailable)?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if !name.starts_with(PREFIX) || !name.ends_with(&suffix) {
                continue;
            }
            let path = entry.path();
            if keep.iter().any(|expected| paths::equal(expected, &path)) {
                continue;
            }
            paths::no_redirected_ancestors(&path)?;
            let details = match read_link(&path) {
                Ok(details) => details,
                Err(error) if strict => return Err(error),
                Err(_) => continue,
            };
            // Do not delete another profile that happens to share the short ID.
            if details.arguments != ["--profile", id] {
                continue;
            }
            let spec = LinkSpec {
                arguments: vec!["--profile".into(), id.into()],
                description: format!("YouTube Router Rust; profile={id}; schema=1"),
                app_id: format!("{MANAGER_APP_ID}.Profile.{id}"),
                icon: paths.executable.clone(),
            };
            if !owned(&details, paths, &spec) {
                if strict {
                    return Err(RouterError::ShellConflict);
                }
                continue;
            }
            candidates.push(path);
        }
    }
    for path in candidates {
        let spec = LinkSpec {
            arguments: vec!["--profile".into(), id.into()],
            description: format!("YouTube Router Rust; profile={id}; schema=1"),
            app_id: format!("{MANAGER_APP_ID}.Profile.{id}"),
            icon: paths.executable.clone(),
        };
        if status(&path, paths, &spec) != ShortcutState::Owned {
            return Err(RouterError::ShellConflict);
        }
        fs::remove_file(path).map_err(|_| RouterError::StorageUnavailable)?;
    }
    Ok(())
}

pub fn remove_owned_profile_shortcuts(id: &str) -> Result<()> {
    remove_profiles_except(&ShellPaths::system()?, id, &[], true)
}

/// Prepare a launcher for manual pinning. Only a registered Gecko YouTube app
/// has a verified per-app identity here; never group ordinary browser windows.
pub fn prepare_taskbar_shortcut() -> Result<PathBuf> {
    let (paths, app) = taskbar_target()?;
    let output = paths::KnownRoots::system()?
        .prototype_directory()?
        .join("Taskbar")
        .join(PIN_NAME);
    prepare_taskbar_link(&paths, &output, &app)?;
    Ok(output)
}

const PIN_NAME: &str = "YouTube Router.lnk";

fn taskbar_target() -> Result<(ShellPaths, crate::native_app::NativeApp)> {
    let roots = paths::KnownRoots::system()?;
    let selection = crate::store::load(&roots)?.ok_or(RouterError::InvalidSelection)?;
    let id = selection
        .web_app_id
        .as_deref()
        .filter(|_| selection.browser_kind.gecko())
        .ok_or(RouterError::NativeRegistrationInvalid)?;
    let catalog = crate::discovery::discover(&roots);
    let (browser, profile) = crate::launch::validate_selection(&selection, &catalog, &roots)?;
    let app = crate::native_app::validate(browser, profile, id, &roots)?;
    let mut paths = ShellPaths::system()?;
    paths
        .executable
        .set_file_name("YouTubeWindowRouterRust.exe");
    paths::no_redirected_ancestors(&paths.executable)?;
    if !paths.executable.is_file() {
        return Err(RouterError::StorageUnavailable);
    }
    Ok((paths, app))
}

fn taskbar_spec(paths: &ShellPaths, app: &crate::native_app::NativeApp) -> Result<LinkSpec> {
    let native = read_link(&app.shortcut)?;
    if !crate::extensions::uuid(&app.id) || !native.app_id.eq_ignore_ascii_case(&app.id) {
        return Err(RouterError::NativeRegistrationInvalid);
    }
    Ok(LinkSpec {
        arguments: Vec::new(),
        description: "YouTube Router — Manage profiles and launchers from the tray.".into(),
        app_id: native.app_id,
        icon: paths.icon(None)?,
    })
}

// Never infer ownership from the filename or the taskbar identity alone.
fn existing_pin(path: &Path, paths: &ShellPaths, spec: &LinkSpec) -> Result<LinkSpec> {
    paths::no_redirected_ancestors(path)?;
    let details = read_link(path)?;
    // Explorer can use the executable path as the identity of a plain pin.
    // Only accept this exact executable. The target, arguments and description
    // must still match the Router launcher below.
    let path_id =
        paths::normalise(&details.app_id).is_ok_and(|id| paths::equal(&id, &paths.executable));
    if !path_id && !crate::extensions::uuid(&details.app_id) && details.app_id != MANAGER_APP_ID {
        return Err(RouterError::ShellConflict);
    }
    let mut old = spec.clone();
    old.app_id = details.app_id.clone();
    if !owned(&details, paths, &old) {
        return Err(RouterError::ShellConflict);
    }
    Ok(old)
}

fn prepare_taskbar_link(
    paths: &ShellPaths,
    output: &Path,
    app: &crate::native_app::NativeApp,
) -> Result<()> {
    let spec = taskbar_spec(paths, app)?;
    if status(output, paths, &spec) == ShortcutState::Foreign {
        let old = existing_pin(output, paths, &spec)?;
        return update_link(output, paths, &spec, Some(&old));
    }
    ensure_link(output, paths, &spec)
}

fn pin_path() -> Result<PathBuf> {
    let pin = known_folder(&windows::Win32::UI::Shell::FOLDERID_RoamingAppData)?
        .join(r"Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar")
        .join(PIN_NAME);
    paths::no_redirected_ancestors(&pin)?;
    Ok(pin)
}

pub fn taskbar_pin_mismatch() -> bool {
    let Ok(pin) = pin_path() else { return false };
    if !pin.is_file() {
        return false;
    }
    let Ok((paths, app)) = taskbar_target() else {
        return false;
    };
    let Ok(spec) = taskbar_spec(&paths, &app) else {
        return false;
    };
    existing_pin(&pin, &paths, &spec).is_ok_and(|old| old.app_id != spec.app_id)
}

fn reveal_launcher(path: &Path) -> Result<()> {
    use windows_sys::Win32::System::SystemInformation::GetWindowsDirectoryW;
    let mut buf = [0; 512];
    let len = unsafe { GetWindowsDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if len == 0 || len >= buf.len() {
        return Err(RouterError::WindowsFailure);
    }
    let root = String::from_utf16(&buf[..len]).map_err(|_| RouterError::InvalidPath)?;
    std::process::Command::new(PathBuf::from(root).join("explorer.exe"))
        .arg("/select,")
        .arg(path)
        .spawn()
        .map_err(|_| RouterError::WindowsFailure)?;
    Ok(())
}

pub fn repair_taskbar_pin() -> Result<()> {
    use windows_sys::Win32::UI::Shell::{SHCNE_UPDATEITEM, SHCNF_PATHW, SHChangeNotify};
    let pin = pin_path()?;
    if !pin
        .try_exists()
        .map_err(|_| RouterError::StorageUnavailable)?
    {
        return reveal_launcher(&prepare_taskbar_shortcut()?);
    }
    let (paths, app) = taskbar_target()?;
    let spec = taskbar_spec(&paths, &app)?;
    let old = existing_pin(&pin, &paths, &spec)?;
    update_link(&pin, &paths, &spec, Some(&old))?;
    unsafe {
        SHChangeNotify(
            SHCNE_UPDATEITEM as i32,
            SHCNF_PATHW,
            native::wide(&pin).as_ptr().cast(),
            ptr::null(),
        );
    }
    Ok(())
}

pub fn create_manager_start_shortcut() -> Result<()> {
    let paths = ShellPaths::system()?;
    let spec = LinkSpec {
        arguments: vec!["--settings".into()],
        description: "YouTube Router Rust; manager; schema=1".into(),
        app_id: MANAGER_APP_ID.into(),
        icon: paths.icon(None)?,
    };
    ensure_link(&paths.programs.join(STARTUP_NAME), &paths, &spec)
}

#[cfg(test)]
mod tests {
    use super::*;
    const ID: &str = "0123456789abcdef0123456789abcdef";

    fn fixture_paths(root: &Path) -> ShellPaths {
        let executable = root.join("router.exe");
        fs::write(&executable, b"isolated shortcut target; never executed").unwrap();
        let result = ShellPaths {
            executable,
            desktop: root.join("Desktop"),
            programs: root.join("Programs"),
            startup: root.join("Startup"),
            staging: root.join("Staging"),
        };
        for directory in [
            &result.desktop,
            &result.programs,
            &result.startup,
            &result.staging,
        ] {
            fs::create_dir(directory).unwrap();
        }
        result
    }
    fn cleanup(root: &Path) {
        assert!(
            root.starts_with(
                std::env::current_dir()
                    .unwrap()
                    .join(".build/test-fixtures")
            )
        );
        fn remove_contents(root: &Path) {
            for entry in fs::read_dir(root).unwrap() {
                let path = entry.unwrap().path();
                paths::no_redirected_ancestors(&path).unwrap();
                if path.is_dir() {
                    remove_contents(&path);
                    fs::remove_dir(path).unwrap();
                } else {
                    fs::remove_file(path).unwrap();
                }
            }
        }
        remove_contents(root);
    }

    #[test]
    fn labels_and_arguments_cannot_inject_paths_or_shell_switches() {
        assert_eq!(safe_name(" .. A / B : C\n\u{202e} <> "), "A B C");
        assert_eq!(safe_name("../\\"), "Profile");
        assert!(safe_name(&"x".repeat(100)).chars().count() <= 48);
        assert!(profile_name("../profile", "Test", BrowserKind::Firefox).is_err());
        assert_ne!(
            profile_name(ID, "Test", BrowserKind::Opera).unwrap(),
            profile_name(ID, "Test", BrowserKind::OperaGx).unwrap()
        );
        assert!(
            profile_name(ID, "Test", BrowserKind::Zen)
                .unwrap()
                .ends_with("[01234567].lnk")
        );
    }

    #[test]
    fn isolated_links_bind_full_profile_identity_and_never_replace_a_short_id_collision() {
        let fixture = crate::test_support::FixtureDirectory::new();
        let paths = fixture_paths(&fixture.0);
        create_profiles_in(&paths, ID, "Watching", BrowserKind::Zen).unwrap();
        let filename = profile_name(ID, "Watching", BrowserKind::Zen).unwrap();
        let spec = profile_spec(&paths, ID, BrowserKind::Zen).unwrap();
        for directory in [&paths.desktop, &paths.programs] {
            let details = read_link(&directory.join(&filename)).unwrap();
            assert!(complete(&details, &paths, &spec));
            assert_eq!(details.arguments, ["--profile", ID]);
        }
        let collision = "01234567000000000000000000000000";
        assert!(create_profiles_in(&paths, collision, "Watching", BrowserKind::Zen).is_err());
        assert!(remove_profiles_except(&paths, collision, &[], true).is_ok());
        assert!(paths.desktop.join(&filename).is_file());
        remove_profiles_except(&paths, ID, &[], true).unwrap();
        assert!(!paths.desktop.join(filename).exists());
        cleanup(&fixture.0);
    }

    #[test]
    fn taskbar_link_keeps_router_launch_and_matches_only_the_registered_app() {
        let fixture = crate::test_support::FixtureDirectory::new();
        let paths = fixture_paths(&fixture.0);
        let app = crate::native_app::NativeApp {
            id: "01234567-89ab-cdef-0123-456789abcdef".into(),
            start_url: "https://www.youtube.com/".into(),
            shortcut: paths.programs.join("YouTube.lnk"),
        };
        let mut native = startup_spec(&paths).unwrap();
        native.app_id = app.id.clone();
        write_link(&app.shortcut, &paths, &native).unwrap();
        let original = fs::read(&app.shortcut).unwrap();
        let output = fixture.0.join("Taskbar").join("YouTube Router.lnk");
        fs::write(fixture.0.join("youtube.ico"), b"fixture").unwrap();
        prepare_taskbar_link(&paths, &output, &app).unwrap();
        prepare_taskbar_link(&paths, &output, &app).unwrap();
        let link = read_link(&output).unwrap();
        assert_eq!(link.app_id, app.id);
        assert_eq!(link.target, paths.executable);
        assert_eq!(link.icon, paths.icon(None).unwrap());
        assert!(link.arguments.is_empty());
        assert!(prepare_taskbar_link(&paths, &app.shortcut, &app).is_err());
        assert_eq!(fs::read(&app.shortcut).unwrap(), original);
        let mut wrong = app;
        wrong.id = "11234567-89ab-cdef-0123-456789abcdef".into();
        assert!(prepare_taskbar_link(&paths, &output, &wrong).is_err());
        cleanup(&fixture.0);
    }

    #[test]
    fn pin_repair_recognises_explorer_executable_identity() {
        let fixture = crate::test_support::FixtureDirectory::new();
        let paths = fixture_paths(&fixture.0);
        let pin = paths.desktop.join(PIN_NAME);
        let mut old = startup_spec(&paths).unwrap();
        old.arguments.clear();
        old.app_id = paths.executable.to_string_lossy().into_owned();
        let mut new = old.clone();
        new.app_id = "11234567-89ab-cdef-0123-456789abcdef".into();
        write_link(&pin, &paths, &old).unwrap();
        let recognised = existing_pin(&pin, &paths, &new).unwrap();
        update_link(&pin, &paths, &new, Some(&recognised)).unwrap();
        assert!(complete(&read_link(&pin).unwrap(), &paths, &new));
    }

    #[test]
    fn pin_repair_preserves_backup_and_rejects_foreign_or_missing_links() {
        let fixture = crate::test_support::FixtureDirectory::new();
        let paths = fixture_paths(&fixture.0);
        let pin = paths.desktop.join(PIN_NAME);
        let mut old = startup_spec(&paths).unwrap();
        old.arguments.clear();
        old.app_id = "01234567-89ab-cdef-0123-456789abcdef".into();
        let mut new = old.clone();
        new.app_id = "11234567-89ab-cdef-0123-456789abcdef".into();
        assert!(update_link(&pin, &paths, &new, Some(&old)).is_err());
        assert!(!pin.exists());
        write_link(&pin, &paths, &old).unwrap();
        let original = fs::read(&pin).unwrap();
        let recognised = existing_pin(&pin, &paths, &new).unwrap();
        assert_ne!(recognised.app_id, new.app_id);
        update_link(&pin, &paths, &new, Some(&recognised)).unwrap();
        assert!(complete(&read_link(&pin).unwrap(), &paths, &new));
        assert!(
            fs::read_dir(&paths.staging)
                .unwrap()
                .any(|entry| fs::read(entry.unwrap().path()).unwrap() == original)
        );
        assert!(update_link(&pin, &paths, &old, Some(&old)).is_err());
        let mut other = new.clone();
        other.arguments.push("--settings".into());
        assert!(existing_pin(&pin, &paths, &other).is_err());
        other = new.clone();
        other.description.push('!');
        assert!(existing_pin(&pin, &paths, &other).is_err());
        assert!(complete(&read_link(&pin).unwrap(), &paths, &new));
        cleanup(&fixture.0);
    }

    #[test]
    fn startup_repairs_only_its_owned_link_and_preserves_foreign_links() {
        let fixture = crate::test_support::FixtureDirectory::new();
        let paths = fixture_paths(&fixture.0);
        let path = paths.startup.join(STARTUP_NAME);
        let spec = startup_spec(&paths).unwrap();
        assert_eq!(status(&path, &paths, &spec), ShortcutState::Absent);
        ensure_link(&path, &paths, &spec).unwrap();
        assert_eq!(status(&path, &paths, &spec), ShortcutState::Owned);
        let mut changed = spec.clone();
        changed.icon = fixture.0.join("another.ico");
        fs::write(&changed.icon, b"fixture only").unwrap();
        // Owned identity is unchanged; only our icon metadata is repaired atomically.
        ensure_link(&path, &paths, &changed).unwrap();
        assert!(complete(&read_link(&path).unwrap(), &paths, &changed));
        assert_eq!(fs::read_dir(&paths.staging).unwrap().count(), 0);
        fs::remove_file(&path).unwrap();
        let mut foreign = spec.clone();
        foreign.description = "Not owned by the router".into();
        write_link(&path, &paths, &foreign).unwrap();
        let before = fs::read(&path).unwrap();
        assert_eq!(status(&path, &paths, &spec), ShortcutState::Foreign);
        assert!(ensure_link(&path, &paths, &spec).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
        cleanup(&fixture.0);
    }

    #[test]
    fn renaming_labels_removes_only_old_owned_links_after_verifying_the_new_pair() {
        let fixture = crate::test_support::FixtureDirectory::new();
        let paths = fixture_paths(&fixture.0);
        create_profiles_in(&paths, ID, "Old name", BrowserKind::Firefox).unwrap();
        let old = profile_name(ID, "Old name", BrowserKind::Firefox).unwrap();
        let foreign_path = paths
            .desktop
            .join(profile_name(ID, "Foreign", BrowserKind::Firefox).unwrap());
        let mut foreign = profile_spec(&paths, ID, BrowserKind::Firefox).unwrap();
        foreign.description = "Not our shortcut".into();
        write_link(&foreign_path, &paths, &foreign).unwrap();
        let before = fs::read(&foreign_path).unwrap();
        create_profiles_in(&paths, ID, "New name", BrowserKind::Firefox).unwrap();
        assert!(!paths.desktop.join(&old).exists());
        assert!(!paths.programs.join(&old).exists());
        let new = profile_name(ID, "New name", BrowserKind::Firefox).unwrap();
        assert!(paths.desktop.join(&new).is_file());
        assert!(paths.programs.join(&new).is_file());
        assert_eq!(fs::read(&foreign_path).unwrap(), before);
        cleanup(&fixture.0);
    }

    #[test]
    fn failed_staging_reservation_does_not_delete_an_existing_file() {
        let fixture = crate::test_support::FixtureDirectory::new();
        let paths = fixture_paths(&fixture.0);
        let target = paths.staging.join("existing.lnk");
        fs::write(&target, b"not owned").unwrap();
        assert!(write_link(&target, &paths, &startup_spec(&paths).unwrap()).is_err());
        assert_eq!(fs::read(target).unwrap(), b"not owned");
        cleanup(&fixture.0);
    }

    #[test]
    fn exclusive_commit_never_replaces_a_destination_created_after_preflight() {
        let fixture = crate::test_support::FixtureDirectory::new();
        let paths = fixture_paths(&fixture.0);
        let prepared = paths.staging.join("prepared.lnk");
        let destination = paths.desktop.join("new.lnk");
        fs::write(&prepared, b"our prepared link").unwrap();
        assert!(!destination.exists());
        // Another owner creates the destination between preflight and commit.
        fs::write(&destination, b"foreign destination").unwrap();
        assert_eq!(
            move_exclusive(&prepared, &destination),
            Err(RouterError::ShellConflict)
        );
        assert_eq!(fs::read(&prepared).unwrap(), b"our prepared link");
        assert_eq!(fs::read(&destination).unwrap(), b"foreign destination");
        fs::remove_file(&destination).unwrap();
        move_exclusive(&prepared, &destination).unwrap();
        assert!(!prepared.exists());
        assert_eq!(fs::read(destination).unwrap(), b"our prepared link");
        cleanup(&fixture.0);
    }
}
