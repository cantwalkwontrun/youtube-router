//! Read-only native Firefox registration/shortcut validation.
use crate::{
    Result, RouterError,
    discovery::{read_bounded, strict_json},
    extensions::uuid,
    model::{BrowserInstallation, BrowserProfile},
    native::wide,
    paths::{self, KnownRoots},
};
use std::{
    collections::HashMap,
    ffi::OsString,
    marker::PhantomData,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    ptr,
};
use windows::{
    Win32::{
        System::Com::*,
        UI::Shell::{IShellLinkW, ShellLink},
    },
    core::{Interface, PCWSTR},
};

/// A successful CoInitializeEx must be balanced on the same thread.
pub struct ComApartment {
    uninitialise: bool,
    _thread_affine: PhantomData<*mut ()>,
}
impl ComApartment {
    pub fn new() -> Result<Self> {
        let status = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        // An already-initialised STA is valid for the shell-link read operation.
        if status.0 == 0x80010106u32 as i32 {
            return Ok(Self {
                uninitialise: false,
                _thread_affine: PhantomData,
            });
        }
        status.ok().map_err(|_| RouterError::WindowsFailure)?;
        Ok(Self {
            uninitialise: true,
            _thread_affine: PhantomData,
        })
    }
}
impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.uninitialise {
            unsafe { CoUninitialize() };
        }
    }
}

#[derive(Clone, Debug)]
pub struct NativeApp {
    pub id: String,
    pub start_url: String,
    pub shortcut: PathBuf,
}

pub fn parse(bytes: &[u8], programs: &Path) -> Result<Vec<NativeApp>> {
    let value = strict_json(bytes)?;
    let tabs = value
        .get("taskbarTabs")
        .and_then(|v| v.as_array())
        .filter(|v| v.len() <= 64)
        .ok_or(RouterError::NativeRegistrationInvalid)?;
    let mut counts = HashMap::new();
    for tab in tabs {
        if let Some(id) = tab.get("id").and_then(|v| v.as_str()) {
            *counts.entry(id.to_ascii_lowercase()).or_insert(0) += 1;
        }
    }
    let mut apps = Vec::new();
    for tab in tabs {
        let Some(id) = tab
            .get("id")
            .and_then(|v| v.as_str())
            .filter(|id| uuid(id) && counts.get(&id.to_ascii_lowercase()) == Some(&1))
        else {
            continue;
        };
        let Some(start) = tab.get("startUrl").and_then(|v| v.as_str()).filter(|v| {
            matches!(
                *v,
                "https://www.youtube.com/" | "https://www.youtube.com/?feature=ytca"
            )
        }) else {
            continue;
        };
        let scope_ok = tab
            .get("scopes")
            .and_then(|v| v.as_array())
            .is_some_and(|v| {
                v.len() == 1
                    && v[0].get("hostname").and_then(|v| v.as_str()) == Some("www.youtube.com")
                    && v[0].get("prefix").and_then(|v| v.as_str()) == Some("/")
            });
        if !scope_ok || tab.get("userContextId").and_then(|v| v.as_i64()) != Some(0) {
            continue;
        };
        let Some(relative) = tab
            .get("shortcutRelativePath")
            .and_then(|v| v.as_str())
            .filter(|v| {
                !v.is_empty()
                    && v.len() <= 1024
                    && !v.chars().any(char::is_control)
                    && !v.contains(':')
                    && !v.starts_with(['\\', '/'])
            })
        else {
            continue;
        };
        if relative
            .split(['\\', '/'])
            .any(|part| part.is_empty() || part == "." || part == "..")
            || !relative.to_ascii_lowercase().ends_with(".lnk")
        {
            continue;
        };
        let shortcut = programs.join(relative.replace('/', "\\"));
        if !paths::within(&shortcut, programs) {
            continue;
        };
        apps.push(NativeApp {
            id: id.to_ascii_lowercase(),
            start_url: start.into(),
            shortcut,
        });
    }
    Ok(apps)
}

