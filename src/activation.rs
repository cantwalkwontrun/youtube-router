//! A second desktop launch can ask this exact running application to reopen.
//! No window is shown, focused, closed or launched here; the existing UI thread
//! decides how to respond to a bounded intent. Profile payloads contain only
//! an opaque identifier split across two integers, never paths or pointers.
use crate::{native, paths, startup::Intent};
use std::{
    mem,
    path::{Path, PathBuf},
    ptr,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, FILETIME, HANDLE, HWND, STILL_ACTIVE},
    Security::{
        GetLengthSid, GetTokenInformation, IsValidSid, TOKEN_QUERY, TOKEN_USER, TokenSessionId,
        TokenUser,
    },
    System::Threading::{
        GetCurrentProcessId, GetExitCodeProcess, GetProcessTimes, OpenProcess, OpenProcessToken,
        PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    },
    UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, FindWindowW, GA_ROOT, GetAncestor, GetClassNameW, GetPropW,
        GetWindowThreadProcessId, IsWindow, PostMessageW, RemovePropW, SetPropW, WM_APP,
    },
};

pub const ACTIVATE_MESSAGE: u32 = WM_APP + 25;
pub const ACTIVATE_PROFILE_MESSAGE: u32 = WM_APP + 26;
pub const ACTIVATE_PROFILES_MESSAGE: u32 = WM_APP + 27;
pub(crate) const HEALTH_MESSAGE: u32 = WM_APP + 28;
pub(crate) const STOP_MESSAGE: u32 = WM_APP + 29;
pub(crate) const UPDATE_STOP: u32 = WM_APP + 32;
pub(crate) const UPDATE_RESTORE: u32 = WM_APP + 33;
const ROOT_CLASS: &str = "YouTubeWindowRouterRustPrototype.Settings";
const PROPERTY: &str =
    "YouTubeWindowRouterRustPrototype.Activation.v1.4A412174-68B6-40CD-9E67-C9A9837AE06A";
const RETRY_BUDGET: Duration = Duration::from_millis(250);
const RETRY_INTERVAL: Duration = Duration::from_millis(25);

/// Preserve all 128 identifier bits in an x64 window message. These integers
/// are values, never addresses or cross-process pointers.
pub fn encode_profile(id: &str) -> Option<(usize, isize)> {
    if !crate::profile_registry::valid_id(id) {
        return None;
    }
    #[cfg(target_pointer_width = "64")]
    {
        let high = u64::from_str_radix(&id[..16], 16).ok()?;
        let low = u64::from_str_radix(&id[16..], 16).ok()?;
        Some((high as usize, low as isize))
    }
    #[cfg(not(target_pointer_width = "64"))]
    {
        None
    }
}

pub fn decode_profile(wparam: usize, lparam: isize) -> Option<String> {
    #[cfg(target_pointer_width = "64")]
    {
        let id = format!("{wparam:016x}{:016x}", lparam as u64);
        crate::profile_registry::valid_id(&id).then_some(id)
    }
    #[cfg(not(target_pointer_width = "64"))]
    {
        let _ = (wparam, lparam);
        None
    }
}

fn message_for_intent(intent: &Intent) -> Option<(u32, usize, isize)> {
    match intent {
        Intent::Default | Intent::Route => Some((ACTIVATE_MESSAGE, 0, 0)),
        Intent::Profiles => Some((ACTIVATE_PROFILES_MESSAGE, 0, 0)),
        Intent::Profile(id) => encode_profile(id).map(|(w, l)| (ACTIVATE_PROFILE_MESSAGE, w, l)),
        Intent::Background => None,
    }
}

fn marker() -> HANDLE {
    1usize as HANDLE
}

