//! Native Gecko worker and non-blocking, profile-bound shortcut hooks.
use crate::{
    Result, RouterError, discovery, launch,
    model::{BrowserKind, BrowserProfile, BrowserSelection},
    native, native_app,
    paths::KnownRoots,
    routing::{self, StabilityGate},
    window_access::{self, Automation, WindowIdentity},
};
use std::{
    collections::HashSet,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

fn tick() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH
        .get_or_init(Instant::now)
        .elapsed()
        .as_millis()
        .min(u64::MAX as u128) as u64
}
#[derive(Clone)]
struct InputSnapshot {
    window: WindowIdentity,
    verified: u64,
    page: Arc<routing::PageKey>,
    ordinary: Arc<HashSet<WindowIdentity>>,
}
fn input_verification(
    previous: Option<&InputSnapshot>,
    window: WindowIdentity,
    page: &str,
    address: Option<&str>,
    now: u64,
) -> Option<(u64, Arc<routing::PageKey>)> {
    let key = routing::page_key(page)?;
    if let Some(address) = address {
        return routing::same_page(address, page).then(|| (now, Arc::new(key)));
    }
    // Firefox can momentarily omit the address bar during a UI update.
    // Require a unique, unchanged document and keep the original expiry.
    let old = previous?;
    (old.window == window && old.page.as_ref() == &key && now.saturating_sub(old.verified) < 1000)
        .then(|| (old.verified, Arc::clone(&old.page)))
}

struct MouseIntent {
    process: u32,
    baseline: Arc<HashSet<WindowIdentity>>,
    deadline: u64,
}
struct Shared {
    stop: AtomicBool,
    active: AtomicBool,
    alive: AtomicBool,
    progress: AtomicU64,
    snapshot: Mutex<Option<InputSnapshot>>,
    arm: Mutex<Option<MouseIntent>>,
    minimised: Mutex<Option<StagingWindow>>,
    keyboard: AtomicBool,
    mouse: AtomicBool,
    completed_pass: AtomicBool,
    pending: AtomicBool,
    last_outcome: Mutex<&'static str>,
    restore_failed: AtomicBool,
    converted: AtomicU64,
    failed: AtomicU64,
}
impl Shared {
    fn new() -> Self {
        Self {
            stop: AtomicBool::new(false),
            active: AtomicBool::new(false),
            alive: AtomicBool::new(false),
            progress: AtomicU64::new(tick()),
            snapshot: Mutex::new(None),
            arm: Mutex::new(None),
            minimised: Mutex::new(None),
            keyboard: AtomicBool::new(false),
            mouse: AtomicBool::new(false),
            completed_pass: AtomicBool::new(false),
            pending: AtomicBool::new(false),
            last_outcome: Mutex::new("None"),
            restore_failed: AtomicBool::new(false),
            converted: AtomicU64::new(0),
            failed: AtomicU64::new(0),
        }
    }
    fn operational(&self) -> bool {
        self.active.load(Ordering::Acquire)
            && self.alive.load(Ordering::Acquire)
            && !self.stop.load(Ordering::Acquire)
            && self.keyboard.load(Ordering::Acquire)
            && self.completed_pass.load(Ordering::Acquire)
            && tick().saturating_sub(self.progress.load(Ordering::Acquire)) < 10000
    }
    fn outcome(&self, value: &'static str) {
        if let Ok(mut slot) = self.last_outcome.lock() {
            *slot = value;
        }
    }
}
struct HookState {
    shared: Arc<Shared>,
    sender: SyncSender<()>,
    held: HashSet<u32>,
}
static HOOK: Mutex<Option<HookState>> = Mutex::new(None);

