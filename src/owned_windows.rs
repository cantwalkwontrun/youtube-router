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
    selection: Option<BrowserSelection>,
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
    fn release(self, close: bool) -> bool {
        if !self.valid() {
            return false;
        }
        let removed = unsafe { RemovePropW(self.id.handle as _, marker().as_ptr()) };
        if close
            && removed as usize == std::process::id() as usize
            && win::matches(self.id, &self.exe)
        {
            unsafe {
                return PostMessageW(self.id.handle as _, WM_CLOSE, 0, 0) != 0;
            }
        }
        false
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

pub(crate) fn converted(id: WindowIdentity, exe: &Path, app: &str, selection: &BrowserSelection) {
    Window {
        selection: Some(selection.clone()),
        id,
        exe: exe.into(),
        app: Some(app.into()),
        kind: selection.browser_kind,
    }
    .remember()
}

pub(crate) struct Watch {
    selection: BrowserSelection,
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
            selection: selection.clone(),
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
    pub(crate) fn started(self, child: std::process::Child, restoring: bool) {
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
                        selection: Some(self.selection.clone()),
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
            if restoring {
                // Serialise launches on the restore worker so the next window
                // cannot be mistaken for this launcher's first candidate.
                drop(jobs);
                let _ = job.join();
            } else {
                jobs.push(job)
            }
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Resume {
    profile: String,
    handle: usize,
    video: Option<(String, Option<u32>)>,
}

fn session_file(token: &str) -> Option<PathBuf> {
    if !crate::profile_registry::valid_id(token) {
        return None;
    }
    let file = std::env::current_exe()
        .ok()?
        .parent()?
        .join(format!(".update-{token}"))
        .join("resume.json");
    crate::paths::no_redirected_ancestors(&file).ok()?;
    Some(file)
}

fn capture(
    window: &Window,
    entries: &[crate::profile_registry::NamedSetup],
    automation: &Automation,
) -> Option<Resume> {
    let selection = window.selection.as_ref()?;
    let entry = entries.iter().find(|e| &e.selection == selection)?;
    if !window.valid() || !window.eligible() {
        return None;
    }
    let handle = window.id.handle;
    let read = || automation.inspect_launch(handle, window.kind.gecko()).ok();
    let first = read()?;
    if !single_youtube(&first) {
        return None;
    }
    let video = if let Some(id) = first.video {
        let time = automation.playback_seconds(handle);
        let last = read()?;
        if !single_youtube(&last) || last.video.as_ref() != Some(&id) {
            return None;
        }
        Some((id, time))
    } else {
        None
    };
    Some(Resume {
        profile: entry.id.clone(),
        handle,
        video,
    })
}

fn save_session(windows: Vec<Window>, token: &str) {
    let prepare = || {
        let roots = crate::paths::KnownRoots::system().ok()?;
        let entries = crate::profile_registry::list(&roots).ok()?;
        let automation = Automation::new().ok()?;
        let mut records = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(15);
        for window in &windows {
            if Instant::now() >= deadline || records.len() >= 32 {
                break;
            }
            if let Some(item) = capture(window, &entries, &automation) {
                records.push(item);
            }
        }
        if records.is_empty() {
            return None;
        }
        let path = session_file(token)?;
        let file = std::fs::File::create_new(&path).ok()?;
        serde_json::to_writer(&file, &records).ok()?;
        file.sync_all().ok()?;
        Some((records, path))
    };
    let Some((mut records, path)) = prepare() else {
        for window in windows {
            window.release(false);
        }
        return;
    };
    let mut sent = std::collections::HashSet::new();
    let deadline = Instant::now() + Duration::from_secs(12);
    for window in windows {
        let close = Instant::now() < deadline
            && records.iter().any(|item| item.handle == window.id.handle)
            && window.valid()
            && window.eligible()
            && Automation::new()
                .and_then(|a| a.inspect_launch(window.id.handle, window.kind.gecko()))
                .is_ok_and(|e| {
                    single_youtube(&e)
                        && records.iter().any(|r| {
                            r.handle == window.id.handle
                                && r.video.as_ref().map(|v| &v.0) == e.video.as_ref()
                        })
                });
        let handle = window.id.handle;
        if window.release(close) {
            sent.insert(handle);
        }
    }
    if sent.len() != records.len() {
        records.retain(|r| sent.contains(&r.handle));
        if replace_session(&path, &records).is_err() {
            crate::diagnostics::record(crate::diagnostics::Event::LaunchFailed);
        }
    }
}

fn replace_session(path: &Path, records: &[Resume]) -> std::io::Result<()> {
    let pending = path.with_extension("pending");
    let file = std::fs::File::create_new(&pending)?;
    serde_json::to_writer(&file, records)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(pending, path)
}

fn read_session(file: &Path) -> Option<Vec<Resume>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(file)
        .ok()?
        .take(16385)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > 16384 {
        return None;
    }
    let records: Vec<Resume> = serde_json::from_slice(&bytes).ok()?;
    let mut seen = std::collections::HashSet::new();
    if records.len() > 32
        || records.iter().any(|r| {
            r.handle == 0
                || !seen.insert(r.handle)
                || !crate::profile_registry::valid_id(&r.profile)
                || r.video
                    .as_ref()
                    .is_some_and(|(v, _)| !crate::routing::valid_video(v))
        })
    {
        return None;
    }
    Some(records)
}

pub(crate) fn restore(token: &str) -> bool {
    let Some(path) = session_file(token) else {
        return false;
    };
    let Some(records) = read_session(&path) else {
        return false;
    };
    let Ok(roots) = crate::paths::KnownRoots::system() else {
        return false;
    };
    let (start, ready) = std::sync::mpsc::channel();
    let worker = thread::Builder::new()
        .name("Restore YouTube windows".into())
        .spawn(move || {
            if ready.recv().is_err() {
                return;
            }
            let deadline = Instant::now() + Duration::from_secs(4);
            while Instant::now() < deadline
                && records
                    .iter()
                    .any(|r| unsafe { IsWindow(r.handle as _) != 0 })
            {
                thread::sleep(Duration::from_millis(100));
            }
            for record in records {
                // A browser can veto WM_CLOSE. Never duplicate or force-close it.
                if ENDING.load(Ordering::Acquire) {
                    break;
                }
                if unsafe { IsWindow(record.handle as _) } != 0 {
                    continue;
                }
                if crate::profile_registry::resolve(&record.profile, &roots)
                    .and_then(|entry| {
                        crate::launch::reopen(&entry.selection, &roots, record.video.as_ref())
                    })
                    .is_err()
                {
                    crate::diagnostics::record(crate::diagnostics::Event::LaunchFailed);
                }
            }
        })
        .is_ok();
    worker && std::fs::remove_file(path).is_ok() && start.send(()).is_ok()
}

pub(crate) fn finish(close: bool, update: Option<&str>) {
    let deadline = Instant::now() + Duration::from_secs(2);
    if let Ok(jobs) = WATCHERS.lock() {
        while (close || update.is_some())
            && jobs.iter().any(|job| !job.is_finished())
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(25));
        }
    }
    ENDING.store(true, Ordering::Release);
    let Ok(mut owned) = OWNED.lock() else { return };
    let windows = std::mem::take(&mut *owned);
    drop(owned);
    if let Some(token) = update {
        save_session(windows, token);
        return;
    }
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
    fn failed_filter_preserves_the_original_session() {
        let fixture = crate::test_support::FixtureDirectory::new();
        let file = fixture.0.join("bounded.bin");
        let pending = file.with_extension("pending");
        std::fs::write(&file, b"original").unwrap();
        std::fs::write(&pending, b"busy").unwrap();
        assert!(replace_session(&file, &[]).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"original");
        std::fs::remove_file(pending).unwrap();
        replace_session(&file, &[]).unwrap();
        assert!(read_session(&file).unwrap().is_empty());
    }

    #[test]
    fn update_session_rejects_duplicate_windows_and_untrusted_targets() {
        let fixture = crate::test_support::FixtureDirectory::new();
        let file = fixture.0.join("bounded.bin");
        assert!(session_file("../other").is_none());
        let mut item = Resume {
            profile: "0123456789abcdef0123456789abcdef".into(),
            handle: 32,
            video: Some(("aBc-123_456".into(), Some(98))),
        };
        std::fs::write(&file, serde_json::to_vec(&[&item]).unwrap()).unwrap();
        assert_eq!(read_session(&file).unwrap()[0].video, item.video);
        std::fs::write(&file, serde_json::to_vec(&[&item, &item]).unwrap()).unwrap();
        assert!(read_session(&file).is_none());
        item.video = Some(("https://example.org".into(), None));
        std::fs::write(&file, serde_json::to_vec(&[&item]).unwrap()).unwrap();
        assert!(read_session(&file).is_none());
    }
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
                    selection: None,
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
                selection: None,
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