struct OwnedHandle(HANDLE);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ProcessIdentity {
    pid: u32,
    created: u64,
    executable: PathBuf,
    user: Vec<u8>,
    session: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct WindowIdentity {
    process: ProcessIdentity,
    thread: u32,
}

/// Resolve only ordinary local-drive paths. In particular, stripping the known
/// canonical local-drive prefix must never turn a UNC/device path into a target.
fn canonical_executable(value: &Path) -> Option<PathBuf> {
    fn local(value: &Path) -> Option<PathBuf> {
        let text = value.to_str()?;
        let text = text.strip_prefix(r"\\?\").unwrap_or(text);
        paths::normalise(text).ok()
    }
    let ordinary = local(value)?;
    local(&std::fs::canonicalize(ordinary).ok()?)
}

fn root_window(window: HWND) -> bool {
    if window.is_null() {
        return false;
    }
    unsafe {
        if IsWindow(window) == 0 || GetAncestor(window, GA_ROOT) != window {
            return false;
        }
        let mut name = [0u16; 128];
        let size = GetClassNameW(window, name.as_mut_ptr(), name.len() as i32);
        size > 0 && String::from_utf16(&name[..size as usize]).ok().as_deref() == Some(ROOT_CLASS)
    }
}

fn owner(window: HWND) -> Option<(u32, u32)> {
    if !root_window(window) {
        return None;
    }
    let mut pid = 0;
    let thread = unsafe { GetWindowThreadProcessId(window, &mut pid) };
    (pid != 0 && thread != 0).then_some((pid, thread))
}

/// Mark only a root window belonging to this process. The property is a protocol
/// version, not a secret and not a pointer to application memory.
pub(crate) fn mark_window(window: HWND) -> bool {
    if owner(window).is_none_or(|(pid, _)| pid != unsafe { GetCurrentProcessId() }) {
        return false;
    }
    unsafe { SetPropW(window, native::wide(PROPERTY).as_ptr(), marker()) != 0 }
}

/// Never remove a property from another process or an unrelated window.
pub(crate) fn unmark_window(window: HWND) {
    if owner(window).is_none_or(|(pid, _)| pid != unsafe { GetCurrentProcessId() }) {
        return;
    }
    let property = native::wide(PROPERTY);
    unsafe {
        if GetPropW(window, property.as_ptr()) == marker() {
            RemovePropW(window, property.as_ptr());
        }
    }
}

fn token_identity(process: HANDLE) -> Option<(Vec<u8>, u32)> {
    let mut token = ptr::null_mut();
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 || token.is_null() {
        return None;
    }
    let token = OwnedHandle(token);
    let mut needed = 0;
    unsafe {
        GetTokenInformation(token.0, TokenUser, ptr::null_mut(), 0, &mut needed);
    }
    if !(mem::size_of::<TOKEN_USER>() as u32..=4096).contains(&needed) {
        return None;
    }
    // TOKEN_USER contains a pointer, so the returned buffer must be pointer-aligned.
    let mut words = vec![0usize; (needed as usize).div_ceil(mem::size_of::<usize>())];
    let mut returned = 0;
    if unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            words.as_mut_ptr().cast(),
            needed,
            &mut returned,
        )
    } == 0
        || returned < mem::size_of::<TOKEN_USER>() as u32
        || returned > needed
    {
        return None;
    }
    let data = words.as_ptr().cast::<TOKEN_USER>();
    let sid = unsafe { (*data).User.Sid };
    let begin = words.as_ptr() as usize;
    let end = begin.checked_add(returned as usize)?;
    let start = sid as usize;
    if start < begin || start.checked_add(8)? > end {
        return None;
    }
    let count = unsafe { *sid.cast::<u8>().add(1) } as usize;
    if count > 15 || start.checked_add(8 + count * 4)? > end || unsafe { IsValidSid(sid) } == 0 {
        return None;
    }
    let length = unsafe { GetLengthSid(sid) } as usize;
    if length != 8 + count * 4 {
        return None;
    }
    let user = unsafe { std::slice::from_raw_parts(sid.cast::<u8>(), length) }.to_vec();
    let mut session = 0u32;
    if unsafe {
        GetTokenInformation(
            token.0,
            TokenSessionId,
            (&mut session as *mut u32).cast(),
            mem::size_of::<u32>() as u32,
            &mut returned,
        )
    } == 0
        || returned != mem::size_of::<u32>() as u32
    {
        return None;
    }
    Some((user, session))
}