fn snapshot(shared: &Shared) -> Option<InputSnapshot> {
    if !shared.operational() {
        return None;
    };
    let snapshot = shared.snapshot.try_lock().ok()?.clone()?;
    if tick().saturating_sub(snapshot.verified) >= 1000 {
        return None;
    };
    unsafe {
        let foreground = GetForegroundWindow();
        let mut process = 0;
        let thread = GetWindowThreadProcessId(foreground, &mut process);
        if foreground as usize != snapshot.window.handle
            || process != snapshot.window.process
            || thread != snapshot.window.thread
            || IsWindowVisible(foreground) == 0
            || IsIconic(foreground) != 0
        {
            return None;
        };
    }
    Some(snapshot)
}
unsafe extern "system" fn keyboard(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    let next = || unsafe { CallNextHookEx(std::ptr::null_mut(), code, message, data) };
    if code < 0 || data == 0 {
        return next();
    };
    let key = unsafe { &*(data as *const KBDLLHOOKSTRUCT) };
    if ![0x54, 0x4e].contains(&key.vkCode) {
        return next();
    };
    let Ok(mut state) = HOOK.try_lock() else {
        return next();
    };
    let Some(state) = state.as_mut() else {
        return next();
    };
    if !state.shared.operational() {
        state.held.clear();
        return next();
    }
    let down = [WM_KEYDOWN, WM_SYSKEYDOWN].contains(&(message as u32));
    let up = [WM_KEYUP, WM_SYSKEYUP].contains(&(message as u32));
    if up && state.held.remove(&key.vkCode) {
        return 1;
    };
    if !down {
        return next();
    };
    if state.held.contains(&key.vkCode) {
        return 1;
    };
    let pressed = |key: u16| unsafe { GetAsyncKeyState(key as i32) } as u16 & 0x8000 != 0;
    if !routing::intercept_shortcut(
        key.vkCode,
        pressed(VK_CONTROL),
        pressed(VK_SHIFT),
        pressed(VK_MENU),
        pressed(VK_LWIN) || pressed(VK_RWIN),
        key.flags & (LLKHF_INJECTED | LLKHF_LOWER_IL_INJECTED) != 0,
        snapshot(&state.shared).is_some(),
    ) {
        return next();
    };
    // Bounded and non-blocking. No COM, filesystem or browser work in the hook.
    match state.sender.try_send(()) {
        Ok(()) | Err(mpsc::TrySendError::Full(())) => {} // Coalesce excess launches.
        Err(mpsc::TrySendError::Disconnected(())) => return next(),
    }
    state.held.insert(key.vkCode);
    1
}
unsafe extern "system" fn mouse(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    let next = || unsafe { CallNextHookEx(std::ptr::null_mut(), code, message, data) };
    if code < 0 || message as u32 != WM_MBUTTONDOWN || data == 0 {
        return next();
    };
    let input = unsafe { &*(data as *const MSLLHOOKSTRUCT) };
    if input.flags & (LLMHF_INJECTED | LLMHF_LOWER_IL_INJECTED) != 0 {
        return next();
    };
    let Ok(state) = HOOK.try_lock() else {
        return next();
    };
    let Some(state) = state.as_ref() else {
        return next();
    };
    if let Some(snapshot) = snapshot(&state.shared) {
        let root = unsafe { GetAncestor(WindowFromPoint(input.pt), GA_ROOT) };
        let now = tick();
        if root as usize == snapshot.window.handle
            && !state.shared.pending.load(Ordering::Acquire)
            && state
                .shared
                .minimised
                .try_lock()
                .is_ok_and(|entry| entry.is_none())
            && let Ok(mut arm) = state.shared.arm.try_lock()
            && arm.as_ref().is_none_or(|intent| now >= intent.deadline)
        {
            *arm = Some(MouseIntent {
                process: snapshot.window.process,
                baseline: snapshot.ordinary,
                deadline: now + 5000,
            });
        }
    }
    next() // Passive observation: mouse input is never consumed.
}

