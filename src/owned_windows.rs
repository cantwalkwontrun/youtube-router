//! Session-only ownership. A launch can hand off to a running browser, so a
//! child PID alone is neither necessary nor sufficient to identify its window.
use crate::{
    model::*,
    native, process_tree,
    window_access::{self as win, Automation, WindowIdentity},
};
use std::{
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

static OWNED: Mutex<Vec<Window>> = Mutex::new(Vec::new());
static WATCHERS: Mutex<Vec<thread::JoinHandle<()>>> = Mutex::new(Vec::new());
static ENDING: AtomicBool = AtomicBool::new(false);

struct Window {
    id: WindowIdentity,
    exe: PathBuf,
    app: Option<String>,
    kind: BrowserKind,
}

fn marker() -> Vec<u16> {
    native::wide("YouTubeRouter.LaunchedWindow")
}
fn marked(id: WindowIdentity) -> bool {
    unsafe { GetPropW(id.handle as _, marker().as_ptr()) as usize == std::process::id() as usize }
}

impl Window {
    fn valid(&self) -> bool {
        win::matches(self.id, &self.exe) && marked(self.id)
    }
    fn remember(self) {
        let Ok(mut owned) = OWNED.lock() else { return };
        if ENDING.load(Ordering::Acquire) {
            return;
        }
        owned.retain(Window::valid);
        if owned.len() >= 256 || !win::matches(self.id, &self.exe) || marked(self.id) {
            return;
        }
        if unsafe {
            SetPropW(
                self.id.handle as _,
                marker().as_ptr(),
                std::process::id() as usize as _,
            )
        } != 0
        {
            owned.push(self);
        }
    }
    fn release(self, close: bool) {
        if !self.valid() {
            return;
        }
        let removed = unsafe { RemovePropW(self.id.handle as _, marker().as_ptr()) };
        if close
            && removed as usize == std::process::id() as usize
            && win::matches(self.id, &self.exe)
        {
            unsafe {
                PostMessageW(self.id.handle as _, WM_CLOSE, 0, 0);
            }
        }
    }
    fn eligible(&self) -> bool {
        if !win::matches(self.id, &self.exe) {
            return false;
        }
        if let Some(app) = &self.app {
            return win::app_id(self.id.handle).is_some_and(|id| id.eq_ignore_ascii_case(app));
        }
        let Ok(automation) = Automation::new() else {
            return false;
        };
        let Ok(evidence) = automation.inspect_launch(self.id.handle, self.kind.gecko()) else {
            return false;
        };
        single_youtube(&evidence)
            && (!self.kind.app_window() || automation.app_chrome(self.id.handle) == Ok(true))
    }
}

fn single_youtube(evidence: &win::LaunchEvidence) -> bool {
    evidence.expected_origin && evidence.tabs <= 1
}

pub(crate) fn converted(id: WindowIdentity, exe: &Path, app: &str, kind: BrowserKind) {
    Window {
        id,
        exe: exe.into(),
        app: Some(app.into()),
        kind,
    }
    .remember()
}

pub(crate) struct Watch {
    before: Vec<WindowIdentity>,
    exe: PathBuf,
    profile: PathBuf,
    kind: BrowserKind,
    app: Option<String>,
}

impl Watch {
    pub(crate) fn before(
        selection: &BrowserSelection,
        browser: &BrowserInstallation,
        profile: &BrowserProfile,
    ) -> Self {
        Self {
            before: win::windows(&browser.executable),
            exe: browser.executable.clone(),
            profile: if browser.kind.gecko() {
                profile.directory.clone()
            } else {
                profile.user_data.clone()
            },
            kind: browser.kind,
            app: selection.web_app_id.clone(),
        }
    }
    pub(crate) fn started(self, child: std::process::Child) {
        let Ok(mut jobs) = WATCHERS.lock() else {
            return;
        };
        jobs.retain(|j| !j.is_finished());
        if jobs.len() >= 16 || self.before.len() >= 256 {
            return;
        }
        if let Ok(job) = thread::Builder::new()
            .name("Identify YouTube window".into())
            .spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(15);
                let mut candidate = None;
                while Instant::now() < deadline && !ENDING.load(Ordering::Acquire) {
                    thread::sleep(Duration::from_millis(150));
                    let windows = win::windows(&self.exe);
                    if windows.len() >= 256 {
                        return;
                    }
                    let mut fresh = windows.into_iter().filter(|id| {
                        !self.before.contains(id)
                            && !marked(*id)
                            && unsafe {
                                IsWindowVisible(id.handle as _) != 0
                                    && GetWindow(id.handle as _, GW_OWNER).is_null()
                            }
                            && win::class(id.handle)
                                == if self.kind.gecko() {
                                    "MozillaWindowClass"
                                } else {
                                    "Chrome_WidgetWin_1"
                                }
                            && (if let Some(app) = &self.app {
                                win::app_id(id.handle)
                                    .is_some_and(|id| id.eq_ignore_ascii_case(app))
                            } else {
                                id.process == child.id()
                                    || process_tree::uses_profile(
                                        *id,
                                        &self.profile,
                                        self.kind.gecko(),
                                    )
                            })
                    });
                    let Some(id) = fresh.next() else { continue };
                    if candidate.is_some_and(|prior| prior != id) {
                        return;
                    }
                    if fresh.next().is_some() {
                        continue;
                    }
                    candidate = Some(id);
                    let window = Window {
                        id,
                        exe: self.exe.clone(),
                        kind: self.kind,
                        app: self.app.clone(),
                    };
                    if window.eligible() {
                        window.remember();
                        return;
                    }
                }
            })
        {
            jobs.push(job)
        }
    }
}

