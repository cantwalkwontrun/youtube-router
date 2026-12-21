//! Native tray and locally bundled WebView2 onboarding, on one UI message loop.
use crate::{
    Result, RouterError, activation,
    audio_bridge::AudioBridge,
    audio_setup,
    diagnostics::{self, Event},
    discovery,
    extensions::ExtensionEntry,
    launch,
    model::*,
    native::{self, wide},
    native_app, onboarding,
    onboarding_host::{self, WizardHost},
    owned_profiles,
    paths::KnownRoots,
    profile_management, profile_registry,
    runtime::Runtime,
    setup::SetupAction,
    shell_integration,
    startup::Intent,
    store,
    tray_menu::{Glyph, Popup},
    updates,
};
use std::{cell::RefCell, mem, ptr};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::{Dwm::*, Gdi::*},
    System::{DataExchange::*, LibraryLoader::*, Memory::*},
    UI::{
        Controls::{BST_CHECKED, BST_UNCHECKED},
        HiDpi::*,
        Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled},
        Shell::*,
        WindowsAndMessaging::*,
    },
};

const CLASS: &str = "YouTubeWindowRouterRustPrototype.Settings";
const CAPTION: &str = "YouTube Router";
const TRAY_MESSAGE: u32 = WM_APP + 1;
const BROWSER: usize = 101;
const PROFILE: usize = 102;
const REFRESH: usize = 103;
const SAVE: usize = 104;
const OPEN: usize = 105;
const WARNING: usize = 106;
const STATUS: usize = 107;
const CREATE_BLANK: usize = 108;
const TAMPERMONKEY: usize = 109;
const MASTER_SUITE: usize = 110;
const EXTENSIONS: usize = 111;
const NATIVE_MODE: usize = 112;
const EXTENSION_MENU: usize = 1000;
const SETTINGS: usize = 201;
const ABOUT: usize = 202;
const EXIT: usize = 203;
const STOP_ONLY: usize = 218;
const STOP_FOR_UPDATE: usize = 220;
const REPAIR_PIN: usize = 219;
const MANAGER_MENU: usize = 204;
const HEALTH_TIMER: usize = 1;
const AUDIO: usize = 205;
const AUDIO_ENABLE: usize = 206;
const AUDIO_PAIR: usize = 207;
const AUDIO_COMPANION: usize = 208;
const AUDIO_STATUS: usize = 209;
const TROUBLESHOOTING: usize = 210;
const HIDE_WINDOW: usize = 211;
const PROFILES: usize = 212;
const STARTUP: usize = 213;
const COPY_DIAGNOSTICS: usize = 214;
const OPEN_LOG: usize = 215;
const UPDATE: usize = 216;
const DAILY: usize = 217;
const UPDATE_TIMER: usize = 2;
const PROFILE_MENU: usize = 2000;
struct UiState {
    window: HWND,
    roots: KnownRoots,
    catalog: Vec<BrowserInstallation>,
    saved: Option<BrowserSelection>,
    selection_error: Option<RouterError>,
    controls: Vec<(HWND, i32, i32, i32, i32)>,
    font: HFONT,
    // Retain the WM_SETICON handle for the lifetime of this window.
    _window_icon: Icon,
    tray_icon: Icon,
    tray_active: bool,
    taskbar_created: u32,
    runtime: Option<Runtime>,
    audio: Option<AudioBridge>,
    extension_entries: Vec<ExtensionEntry>,
    profile_entries: Vec<profile_registry::NamedSetup>,
    routing_warning: bool,
    last_click: Option<std::time::Instant>,
    wizard: Option<WizardHost>,
    modern_visible: bool,
    wizard_busy: bool,
    pending_action: Option<usize>,
    pending_host: bool,
    pending_resize: bool,
    pending_profile: Option<String>,
}
thread_local! { static UI: RefCell<Option<UiState>> = const { RefCell::new(None) }; }

impl UiState {
    fn healthy(&self) -> bool {
        self.tray_active
            && self.selection_error.is_none()
            && self.saved.as_ref().is_some_and(|s| {
                if self.runtime.is_some()
                    || (s.browser_kind == BrowserKind::Firefox && s.web_app_id.is_some())
                {
                    self.runtime.as_ref().is_some_and(Runtime::healthy)
                } else {
                    self.runtime.is_none()
                }
            })
    }
    fn status(&self) -> &'static str {
        match (self.healthy(), self.saved.is_some(), self.runtime.is_some()) {
            (true, _, true)
                if self
                    .saved
                    .as_ref()
                    .is_some_and(|s| s.browser_kind == BrowserKind::Zen) =>
            {
                "Zen routing active (WIP)"
            }
            (true, _, true) => "Firefox routing active",
            (true, _, false) => "Ready to launch",
            (false, false, _) => "Choose a browser and profile",
            _ => "Routing unavailable",
        }
    }
    fn report(&self) -> String {
        serde_json::json!({
            "version":env!("CARGO_PKG_VERSION"), "status":self.status(),
            "healthy":self.healthy(), "browser":self.saved.as_ref().map(|s|s.browser_kind),
            "routing":self.runtime.as_ref().map(Runtime::diagnostics),
            "privacy":"privacy-v1"
        })
        .to_string()
    }
}

fn accept_click(
    last: &mut Option<std::time::Instant>,
    now: std::time::Instant,
    interval: std::time::Duration,
) -> bool {
    last.replace(now)
        .is_none_or(|previous| now.saturating_duration_since(previous) > interval)
}

fn window() -> HWND {
    UI.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|state| state.window)
            .unwrap_or(ptr::null_mut())
    })
}
fn control(id: usize) -> HWND {
    unsafe { GetDlgItem(window(), id as i32) }
}
fn text(handle: HWND, value: &str) {
    unsafe {
        SetWindowTextW(handle, wide(value).as_ptr());
    }
}
use crate::onboarding_host::update_dialog::{Prompt, prompt};

