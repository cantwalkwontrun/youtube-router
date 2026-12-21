//! Narrow Win32 boundary. No input hooks, window enumeration or browser UI automation.
use crate::{Result, RouterError};
use std::{ffi::OsStr, os::windows::ffi::OsStrExt, path::Path, ptr};
use windows_sys::Win32::{
    Foundation::*,
    Storage::FileSystem::*,
    System::{Registry::*, Threading::*},
};

pub fn random_identifier() -> Result<String> {
    use windows_sys::Win32::Security::Cryptography::{
        BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
    };
    let mut bytes = [0u8; 16];
    // Windows CSPRNG; no process, account or machine identifiers in folder names.
    if unsafe {
        BCryptGenRandom(
            ptr::null_mut(),
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    } < 0
    {
        return Err(RouterError::WindowsFailure);
    }
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
    value.as_ref().encode_wide().chain(Some(0)).collect()
}

pub(crate) fn confirm_local_action(value: &str) -> Result<bool> {
    use windows_sys::Win32::UI::{
        Input::KeyboardAndMouse::GetActiveWindow, WindowsAndMessaging::*,
    };
    unsafe {
        let owner = GetActiveWindow();
        let mut process = 0;
        if owner.is_null()
            || GetWindowThreadProcessId(owner, &mut process) == 0
            || process != GetCurrentProcessId()
        {
            return Err(RouterError::WindowsFailure);
        }
        use crate::onboarding_host::update_dialog::{Prompt, prompt};
        if let Some(choice) = prompt(owner, Prompt::Confirm, value) {
            return Ok(choice);
        }
        Ok(MessageBoxW(
            owner,
            wide(value).as_ptr(),
            wide("YouTube Router").as_ptr(),
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
        ) == IDYES)
    }
}

/// Conservative deletion guard: never stop browsers or inspect their private
/// command lines. Any running instance of the affected browser blocks removal.
pub(crate) fn browser_running(kind: crate::model::BrowserKind) -> Result<bool> {
    use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(RouterError::WindowsFailure);
        }
        let result = (|| {
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            if Process32FirstW(snapshot, &mut entry) == 0 {
                return Err(RouterError::WindowsFailure);
            }
            loop {
                let length = entry
                    .szExeFile
                    .iter()
                    .position(|value| *value == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..length]);
                if kind
                    .executables()
                    .iter()
                    .any(|value| name.eq_ignore_ascii_case(value))
                {
                    return Ok(true);
                }
                if Process32NextW(snapshot, &mut entry) == 0 {
                    return if GetLastError() == ERROR_NO_MORE_FILES {
                        Ok(false)
                    } else {
                        Err(RouterError::WindowsFailure)
                    };
                }
            }
        })();
        CloseHandle(snapshot);
        result
    }
}

/// Explicit native copy only; the offline web view retains clipboard denial.
/// Fail closed unless this UI thread has an active window owned by this process.
pub(crate) fn copy_text_to_clipboard(text: &str) -> Result<()> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
    copy_text_for_owner(unsafe { GetActiveWindow() }, text)
}

/// A tray command can own the clipboard via its hidden router window, even
/// while no window on the UI thread is active. Reject foreign window handles.
pub(crate) fn copy_text_for_owner(owner: HWND, text: &str) -> Result<()> {
    use windows_sys::Win32::{
        System::{DataExchange::*, Memory::*},
        UI::WindowsAndMessaging::GetWindowThreadProcessId,
    };
    if text.is_empty() || text.len() > 16 * 1024 || text.contains('\0') {
        return Err(RouterError::MetadataInvalid);
    }
    let value = wide(text);
    unsafe {
        let mut process = 0;
        if owner.is_null()
            || GetWindowThreadProcessId(owner, &mut process) == 0
            || process != GetCurrentProcessId()
        {
            return Err(RouterError::WindowsFailure);
        }
        let allocation = GlobalAlloc(GMEM_MOVEABLE, std::mem::size_of_val(value.as_slice()));
        if allocation.is_null() {
            return Err(RouterError::WindowsFailure);
        }
        let buffer = GlobalLock(allocation);
        if buffer.is_null() {
            GlobalFree(allocation);
            return Err(RouterError::WindowsFailure);
        }
        ptr::copy_nonoverlapping(value.as_ptr(), buffer.cast(), value.len());
        GlobalUnlock(allocation);
        // Prepare the complete Unicode payload before changing the clipboard.
        let copied = if OpenClipboard(owner) != 0 {
            let success = EmptyClipboard() != 0 && !SetClipboardData(13, allocation).is_null();
            CloseClipboard();
            success
        } else {
            false
        };
        if !copied {
            GlobalFree(allocation);
            return Err(RouterError::WindowsFailure);
        }
        // SetClipboardData has transferred allocation ownership to Windows.
        Ok(())
    }
}

