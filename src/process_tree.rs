//! Retained process handles prove test-process ownership across launcher hand-offs.
use crate::{Result, RouterError, paths, window_access};
use std::{
    os::windows::io::AsRawHandle,
    path::{Path, PathBuf},
    process::Child,
};
use windows_sys::Win32::{
    Foundation::*,
    Storage::FileSystem::SYNCHRONIZE,
    System::{Diagnostics::ToolHelp::*, Threading::*},
};

struct Process {
    id: u32,
    birth: u64,
    handle: HANDLE,
    owned: bool,
}
pub struct ProcessTree {
    nodes: Vec<Process>,
    complete: bool,
    profile: PathBuf,
    gecko: bool,
}
#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum: u16,
    buffer: *const u16,
}
#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryInformationProcess(
        process: HANDLE,
        class: u32,
        buffer: *mut std::ffi::c_void,
        length: u32,
        returned: *mut u32,
    ) -> i32;
}
pub(crate) fn uses_profile(
    window: window_access::WindowIdentity,
    profile: &Path,
    gecko: bool,
) -> bool {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, window.process);
        if handle.is_null() {
            return false;
        }
        let matches = times(handle)
            .is_some_and(|(birth, exit)| birth == window.process_created && exit == 0)
            && profile_matches(handle, profile, gecko);
        CloseHandle(handle);
        matches
    }
}