fn message(value: &str, flags: MESSAGEBOX_STYLE) {
    // Never retain a Rust state borrow while a modal Win32 loop can re-enter us.
    let owner = window();
    let kind = if flags == MB_ICONWARNING {
        Prompt::Warning
    } else {
        Prompt::Info
    };
    if prompt(owner, kind, value).is_some() {
        return;
    }
    unsafe {
        MessageBoxW(
            owner,
            wide(value).as_ptr(),
            wide(CAPTION).as_ptr(),
            MB_OK | flags,
        );
    }
}
pub fn notify_error(error: RouterError) {
    message(error.message(), MB_ICONWARNING);
}
fn confirm(value: &str) -> bool {
    if let Some(choice) = prompt(window(), Prompt::Confirm, value) {
        return choice;
    }
    unsafe {
        MessageBoxW(
            window(),
            wide(value).as_ptr(),
            wide(CAPTION).as_ptr(),
            MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
        ) == IDYES
    }
}
fn chosen_browser() -> Result<(KnownRoots, BrowserInstallation)> {
    let index = combo_index(BROWSER).ok_or(RouterError::InvalidSelection)?;
    UI.with(|slot| {
        let state = slot.borrow();
        let state = state.as_ref().ok_or(RouterError::WindowsFailure)?;
        let browser = state
            .catalog
            .get(index)
            .ok_or(RouterError::InvalidSelection)?
            .clone();
        Ok((state.roots.clone(), browser))
    })
}
fn combo_index(id: usize) -> Option<usize> {
    let index = unsafe { SendMessageW(control(id), CB_GETCURSEL, 0, 0) };
    (index >= 0).then_some(index as usize)
}
fn selection() -> Result<(KnownRoots, BrowserInstallation, BrowserProfile)> {
    let b = combo_index(BROWSER).ok_or(RouterError::InvalidSelection)?;
    let p = combo_index(PROFILE).ok_or(RouterError::InvalidSelection)?;
    UI.with(|slot| {
        let state = slot.borrow();
        let state = state.as_ref().ok_or(RouterError::WindowsFailure)?;
        let browser = state
            .catalog
            .get(b)
            .ok_or(RouterError::InvalidSelection)?
            .clone();
        let profile = browser
            .profiles
            .get(p)
            .ok_or(RouterError::InvalidSelection)?
            .clone();
        Ok((state.roots.clone(), browser, profile))
    })
}
fn selection_record(
    roots: &KnownRoots,
    browser: &BrowserInstallation,
    profile: &BrowserProfile,
) -> Result<BrowserSelection> {
    let mut record = launch::selection_for(browser, profile, roots)?;
    if unsafe { SendMessageW(control(NATIVE_MODE), BM_GETCHECK, 0, 0) } == BST_CHECKED as isize {
        let apps = native_app::discover(profile, roots)?;
        if apps.len() != 1 {
            return Err(RouterError::NativeRegistrationInvalid);
        };
        native_app::validate(browser, profile, &apps[0].id, roots)?;
        record.web_app_id = Some(apps[0].id.clone());
    }
    Ok(record)
}
fn update_buttons() {
    let readable = UI.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_some_and(|state| state.selection_error.is_none())
    });
    let selected = selection().ok();
    let label = match selected.as_ref() {
        Some((roots, browser, profile)) if browser.kind == BrowserKind::Zen => {
            if owned_profiles::zen_routing_ready(profile, roots) {
                "Native YouTube app with Zen routing (WIP)"
            } else {
                "Native YouTube app (launch only)"
            }
        }
        _ => "Native YouTube app",
    };
    text(control(NATIVE_MODE), label);
    let native_available = selected.as_ref().is_some_and(|(roots, browser, profile)| {
        browser.kind.gecko()
            && native_app::discover(profile, roots).is_ok_and(|apps| {
                apps.len() == 1
                    && native_app::validate(browser, profile, &apps[0].id, roots).is_ok()
            })
    });
    unsafe {
        EnableWindow(control(NATIVE_MODE), (readable && native_available) as i32);
        if !native_available {
            SendMessageW(control(NATIVE_MODE), BM_SETCHECK, BST_UNCHECKED as usize, 0);
        }
    }
    let valid = readable && selected.is_some();
    let current = selected
        .and_then(|(roots, browser, profile)| selection_record(&roots, &browser, &profile).ok());
    let saved = UI.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_some_and(|state| readable && state.saved.is_some() && state.saved == current)
    });
    unsafe {
        EnableWindow(control(SAVE), valid as i32);
        EnableWindow(control(OPEN), saved as i32);
        EnableWindow(
            control(CREATE_BLANK),
            (readable && chosen_browser().is_ok()) as i32,
        );
        for id in [TAMPERMONKEY, MASTER_SUITE, EXTENSIONS] {
            EnableWindow(control(id), saved as i32);
        }
    }
}
fn fill_profiles(preferred: Option<&BrowserSelection>) {
    unsafe {
        SendMessageW(
            control(NATIVE_MODE),
            BM_SETCHECK,
            if preferred.is_some_and(|v| v.web_app_id.is_some()) {
                BST_CHECKED as usize
            } else {
                BST_UNCHECKED as usize
            },
            0,
        );
    }
    let browser = combo_index(BROWSER).and_then(|index| {
        UI.with(|slot| {
            slot.borrow()
                .as_ref()
                .and_then(|state| state.catalog.get(index).cloned())
        })
    });
    let combo = control(PROFILE);
    unsafe {
        SendMessageW(combo, CB_RESETCONTENT, 0, 0);
    }
    if let Some(browser) = browser {
        for profile in &browser.profiles {
            unsafe {
                SendMessageW(
                    combo,
                    CB_ADDSTRING,
                    0,
                    wide(&profile.name).as_ptr() as isize,
                );
            }
        }
        if let Some(saved) = preferred {
            let roots = UI.with(|slot| slot.borrow().as_ref().map(|state| state.roots.clone()));
            if let Some(roots) = roots
                && let Ok(path) = roots.decode(&saved.profile_directory)
                && let Some(index) = browser
                    .profiles
                    .iter()
                    .position(|p| crate::paths::equal(&p.directory, &path))
            {
                unsafe {
                    SendMessageW(combo, CB_SETCURSEL, index, 0);
                }
            }
        }
        text(control(WARNING), browser.kind.warning());
        unsafe {
            EnableWindow(combo, (!browser.profiles.is_empty()) as i32);
        }
    } else {
        text(
            control(WARNING),
            "Choose a browser, then create a blank YouTube profile (recommended), or explicitly link an existing one. No sign-ins, cookies, passwords or extensions are copied.",
        );
        unsafe {
            EnableWindow(combo, 0);
        }
    }
    update_buttons();
}
fn refresh() {
    let Some(roots) = UI.with(|slot| slot.borrow().as_ref().map(|state| state.roots.clone()))
    else {
        return;
    };
    let catalog = discovery::discover(&roots);
    let (saved, selection_error) = store::load_status(store::load(&roots));
    let changed = UI.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_some_and(|state| state.saved != saved || selection_error.is_some())
    });
    if changed {
        let mut previous = UI.with(|slot| {
            slot.borrow_mut()
                .as_mut()
                .and_then(|state| state.runtime.take())
        });
        if let Some(runtime) = previous.as_mut()
            && let Err(error) = runtime.stop()
        {
            UI.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    state.runtime = previous;
                    state.selection_error = Some(error);
                }
            });
            update_buttons();
            text(
                control(STATUS),
                "Native routing could not be stopped safely. The active selection has not changed. Restore any router-minimised window, then refresh or exit/reopen the Rust router.",
            );
            return;
        }
        drop(previous);
    }
    UI.with(|slot| {
        if let Some(state) = slot.borrow_mut().as_mut() {
            state.catalog = catalog.clone();
            state.saved = saved.clone();
            state.selection_error = selection_error;
        }
    });
    let combo = control(BROWSER);
    unsafe {
        SendMessageW(combo, CB_RESETCONTENT, 0, 0);
    }
    for browser in &catalog {
        unsafe {
            SendMessageW(
                combo,
                CB_ADDSTRING,
                0,
                wide(browser.kind.name()).as_ptr() as isize,
            );
        }
    }
    let valid = saved
        .as_ref()
        .filter(|saved| launch::validate_selection(saved, &catalog, &roots).is_ok());
    if let Some(saved) = valid {
        if let Ok(path) = roots.decode(&saved.executable_path)
            && let Some(index) = catalog.iter().position(|b| {
                b.kind == saved.browser_kind && crate::paths::equal(&b.executable, &path)
            })
        {
            unsafe {
                SendMessageW(combo, CB_SETCURSEL, index, 0);
            }
        }
    } else {
        UI.with(|slot| {
            if let Some(state) = slot.borrow_mut().as_mut() {
                state.saved = None;
            }
        });
    }
    fill_profiles(valid);
    text(
        control(STATUS),
        if selection_error.is_some() {
            store::RECOVERY_MESSAGE
        } else if catalog.is_empty() {
            "No recognised browser found. Nothing has been linked or launched."
        } else if native::legacy_router_running() {
            "Existing router detected. It is untouched; exit it before testing prototype launches."
        } else if valid.is_some() {
            "Saved selection validated. New window opens only when requested."
        } else {
            "Not configured. Choose a browser, create a blank profile (or link an existing one), then save."
        },
    );
}
fn save_selection() {
    let result = (|| {
        if UI.with(|slot| {
            slot.borrow()
                .as_ref()
                .is_some_and(|state| state.selection_error.is_some())
        }) {
            text(control(STATUS), store::RECOVERY_MESSAGE);
            return Err(RouterError::StorageUnavailable);
        }
        let (roots, browser, profile) = selection()?;
        let saved = selection_record(&roots, &browser, &profile)?;
        let mut previous_runtime = UI.with(|slot| {
            slot.borrow_mut()
                .as_mut()
                .and_then(|state| state.runtime.take())
        });
        if let Some(runtime) = previous_runtime.as_mut()
            && let Err(error) = runtime.stop()
        {
            UI.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    state.runtime = previous_runtime;
                }
            });
            return Err(error);
        };
        drop(previous_runtime);
        let previous = UI.with(|slot| slot.borrow().as_ref().and_then(|state| state.saved.clone()));
        let change = (|| -> Result<Option<Runtime>> {
            let runtime = Runtime::start(&saved, &roots)?;
            if let Some(runtime) = &runtime {
                runtime.activate();
                runtime.await_healthy()?;
            }
            onboarding::save_explicit_selection(&saved, &roots)?;
            Ok(runtime)
        })();
        let runtime = match change {
            Ok(runtime) => runtime,
            Err(error) => {
                let restored = previous
                    .as_ref()
                    .and_then(|selection| Runtime::start(selection, &roots).ok().flatten());
                if let Some(runtime) = &restored {
                    runtime.activate();
                }
                UI.with(|slot| {
                    if let Some(state) = slot.borrow_mut().as_mut() {
                        state.runtime = restored;
                    }
                });
                return Err(error);
            }
        };
        UI.with(|slot| {
            if let Some(state) = slot.borrow_mut().as_mut() {
                state.saved = Some(saved);
                state.runtime = runtime;
                state.routing_warning = false;
            }
        });
        Ok(())
    })();
    match result {
        Ok(()) => {
            diagnostics::record(Event::ProfileChanged);
            let status = UI.with(|slot| {
                slot.borrow()
                    .as_ref()
                    .map(UiState::status)
                    .unwrap_or("Selection saved")
            });
            text(control(STATUS), status);
            update_buttons();
            unsafe {
                SetTimer(window(), HEALTH_TIMER, 1000, None);
            }
        }
        Err(error) => notify_error(error),
    }
}
fn show_troubleshooting() {
    if defer_action(TROUBLESHOOTING) {
        return;
    }
    let Some(_activity) = WizardActivity::begin() else {
        return;
    };
    let handle = window();
    let wizard = UI.with(|slot| {
        slot.borrow_mut()
            .as_mut()
            .and_then(|state| state.wizard.take())
    });
    drop(wizard);
    let controls = UI.with(|slot| {
        let mut state = slot.borrow_mut();
        state
            .as_mut()
            .map(|state| {
                state.modern_visible = false;
                state.controls.clone()
            })
            .unwrap_or_default()
    });
    unsafe {
        for (child, ..) in controls {
            ShowWindow(child, SW_SHOW);
        }
        let dpi = GetDpiForWindow(handle).max(96) as i32;
        SetWindowPos(
            handle,
            ptr::null_mut(),
            0,
            0,
            700 * dpi / 96,
            670 * dpi / 96,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
        ShowWindow(handle, SW_SHOW);
        SetForegroundWindow(handle);
    }
}
// WebView construction and script callbacks may pump the Win32 queue. Never
// hold the thread-local UI RefCell borrow whilst calling into the renderer.
// Defer re-entrant UI actions until the temporarily owned host is returned.
struct WizardActivity;
impl WizardActivity {
    fn begin() -> Option<Self> {
        UI.with(|slot| {
            let mut state = slot.borrow_mut();
            let state = state.as_mut()?;
            if state.wizard_busy {
                return None;
            }
            state.wizard_busy = true;
            Some(Self)
        })
    }
}
impl Drop for WizardActivity {
    fn drop(&mut self) {
        let pending = UI.with(|slot| {
            let mut state = slot.borrow_mut();
            let state = state.as_mut()?;
            state.wizard_busy = false;
            Some((
                state.window,
                state.pending_action.take(),
                mem::take(&mut state.pending_host),
                mem::take(&mut state.pending_resize),
                state.pending_profile.take(),
            ))
        });
        if let Some((window, action, host, resize, profile)) = pending {
            unsafe {
                if let Some(action) = action {
                    PostMessageW(window, WM_COMMAND, action, 0);
                }
                if host {
                    PostMessageW(window, onboarding_host::HOST_MESSAGE, 0, 0);
                }
                if resize {
                    PostMessageW(window, WM_SIZE, 0, 0);
                }
                if let Some((wp, lp)) = profile.as_deref().and_then(activation::encode_profile) {
                    PostMessageW(window, activation::ACTIVATE_PROFILE_MESSAGE, wp, lp);
                }
            }
        }
    }
}
fn defer_action(id: usize) -> bool {
    UI.with(|slot| {
        let mut state = slot.borrow_mut();
        let Some(state) = state.as_mut() else {
            return false;
        };
        if !state.wizard_busy {
            return false;
        }
        // Exiting takes priority over another click while WebView2 is busy.
        if !matches!(
            state.pending_action,
            Some(EXIT | STOP_ONLY | STOP_FOR_UPDATE)
        ) {
            state.pending_action = Some(id);
        }
        true
    })
}
fn with_wizard<T>(operation: impl FnOnce(&mut WizardHost) -> T) -> Option<T> {
    let _activity = WizardActivity::begin()?;
    let mut wizard = UI.with(|slot| {
        slot.borrow_mut()
            .as_mut()
            .and_then(|state| state.wizard.take())
    })?;
    let value = operation(&mut wizard);
    let mut returned = Some(wizard);
    UI.with(|slot| {
        if let Some(state) = slot.borrow_mut().as_mut() {
            state.wizard = returned.take();
        }
    });
    drop(returned);
    Some(value)
}
fn size_wizard() {
    if UI.with(|slot| {
        let mut state = slot.borrow_mut();
        state.as_mut().is_some_and(|state| {
            if state.wizard_busy {
                state.pending_resize = true;
                return true;
            }
            false
        })
    }) {
        return;
    }
    let mut bounds: RECT = unsafe { mem::zeroed() };
    unsafe {
        GetClientRect(window(), &mut bounds);
    }
    with_wizard(|wizard| {
        let _ = wizard.set_bounds(bounds.right, bounds.bottom);
    });
}
fn modern_mode() -> bool {
    UI.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_some_and(|state| state.modern_visible)
    })
}
fn minimum_wizard_size(dpi: u32, work_width: i32, work_height: i32) -> (i32, i32) {
    let dpi = dpi.max(96) as i32;
    (
        (780 * dpi / 96).min((work_width - 24).max(1)),
        (620 * dpi / 96).min((work_height - 24).max(1)),
    )
}
fn show_settings() {
    if defer_action(SETTINGS) {
        return;
    }
    let handle = window();
    let roots = UI.with(|slot| slot.borrow().as_ref().map(|state| state.roots.clone()));
    let Some(roots) = roots else {
        return;
    };
    let missing = UI.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_some_and(|state| state.wizard.is_none())
    });
    if missing {
        let Some(_activity) = WizardActivity::begin() else {
            return;
        };
        match WizardHost::new(handle, roots) {
            Ok(wizard) => UI.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    state.wizard = Some(wizard);
                }
            }),
            Err(error) => {
                message(
                    &format!(
                        "The setup interface could not start. Your profiles and settings have not been changed.\n\n{error}"
                    ),
                    MB_ICONWARNING,
                );
                return;
            }
        }
    }
    let controls = UI.with(|slot| {
        let mut state = slot.borrow_mut();
        state
            .as_mut()
            .map(|state| {
                state.modern_visible = true;
                state.controls.clone()
            })
            .unwrap_or_default()
    });
    unsafe {
        for (child, ..) in controls {
            ShowWindow(child, SW_HIDE);
        }
        let dpi = GetDpiForWindow(handle).max(96) as i32;
        let monitor = MonitorFromWindow(handle, MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFO = mem::zeroed();
        info.cbSize = mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(monitor, &mut info) != 0 {
            let width = (1000 * dpi / 96).min(info.rcWork.right - info.rcWork.left - 24);
            let height = (760 * dpi / 96).min(info.rcWork.bottom - info.rcWork.top - 24);
            let left = info.rcWork.left + (info.rcWork.right - info.rcWork.left - width) / 2;
            let top = info.rcWork.top + (info.rcWork.bottom - info.rcWork.top - height) / 2;
            SetWindowPos(
                handle,
                ptr::null_mut(),
                left,
                top,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        ShowWindow(handle, SW_SHOW);
        SetForegroundWindow(handle);
    }
    size_wizard();
    with_wizard(|wizard| {
        let _ = wizard.resume();
        let _ = wizard.set_visible(true);
        let _ = wizard.focus();
    });
    unsafe {
        PostMessageW(handle, onboarding_host::HOST_MESSAGE, 0, 0);
    }
}
fn report_wizard_error(error: RouterError) {
    show_settings();
    with_wizard(|wizard| {
        let _ = wizard.report_error(error.message().into());
    });
}
fn show_profiles() {
    if defer_action(PROFILES) {
        return;
    }
    show_settings();
    with_wizard(|wizard| {
        let _ = wizard.show_profiles();
    });
}

fn open_profile(id: &str) {
    if !profile_registry::valid_id(id) {
        return;
    }
    if UI.with(|slot| {
        let mut state = slot.borrow_mut();
        if let Some(state) = state.as_mut()
            && state.wizard_busy
        {
            state.pending_profile = Some(id.into());
            return true;
        }
        false
    }) {
        // IDs are immutable bindings; never queue a menu index that could change.
        return;
    }
    let roots = UI.with(|slot| slot.borrow().as_ref().map(|state| state.roots.clone()));
    if let Some(roots) = roots
        && let Err(error) = profile_management::launch(id, &roots)
    {
        notify_error(error)
    }
}

fn sync_manager_default() {
    let selected = UI.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|state| (state.roots.clone(), state.saved.clone()))
    });
    let Some((roots, previous)) = selected else {
        return;
    };
    let changed = store::load(&roots).is_ok_and(|current| current != previous);
    if changed {
        refresh(); // Stops the old profile's routing before changing its binding.
        if let Err(error) = start_saved_runtime() {
            notify_error(error)
        }
    }
}
fn start_saved_runtime() -> Result<()> {
    let selected = UI.with(|slot| {
        slot.borrow()
            .as_ref()
            .and_then(|state| Some((state.roots.clone(), state.saved.clone()?)))
    });
    if let Some((roots, saved)) = selected {
        // Finish can be used again from settings. Never install a second set of
        // native hooks over an existing runtime, including after a profile change.
        let mut previous = UI.with(|slot| {
            slot.borrow_mut()
                .as_mut()
                .and_then(|state| state.runtime.take())
        });
        if let Some(runtime) = previous.as_mut()
            && let Err(error) = runtime.stop()
        {
            UI.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    state.runtime = previous;
                }
            });
            return Err(error);
        }
        drop(previous);
        let runtime = Runtime::start(&saved, &roots)?;
        if let Some(runtime) = &runtime {
            runtime.activate();
            runtime.await_healthy()?;
            diagnostics::record(Event::RoutingActive);
        }
        UI.with(|slot| {
            if let Some(state) = slot.borrow_mut().as_mut() {
                state.runtime = runtime;
            }
        });
        unsafe {
            SetTimer(window(), HEALTH_TIMER, 1000, None);
        }
    }
    Ok(())
}
fn wizard_events() {
    if UI.with(|slot| {
        let mut state = slot.borrow_mut();
        state.as_mut().is_some_and(|state| {
            if state.wizard_busy {
                state.pending_host = true;
                return true;
            }
            false
        })
    }) {
        return;
    }
    let handled = with_wizard(|wizard| {
        let was_manager = wizard.showing_profiles();
        let outcome = wizard.handle_messages();
        (outcome, was_manager || wizard.showing_profiles())
    });
    if handled.is_some_and(|(_, manager)| manager) {
        sync_manager_default();
    }
    let outcome = handled.map(|(outcome, _)| outcome);
    match outcome {
        Some(onboarding::Outcome::Finished) => {
            refresh();
            if let Err(error) = start_saved_runtime().and_then(|_| try_open_window()) {
                report_wizard_error(error);
            } else {
                unsafe {
                    ShowWindow(window(), SW_HIDE);
                }
            }
        }
        Some(onboarding::Outcome::Advanced) => show_troubleshooting(),
        _ => (),
    }
}
fn create_blank_profile() {
    let result = (|| {
        let (roots, browser) = chosen_browser()?;
        if !confirm(&format!(
            "Create a blank YouTube profile for {}?\n\nIt starts empty. No sign-ins, cookies, passwords, extensions or scripts are copied. You can sign into YouTube normally after opening it. Optional add-on setup can be skipped.\n\nThe new profile stays on disk if you cancel settings; existing profiles and windows remain untouched.",
            browser.kind.name()
        )) {
            return Ok(());
        }
        let fresh = discovery::discover(&roots);
        if !fresh.iter().any(|b| {
            b.kind == browser.kind && crate::paths::equal(&b.executable, &browser.executable)
        }) {
            return Err(RouterError::BrowserUnavailable);
        }
        let profile = owned_profiles::create_blank(browser.kind, &roots)?;
        let preferred = launch::selection_for(&browser, &profile, &roots)?;
        refresh();
        let index = UI
            .with(|slot| {
                slot.borrow().as_ref().and_then(|state| {
                    state.catalog.iter().position(|b| {
                        b.kind == browser.kind
                            && crate::paths::equal(&b.executable, &browser.executable)
                    })
                })
            })
            .ok_or(RouterError::BrowserUnavailable)?;
        unsafe {
            SendMessageW(control(BROWSER), CB_SETCURSEL, index, 0);
        }
        fill_profiles(Some(&preferred));
        text(
            control(STATUS),
            "Blank profile created. Save selection, then use optional setup or New window. Sign into YouTube normally; no credentials are handled by the router.",
        );
        Ok(())
    })();
    if let Err(error) = result {
        notify_error(error);
    }
}
fn optional_setup(action: SetupAction) {
    let result = (|| {
        let (roots, browser, profile) = selection()?;
        let current = selection_record(&roots, &browser, &profile)?;
        let matches = UI.with(|slot| {
            slot.borrow()
                .as_ref()
                .is_some_and(|state| state.saved.as_ref() == Some(&current))
        });
        if !matches {
            return Err(RouterError::InvalidSelection);
        }
        if !matches!(action, SetupAction::ManageExtensions)
            && !confirm(&action.confirmation(browser.kind)?)
        {
            text(
                control(STATUS),
                "Optional installation skipped. Choose New window to use YouTube normally, including account sign-in.",
            );
            return Ok(());
        }
        launch::launch_setup(&current, &roots, action)?;
        text(
            control(STATUS),
            "Browser-owned setup opened in the saved profile. No installation or permission approval is assumed; New window remains available without either add-on.",
        );
        Ok(())
    })();
    if let Err(error) = result {
        notify_error(error);
    }
}
fn try_open_window() -> Result<()> {
    let saved = UI.with(|slot| {
        slot.borrow().as_ref().and_then(|state| {
            state
                .saved
                .clone()
                .map(|saved| (state.roots.clone(), saved))
        })
    });
    let (roots, saved) = saved.ok_or(RouterError::InvalidSelection)?;
    let result = launch::launch(&saved, &roots);
    diagnostics::record(if result.is_ok() {
        Event::LaunchRequested
    } else {
        Event::LaunchFailed
    });
    result
}
fn open_window() {
    // COM may dispatch another window message during profile validation.
    let roots = UI.with(|slot| slot.borrow().as_ref().map(|state| state.roots.clone()));
    if roots.as_ref().is_none_or(onboarding::needs_setup) {
        show_settings();
        return;
    }
    if let Err(error) = try_open_window() {
        report_wizard_error(error);
    }
}
fn audio_enabled() -> bool {
    UI.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_some_and(|state| state.audio.is_some())
    })
}
fn toggle_audio() {
    if audio_enabled() {
        // Drop outside the UI borrow: cancellation may briefly wait for a worker.
        let bridge = UI.with(|slot| {
            slot.borrow_mut()
                .as_mut()
                .and_then(|state| state.audio.take())
        });
        drop(bridge);
        message(
            "Audio waveform previews are off. Any active scan was cancelled and the session pairing code has expired.",
            MB_ICONINFORMATION,
        );
        return;
    }
    let result = (|| -> std::result::Result<(), String> {
        let tools = audio_setup::discover_tools()?;
        if !confirm(&format!(
            "Enable experimental audio waveform previews for this session?\n\nThis starts an authenticated loopback connection on 127.0.0.1:47653. Nothing is exposed to other computers.\n\nOnly videos explicitly selected with Scan are analysed. Scans download the full lowest-quality audio track, use CPU and network bandwidth, and may affect playback. One scan at a time; six-hour video, 200 MiB and five-minute scan limits. No cookies, sign-ins or browser profiles are read.\n\nExisting tools:\n{}\n{}\n{}\n\nUse trusted tools only. Their filenames are checked, not their signatures. Requires the optional waveform companion in Tampermonkey. Off again when the Rust app exits. Enable now?",
            tools.yt_dlp.display(),
            tools.ffmpeg.display(),
            tools
                .node
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "No Node runtime found; some videos may be unavailable.".into())
        )) {
            return Ok(());
        }
        let bridge = AudioBridge::start(tools)?;
        UI.with(|slot| {
            if let Some(state) = slot.borrow_mut().as_mut() {
                state.audio = Some(bridge);
            }
        });
        message(
            "Audio waveform previews are enabled for this session only.\n\nImport waveform-companion.user.js into Tampermonkey in your chosen Rust-app browser profile. In the Audio previews menu, choose Copy pairing code. Then use the companion's Tampermonkey pairing command.\n\nThe main Suite, other profiles and current playback have not been changed.",
            MB_ICONINFORMATION,
        );
        Ok(())
    })();
    if let Err(error) = result {
        message(&error, MB_ICONWARNING);
    }
}
fn copy_audio_pairing() {
    let code = UI.with(|slot| {
        slot.borrow()
            .as_ref()
            .and_then(|state| state.audio.as_ref().map(|bridge| bridge.pairing_code()))
    });
    let Some(code) = code else {
        return;
    };
    let value = wide(&code);
    let copied = unsafe {
        let allocation = GlobalAlloc(GMEM_MOVEABLE, value.len() * mem::size_of::<u16>());
        if allocation.is_null() {
            false
        } else {
            let buffer = GlobalLock(allocation);
            if buffer.is_null() {
                GlobalFree(allocation);
                false
            } else {
                ptr::copy_nonoverlapping(value.as_ptr(), buffer.cast(), value.len());
                GlobalUnlock(allocation);
                let copied = if OpenClipboard(window()) != 0 {
                    let success =
                        EmptyClipboard() != 0 && !SetClipboardData(13, allocation).is_null();
                    CloseClipboard();
                    success
                } else {
                    false
                };
                if !copied {
                    GlobalFree(allocation);
                }
                copied
            }
        }
    };
    if copied {
        message(
            "Pairing code copied. Paste it only into the waveform companion's Tampermonkey pairing prompt, not into a webpage.\n\nThis code grants local audio-scan access until you disable previews or exit the Rust app. Replace the clipboard contents afterwards; Windows clipboard history may retain a copy.",
            MB_ICONINFORMATION,
        );
    } else {
        message(
            "The clipboard is unavailable. Nothing was copied. Try again after closing another clipboard operation.",
            MB_ICONWARNING,
        );
    }
}
fn show_audio_companion() {
    match audio_setup::companion_path() {
        Ok(path) => {
            if !confirm(
                "Show the waveform companion file in Explorer?\n\nImport waveform-companion.user.js using Tampermonkey's Utilities > Import from file in your chosen Rust-app browser profile. Inspect the permissions and confirm installation yourself. The companion is off by default and must be paired manually.\n\nThis does not update the main Suite or install anything automatically.",
            ) {
                return;
            }
            let folder = path.parent().unwrap();
            let result = unsafe {
                ShellExecuteW(
                    window(),
                    wide("open").as_ptr(),
                    wide(folder.as_os_str()).as_ptr(),
                    ptr::null(),
                    ptr::null(),
                    SW_SHOWNORMAL,
                )
            };
            if result as isize <= 32 {
                message(
                    "Explorer could not open the companion folder.",
                    MB_ICONWARNING,
                );
            }
        }
        Err(error) => message(&error, MB_ICONWARNING),
    }
}
fn audio_status() {
    let status = UI.with(|slot| {
        slot.borrow()
            .as_ref()
            .and_then(|state| state.audio.as_ref().map(|bridge| bridge.status()))
    });
    message(&status.unwrap_or_else(|| "Audio waveform previews are off. No listener or scan is running. Use Enable for this session to opt in.".into()), MB_ICONINFORMATION);
}
fn audio_popup(enabled: bool) -> Option<Popup> {
    let menu = Popup::new()?;
    menu.item(
        AUDIO_ENABLE,
        if enabled { Glyph::Stop } else { Glyph::Play },
        if enabled {
            "Disable audio previews"
        } else {
            "Enable for this session…"
        },
    );
    menu.state(
        AUDIO_PAIR,
        Glyph::Link,
        "Copy pairing code",
        if enabled { MFS_ENABLED } else { MFS_DISABLED },
    );
    menu.item(AUDIO_COMPANION, Glyph::Folder, "Show companion file…");
    menu.item(AUDIO_STATUS, Glyph::Diagnostic, "Scan status");
    Some(menu)
}