fn version_words(data: &[u32], address: *const std::ffi::c_void, count: usize) -> Option<&[u16]> {
    let start = data.as_ptr() as usize;
    let address_value = address as usize;
    let end = start.checked_add(std::mem::size_of_val(data))?;
    let value_end = address_value.checked_add(count.checked_mul(2)?)?;
    if count == 0 || address_value < start || value_end > end || !address_value.is_multiple_of(2) {
        return None;
    }
    // VerQueryValueW returned this aligned span inside our version block.
    let offset = (address_value - start) / 2;
    Some(unsafe { std::slice::from_raw_parts(data.as_ptr().cast::<u16>().add(offset), count) })
}

pub fn executable_identity(path: &Path) -> Option<(String, String)> {
    unsafe {
        let path = wide(path);
        let mut unused = 0;
        let size = GetFileVersionInfoSizeW(path.as_ptr(), &mut unused);
        if size == 0 || size > 2 * 1024 * 1024 {
            return None;
        }
        let mut data = vec![0u32; (size as usize).div_ceil(4)];
        if GetFileVersionInfoW(path.as_ptr(), 0, size, data.as_mut_ptr().cast()) == 0 {
            return None;
        }
        let mut translations: *mut std::ffi::c_void = ptr::null_mut();
        let mut bytes = 0;
        let query = wide(r"\VarFileInfo\Translation");
        if VerQueryValueW(
            data.as_ptr().cast(),
            query.as_ptr(),
            &mut translations,
            &mut bytes,
        ) == 0
            || bytes < 4
            || bytes % 4 != 0
        {
            return None;
        }
        let words = version_words(&data, translations, bytes as usize / 2)?;
        for pair in words.as_chunks::<2>().0.iter().take(16) {
            let read = |key: &str| -> Option<String> {
                let query = wide(format!(
                    r"\StringFileInfo\{:04x}{:04x}\{}",
                    pair[0], pair[1], key
                ));
                let mut value: *mut std::ffi::c_void = ptr::null_mut();
                let mut length = 0;
                if VerQueryValueW(
                    data.as_ptr().cast(),
                    query.as_ptr(),
                    &mut value,
                    &mut length,
                ) == 0
                    || value.is_null()
                    || length == 0
                    || length > 4096
                {
                    return None;
                }
                let text = version_words(&data, value, length as usize)?;
                Some(String::from_utf16_lossy(
                    &text[..text.iter().position(|c| *c == 0).unwrap_or(text.len())],
                ))
            };
            if let (Some(product), Some(original)) = (read("ProductName"), read("OriginalFilename"))
            {
                return Some((product, original));
            }
        }
        None
    }
}

pub fn registry_executables(filename: &str) -> Vec<String> {
    let mut result = Vec::new();
    unsafe {
        for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
                let key_name = wide(format!(
                    r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{filename}"
                ));
                let mut key = ptr::null_mut();
                if RegOpenKeyExW(root, key_name.as_ptr(), 0, KEY_READ | view, &mut key)
                    != ERROR_SUCCESS
                {
                    continue;
                }
                let mut kind = 0;
                let mut bytes = 0;
                if RegQueryValueExW(
                    key,
                    ptr::null(),
                    ptr::null(),
                    &mut kind,
                    ptr::null_mut(),
                    &mut bytes,
                ) == ERROR_SUCCESS
                    && kind == REG_SZ
                    && (2..=8192).contains(&bytes)
                    && bytes % 2 == 0
                {
                    let mut value = vec![0u16; bytes as usize / 2];
                    if RegQueryValueExW(
                        key,
                        ptr::null(),
                        ptr::null(),
                        &mut kind,
                        value.as_mut_ptr().cast(),
                        &mut bytes,
                    ) == ERROR_SUCCESS
                        && kind == REG_SZ
                    {
                        let end = value.iter().position(|c| *c == 0).unwrap_or(value.len());
                        if let Ok(text) = String::from_utf16(&value[..end]) {
                            result.push(text.trim().trim_matches('"').into());
                        }
                    }
                }
                RegCloseKey(key);
            }
        }
    }
    result
}