fn profile_matches(handle: HANDLE, profile: &Path, gecko: bool) -> bool {
    let mut required = 0;
    unsafe { NtQueryInformationProcess(handle, 60, std::ptr::null_mut(), 0, &mut required) };
    if required < std::mem::size_of::<UnicodeString>() as u32 || required > 65536 {
        return false;
    };
    let mut data = vec![0u64; (required as usize).div_ceil(8)];
    let mut written = 0;
    if unsafe {
        NtQueryInformationProcess(handle, 60, data.as_mut_ptr().cast(), required, &mut written)
    } != 0
        || written > required
        || written < std::mem::size_of::<UnicodeString>() as u32
    {
        return false;
    };
    // The u64 backing allocation is suitably aligned for the x64 header.
    // Only the reported output span belongs to the returned command line.
    let value = unsafe { &*(data.as_ptr() as *const UnicodeString) };
    let start = data.as_ptr() as usize;
    let Some(offset) = (value.buffer as usize).checked_sub(start) else {
        return false;
    };
    if !offset.is_multiple_of(2)
        || offset < std::mem::size_of::<UnicodeString>()
        || value.length == 0
        || !value.length.is_multiple_of(2)
        || value.length > value.maximum
        || offset
            .checked_add(value.length as usize)
            .is_none_or(|end_of_text| end_of_text > written as usize)
    {
        return false;
    };
    // Derive the slice pointer from the allocation after checking alignment
    // and bounds, rather than trusting the pointer returned in the header.
    let Ok(text) = String::from_utf16(unsafe {
        std::slice::from_raw_parts(
            data.as_ptr().cast::<u16>().add(offset / 2),
            value.length as usize / 2,
        )
    }) else {
        return false;
    };
    if text.contains('\0') {
        return false;
    };
    let Ok(arguments) = crate::native_app::split_arguments(&text) else {
        return false;
    };
    profile_arguments_match(&arguments, profile, gecko)
}
fn profile_arguments_match(arguments: &[std::ffi::OsString], profile: &Path, gecko: bool) -> bool {
    let mut selected = None;
    for (index, value) in arguments.iter().enumerate() {
        let Some(value) = value.to_str() else {
            return false;
        };
        let candidate = if gecko && value.eq_ignore_ascii_case("-profile") {
            arguments.get(index + 1).and_then(|v| v.to_str())
        } else if !gecko {
            value.strip_prefix("--user-data-dir=")
        } else {
            None
        };
        if let Some(candidate) = candidate {
            if selected.is_some() {
                return false;
            }
            selected = Some(candidate);
        } else if gecko && value.eq_ignore_ascii_case("-profile") {
            return false;
        }
    }
    selected.is_some_and(|value| {
        paths::normalise(value).is_ok_and(|value| paths::equal(&value, profile))
    })
}
fn times(handle: HANDLE) -> Option<(u64, u64)> {
    unsafe {
        let mut create: FILETIME = std::mem::zeroed();
        let mut exit: FILETIME = std::mem::zeroed();
        let mut kernel: FILETIME = std::mem::zeroed();
        let mut user: FILETIME = std::mem::zeroed();
        if GetProcessTimes(handle, &mut create, &mut exit, &mut kernel, &mut user) == 0 {
            return None;
        };
        Some((
            ((create.dwHighDateTime as u64) << 32) | create.dwLowDateTime as u64,
            ((exit.dwHighDateTime as u64) << 32) | exit.dwLowDateTime as u64,
        ))
    }
}
impl ProcessTree {
    pub fn new(child: &Child, profile: &Path, gecko: bool) -> Result<Self> {
        let mut handle = std::ptr::null_mut();
        if unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                child.as_raw_handle() as HANDLE,
                GetCurrentProcess(),
                &mut handle,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        } == 0
        {
            return Err(RouterError::BrowserUnavailable);
        };
        let Some((birth, _)) = times(handle) else {
            unsafe { CloseHandle(handle) };
            return Err(RouterError::BrowserUnavailable);
        };
        Ok(Self {
            complete: true,
            profile: profile.to_path_buf(),
            gecko,
            nodes: vec![Process {
                id: child.id(),
                birth,
                handle,
                owned: true,
            }],
        })
    }
    pub fn refresh(&mut self, executable: &Path) {
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                self.complete = false;
                return;
            };
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut pairs = Vec::new();
            let mut more = Process32FirstW(snapshot, &mut entry);
            while more != 0 && pairs.len() < 8192 {
                pairs.push((entry.th32ProcessID, entry.th32ParentProcessID));
                more = Process32NextW(snapshot, &mut entry);
            }
            if more != 0 {
                self.complete = false;
            }
            CloseHandle(snapshot);
            for _ in 0..8 {
                let before = self.nodes.len();
                for (id, parent) in &pairs {
                    if !self.nodes.iter().any(|node| node.id == *parent) {
                        continue;
                    }
                    let Some((path, birth)) = window_access::process_identity(*id) else {
                        continue;
                    };
                    if self
                        .nodes
                        .iter()
                        .any(|node| node.id == *id && node.birth == birth)
                    {
                        continue;
                    };
                    if !paths::equal(&path, executable) {
                        continue;
                    };
                    let Some(parent) = self
                        .nodes
                        .iter()
                        .filter(|node| node.id == *parent && node.birth <= birth)
                        .max_by_key(|node| node.birth)
                    else {
                        continue;
                    };
                    let Some((_, exit)) = times(parent.handle) else {
                        self.complete = false;
                        continue;
                    };
                    if self.nodes.len() >= 256 {
                        self.complete = false;
                        continue;
                    };
                    let handle = OpenProcess(
                        PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE | PROCESS_TERMINATE,
                        0,
                        *id,
                    );
                    if handle.is_null() {
                        continue;
                    };
                    if times(handle).is_none_or(|(created, _)| created != birth) {
                        CloseHandle(handle);
                        continue;
                    };
                    // Firefox can queue an exact-profile child after its launcher
                    // exits. Require the generated profile argument before crossing
                    // that ambiguous parent-lifetime boundary; never use names alone.
                    if exit != 0
                        && birth > exit
                        && !profile_matches(handle, &self.profile, self.gecko)
                    {
                        CloseHandle(handle);
                        self.complete = false;
                        continue;
                    }
                    self.nodes.push(Process {
                        id: *id,
                        birth,
                        handle,
                        owned: true,
                    });
                }
                if self.nodes.len() == before {
                    break;
                };
            }
        }
    }
    pub fn owns(&self, window: window_access::WindowIdentity) -> bool {
        self.nodes.iter().any(|node| {
            node.id == window.process
                && node.birth == window.process_created
                && times(node.handle).is_some_and(|(_, exit)| exit == 0)
        })
    }
    pub fn exited(&self) -> bool {
        self.complete
            && self
                .nodes
                .iter()
                .all(|node| unsafe { WaitForSingleObject(node.handle, 0) } == WAIT_OBJECT_0)
    }
    pub fn terminate(&self) {
        // Exact retained handles, never Stop-Process/name matches or recyclable PIDs.
        for node in self.nodes.iter().rev() {
            if unsafe { WaitForSingleObject(node.handle, 0) } == WAIT_TIMEOUT {
                unsafe { TerminateProcess(node.handle, 1) };
            }
        }
    }
}
impl Drop for ProcessTree {
    fn drop(&mut self) {
        for node in &self.nodes {
            if node.owned && !node.handle.is_null() {
                unsafe { CloseHandle(node.handle) };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn delayed_handoff_requires_one_exact_profile_argument() {
        let profile = Path::new(r"F:\isolated\generated\profile");
        let args = |items: &[&str]| items.iter().map(OsString::from).collect::<Vec<_>>();
        assert!(profile_arguments_match(
            &args(&[
                "browser.exe",
                "-no-remote",
                "-profile",
                "f:/isolated/generated/profile",
            ]),
            profile,
            true
        ));
        assert!(!profile_arguments_match(
            &args(&["browser.exe", "-profile", r"F:\other\profile",]),
            profile,
            true
        ));
        assert!(!profile_arguments_match(
            &args(&[
                "browser.exe",
                "-profile",
                r"F:\isolated\generated\profile",
                "-profile",
                r"F:\other",
            ]),
            profile,
            true
        ));
        assert!(!profile_arguments_match(
            &args(&["browser.exe", "-profile"]),
            profile,
            true
        ));
        assert!(profile_arguments_match(
            &args(&[
                "browser.exe",
                "--user-data-dir=F:/isolated/generated/profile",
            ]),
            profile,
            false
        ));
        assert!(!profile_arguments_match(
            &args(&[
                "browser.exe",
                "--user-data-dir=F:/isolated/generated/profile",
                "--user-data-dir=F:/other",
            ]),
            profile,
            false
        ));
    }
}