pub(crate) fn finish(close: bool) {
    let deadline = Instant::now() + Duration::from_secs(2);
    if let Ok(jobs) = WATCHERS.lock() {
        while close && jobs.iter().any(|job| !job.is_finished()) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(25));
        }
    }
    ENDING.store(true, Ordering::Release);
    let Ok(mut owned) = OWNED.lock() else { return };
    let windows = std::mem::take(&mut *owned);
    drop(owned);
    for window in windows {
        let request = close && window.valid() && window.eligible();
        window.release(request);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;
    #[test]
    fn navigation_and_added_tabs_prevent_close() {
        let mut evidence = win::LaunchEvidence {
            expected_origin: true,
            tabs: 1,
            ..Default::default()
        };
        assert!(single_youtube(&evidence));
        evidence.tabs = 2;
        assert!(!single_youtube(&evidence));
        evidence.tabs = 1;
        evidence.expected_origin = false;
        assert!(!single_youtube(&evidence));
    }

    #[test]
    fn close_is_per_window_and_stop_only_releases_the_marker() {
        unsafe {
            let exe = std::env::current_exe().unwrap();
            let create = || {
                let hwnd = CreateWindowExW(
                    0,
                    native::wide("STATIC").as_ptr(),
                    ptr::null(),
                    WS_POPUP,
                    0,
                    0,
                    16,
                    16,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null(),
                );
                assert!(!hwnd.is_null());
                let id = win::identity(hwnd as usize, &exe).unwrap();
                Window {
                    id,
                    exe: exe.clone(),
                    app: None,
                    kind: BrowserKind::Zen,
                }
            };
            let owned = create();
            let other = create();
            let hwnd = owned.id.handle as _;
            let sibling = other.id.handle as _;
            let mut msg = MSG::default();
            let close_pending =
                |hwnd, msg: &mut MSG| PeekMessageW(msg, hwnd, WM_CLOSE, WM_CLOSE, PM_REMOVE) != 0;
            let id = owned.id;
            let fixture = || Window {
                id,
                exe: exe.clone(),
                app: None,
                kind: BrowserKind::Zen,
            };
            owned.remember();
            assert!(marked(id));
            assert!(!other.valid());
            other.release(true);
            fixture().release(false);
            assert!(!marked(id));
            assert!(!close_pending(hwnd, &mut msg));
            fixture().remember();
            let mut stale = fixture();
            stale.id.process_created += 1;
            stale.release(true);
            assert!(!close_pending(hwnd, &mut msg));
            fixture().release(true);
            assert!(close_pending(hwnd, &mut msg));
            assert!(!close_pending(sibling, &mut msg));
            assert!(!marked(id));
            DestroyWindow(hwnd);
            DestroyWindow(sibling);
        }
    }
}