fn process_identity(pid: u32) -> Option<ProcessIdentity> {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return None;
    }
    let process = OwnedHandle(process);
    let mut text = [0u16; 4096];
    let mut length = text.len() as u32;
    if unsafe { QueryFullProcessImageNameW(process.0, 0, text.as_mut_ptr(), &mut length) } == 0
        || length == 0
        || length as usize > text.len()
    {
        return None;
    }
    let executable = canonical_executable(Path::new(
        &String::from_utf16(&text[..length as usize]).ok()?,
    ))?;
    let mut created: FILETIME = unsafe { mem::zeroed() };
    let mut exit: FILETIME = unsafe { mem::zeroed() };
    let mut kernel: FILETIME = unsafe { mem::zeroed() };
    let mut user_time: FILETIME = unsafe { mem::zeroed() };
    let mut exit_code = 0;
    if unsafe {
        GetProcessTimes(
            process.0,
            &mut created,
            &mut exit,
            &mut kernel,
            &mut user_time,
        )
    } == 0
        || unsafe { GetExitCodeProcess(process.0, &mut exit_code) } == 0
        || exit_code != STILL_ACTIVE as u32
    {
        return None;
    }
    let created = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
    if created == 0 {
        return None;
    }
    let (user, session) = token_identity(process.0)?;
    Some(ProcessIdentity {
        pid,
        created,
        executable,
        user,
        session,
    })
}

fn inspect(window: HWND) -> Option<WindowIdentity> {
    let (pid, thread) = owner(window)?;
    if unsafe { GetPropW(window, native::wide(PROPERTY).as_ptr()) } != marker() {
        return None;
    }
    Some(WindowIdentity {
        process: process_identity(pid)?,
        thread,
    })
}

fn matches(expected: &ProcessIdentity, first: &WindowIdentity, second: &WindowIdentity) -> bool {
    first == second
        && first.process.pid != 0
        && first.process.created != 0
        && first.thread != 0
        && paths::equal(&first.process.executable, &expected.executable)
        && first.process.user == expected.user
        && !expected.user.is_empty()
        && first.process.session == expected.session
}

fn post_candidate(window: HWND, expected: &ProcessIdentity) -> bool {
    post_candidate_intent(window, expected, &Intent::Default)
}

pub fn request_control(stop: bool) -> bool {
    control(if stop { STOP_MESSAGE } else { HEALTH_MESSAGE }, 0, 0)
}

pub fn request_update_control(restore: bool) -> bool {
    let Some((a, b)) = std::env::var("YTR_SESSION")
        .ok()
        .and_then(|id| encode_profile(&id))
    else {
        return false;
    };
    control(if restore { UPDATE_RESTORE } else { UPDATE_STOP }, a, b)
}

fn control(command: u32, a: usize, b: isize) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW,
    };
    let Some(expected) = process_identity(unsafe { GetCurrentProcessId() }) else {
        return false;
    };
    let window = unsafe { FindWindowW(native::wide(ROOT_CLASS).as_ptr(), ptr::null()) };
    let (Some(first), Some(second)) = (inspect(window), inspect(window)) else {
        return false;
    };
    if !matches(&expected, &first, &second) {
        return false;
    }
    let mut response = 0;
    // Only numeric commands with no payload. Stop is queued by the owner so the
    // calling thread never blocks on browser automation or worker shutdown.
    let sent = unsafe {
        SendMessageTimeoutW(
            window,
            command,
            a,
            b,
            SMTO_BLOCK | SMTO_ABORTIFHUNG,
            1500,
            &mut response,
        )
    };
    sent != 0 && response == 1
}