/// Only opted-in Zen profiles may use the Gecko worker. A browser-created
/// registration is still required and validated independently of this policy.
pub fn routing_profile(kind: BrowserKind, profile: &BrowserProfile, roots: &KnownRoots) -> bool {
    match kind {
        BrowserKind::Firefox => true,
        BrowserKind::Zen => crate::owned_profiles::zen_routing_ready(profile, roots),
        _ => false,
    }
}

pub struct Runtime {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
    hooks: Option<JoinHandle<()>>,
    executable: std::path::PathBuf,
}
impl Runtime {
    pub fn start(selection: &BrowserSelection, roots: &KnownRoots) -> Result<Option<Self>> {
        let Some(id) = selection
            .web_app_id
            .as_deref()
            .filter(|_| selection.browser_kind.gecko())
        else {
            return Ok(None);
        };
        let catalog = discovery::discover(roots);
        let (browser, profile) = launch::validate_selection(selection, &catalog, roots)?;
        if !routing_profile(browser.kind, profile, roots) {
            return Ok(None);
        }
        if native::legacy_router_running() {
            return Err(RouterError::ExistingRouterRunning);
        }
        let app = native_app::validate(browser, profile, id, roots)?;
        let executable = browser.executable.clone();
        let shared = Arc::new(Shared::new());
        let (sender, receiver) = mpsc::sync_channel(4);
        let (ready_sender, ready_receiver) = mpsc::sync_channel(1);
        let state = shared.clone();
        let selection = selection.clone();
        let roots = roots.clone();
        let worker_executable = executable.clone();
        let observe_mouse = selection.browser_kind == BrowserKind::Firefox;
        let worker = thread::Builder::new()
            .name(format!("{} routing", selection.browser_kind.name()))
            .spawn(move || {
                let Ok(automation) = Automation::new() else {
                    let _ = ready_sender.send(false);
                    return;
                };
                state.alive.store(true, Ordering::Release);
                let _ = ready_sender.send(true);
                let mut gate = StabilityGate::new();
                let mut pending: Option<(WindowIdentity, String, HashSet<WindowIdentity>, u64)> =
                    None;
                let mut revalidate = tick();
                let mut next_launch = 0;
                while !state.stop.load(Ordering::Acquire) {
                    if !state.active.load(Ordering::Acquire) {
                        thread::sleep(Duration::from_millis(25));
                        continue;
                    };
                    let now = tick();
                    if native::legacy_router_running() {
                        break;
                    };
                    if now.saturating_sub(revalidate) >= 2000 {
                        let fresh = discovery::discover(&roots);
                        if !launch::validate_selection(&selection, &fresh, &roots).is_ok_and(
                            |(browser, profile)| routing_profile(browser.kind, profile, &roots),
                        ) {
                            break;
                        };
                        revalidate = now;
                    }
                    // Keep window inspection responsive during shortcut bursts.
                    if now >= next_launch
                        && !state.stop.load(Ordering::Acquire)
                        && receiver.try_recv().is_ok()
                    {
                        if launch::launch(&selection, &roots).is_err() {
                            state.stop.store(true, Ordering::Release);
                        };
                        next_launch = tick() + 300;
                    }
                    if state.stop.load(Ordering::Acquire) {
                        break;
                    }
                    let windows: Vec<_> = window_access::windows(&worker_executable)
                        .into_iter()
                        .filter(|window| {
                            window_access::class(window.handle) == "MozillaWindowClass"
                                && unsafe { IsWindowVisible(window.handle as _) } != 0
                        })
                        .collect();
                    let identities: HashSet<_> = windows.iter().copied().collect();
                    gate.reconcile(&identities, now);
                    let mut natives = Vec::new();
                    let mut native_processes = HashSet::new();
                    let mut before_native = HashSet::new();
                    let mut ordinary = HashSet::new();
                    let mut input = None;
                    for window in &windows {
                        if state.stop.load(Ordering::Acquire) {
                            break;
                        }
                        let identity = window_access::app_id(window.handle);
                        if !identity
                            .as_ref()
                            .is_some_and(|id| id.eq_ignore_ascii_case(&app.id))
                        {
                            if !identity.as_deref().is_some_and(crate::extensions::uuid) {
                                ordinary.insert(*window);
                            }
                            continue;
                        }
                        // A loading or inaccessible app remains native. It can
                        // neither be promoted nor later verify a new conversion.
                        before_native.insert(*window);
                        let zen = selection.browser_kind == BrowserKind::Zen;
                        if !zen {
                            native_processes.insert((window.process, window.process_created));
                        }
                        let foreground = unsafe { GetForegroundWindow() } as usize == window.handle;
                        if !foreground && pending.is_none() && !zen {
                            continue;
                        }
                        if let Ok(evidence) = automation.inspect(window.handle, true)
                            && let Some(page) = evidence
                                .page
                                .filter(|page| routing::page_key(page).is_some())
                        {
                            // Zen's mirrored previews must never count as evidence of an
                            // app process. Require a live matching document and address.
                            if zen {
                                if !evidence
                                    .address
                                    .as_deref()
                                    .is_some_and(|url| routing::same_page(url, &page))
                                    || !window_access::matches(*window, &worker_executable)
                                    || !window_access::app_id(window.handle)
                                        .is_some_and(|id| id.eq_ignore_ascii_case(&app.id))
                                {
                                    continue;
                                }
                                native_processes.insert((window.process, window.process_created));
                            }
                            if foreground
                                && window_access::matches(*window, &worker_executable)
                                && unsafe { GetForegroundWindow() } as usize == window.handle
                                && let Ok(previous) = state.snapshot.lock()
                                && let Some((verified, key)) = input_verification(
                                    previous.as_ref(),
                                    *window,
                                    &page,
                                    evidence.address.as_deref(),
                                    tick(),
                                )
                            {
                                input = Some((*window, verified, key));
                            }
                            natives.push((*window, page));
                        }
                    }
                    ordinary.retain(|window| {
                        native_processes.contains(&(window.process, window.process_created))
                    });
                    if let Ok(mut arm) = state.arm.lock()
                        && arm.as_ref().is_some_and(|intent| tick() >= intent.deadline)
                    {
                        *arm = None;
                    }
                    if let Ok(mut published) = state.snapshot.lock() {
                        *published = input.map(|(window, verified, page)| InputSnapshot {
                            window,
                            verified,
                            page,
                            ordinary: Arc::new(ordinary.clone()),
                        });
                    }
                    if let Some((source, url, before, deadline)) = &pending {
                        let mut converted = natives.iter().filter(|(window, page)| {
                            window.process == source.process
                                && window.process_created == source.process_created
                                && !before.contains(window)
                                && routing::same_page(page, url)
                        });
                        let target = converted.next();
                        let verified = target.is_some();
                        if let Some((window, _)) = target
                            && converted.next().is_none()
                        {
                            crate::owned_windows::converted(
                                *window,
                                &worker_executable,
                                &app.id,
                                selection.browser_kind,
                            );
                        }
                        let source_changed = !identities.contains(source)
                            || automation
                                .inspect(source.handle, true)
                                .ok()
                                .and_then(|v| v.address)
                                .is_none_or(|address| !routing::same_page(&address, url));
                        if verified || now >= *deadline {
                            if verified {
                                state.converted.fetch_add(1, Ordering::Relaxed);
                                state.outcome("Verified");
                            } else {
                                state.failed.fetch_add(1, Ordering::Relaxed);
                                state.outcome("TimedOut");
                            }
                            state.pending.store(false, Ordering::Release);
                            restore_tracked(&state, &worker_executable);
                            pending = None;
                        } else if source_changed {
                            restore_tracked(&state, &worker_executable);
                        }
                    }
                    if pending.is_none() {
                        restore_tracked(&state, &worker_executable);
                    }
                    if pending.is_none() && state.minimised.lock().is_ok_and(|v| v.is_none()) {
                        for window in windows.iter().filter(|window| ordinary.contains(window)) {
                            if state.stop.load(Ordering::Acquire) {
                                break;
                            }
                            if unsafe { IsWindowVisible(window.handle as _) } == 0 {
                                continue;
                            };
                            let Ok(evidence) = automation.inspect(window.handle, true) else {
                                gate.invalidate(*window);
                                continue;
                            };
                            if !gate.observe(*window, &evidence, tick()) {
                                continue;
                            };
                            if state.stop.load(Ordering::Acquire) {
                                break;
                            };
                            let Some(key) = routing::eligible(&evidence) else {
                                continue;
                            };
                            let Some(page) = evidence.page.as_deref() else {
                                continue;
                            };
                            // Cosmetic minimisation requires a genuine recent middle click,
                            // a newly-seen foreground window and the same verified process.
                            let should_minimise = selection.browser_kind == BrowserKind::Firefox
                                && state.arm.lock().ok().is_some_and(|mut arm| {
                                    if arm.as_ref().is_some_and(|intent| tick() > intent.deadline) {
                                        *arm = None;
                                    }
                                    let eligible = arm.as_ref().is_some_and(|intent| {
                                        intent.process == window.process
                                            && !intent.baseline.contains(window)
                                            && unsafe { GetForegroundWindow() } as usize
                                                == window.handle
                                    });
                                    if eligible {
                                        *arm = None
                                    };
                                    eligible
                                });
                            if should_minimise
                                && window_access::ordinary_firefox(*window, &worker_executable)
                                && let Ok(mut tracked) = state.minimised.lock()
                                && !state.stop.load(Ordering::Acquire)
                                && unsafe { GetForegroundWindow() } as usize == window.handle
                                && unsafe { IsIconic(window.handle as _) } == 0
                                && unsafe { ShowWindowAsync(window.handle as _, SW_MINIMIZE) } != 0
                            {
                                *tracked = Some(StagingWindow::new(*window, tick()));
                            }
                            state.pending.store(true, Ordering::Release);
                            if automation
                                .invoke_add(
                                    *window,
                                    &worker_executable,
                                    &key,
                                    || state.stop.load(Ordering::Acquire),
                                    || gate.mark(*window, key.clone()),
                                )
                                .is_err()
                            {
                                gate.invalidate(*window);
                                state.pending.store(false, Ordering::Release);
                                state.failed.fetch_add(1, Ordering::Relaxed);
                                state.outcome("SourceChanged");
                                restore_tracked(&state, &worker_executable);
                                break;
                            };
                            pending = Some((*window, page.into(), before_native, tick() + 12000));
                            break;
                        }
                    }
                    state.progress.store(tick(), Ordering::Release);
                    state.completed_pass.store(true, Ordering::Release);
                    if state.minimised.lock().is_ok_and(|tracked| {
                        tracked.as_ref().is_some_and(|entry| {
                            entry.restore_since.is_some()
                                || tick().saturating_sub(entry.started) >= 5000
                        })
                    }) {
                        restore_tracked(&state, &worker_executable);
                    }
                    let delay = if windows.is_empty() && pending.is_none() {
                        750
                    } else {
                        250
                    };
                    for _ in 0..delay / 25 {
                        if state.stop.load(Ordering::Acquire) {
                            break;
                        };
                        thread::sleep(Duration::from_millis(25));
                    }
                }
                state.alive.store(false, Ordering::Release);
                state.stop.store(true, Ordering::Release);
                state.pending.store(false, Ordering::Release);
                if let Ok(mut snapshot) = state.snapshot.lock() {
                    *snapshot = None;
                }
                restore_tracked(&state, &worker_executable);
            })
            .map_err(|_| RouterError::RoutingUnavailable)?;
        if ready_receiver.recv_timeout(Duration::from_secs(2)).ok() != Some(true) {
            shared.stop.store(true, Ordering::Release);
            return Err(RouterError::RoutingUnavailable);
        };
        // Win32 delivers low-level callbacks on the registering thread.
        // Dedicated pumping keeps settings, dialogs and disk I/O off that path.
        let (started, ready) = mpsc::sync_channel(1);
        let hook_shared = shared.clone();
        let hooks = thread::Builder::new()
            .name("Gecko shortcuts".into())
            .spawn(move || pump_hooks(hook_shared, sender, started, observe_mouse))
            .map_err(|_| {
                shared.stop.store(true, Ordering::Release);
                RouterError::RoutingUnavailable
            })?;
        if ready.recv_timeout(Duration::from_secs(2)).ok() != Some(true) {
            shared.stop.store(true, Ordering::Release);
            return Err(RouterError::RoutingUnavailable);
        }
        Ok(Some(Self {
            shared,
            worker: Some(worker),
            hooks: Some(hooks),
            executable,
        }))
    }
    pub fn activate(&self) {
        self.shared.active.store(true, Ordering::Release);
    }
    pub fn healthy(&self) -> bool {
        self.shared.operational()
            && self.hooks.as_ref().is_some_and(|h| !h.is_finished())
            && self.worker.as_ref().is_some_and(|h| !h.is_finished())
    }
    pub fn await_healthy(&self) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && !self.shared.stop.load(Ordering::Acquire) {
            if self.healthy() {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(25));
        }
        Err(RouterError::RoutingUnavailable)
    }

    pub fn diagnostics(&self) -> serde_json::Value {
        let state = &self.shared;
        let restoring = state
            .minimised
            .try_lock()
            .ok()
            .and_then(|slot| slot.as_ref().map(|s| s.restore_since.is_some()));
        let armed = state
            .arm
            .try_lock()
            .is_ok_and(|slot| slot.as_ref().is_some_and(|a| tick() < a.deadline));
        serde_json::json!({
            "healthy":self.healthy(),
            "keyboardHookAvailable":state.keyboard.load(Ordering::Acquire),
            "middleClickHookAvailable":state.mouse.load(Ordering::Acquire),
            "middleClickStage":match restoring {Some(true)=>"Restoring",Some(false)=>"Minimised",None if armed=>"Armed",None=>"Idle"},
            "pendingVerificationCount":u8::from(state.pending.load(Ordering::Acquire)),
            "pendingRestorationCount":u8::from(restoring==Some(true)),
            "lastConversionOutcome":state.last_outcome.try_lock().map(|s|*s).unwrap_or("Unavailable"),
            "verifiedCount":state.converted.load(Ordering::Relaxed),
            "failedCount":state.failed.load(Ordering::Relaxed),
            "restorationFailed":state.restore_failed.load(Ordering::Acquire),
        })
    }

    pub fn stop(&mut self) -> Result<()> {
        self.shared.stop.store(true, Ordering::Release);
        self.shared.alive.store(false, Ordering::Release);
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            restore_tracked(&self.shared, &self.executable);
            for handle in [&mut self.hooks, &mut self.worker] {
                if handle.as_ref().is_some_and(JoinHandle::is_finished)
                    && let Some(thread) = handle.take()
                {
                    thread.join().map_err(|_| RouterError::RoutingUnavailable)?;
                }
            }
            if self.hooks.is_none()
                && self.worker.is_none()
                && self.shared.minimised.lock().is_ok_and(|v| v.is_none())
            {
                return if self.shared.restore_failed.load(Ordering::Acquire) {
                    Err(RouterError::RoutingUnavailable)
                } else {
                    Ok(())
                };
            }
            if Instant::now() >= deadline {
                return Err(RouterError::RoutingUnavailable);
            }
            thread::sleep(Duration::from_millis(25));
        }
    }
}
impl Drop for Runtime {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}
fn pump_hooks(
    shared: Arc<Shared>,
    sender: SyncSender<()>,
    started: SyncSender<bool>,
    observe_mouse: bool,
) {
    let Ok(mut global) = HOOK.lock() else {
        return;
    };
    if global.is_some() || shared.stop.load(Ordering::Acquire) {
        return;
    }
    *global = Some(HookState {
        shared: shared.clone(),
        sender,
        held: HashSet::new(),
    });
    // SAFETY: hook callbacks have static lifetime. Both handles stay on
    // their installing thread until unhooked before its message pump exits.
    let module = unsafe { GetModuleHandleW(std::ptr::null()) };
    let keyboard = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), module, 0) };
    if keyboard.is_null() {
        *global = None;
        return;
    }
    let mouse = if observe_mouse {
        unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), module, 0) }
    } else {
        std::ptr::null_mut()
    };
    shared.keyboard.store(true, Ordering::Release);
    shared.mouse.store(!mouse.is_null(), Ordering::Release);
    drop(global);
    let _ = started.send(true);
    let mut message: MSG = unsafe { std::mem::zeroed() };
    'pump: while !shared.stop.load(Ordering::Acquire) {
        // A bounded timeout allows shutdown even if no keyboard event occurs.
        if unsafe {
            MsgWaitForMultipleObjectsEx(0, std::ptr::null(), 50, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        } == WAIT_FAILED
        {
            break;
        }
        while unsafe { PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
            if message.message == WM_QUIT || shared.stop.load(Ordering::Acquire) {
                break 'pump;
            }
            unsafe {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
    shared.stop.store(true, Ordering::Release);
    shared.keyboard.store(false, Ordering::Release);
    shared.mouse.store(false, Ordering::Release);
    unsafe {
        UnhookWindowsHookEx(keyboard);
        if !mouse.is_null() {
            UnhookWindowsHookEx(mouse);
        }
    }
    if let Ok(mut global) = HOOK.lock() {
        *global = None;
    }
}

struct StagingWindow {
    window: WindowIdentity,
    started: u64,
    restore_since: Option<u64>,
    hidden_since: Option<u64>,
    last_post: Option<u64>,
    confirmations: u8,
}
#[derive(PartialEq, Eq, Debug)]
enum Restore {
    Wait,
    Post,
    Confirmed,
    Hidden,
    Failed,
}
impl StagingWindow {
    fn new(window: WindowIdentity, started: u64) -> Self {
        Self {
            window,
            started,
            restore_since: None,
            hidden_since: None,
            last_post: None,
            confirmations: 0,
        }
    }
    fn next(&mut self, now: u64, visible: bool, iconic: bool) -> Restore {
        let since = *self.restore_since.get_or_insert(now);
        if !visible {
            self.confirmations = 0;
            return if now.saturating_sub(*self.hidden_since.get_or_insert(now)) >= 2000 {
                Restore::Hidden
            } else {
                Restore::Wait
            };
        }
        self.hidden_since = None;
        if now.saturating_sub(since) >= 10000 {
            return Restore::Failed;
        }
        // The asynchronous minimise may still be queued. Post the matching
        // restore even if the first observation finds a normal window.
        if self
            .last_post
            .is_none_or(|posted| now.saturating_sub(posted) >= 250)
        {
            if iconic || self.last_post.is_none() {
                self.confirmations = 0;
                return Restore::Post;
            }
            if now.saturating_sub(self.started) >= 750 {
                self.confirmations = self.confirmations.saturating_add(1);
                if self.confirmations >= 2 {
                    return Restore::Confirmed;
                }
            }
        }
        Restore::Wait
    }
}

fn restore_tracked(state: &Shared, executable: &std::path::Path) {
    let Ok(mut slot) = state.minimised.lock() else {
        return;
    };
    let Some(entry) = slot.as_mut() else {
        return;
    };
    let window = entry.window;
    if !window_access::matches(window, executable)
        || window_access::class(window.handle) != "MozillaWindowClass"
    {
        *slot = None;
        return;
    }
    let handle = window.handle as HWND;
    let visible = unsafe { IsWindowVisible(handle) } != 0;
    let iconic = unsafe { IsIconic(handle) } != 0;
    let now = tick();
    match entry.next(now, visible, iconic) {
        Restore::Wait => (),
        Restore::Confirmed => *slot = None,
        Restore::Post => {
            if unsafe { IsWindowVisible(handle) } != 0
                && unsafe { ShowWindowAsync(handle, SW_SHOWNOACTIVATE) } != 0
            {
                entry.last_post = Some(now);
            }
        }
        Restore::Hidden => {
            state.failed.fetch_add(1, Ordering::Relaxed);
            state.outcome("HiddenWindowRetired");
            *slot = None;
        }
        Restore::Failed => {
            state.restore_failed.store(true, Ordering::Release);
            state.outcome("RestorationFailed");
            state.stop.store(true, Ordering::Release);
            *slot = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn staging() -> StagingWindow {
        StagingWindow::new(
            WindowIdentity {
                handle: 1,
                process: 2,
                thread: 3,
                process_created: 4,
            },
            0,
        )
    }
    #[test]
    fn missing_address_retention_expires_and_never_covers_changed_evidence() {
        let page = "https://www.youtube.com/watch?v=abc";
        let window = staging().window;
        let (verified, key) = input_verification(None, window, page, Some(page), 10).unwrap();
        let previous = InputSnapshot {
            window,
            verified,
            page: key,
            ordinary: Arc::default(),
        };
        assert_eq!(
            input_verification(Some(&previous), window, page, None, 1009)
                .unwrap()
                .0,
            10
        );
        assert!(input_verification(Some(&previous), window, page, None, 1010).is_none());
        let changed = WindowIdentity {
            process_created: 3,
            ..window
        };
        assert!(input_verification(Some(&previous), changed, page, None, 20).is_none());
        assert!(
            input_verification(
                Some(&previous),
                window,
                "https://www.youtube.com/",
                None,
                20
            )
            .is_none()
        );
        assert!(
            input_verification(
                Some(&previous),
                window,
                page,
                Some("https://example.com"),
                20
            )
            .is_none()
        );
        assert!(input_verification(None, window, page, None, 20).is_none());
    }
    #[test]
    fn asynchronous_minimise_requires_a_restore_post_settling_and_confirmation() {
        let mut s = staging();
        assert_eq!(s.next(10, true, false), Restore::Post);
        s.last_post = Some(10);
        assert_eq!(s.next(200, true, false), Restore::Wait);
        assert_eq!(s.next(290, true, true), Restore::Post);
        s.last_post = Some(290);
        assert_eq!(s.next(740, true, false), Restore::Wait);
        assert_eq!(s.next(750, true, false), Restore::Wait);
        assert_eq!(s.next(800, true, false), Restore::Confirmed);
    }
    #[test]
    fn hidden_windows_are_never_shown_and_retries_are_bounded() {
        let mut s = staging();
        assert_eq!(s.next(20, false, true), Restore::Wait);
        assert_eq!(s.next(2000, false, false), Restore::Wait);
        assert_eq!(s.next(2020, false, false), Restore::Hidden);
        let mut s = staging();
        assert_eq!(s.next(0, true, true), Restore::Post);
        assert_eq!(s.next(10000, true, true), Restore::Failed);
    }
    #[test]
    fn health_requires_worker_progress_and_keyboard_but_mouse_is_optional() {
        let state = Shared::new();
        state.active.store(true, Ordering::Release);
        state.alive.store(true, Ordering::Release);
        state.keyboard.store(true, Ordering::Release);
        assert!(!state.operational());
        state.completed_pass.store(true, Ordering::Release);
        assert!(state.operational());
        state.keyboard.store(false, Ordering::Release);
        assert!(!state.operational());
        state.keyboard.store(true, Ordering::Release);
        state.stop.store(true, Ordering::Release);
        assert!(!state.operational());
    }
}