fn show_popup(menu: Popup) {
    let id = crate::tray_menu::track(window(), menu);
    if id > 0 {
        action(id as usize);
    }
}

enum PinResult {
    Checked(bool),
    Repaired(Result<()>),
}
thread_local! {
    static PIN_JOB: RefCell<Option<std::thread::JoinHandle<PinResult>>> = const { RefCell::new(None) };
    static PIN_MISMATCH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn check_pin(repair: bool) {
    let started = PIN_JOB.with(|slot| {
        let mut job = slot.borrow_mut();
        if job.is_some() {
            return false;
        }
        *job = std::thread::Builder::new()
            .spawn(move || {
                if repair {
                    PinResult::Repaired(shell_integration::repair_taskbar_pin())
                } else {
                    PinResult::Checked(shell_integration::taskbar_pin_mismatch())
                }
            })
            .ok();
        job.is_some()
    });
    if repair && !started {
        message(
            "The taskbar check is busy or unavailable. Try again shortly.",
            MB_ICONWARNING,
        );
    }
}

fn poll_pin() {
    let Some(job) = PIN_JOB.with(|slot| {
        let mut job = slot.borrow_mut();
        if job.as_ref().is_some_and(|thread| thread.is_finished()) {
            job.take()
        } else {
            None
        }
    }) else {
        return;
    };
    match job.join() {
        Ok(PinResult::Checked(mismatch)) => {
            if !PIN_MISMATCH.with(|state| state.replace(mismatch)) && mismatch {
                let mut data = notification(window(), ptr::null_mut());
                data.uFlags = NIF_INFO;
                data.dwInfoFlags = NIIF_WARNING;
                let title = wide("YouTube may appear twice on your taskbar");
                let detail = wide(
                    "The Router shortcut does not match your default YouTube app. Right-click the Router tray icon and choose Repair taskbar shortcut.",
                );
                data.szInfoTitle[..title.len()].copy_from_slice(&title);
                data.szInfo[..detail.len()].copy_from_slice(&detail);
                unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
            }
        }
        Ok(PinResult::Repaired(Ok(()))) => {
            PIN_MISMATCH.with(|state| state.set(false));
            message(
                "The matching Router shortcut is ready. If Explorer opened, pin the selected shortcut to your taskbar. If Windows still shows two icons, unpin the old Router shortcut and pin the matching one again.",
                MB_ICONINFORMATION,
            );
        }
        Ok(PinResult::Repaired(Err(error))) => notify_error(error),
        Err(_) => message(
            "The taskbar shortcut check could not finish. Choose Refresh browsers to try again.",
            MB_ICONWARNING,
        ),
    }
}

enum UpdateJob {
    Checking(
        std::thread::JoinHandle<Option<Option<updates::Release>>>,
        bool,
    ),
    Opening,
    Offer(
        updates::Release,
        Box<onboarding_host::update_dialog::Dialog>,
    ),
    Installing(std::process::Child, String),
}
thread_local! {
    static JOB: RefCell<Option<UpdateJob>>=const{ RefCell::new(None) };
    static NEXT_CHECK: std::cell::Cell<Option<std::time::Instant>>=const{std::cell::Cell::new(None)};
}
fn check_updates(manual: bool) {
    let busy = JOB.with(|slot| {
        let mut job = slot.borrow_mut();
        match job.as_mut() {
            Some(UpdateJob::Checking(_, requested)) => {
                *requested |= manual;
                true
            }
            Some(_) => true,
            None => {
                *job = std::thread::Builder::new()
                    .spawn(updates::check)
                    .ok()
                    .map(|thread| UpdateJob::Checking(thread, manual));
                job.is_none()
            }
        }
    });
    if busy && manual {
        message(
            "An update is already in progress or could not be started.",
            MB_ICONINFORMATION,
        );
    }
}
fn poll_updates() {
    let job = JOB.with(|slot| slot.take());
    match job {
        None => {
            let now = std::time::Instant::now();
            if NEXT_CHECK.with(|at| at.get().is_some_and(|t| now < t)) {
                return;
            }
            NEXT_CHECK.with(|at| at.set(Some(now + std::time::Duration::from_secs(900))));
            if updates::last_check().is_some_and(updates::due) && updates::save(true).is_some() {
                check_updates(false);
            }
        }
        Some(UpdateJob::Opening) => {
            JOB.with(|slot| slot.replace(Some(UpdateJob::Opening)));
        }
        Some(UpdateJob::Offer(release, dialog)) => {
            let Some(install) = dialog.decision() else {
                JOB.with(|slot| slot.replace(Some(UpdateJob::Offer(release, dialog))));
                return;
            };
            drop(dialog);
            if install {
                if let Ok(session) = native::random_identifier()
                    && let Some(child) = updates::install(&release, &session)
                {
                    JOB.with(|slot| slot.replace(Some(UpdateJob::Installing(child, session))));
                } else {
                    message("Unable to start the updater.", MB_ICONWARNING);
                }
            }
        }
        Some(UpdateJob::Installing(mut child, session)) => {
            match child.try_wait() {
                Ok(None) => {
                    JOB.with(|slot| slot.replace(Some(UpdateJob::Installing(child, session))))
                }
                _ => {
                    message(
                        "Update failed. Check your connection and folder permissions. The Router is still running.",
                        MB_ICONWARNING,
                    );
                    None
                }
            };
        }
        Some(UpdateJob::Checking(thread, manual)) => {
            if !thread.is_finished() {
                JOB.with(|slot| slot.replace(Some(UpdateJob::Checking(thread, manual))));
                return;
            }
            let result = thread.join().ok().flatten();
            if !manual && updates::last_check().is_none() {
                return;
            }
            match result {
                Some(Some(release)) if manual => {
                    JOB.with(|slot| slot.replace(Some(UpdateJob::Opening)));
                    let Some(_guard) = WizardActivity::begin() else {
                        JOB.with(|slot| slot.take());
                        return;
                    };
                    match onboarding_host::update_dialog::Dialog::new(
                        window(),
                        &release.tag,
                        &release.notes,
                    ) {
                        Ok(dialog) => {
                            JOB.with(|slot| {
                                slot.replace(Some(UpdateJob::Offer(release, Box::new(dialog))))
                            });
                        }
                        Err(_) => {
                            JOB.with(|slot| slot.take());
                            message(
                                "Could not display the update. Check Microsoft Edge WebView2 Runtime or download the release from GitHub.",
                                MB_ICONWARNING,
                            );
                        }
                    }
                }
                Some(Some(release)) => {
                    let mut data = notification(window(), ptr::null_mut());
                    data.uFlags = NIF_INFO;
                    data.dwInfoFlags = NIIF_INFO;
                    let title = wide(format!("YouTube Router {} available", release.tag));
                    data.szInfoTitle[..title.len()].copy_from_slice(&title);
                    let text = format!("Choose Check for updates to install.\n{}", release.notes);
                    for (out, c) in data.szInfo.iter_mut().take(254).zip(text.encode_utf16()) {
                        *out = c;
                    }
                    unsafe {
                        Shell_NotifyIconW(NIM_MODIFY, &data);
                    }
                }
                Some(None) if manual => message(
                    concat!(
                        "YouTube Router v",
                        env!("CARGO_PKG_VERSION"),
                        " is up to date."
                    ),
                    MB_ICONINFORMATION,
                ),
                None if manual => message(
                    "Could not check GitHub for a compatible release. Please retry later.",
                    MB_ICONWARNING,
                ),
                _ => {}
            }
        }
    }
}

fn audio_menu() {
    if let Some(menu) = audio_popup(audio_enabled()) {
        show_popup(menu);
    }
}

pub(super) fn tray_popup(
    status: &str,
    healthy: bool,
    startup: shell_integration::ShortcutState,
    audio: bool,
    profiles: &[profile_registry::NamedSetup],
    extensions: &[ExtensionEntry],
) -> Option<Popup> {
    let menu = Popup::new()?;
    menu.state(
        0,
        if healthy {
            Glyph::Ready
        } else {
            Glyph::Warning
        },
        status,
        MFS_DISABLED,
    );
    menu.separator();
    menu.item(OPEN, Glyph::Window, "New YouTube window");
    let launch = Popup::new()?;
    for (index, profile) in profiles.iter().enumerate() {
        let label = format!(
            "{} — {}",
            profile.name,
            profile.selection.browser_kind.name()
        );
        launch.item(
            PROFILE_MENU + index,
            Glyph::Profile,
            &label.replace('&', "&&"),
        );
    }
    if !profiles.is_empty() {
        launch.separator();
    }
    launch.item(PROFILES, Glyph::Profiles, "Manage profiles…");
    menu.submenu(Glyph::Profile, "Open profile", launch);
    menu.item(PROFILES, Glyph::Profiles, "Profiles and launchers…");

    menu.separator();
    menu.item(SETTINGS, Glyph::Settings, "Setup and settings…");
    let options = Popup::new()?;
    for (index, entry) in extensions.iter().enumerate() {
        let mut label = entry.name.replace('&', "&&");
        if entry.settings_url.is_none() {
            label.push_str(" — Add-ons Manager");
        }
        options.item(EXTENSION_MENU + index, Glyph::Extension, &label);
    }
    if !extensions.is_empty() {
        options.separator();
    }
    options.item(MANAGER_MENU, Glyph::Apps, "Manage extensions…");
    menu.submenu(Glyph::Extension, "Extension settings", options);
    menu.submenu(Glyph::Audio, "Audio waveform previews", audio_popup(audio)?);
    menu.state(
        STARTUP,
        Glyph::Startup,
        "Start with Windows (tray only)",
        match startup {
            shell_integration::ShortcutState::Owned => MFS_CHECKED,
            shell_integration::ShortcutState::Absent => MFS_ENABLED,
            _ => MFS_DISABLED,
        },
    );

    menu.separator();
    menu.item(REFRESH, Glyph::Refresh, "Refresh browsers");
    if PIN_MISMATCH.with(|state| state.get()) {
        menu.item(REPAIR_PIN, Glyph::Repair, "Repair taskbar shortcut…");
    }
    menu.item(TROUBLESHOOTING, Glyph::Repair, "Advanced troubleshooting…");
    menu.item(COPY_DIAGNOSTICS, Glyph::Copy, "Copy diagnostics");
    menu.item(OPEN_LOG, Glyph::Log, "Open log");
    menu.separator();
    menu.item(UPDATE, Glyph::Update, "Check for updates…");
    menu.state(
        DAILY,
        Glyph::Schedule,
        "Check daily",
        if updates::last_check().is_some() {
            MFS_CHECKED
        } else {
            MFS_ENABLED
        },
    );
    menu.item(ABOUT, Glyph::Info, "About YouTube Router");
    menu.item(EXIT, Glyph::Exit, "Exit");
    Some(menu)
}
fn action(id: usize) {
    if (PROFILE_MENU..PROFILE_MENU + 64).contains(&id) {
        let selected = UI.with(|slot| {
            slot.borrow()
                .as_ref()
                .and_then(|state| state.profile_entries.get(id - PROFILE_MENU))
                .map(|entry| entry.id.clone())
        });
        if let Some(selected) = selected {
            open_profile(&selected);
        }
        return;
    }
    if defer_action(id) {
        return;
    }
    if (EXTENSION_MENU..EXTENSION_MENU + 512).contains(&id) {
        let request = UI.with(|slot| {
            slot.borrow().as_ref().and_then(|state| {
                Some((
                    state.roots.clone(),
                    state.saved.clone()?,
                    state.extension_entries.get(id - EXTENSION_MENU)?.id.clone(),
                ))
            })
        });
        if let Some((roots, saved, id)) = request
            && let Err(error) = launch::launch_extension(&saved, &roots, Some(&id))
        {
            notify_error(error);
        }
        return;
    }
    match id {
        REFRESH => {
            refresh();
            check_pin(false);
        }
        REPAIR_PIN => {
            if confirm(
                "Match the YouTube Router taskbar shortcut to your default YouTube app? Your browser windows will stay open.",
            ) {
                check_pin(true);
            }
        }
        SAVE => save_selection(),
        OPEN => open_window(),
        SETTINGS => show_settings(),
        COPY_DIAGNOSTICS => {
            let report = UI.with(|slot| slot.borrow().as_ref().map(UiState::report));
            if let Some(report) = report
                && let Err(error) = native::copy_text_for_owner(window(), &report)
            {
                notify_error(error);
            }
        }
        OPEN_LOG => {
            let result = diagnostics::log_path().and_then(|path| {
                let code = unsafe {
                    ShellExecuteW(
                        window(),
                        wide("open").as_ptr(),
                        wide(&path).as_ptr(),
                        ptr::null(),
                        ptr::null(),
                        SW_SHOWNORMAL,
                    )
                };
                if code as isize > 32 {
                    Ok(())
                } else {
                    Err(RouterError::WindowsFailure)
                }
            });
            if let Err(error) = result {
                notify_error(error);
            }
        }
        PROFILES => show_profiles(),
        STARTUP => {
            let enabled = matches!(
                shell_integration::startup_status(),
                shell_integration::ShortcutState::Owned
            );
            if let Err(error) = shell_integration::set_startup(!enabled) {
                notify_error(error);
            }
        }
        TROUBLESHOOTING => show_troubleshooting(),
        AUDIO => audio_menu(),
        AUDIO_ENABLE => toggle_audio(),
        AUDIO_PAIR => copy_audio_pairing(),
        AUDIO_COMPANION => show_audio_companion(),
        AUDIO_STATUS => audio_status(),
        CREATE_BLANK => create_blank_profile(),
        TAMPERMONKEY => optional_setup(SetupAction::Tampermonkey),
        MASTER_SUITE => optional_setup(SetupAction::MasterSuite),
        EXTENSIONS => optional_setup(SetupAction::ManageExtensions),
        NATIVE_MODE => update_buttons(),
        MANAGER_MENU => {
            let selected = UI.with(|slot| {
                slot.borrow()
                    .as_ref()
                    .and_then(|state| Some((state.roots.clone(), state.saved.clone()?)))
            });
            if let Some((roots, saved)) = selected {
                if let Err(error) = launch::launch_extension(&saved, &roots, None) {
                    notify_error(error);
                }
            } else {
                show_settings();
            }
        }
        UPDATE => check_updates(true),
        DAILY => {
            let enabled = updates::last_check().is_none();
            if updates::save(enabled).is_none() {
                notify_error(RouterError::StorageUnavailable);
            } else if enabled {
                check_updates(false);
            }
        }
        ABOUT => {
            if prompt(window(), Prompt::About, "").is_none() {
                message(
                    concat!(
                        "YouTube Router v",
                        env!("CARGO_PKG_VERSION"),
                        "\n\nCreated by cantwalkwontrun\nhttps://github.com/cantwalkwontrun/youtube-router"
                    ),
                    MB_ICONINFORMATION,
                );
            }
        }
        EXIT | STOP_ONLY | STOP_FOR_UPDATE => unsafe {
            let session = JOB.with(|slot| match slot.borrow().as_ref() {
                Some(UpdateJob::Installing(_, id)) if id.len() == 32 => Some(id.clone()),
                _ => None,
            });
            if id == STOP_FOR_UPDATE && session.is_none() {
                return;
            }
            activation::unmark_window(window());
            DestroyWindow(window());
            crate::owned_windows::finish(
                id == EXIT,
                if id == STOP_FOR_UPDATE {
                    session.as_deref()
                } else {
                    None
                },
            );
        },
        HIDE_WINDOW => unsafe {
            ShowWindow(window(), SW_HIDE);
        },
        _ => (),
    }
}
fn notification(handle: HWND, icon: HICON) -> NOTIFYICONDATAW {
    let mut data: NOTIFYICONDATAW = unsafe { mem::zeroed() };
    data.cbSize = mem::size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = handle;
    data.uID = 1;
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    data.uCallbackMessage = TRAY_MESSAGE;
    data.hIcon = icon;
    let tip = wide(CAPTION);
    data.szTip[..tip.len()].copy_from_slice(&tip);
    data
}
fn warn_startup_failure() {
    diagnostics::record(Event::RoutingUnavailable);
    let mut data = notification(window(), ptr::null_mut());
    data.uFlags = NIF_INFO;
    data.dwInfoFlags = NIIF_WARNING;
    let title = wide("YouTube Router could not start routing");
    let detail = wide("Check your browser and profile in tray settings, then restart the router.");
    data.szInfoTitle[..title.len()].copy_from_slice(&title);
    data.szInfo[..detail.len()].copy_from_slice(&detail);
    // Only modify the notification on the existing tray icon, without stealing focus.
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
}
fn add_tray() -> Result<()> {
    let (handle, icon) = UI
        .with(|slot| {
            slot.borrow()
                .as_ref()
                .map(|state| (state.window, state.tray_icon.handle))
        })
        .ok_or(RouterError::WindowsFailure)?;
    let mut data = notification(handle, icon);
    unsafe {
        if Shell_NotifyIconW(NIM_ADD, &data) == 0 {
            return Err(RouterError::WindowsFailure);
        }
        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        Shell_NotifyIconW(NIM_SETVERSION, &data);
    }
    UI.with(|slot| {
        if let Some(state) = slot.borrow_mut().as_mut() {
            state.tray_active = true;
        }
    });
    Ok(())
}
fn menu() {
    let selected = UI.with(|slot| {
        slot.borrow()
            .as_ref()
            .and_then(|state| Some((state.roots.clone(), state.saved.clone()?)))
    });
    let entries = selected
        .as_ref()
        .and_then(|(roots, saved)| {
            let catalog = discovery::discover(roots);
            let mut ordinary = saved.clone();
            ordinary.web_app_id = None;
            let (browser, profile) = launch::validate_selection(&ordinary, &catalog, roots).ok()?;
            if !browser.kind.gecko() {
                return None;
            };
            crate::extensions::load(&profile.directory).ok()
        })
        .unwrap_or_default();
    UI.with(|slot| {
        if let Some(state) = slot.borrow_mut().as_mut() {
            state.extension_entries = entries.clone();
        }
    });
    let profile_entries = UI
        .with(|slot| slot.borrow().as_ref().map(|state| state.roots.clone()))
        .and_then(|roots| profile_registry::list(&roots).ok())
        .unwrap_or_default();
    UI.with(|slot| {
        if let Some(state) = slot.borrow_mut().as_mut() {
            state.profile_entries = profile_entries.clone();
        }
    });
    let (status, healthy) = UI.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|state| (state.status(), state.healthy()))
            .unwrap_or(("Unavailable", false))
    });
    if let Some(popup) = tray_popup(
        status,
        healthy,
        shell_integration::startup_status(),
        audio_enabled(),
        &profile_entries,
        &entries,
    ) {
        show_popup(popup);
    }
}
unsafe extern "system" fn proc(handle: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if UI.with(|slot| {
        slot.borrow().as_ref().is_some_and(|state| {
            state.taskbar_created != 0 && state.taskbar_created == msg && state.tray_active
        })
    }) {
        let _ = add_tray();
        check_pin(false);
        return 0;
    }
    match msg {
        WM_MEASUREITEM | WM_DRAWITEM
            if wp == 0 && lp != 0 && unsafe { crate::tray_menu::handle(msg, lp) } =>
        {
            1
        }
        activation::HEALTH_MESSAGE if wp == 0 && lp == 0 => UI.with(|slot| {
            slot.try_borrow()
                .is_ok_and(|s| s.as_ref().is_some_and(UiState::healthy))
        }) as isize,
        activation::UPDATE_STOP => {
            let token = activation::decode_profile(wp, lp);
            if JOB.with(|slot| matches!(slot.try_borrow().as_deref(),Ok(Some(UpdateJob::Installing(_,key))) if Some(key)==token.as_ref())) {
                unsafe{PostMessageW(handle,WM_COMMAND,STOP_FOR_UPDATE,0) as isize}
            }else{0}
        }
        activation::UPDATE_RESTORE => activation::decode_profile(wp, lp)
            .is_some_and(|token| crate::owned_windows::restore(&token))
            as isize,
        activation::STOP_MESSAGE if wp == 0 && lp == 0 => unsafe {
            PostMessageW(handle, WM_COMMAND, STOP_ONLY, 0) as isize
        },
        activation::ACTIVATE_MESSAGE if wp == 0 && lp == 0 => {
            action(OPEN);
            0
        }
        activation::ACTIVATE_PROFILES_MESSAGE if wp == 0 && lp == 0 => {
            action(PROFILES);
            0
        }
        activation::ACTIVATE_PROFILE_MESSAGE => {
            if let Some(id) = activation::decode_profile(wp, lp) {
                open_profile(&id);
            }
            0
        }
        onboarding_host::HOST_MESSAGE => {
            wizard_events();
            0
        }
        WM_SIZE => {
            size_wizard();
            0
        }
        WM_GETMINMAXINFO if modern_mode() && lp != 0 => {
            let constraints = unsafe { &mut *(lp as *mut MINMAXINFO) };
            let dpi = unsafe { GetDpiForWindow(handle) };
            let (width, height) = minimum_wizard_size(dpi, i32::MAX, i32::MAX);
            constraints.ptMinTrackSize.x = width;
            constraints.ptMinTrackSize.y = height;
            let monitor = unsafe { MonitorFromWindow(handle, MONITOR_DEFAULTTONEAREST) };
            let mut info: MONITORINFO = unsafe { mem::zeroed() };
            info.cbSize = mem::size_of::<MONITORINFO>() as u32;
            if unsafe { GetMonitorInfoW(monitor, &mut info) } != 0 {
                let (width, height) = minimum_wizard_size(
                    dpi,
                    info.rcWork.right - info.rcWork.left,
                    info.rcWork.bottom - info.rcWork.top,
                );
                constraints.ptMinTrackSize.x = width;
                constraints.ptMinTrackSize.y = height;
            }
            0
        }
        onboarding_host::update_dialog::UPDATE_RESPONSE => {
            poll_updates();
            0
        }
        WM_TIMER if wp == UPDATE_TIMER => {
            poll_updates();
            poll_pin();
            0
        }
        WM_TIMER if wp == HEALTH_TIMER => {
            let warning = UI.with(|slot| {
                let mut state = slot.borrow_mut();
                let Some(state) = state.as_mut() else {
                    return false;
                };
                let unhealthy = state
                    .runtime
                    .as_ref()
                    .is_some_and(|runtime| !runtime.healthy());
                let report = unhealthy && !state.routing_warning;
                if !unhealthy && state.routing_warning {
                    diagnostics::record(Event::RoutingRecovered);
                }
                state.routing_warning = unhealthy;
                report
            });
            if warning {
                diagnostics::record(Event::RoutingStalled);
                text(
                    control(STATUS),
                    "Native routing stopped or is unresponsive. Shortcut interception fails closed. Existing browser windows and the saved selection remain unchanged; exit/reopen the Rust router to retry.",
                );
                notify_error(RouterError::RoutingUnavailable);
            }
            0
        }
        WM_CLOSE => {
            action(HIDE_WINDOW);
            0
        }
        WM_COMMAND => {
            let id = wp & 0xffff;
            let event = (wp >> 16) as u32;
            if id == BROWSER && event == CBN_SELCHANGE {
                fill_profiles(None);
                text(
                    control(STATUS),
                    "Create a blank YouTube profile, or link an existing profile, then save before launching. Optional add-on setup can be skipped.",
                );
            } else if id == PROFILE && event == CBN_SELCHANGE {
                unsafe {
                    SendMessageW(control(NATIVE_MODE), BM_SETCHECK, BST_UNCHECKED as usize, 0);
                }
                update_buttons();
                text(
                    control(STATUS),
                    "Save any changes before launching. No browser/profile has been changed.",
                );
            } else if event == BN_CLICKED {
                action(id);
            }
            0
        }
        TRAY_MESSAGE => {
            let event = (lp as u32) & 0xffff;
            if event == WM_CONTEXTMENU || event == WM_RBUTTONUP {
                menu();
            } else if event == WM_LBUTTONUP
                || event == NIN_SELECT
                || event == (NIN_SELECT | NINF_KEY)
            {
                let now = std::time::Instant::now();
                let interval = std::time::Duration::from_millis(unsafe {
                    windows_sys::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime()
                } as u64);
                if UI.with(|slot| {
                    slot.borrow_mut()
                        .as_mut()
                        .is_some_and(|state| accept_click(&mut state.last_click, now, interval))
                }) {
                    action(OPEN);
                }
            }
            0
        }
        WM_DPICHANGED => {
            if lp != 0 {
                let rect = unsafe { &*(lp as *const RECT) };
                unsafe {
                    SetWindowPos(
                        handle,
                        ptr::null_mut(),
                        rect.left,
                        rect.top,
                        rect.right - rect.left,
                        rect.bottom - rect.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                relayout();
            }
            0
        }
        WM_DESTROY => {
            let job = JOB.with(|slot| slot.take());
            drop(job);
            activation::unmark_window(handle);
            let wizard = UI.with(|slot| {
                slot.borrow_mut()
                    .as_mut()
                    .and_then(|state| state.wizard.take())
            });
            drop(wizard);
            let icon = UI.with(|slot| {
                slot.borrow()
                    .as_ref()
                    .filter(|state| state.tray_active)
                    .map(|state| state.tray_icon.handle)
            });
            if let Some(icon) = icon {
                unsafe {
                    Shell_NotifyIconW(NIM_DELETE, &notification(handle, icon));
                }
            }
            unsafe {
                PostQuitMessage(0);
            }
            0
        }
        WM_NCDESTROY => {
            // Children no longer use our font once non-client destruction begins.
            let state = UI.with(|slot| slot.borrow_mut().take());
            if let Some(state) = state {
                drop(state.runtime);
                drop(state.audio);
                unsafe {
                    if !state.font.is_null() {
                        DeleteObject(state.font);
                    }
                }
            }
            unsafe { DefWindowProcW(handle, msg, wp, lp) }
        }
        _ => unsafe { DefWindowProcW(handle, msg, wp, lp) },
    }
}
struct Icon {
    handle: HICON,
    owned: bool,
}
impl Drop for Icon {
    fn drop(&mut self) {
        if self.owned {
            // Only CreateIconFromResourceEx transfers ownership. LoadIconW is shared.
            unsafe { DestroyIcon(self.handle) };
        }
    }
}
fn icon(bytes: &'static [u8]) -> Icon {
    if bytes.len() >= 6 && bytes[..4] == [0, 0, 1, 0] {
        let count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
        for index in 0..count.min(64) {
            let e = 6 + index * 16;
            if e + 16 > bytes.len() {
                break;
            }
            if bytes[e] != 32 || bytes[e + 1] != 32 {
                continue;
            }
            let size = u32::from_le_bytes(bytes[e + 8..e + 12].try_into().unwrap()) as usize;
            let offset = u32::from_le_bytes(bytes[e + 12..e + 16].try_into().unwrap()) as usize;
            if offset
                .checked_add(size)
                .is_some_and(|end| end <= bytes.len())
            {
                let icon = unsafe {
                    CreateIconFromResourceEx(
                        bytes[offset..].as_ptr(),
                        size as u32,
                        1,
                        0x30000,
                        32,
                        32,
                        LR_DEFAULTCOLOR,
                    )
                };
                if !icon.is_null() {
                    return Icon {
                        handle: icon,
                        owned: true,
                    };
                }
            }
        }
    }
    Icon {
        handle: unsafe { LoadIconW(ptr::null_mut(), IDI_APPLICATION) },
        owned: false,
    }
}
fn relayout() {
    let data = UI.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|state| (state.window, state.controls.clone(), state.font))
    });
    let Some((handle, controls, old_font)) = data else {
        return;
    };
    let dpi = unsafe { GetDpiForWindow(handle) }.max(96) as i32;
    let scale = |n: i32| n * dpi / 96;
    let font = unsafe {
        CreateFontW(
            -scale(16),
            0,
            0,
            0,
            FW_NORMAL as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            CLEARTYPE_QUALITY as u32,
            DEFAULT_PITCH as u32,
            wide("Segoe UI").as_ptr(),
        )
    };
    for (child, x, y, w, h) in controls {
        unsafe {
            SetWindowPos(
                child,
                ptr::null_mut(),
                scale(x),
                scale(y),
                scale(w),
                scale(h),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            if !font.is_null() {
                SendMessageW(child, WM_SETFONT, font as usize, 1);
            }
        }
    }
    if !font.is_null() {
        UI.with(|slot| {
            if let Some(state) = slot.borrow_mut().as_mut() {
                state.font = font;
            }
        });
        if !old_font.is_null() {
            unsafe {
                DeleteObject(old_font);
            }
        }
    }
}
fn create_ui() -> Result<HWND> {
    let roots = KnownRoots::system()?;
    let (saved, selection_error) = store::load_status(store::load(&roots));
    let window_icon = icon(include_bytes!("../youtube.ico"));
    let tray_icon = icon(include_bytes!("../router-tray.ico"));
    unsafe {
        let instance = GetModuleHandleW(ptr::null());
        if instance.is_null() {
            return Err(RouterError::WindowsFailure);
        }
        let class = wide(CLASS);
        let mut definition: WNDCLASSW = mem::zeroed();
        definition.lpfnWndProc = Some(proc);
        definition.hInstance = instance;
        definition.lpszClassName = class.as_ptr();
        definition.hCursor = LoadCursorW(ptr::null_mut(), IDC_ARROW);
        definition.hbrBackground = (COLOR_WINDOW + 1) as HBRUSH;
        if RegisterClassW(&definition) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            return Err(RouterError::WindowsFailure);
        }
        let handle = CreateWindowExW(
            WS_EX_CONTROLPARENT,
            class.as_ptr(),
            wide(CAPTION).as_ptr(),
            WS_OVERLAPPED
                | WS_CAPTION
                | WS_SYSMENU
                | WS_MINIMIZEBOX
                | WS_THICKFRAME
                | WS_MAXIMIZEBOX,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            700,
            670,
            ptr::null_mut(),
            ptr::null_mut(),
            instance,
            ptr::null(),
        );
        if handle.is_null() {
            return Err(RouterError::WindowsFailure);
        }
        SendMessageW(
            handle,
            WM_SETICON,
            ICON_BIG as usize,
            window_icon.handle as isize,
        );
        UI.with(|slot| {
            *slot.borrow_mut() = Some(UiState {
                window: handle,
                roots,
                catalog: vec![],
                saved,
                selection_error,
                controls: vec![],
                font: ptr::null_mut(),
                _window_icon: window_icon,
                tray_icon,
                tray_active: false,
                taskbar_created: RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()),
                runtime: None,
                audio: None,
                extension_entries: Vec::new(),
                profile_entries: Vec::new(),
                routing_warning: false,
                last_click: None,
                wizard: None,
                modern_visible: false,
                wizard_busy: false,
                pending_action: None,
                pending_host: false,
                pending_resize: false,
                pending_profile: None,
            })
        });
        let dark_title: i32 = 1;
        DwmSetWindowAttribute(
            handle,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&dark_title as *const i32).cast(),
            mem::size_of::<i32>() as u32,
        );
        let dpi = GetDpiForWindow(handle).max(96) as i32;
        SetWindowPos(
            handle,
            ptr::null_mut(),
            0,
            0,
            700 * dpi / 96,
            670 * dpi / 96,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
        for (id, class, label, style, x, y, w, h) in [
            (0, "STATIC", CAPTION, 0, 20, 20, 640, 26),
            (
                0,
                "STATIC",
                "Choose your browser and create a blank YouTube profile. Existing browser data and the installed router remain untouched.",
                0,
                20,
                52,
                640,
                42,
            ),
            (0, "STATIC", "&Browser", 0, 20, 104, 95, 24),
            (
                BROWSER,
                "COMBOBOX",
                "",
                WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST as u32,
                130,
                100,
                525,
                240,
            ),
            (0, "STATIC", "&Profile", 0, 20, 146, 95, 24),
            (
                PROFILE,
                "COMBOBOX",
                "",
                WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST as u32,
                130,
                142,
                327,
                280,
            ),
            (
                CREATE_BLANK,
                "BUTTON",
                "Create blank profile…",
                WS_TABSTOP,
                469,
                140,
                186,
                34,
            ),
            (
                NATIVE_MODE,
                "BUTTON",
                "Native YouTube app",
                WS_TABSTOP | BS_AUTOCHECKBOX as u32,
                20,
                182,
                635,
                26,
            ),
            (WARNING, "STATIC", "", 0, 20, 216, 635, 76),
            (STATUS, "STATIC", "", 0, 20, 302, 635, 67),
            (
                0,
                "STATIC",
                "Optional add-ons — YouTube works without either",
                0,
                20,
                376,
                635,
                24,
            ),
            (
                TAMPERMONKEY,
                "BUTTON",
                "1. Tampermonkey…",
                WS_TABSTOP,
                20,
                411,
                197,
                34,
            ),
            (
                MASTER_SUITE,
                "BUTTON",
                "2. Master Suite…",
                WS_TABSTOP,
                231,
                411,
                197,
                34,
            ),
            (
                EXTENSIONS,
                "BUTTON",
                "Manage extensions…",
                WS_TABSTOP,
                442,
                411,
                213,
                34,
            ),
            (
                0,
                "STATIC",
                "Each optional install explains its source and asks Yes/No. Browser permission approval still applies. Master Suite is public and needs no GitHub sign-in. Chromium users may also need Allow User Scripts in extension settings.",
                0,
                20,
                462,
                635,
                75,
            ),
            (
                AUDIO,
                "BUTTON",
                "Audio waveform previews…",
                WS_TABSTOP,
                20,
                539,
                240,
                32,
            ),
            (
                REFRESH,
                "BUTTON",
                "Refresh browsers",
                WS_TABSTOP,
                20,
                573,
                154,
                34,
            ),
            (
                SAVE,
                "BUTTON",
                "Save selection",
                WS_TABSTOP,
                376,
                573,
                144,
                34,
            ),
            (OPEN, "BUTTON", "New window", WS_TABSTOP, 532, 573, 122, 34),
        ] {
            let child = CreateWindowExW(
                0,
                wide(class).as_ptr(),
                wide(label).as_ptr(),
                WS_CHILD | WS_VISIBLE | style,
                x,
                y,
                w,
                h,
                handle,
                id as HMENU,
                instance,
                ptr::null(),
            );
            if child.is_null() {
                DestroyWindow(handle);
                return Err(RouterError::WindowsFailure);
            }
            UI.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    state.controls.push((child, x, y, w, h));
                }
            });
        }
        relayout();
        refresh();
        Ok(handle)
    }
}
pub fn run() -> Result<()> {
    run_with_intent(Intent::Default)
}