fn post_candidate_intent(window: HWND, expected: &ProcessIdentity, intent: &Intent) -> bool {
    // A sign-in launch is deliberately silent, even if a manager is already
    // running. Do not inspect or grant foreground access to another window.
    if matches!(intent, Intent::Background) {
        return true;
    }
    let Some((message, wparam, lparam)) = message_for_intent(intent) else {
        return false;
    };
    let Some(first) = inspect(window) else {
        return false;
    };
    let Some(second) = inspect(window) else {
        return false;
    };
    if !matches(expected, &first, &second) {
        return false;
    }
    // Recheck the HWND's owner and marker immediately before the bounded post. A
    // reused HWND/PID or a destroyed/unmarked window must not receive activation.
    if owner(window) != Some((first.process.pid, first.thread))
        || unsafe { GetPropW(window, native::wide(PROPERTY).as_ptr()) } != marker()
    {
        return false;
    }
    unsafe {
        // Delegate only to the exact revalidated instance. This does not focus
        // any window; the receiving UI retains that decision. Windows may deny
        // the grant, but activation should still be delivered in that case.
        AllowSetForegroundWindow(first.process.pid);
        PostMessageW(window, message, wparam, lparam) != 0
    }
}

/// Only call after acquiring the existing single-instance mutex has failed.
/// The bounded retry allows the first instance to publish its marked root window
/// during startup. OS calls themselves do not use blocking cross-window sends.
pub fn request_existing() -> bool {
    request_existing_intent(&Intent::Default)
}