pub fn discover(profile: &BrowserProfile, roots: &KnownRoots) -> Result<Vec<NativeApp>> {
    let programs = roots
        .root("%APPDATA%")?
        .join(r"Microsoft\Windows\Start Menu\Programs");
    let bytes = read_bounded(
        &profile.directory.join(r"taskbartabs\taskbartabs.json"),
        2 * 1024 * 1024,
    )?;
    parse(&bytes, &programs)
}

pub fn arguments(app: &NativeApp, profile: &BrowserProfile) -> Vec<OsString> {
    vec![
        "-taskbar-tab".into(),
        app.id.clone().into(),
        "-new-window".into(),
        app.start_url.clone().into(),
        "-profile".into(),
        profile.directory.as_os_str().into(),
        "-container".into(),
        "0".into(),
    ]
}

fn arguments_match(actual: &[OsString], app: &NativeApp, profile: &BrowserProfile) -> bool {
    if actual.len() != 8 {
        return false;
    };
    let text: Option<Vec<_>> = actual.iter().map(|argument| argument.to_str()).collect();
    let Some(text) = text else { return false };
    text[0].eq_ignore_ascii_case("-taskbar-tab")
        && text[1].eq_ignore_ascii_case(&app.id)
        && text[2].eq_ignore_ascii_case("-new-window")
        && text[3] == app.start_url
        && text[4].eq_ignore_ascii_case("-profile")
        && paths::normalise(text[5]).is_ok_and(|path| paths::equal(&path, &profile.directory))
        && text[6].eq_ignore_ascii_case("-container")
        && text[7] == "0"
}

pub(crate) fn split_arguments(value: &str) -> Result<Vec<OsString>> {
    use windows_sys::Win32::{Foundation::LocalFree, UI::Shell::CommandLineToArgvW};
    let input = wide(format!("browser.exe {value}"));
    let mut count = 0;
    let argv = unsafe { CommandLineToArgvW(input.as_ptr(), &mut count) };
    if argv.is_null() || !(1..=32).contains(&count) {
        if !argv.is_null() {
            unsafe {
                LocalFree(argv.cast());
            }
        }
        return Err(RouterError::NativeRegistrationInvalid);
    }
    let mut result = Vec::new();
    for pointer in unsafe { std::slice::from_raw_parts(argv, count as usize) }
        .iter()
        .skip(1)
    {
        let mut length = 0;
        while length < 16384 && unsafe { *(*pointer).add(length) } != 0 {
            length += 1;
        }
        if length == 16384 {
            unsafe {
                LocalFree(argv.cast());
            }
            return Err(RouterError::NativeRegistrationInvalid);
        }
        result.push(OsString::from_wide(unsafe {
            std::slice::from_raw_parts(*pointer, length)
        }));
    }
    unsafe {
        LocalFree(argv.cast());
    }
    Ok(result)
}