pub fn run_with_intent(intent: Intent) -> Result<()> {
    let _instance = match native::PrototypeMutex::acquire() {
        Ok(instance) => instance,
        Err(RouterError::PrototypeAlreadyRunning)
            if activation::request_existing_intent(&intent) =>
        {
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    KnownRoots::system()?.migrate_legacy_directory()?;
    shell_integration::identify_manager()?;
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let handle = create_ui()?;
    if !activation::mark_window(handle) {
        unsafe {
            DestroyWindow(handle);
        }
        return Err(RouterError::WindowsFailure);
    }
    if let Err(error) = add_tray() {
        unsafe {
            DestroyWindow(handle);
        }
        return Err(error);
    }
    let roots = UI
        .with(|slot| slot.borrow().as_ref().map(|state| state.roots.clone()))
        .ok_or(RouterError::WindowsFailure)?;
    unsafe {
        SetTimer(handle, UPDATE_TIMER, 1000, None);
    }
    diagnostics::record(Event::Started);
    check_pin(false);
    if let Err(error) = profile_management::initialise(&roots) {
        if intent != Intent::Background {
            report_wizard_error(error);
        } else {
            warn_startup_failure();
        }
    } else {
        match intent {
            Intent::Background | Intent::Route => {
                if UI.with(|slot| {
                    slot.borrow()
                        .as_ref()
                        .is_some_and(|s| s.selection_error.is_some())
                }) || start_saved_runtime().is_err()
                {
                    warn_startup_failure();
                }
                if intent == Intent::Route && onboarding::needs_setup(&roots) {
                    show_settings();
                }
            }
            Intent::Profiles => {
                if start_saved_runtime().is_err() {
                    diagnostics::record(Event::RoutingUnavailable);
                }
                show_profiles();
            }
            Intent::Profile(id) => {
                // An unrelated default's optional routing must not prevent a
                // fixed launcher from opening its explicitly selected profile.
                let _ = start_saved_runtime();
                if let Err(error) = profile_management::launch(&id, &roots) {
                    report_wizard_error(error);
                }
            }
            Intent::Default => {
                if onboarding::needs_setup(&roots) {
                    show_settings();
                } else if let Err(error) = start_saved_runtime().and_then(|_| try_open_window()) {
                    report_wizard_error(error);
                }
            }
        }
    }
    unsafe {
        let mut msg: MSG = mem::zeroed();
        loop {
            let value = GetMessageW(&mut msg, ptr::null_mut(), 0, 0);
            if value == 0 {
                break;
            }
            if value < 0 {
                DestroyWindow(handle);
                return Err(RouterError::WindowsFailure);
            }
            if msg.message == WM_KEYDOWN
                && msg.wParam == 27
                && (msg.hwnd == handle || IsChild(handle, msg.hwnd) != 0)
            {
                ShowWindow(handle, SW_HIDE);
                continue;
            }
            if modern_mode() || IsDialogMessageW(handle, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
    diagnostics::record(Event::Stopped);
    Ok(())
}
pub fn check_hidden_ui() -> Result<()> {
    let foreground = unsafe { GetForegroundWindow() };
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let handle = create_ui()?;
    let result = (|| {
        if audio_enabled() || control(AUDIO).is_null() {
            return Err(RouterError::WindowsFailure);
        }
        if unsafe { IsWindowVisible(handle) } != 0 {
            return Err(RouterError::WindowsFailure);
        }
        // A renderer can pump native messages whilst it is temporarily owned.
        // Exercise the real handlers only against this diagnostic's hidden root.
        {
            let activity = WizardActivity::begin().ok_or(RouterError::WindowsFailure)?;
            if WizardActivity::begin().is_some() {
                return Err(RouterError::WindowsFailure);
            }
            action(SETTINGS);
            action(EXIT);
            action(SETTINGS);
            wizard_events();
            size_wizard();
            let deferred = UI.with(|slot| {
                slot.borrow().as_ref().is_some_and(|state| {
                    state.wizard_busy
                        && state.pending_action == Some(EXIT)
                        && state.pending_host
                        && state.pending_resize
                })
            });
            if !deferred || unsafe { IsWindow(handle) } == 0 {
                return Err(RouterError::WindowsFailure);
            }
            // Check the deferral without executing Exit until normal cleanup.
            UI.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    state.pending_action = None;
                }
            });
            drop(activity);
        }
        let count = UI.with(|slot| {
            slot.borrow()
                .as_ref()
                .map(|state| state.catalog.len())
                .unwrap_or(0)
        });
        if unsafe { SendMessageW(control(BROWSER), CB_GETCOUNT, 0, 0) } != count as isize {
            return Err(RouterError::WindowsFailure);
        }
        // Exercise our own hidden controls only. Never save or launch anything.
        let catalog = UI.with(|slot| slot.borrow().as_ref().unwrap().catalog.clone());
        for (index, browser) in catalog.iter().enumerate() {
            unsafe {
                SendMessageW(control(BROWSER), CB_SETCURSEL, index, 0);
            }
            fill_profiles(None);
            if unsafe { IsWindowEnabled(control(CREATE_BLANK)) } == 0 {
                return Err(RouterError::WindowsFailure);
            }
            if unsafe { SendMessageW(control(PROFILE), CB_GETCOUNT, 0, 0) }
                != browser.profiles.len() as isize
                || unsafe { IsWindowEnabled(control(SAVE)) } != 0
            {
                return Err(RouterError::WindowsFailure);
            }
            if !browser.profiles.is_empty() {
                unsafe {
                    SendMessageW(control(PROFILE), CB_SETCURSEL, 0, 0);
                }
                update_buttons();
                if unsafe { IsWindowEnabled(control(SAVE)) } == 0 {
                    return Err(RouterError::WindowsFailure);
                }
                let (roots, selected, profile) = selection()?;
                let selected = launch::selection_for(&selected, &profile, &roots)?;
                {
                    launch::validate_selection(&selected, &catalog, &roots)?;
                    // Build arguments only; this does not create a browser process.
                    launch::plan(browser, &profile)?;
                    for action in [
                        SetupAction::Tampermonkey,
                        SetupAction::MasterSuite,
                        SetupAction::SponsorBlock,
                        SetupAction::ManageExtensions,
                    ] {
                        launch::setup_plan(browser, &profile, action)?;
                    }
                }
            }
        }
        UI.with(|slot| {
            if let Some(state) = slot.borrow_mut().as_mut() {
                state.selection_error = Some(RouterError::InvalidSelection);
            }
        });
        update_buttons();
        for id in [
            SAVE,
            OPEN,
            CREATE_BLANK,
            TAMPERMONKEY,
            MASTER_SUITE,
            EXTENSIONS,
            NATIVE_MODE,
        ] {
            if unsafe { IsWindowEnabled(control(id)) } != 0 {
                return Err(RouterError::WindowsFailure);
            };
        }
        let mut rect: RECT = unsafe { mem::zeroed() };
        unsafe {
            GetClientRect(handle, &mut rect);
        }
        let children = UI.with(|slot| {
            slot.borrow()
                .as_ref()
                .map(|state| state.controls.clone())
                .unwrap_or_default()
        });
        for (child, _, _, _, _) in children {
            let mut bounds: RECT = unsafe { mem::zeroed() };
            unsafe {
                GetWindowRect(child, &mut bounds);
                MapWindowPoints(
                    ptr::null_mut(),
                    handle,
                    &mut bounds as *mut RECT as *mut POINT,
                    2,
                );
            }
            if bounds.left < 0
                || bounds.top < 0
                || bounds.right > rect.right
                || bounds.bottom > rect.bottom
            {
                return Err(RouterError::WindowsFailure);
            }
        }
        if unsafe { GetForegroundWindow() } != foreground {
            return Err(RouterError::WindowsFailure);
        }
        println!(
            "{{\"hiddenUiChecks\":true,\"reentrantActionsDeferred\":true,\"browserSelectionsChecked\":{count},\"foregroundUnchanged\":true,\"profileWrites\":false,\"browserLaunches\":false,\"inputHooks\":false,\"waveformsOffByDefault\":true}}"
        );
        Ok(())
    })();
    unsafe {
        DestroyWindow(handle);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::minimum_wizard_size;

    #[test]
    fn tray_and_window_artwork_load_as_custom_windows_icons() {
        let tray = super::icon(include_bytes!("../router-tray.ico"));
        let window = super::icon(include_bytes!("../youtube.ico"));
        assert!(tray.owned && window.owned);
        assert_ne!(tray.handle, window.handle);
    }

    #[test]
    fn a_tray_double_click_requests_just_one_launch() {
        let mut last = None;
        let start = std::time::Instant::now();
        let delay = std::time::Duration::from_millis(500);
        for (offset, expected) in [(0, true), (50, false), (550, false), (1051, true)] {
            assert_eq!(
                super::accept_click(
                    &mut last,
                    start + std::time::Duration::from_millis(offset),
                    delay
                ),
                expected
            );
        }
    }

    #[test]
    fn wizard_minimum_fits_monitor_at_normal_and_high_dpi() {
        assert_eq!(minimum_wizard_size(96, 1920, 1040), (780, 620));
        assert_eq!(minimum_wizard_size(144, 1920, 1040), (1170, 930));
        assert_eq!(minimum_wizard_size(192, 1920, 1040), (1560, 1016));
        assert_eq!(minimum_wizard_size(192, 1280, 720), (1256, 696));
        assert_eq!(minimum_wizard_size(96, 0, 0), (1, 1));
    }
}