pub fn request_existing_intent(intent: &Intent) -> bool {
    if matches!(intent, Intent::Background) {
        return true;
    }
    if message_for_intent(intent).is_none() {
        return false;
    }
    let deadline = Instant::now() + RETRY_BUDGET;
    let Some(mut expected) = process_identity(unsafe { GetCurrentProcessId() }) else {
        return false;
    };
    let Some(executable) = std::env::current_exe()
        .ok()
        .and_then(|path| canonical_executable(&path))
    else {
        return false;
    };
    if !paths::equal(&expected.executable, &executable) {
        return false;
    }
    expected.executable = executable;
    let class = native::wide(ROOT_CLASS);
    loop {
        if Instant::now() >= deadline {
            return false;
        }
        let window = unsafe { FindWindowW(class.as_ptr(), ptr::null()) };
        if !window.is_null() {
            let delivered = if matches!(intent, Intent::Default) {
                post_candidate(window, &expected)
            } else {
                post_candidate_intent(window, &expected, intent)
            };
            if delivered {
                return true;
            }
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return false;
        };
        std::thread::sleep(RETRY_INTERVAL.min(remaining));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};
    use windows_sys::Win32::{
        Foundation::{LPARAM, LRESULT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE,
            PeekMessageW, RegisterClassW, UnregisterClassW, WNDCLASSW, WS_OVERLAPPED,
        },
    };

    fn identity() -> ProcessIdentity {
        ProcessIdentity {
            pid: 41,
            created: 123,
            executable: PathBuf::from(r"C:\Apps\YouTubeWindowRouterRust.exe"),
            user: vec![1, 2, 3],
            session: 7,
        }
    }

    #[test]
    fn exact_executable_user_session_and_stable_process_creation_are_required() {
        let expected = identity();
        let first = WindowIdentity {
            process: expected.clone(),
            thread: 11,
        };
        assert!(matches(&expected, &first, &first));
        for changed in [
            ProcessIdentity {
                executable: PathBuf::from(r"C:\Legacy\YouTubeWindowRouterRust.exe"),
                ..expected.clone()
            },
            ProcessIdentity {
                executable: PathBuf::from(r"C:\Apps\YouTubeWindowRouter.exe"),
                ..expected.clone()
            },
            ProcessIdentity {
                user: vec![9],
                ..expected.clone()
            },
            ProcessIdentity {
                session: 8,
                ..expected.clone()
            },
            ProcessIdentity {
                created: 0,
                ..expected.clone()
            },
            ProcessIdentity {
                pid: 0,
                ..expected.clone()
            },
        ] {
            let candidate = WindowIdentity {
                process: changed,
                thread: 11,
            };
            assert!(!matches(&expected, &candidate, &candidate));
        }
        let reused_pid = WindowIdentity {
            process: ProcessIdentity {
                created: 124,
                ..expected.clone()
            },
            thread: 11,
        };
        assert!(!matches(&expected, &first, &reused_pid));
        let reused_thread = WindowIdentity {
            thread: 12,
            ..first.clone()
        };
        assert!(!matches(&expected, &first, &reused_thread));
        assert!(!matches(
            &expected,
            &WindowIdentity {
                thread: 0,
                ..first.clone()
            },
            &WindowIdentity { thread: 0, ..first }
        ));
    }

    #[test]
    fn null_and_unrelated_windows_are_never_marked_or_posted_to() {
        assert!(!mark_window(ptr::null_mut()));
        unmark_window(ptr::null_mut());
        assert!(!post_candidate(ptr::null_mut(), &identity()));
    }

    #[test]
    fn executable_resolution_rejects_unc_device_relative_and_traversal_paths() {
        for value in [
            r"\\server\share\app.exe",
            r"\\?\UNC\server\share\app.exe",
            r"\\.\PhysicalDrive0",
            r"C:relative.exe",
            r"C:\Apps\..\Outside\app.exe",
            "C:\\Apps\\bad\0.exe",
        ] {
            assert!(canonical_executable(Path::new(value)).is_none());
        }
    }

    #[test]
    fn profile_payloads_are_canonical_values_not_paths_or_pointers() {
        for invalid in [
            "",
            "..",
            "C:\\Private",
            "0123456789ABCDEF0123456789ABCDEF",
            "0123456789abcdef0123456789abcde/",
            "0123456789abcdef0123456789abcde\0",
        ] {
            assert!(encode_profile(invalid).is_none());
        }
        for id in [
            "00000000000000000000000000000000",
            "ffffffffffffffffffffffffffffffff",
            "0123456789abcdef8000000000000000",
            "80000000000000000123456789abcdef",
        ] {
            #[cfg(target_pointer_width = "64")]
            {
                let (w, l) = encode_profile(id).unwrap();
                assert_eq!(decode_profile(w, l).as_deref(), Some(id));
                assert_eq!(
                    message_for_intent(&Intent::Profile(id.into())),
                    Some((ACTIVATE_PROFILE_MESSAGE, w, l))
                );
            }
            #[cfg(not(target_pointer_width = "64"))]
            {
                assert!(encode_profile(id).is_none());
                assert!(decode_profile(0, 0).is_none());
            }
        }
        assert_eq!(
            message_for_intent(&Intent::Default),
            Some((ACTIVATE_MESSAGE, 0, 0))
        );
        assert_eq!(
            message_for_intent(&Intent::Profiles),
            Some((ACTIVATE_PROFILES_MESSAGE, 0, 0))
        );
        assert_eq!(message_for_intent(&Intent::Background), None);
        assert!(message_for_intent(&Intent::Profile("invalid".into())).is_none());
    }

    #[test]
    fn background_intent_never_needs_a_window_or_process_identity() {
        assert!(post_candidate_intent(
            ptr::null_mut(),
            &identity(),
            &Intent::Background
        ));
        assert!(!post_candidate_intent(
            ptr::null_mut(),
            &identity(),
            &Intent::Profiles
        ));
        assert!(!post_candidate_intent(
            ptr::null_mut(),
            &identity(),
            &Intent::Profile("bad".into())
        ));
    }

    static RECEIVED: AtomicUsize = AtomicUsize::new(0);
    static PROFILES_RECEIVED: AtomicUsize = AtomicUsize::new(0);
    static PROFILE_RECEIVED: AtomicUsize = AtomicUsize::new(0);
    static PROFILE_WPARAM: AtomicUsize = AtomicUsize::new(0);
    static PROFILE_LPARAM: AtomicIsize = AtomicIsize::new(0);
    unsafe extern "system" fn fixture_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if message == ACTIVATE_MESSAGE {
            assert_eq!(wparam, 0);
            assert_eq!(lparam, 0);
            RECEIVED.fetch_add(1, Ordering::Relaxed);
            return 0;
        }
        if message == ACTIVATE_PROFILES_MESSAGE {
            assert_eq!(wparam, 0);
            assert_eq!(lparam, 0);
            PROFILES_RECEIVED.fetch_add(1, Ordering::Relaxed);
            return 0;
        }
        if message == ACTIVATE_PROFILE_MESSAGE {
            PROFILE_WPARAM.store(wparam, Ordering::Relaxed);
            PROFILE_LPARAM.store(lparam, Ordering::Relaxed);
            PROFILE_RECEIVED.fetch_add(1, Ordering::Relaxed);
            return 0;
        }
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
    }

    #[test]
    fn owned_hidden_fixture_accepts_only_marked_activation_and_unmarks_cleanly() {
        // Never call request_existing/FindWindow in a test: another real instance
        // may be running. Operate only on the exact hidden HWND created here.
        unsafe {
            let instance = GetModuleHandleW(ptr::null());
            let class = native::wide(ROOT_CLASS);
            let definition = WNDCLASSW {
                lpfnWndProc: Some(fixture_proc),
                hInstance: instance,
                lpszClassName: class.as_ptr(),
                ..mem::zeroed()
            };
            assert_ne!(RegisterClassW(&definition), 0);
            let window = CreateWindowExW(
                0,
                class.as_ptr(),
                native::wide("Owned activation test fixture").as_ptr(),
                WS_OVERLAPPED,
                0,
                0,
                32,
                32,
                ptr::null_mut(),
                ptr::null_mut(),
                instance,
                ptr::null(),
            );
            assert!(!window.is_null());
            let expected = process_identity(GetCurrentProcessId()).unwrap();
            assert!(!post_candidate(window, &expected));
            assert!(!post_candidate_intent(window, &expected, &Intent::Profiles));
            assert!(mark_window(window));
            assert!(post_candidate(window, &expected));
            assert!(post_candidate_intent(window, &expected, &Intent::Profiles));
            assert!(post_candidate_intent(
                window,
                &expected,
                &Intent::Background
            ));
            assert!(!post_candidate_intent(
                window,
                &expected,
                &Intent::Profile("bad".into())
            ));
            #[cfg(target_pointer_width = "64")]
            let id = "fedcba98765432108000000000000000";
            #[cfg(target_pointer_width = "64")]
            assert!(post_candidate_intent(
                window,
                &expected,
                &Intent::Profile(id.into())
            ));
            let mut message: MSG = mem::zeroed();
            while PeekMessageW(
                &mut message,
                window,
                ACTIVATE_MESSAGE,
                ACTIVATE_PROFILES_MESSAGE,
                PM_REMOVE,
            ) != 0
            {
                DispatchMessageW(&message);
            }
            assert_eq!(RECEIVED.load(Ordering::Relaxed), 1);
            assert_eq!(PROFILES_RECEIVED.load(Ordering::Relaxed), 1);
            #[cfg(target_pointer_width = "64")]
            {
                assert_eq!(PROFILE_RECEIVED.load(Ordering::Relaxed), 1);
                assert_eq!(
                    decode_profile(
                        PROFILE_WPARAM.load(Ordering::Relaxed),
                        PROFILE_LPARAM.load(Ordering::Relaxed)
                    )
                    .as_deref(),
                    Some(id)
                );
            }
            unmark_window(window);
            assert!(!post_candidate(window, &expected));
            assert!(!post_candidate_intent(window, &expected, &Intent::Profiles));
            assert_eq!(
                GetPropW(window, native::wide(PROPERTY).as_ptr()),
                ptr::null_mut()
            );
            assert_ne!(DestroyWindow(window), 0);
            assert_ne!(UnregisterClassW(class.as_ptr(), instance), 0);
        }
    }
}