pub fn validate(
    browser: &BrowserInstallation,
    profile: &BrowserProfile,
    id: &str,
    roots: &KnownRoots,
) -> Result<NativeApp> {
    if !browser.kind.gecko() || !uuid(id) {
        return Err(RouterError::NativeRegistrationInvalid);
    };
    let mut matches = discover(profile, roots)?
        .into_iter()
        .filter(|app| app.id.eq_ignore_ascii_case(id));
    let app = matches
        .next()
        .ok_or(RouterError::NativeRegistrationInvalid)?;
    if matches.next().is_some() {
        return Err(RouterError::NativeRegistrationInvalid);
    };
    paths::no_redirected_ancestors(&app.shortcut)?;
    if !app.shortcut.is_file() {
        return Err(RouterError::NativeRegistrationInvalid);
    };
    let _com = ComApartment::new()?;
    let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }
        .map_err(|_| RouterError::NativeRegistrationInvalid)?;
    let persist: IPersistFile = link
        .cast()
        .map_err(|_| RouterError::NativeRegistrationInvalid)?;
    unsafe { persist.Load(PCWSTR(wide(&app.shortcut).as_ptr()), STGM_READ) }
        .map_err(|_| RouterError::NativeRegistrationInvalid)?;
    let mut target = [0u16; 4096];
    let mut args = [0u16; 16384];
    unsafe { link.GetPath(&mut target, ptr::null_mut(), 0) }
        .map_err(|_| RouterError::NativeRegistrationInvalid)?;
    unsafe { link.GetArguments(&mut args) }.map_err(|_| RouterError::NativeRegistrationInvalid)?;
    let target = String::from_utf16(
        &target[..target
            .iter()
            .position(|v| *v == 0)
            .ok_or(RouterError::NativeRegistrationInvalid)?],
    )
    .map_err(|_| RouterError::NativeRegistrationInvalid)?;
    let args = String::from_utf16(
        &args[..args
            .iter()
            .position(|v| *v == 0)
            .ok_or(RouterError::NativeRegistrationInvalid)?],
    )
    .map_err(|_| RouterError::NativeRegistrationInvalid)?;
    if !paths::equal(&paths::normalise(&target)?, &browser.executable)
        || !arguments_match(&split_arguments(&args)?, &app, profile)
    {
        return Err(RouterError::NativeRegistrationInvalid);
    };
    Ok(app)
}

#[cfg(test)]
mod tests {
    use super::*;
    const VALID: &str = r#"{"taskbarTabs":[{"id":"01234567-89ab-cdef-0123-456789abcdef","startUrl":"https://www.youtube.com/?feature=ytca","shortcutRelativePath":"Firefox Web Apps\\YouTube.lnk","scopes":[{"hostname":"www.youtube.com","prefix":"/"}],"userContextId":0}]}"#;
    #[test]
    fn native_registration_requires_youtube_only_scope_and_safe_shortcut() {
        let root = Path::new(r"C:\Programs");
        assert_eq!(parse(VALID.as_bytes(), root).unwrap().len(), 1);
        for bad in [
            VALID.replace("www.youtube.com", "evil.example"),
            VALID.replace("\"prefix\":\"/\"", "\"prefix\":\"/watch\""),
            VALID.replace("\"userContextId\":0", "\"userContextId\":1"),
            VALID.replace("Firefox Web Apps\\\\YouTube.lnk", "..\\\\YouTube.lnk"),
            VALID.replace("01234567-89ab-cdef-0123-456789abcdef", "invalid"),
        ] {
            assert!(parse(bad.as_bytes(), root).unwrap().is_empty());
        }
        assert!(parse(br#"{"taskbarTabs":[],"taskbarTabs":[]}"#, root).is_err());
    }
    #[test]
    fn shortcut_arguments_do_not_merge_profile_paths_or_options() {
        let args=split_arguments(r#""-taskbar-tab" "id" "-new-window" "https://www.youtube.com/" "-profile" "C:\Browser Data\Profile" "-container" "0""#).unwrap();
        assert_eq!(args.len(), 8);
        assert_eq!(args[5], r"C:\Browser Data\Profile");
    }
    #[test]
    fn shortcut_requires_the_exact_app_profile_and_argument_set() {
        let app = parse(VALID.as_bytes(), Path::new(r"C:\Programs"))
            .unwrap()
            .remove(0);
        let profile = BrowserProfile {
            name: "Test".into(),
            directory: r"C:\Browser Data\Profile".into(),
            user_data: r"C:\Browser Data\Profile".into(),
            chromium_name: None,
        };
        let mut args = arguments(&app, &profile);
        assert!(arguments_match(&args, &app, &profile));
        args[5] = "c:/Browser Data/Profile".into();
        assert!(arguments_match(&args, &app, &profile));
        args[5] = r"C:\Another Profile".into();
        assert!(!arguments_match(&args, &app, &profile));
        args = arguments(&app, &profile);
        args.push("--unexpected".into());
        assert!(!arguments_match(&args, &app, &profile));
        args = arguments(&app, &profile);
        args[3] = "https://www.youtube.com/watch?v=other".into();
        assert!(!arguments_match(&args, &app, &profile));
    }
}