// The deployed C# v1.4.7 build used the Ci303 prefix, whilst another
// checkout used unprefixed names. Check both without enumerating processes
// or signalling the other router's activation/stop events.
const LEGACY_ROUTER_MUTEXES: [&str; 4] = [
    r"Local\Ci303.YouTubeWindowRouter",
    r"Local\Ci303.YouTubeWindowRouter.Test",
    r"Local\YouTubeWindowRouter",
    r"Local\YouTubeWindowRouter.Test",
];

pub fn legacy_router_running() -> bool {
    LEGACY_ROUTER_MUTEXES.into_iter().any(mutex_exists)
}

fn mutex_exists(name: &str) -> bool {
    let name = wide(name);
    // The handle is only used as evidence of presence. Never wait or take
    // ownership. An inaccessible mutex also prevents competing routers.
    unsafe {
        let handle = OpenMutexW(SYNCHRONIZE, 0, name.as_ptr());
        if handle.is_null() {
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        CloseHandle(handle);
        true
    }
}

pub struct PrototypeMutex(HANDLE);
impl PrototypeMutex {
    pub fn acquire() -> Result<Self> {
        unsafe {
            let name = wide(r"Local\YouTubeWindowRouterRustPrototype");
            let handle = CreateMutexW(ptr::null(), 0, name.as_ptr());
            if handle.is_null() {
                return Err(RouterError::WindowsFailure);
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                CloseHandle(handle);
                return Err(RouterError::PrototypeAlreadyRunning);
            }
            Ok(Self(handle))
        }
    }
}
impl Drop for PrototypeMutex {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

/// Move within a volume without replacing a destination created after preflight.
/// Both paths should already have passed the caller's ownership checks.
pub(crate) fn move_new(source: &Path, destination: &Path) -> std::io::Result<()> {
    let source = wide(source);
    let destination = wide(destination);
    // No MOVEFILE_REPLACE_EXISTING or MOVEFILE_COPY_ALLOWED. The source and
    // destination are terminated UTF-16 buffers alive for the entire call.
    if unsafe {
        MoveFileExW(
            source.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

pub fn atomic_replace(temporary: &Path, destination: &Path) -> Result<()> {
    unsafe {
        let source = wide(temporary);
        let target = wide(destination);
        if MoveFileExW(
            source.as_ptr(),
            target.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        ) == 0
        {
            Err(RouterError::StorageUnavailable)
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_mutex_detection_covers_both_releases_without_acquiring_ownership() {
        for prefix in ["Ci303.", ""] {
            for suffix in ["", ".Test"] {
                let name = format!(r"Local\{prefix}YouTubeWindowRouter{suffix}");
                assert!(LEGACY_ROUTER_MUTEXES.contains(&name.as_str()));
            }
        }
        let name = format!(r"Local\RustRouterFixture-{}", random_identifier().unwrap());
        assert!(!mutex_exists(&name));
        let handle = unsafe { CreateMutexW(ptr::null(), 0, wide(&name).as_ptr()) };
        assert!(!handle.is_null());
        assert!(mutex_exists(&name));
        unsafe { CloseHandle(handle) };
        assert!(!mutex_exists(&name));
    }

    #[test]
    fn invalid_clipboard_payloads_are_rejected_before_any_windows_access() {
        for text in [
            String::new(),
            "bad\0value".to_string(),
            "x".repeat(16 * 1024 + 1),
        ] {
            assert_eq!(
                copy_text_to_clipboard(&text),
                Err(RouterError::MetadataInvalid)
            );
        }
    }

    #[test]
    fn version_spans_cannot_read_outside_the_aligned_block() {
        let data = [0u32; 4];
        let start = data.as_ptr().cast();
        assert_eq!(version_words(&data, start, 8).unwrap().len(), 8);
        assert!(version_words(&data, start, 9).is_none());
        assert!(version_words(&data, ptr::null(), 1).is_none());
        assert!(
            version_words(
                &data,
                unsafe { data.as_ptr().cast::<u8>().add(1) }.cast(),
                1
            )
            .is_none()
        );
        assert!(version_words(&data, start, usize::MAX).is_none());
    }
}
