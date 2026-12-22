//! Typed Microsoft COM boundary; origin reads are scoped to one validated window.
use crate::{Result, RouterError, native_app::ComApartment, paths};
use std::path::{Path, PathBuf};
use windows::{
    Win32::{
        Foundation::HWND,
        Storage::EnhancedStorage::PKEY_AppUserModel_ID,
        System::{Com::*, Variant::VARIANT},
        UI::{Accessibility::*, Shell::PropertiesSystem::*},
    },
    core::Interface,
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, FILETIME, LPARAM},
    System::Threading::*,
    UI::WindowsAndMessaging::*,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WindowIdentity {
    pub handle: usize,
    pub process: u32,
    pub thread: u32,
    pub process_created: u64,
}

pub fn process_identity(pid: u32) -> Option<(PathBuf, u64)> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        };
        let mut text = [0u16; 4096];
        let mut size = text.len() as u32;
        let mut created: FILETIME = std::mem::zeroed();
        let mut exit: FILETIME = std::mem::zeroed();
        let mut kernel: FILETIME = std::mem::zeroed();
        let mut user: FILETIME = std::mem::zeroed();
        let ok = QueryFullProcessImageNameW(process, 0, text.as_mut_ptr(), &mut size) != 0
            && GetProcessTimes(process, &mut created, &mut exit, &mut kernel, &mut user) != 0;
        CloseHandle(process);
        if !ok {
            return None;
        };
        let path = String::from_utf16(&text[..size as usize]).ok()?;
        Some((
            paths::normalise(&path).ok()?,
            ((created.dwHighDateTime as u64) << 32) | created.dwLowDateTime as u64,
        ))
    }
}

pub fn identity(handle: usize, executable: &Path) -> Option<WindowIdentity> {
    unsafe {
        if IsWindow(handle as _) == 0 {
            return None;
        };
        let mut process = 0;
        let thread = GetWindowThreadProcessId(handle as _, &mut process);
        let (path, process_created) = process_identity(process)?;
        if thread == 0 || !paths::equal(&path, executable) {
            return None;
        };
        Some(WindowIdentity {
            handle,
            process,
            thread,
            process_created,
        })
    }
}

pub fn matches(window: WindowIdentity, executable: &Path) -> bool {
    identity(window.handle, executable) == Some(window)
}
pub fn class(handle: usize) -> String {
    unsafe {
        let mut text = [0u16; 256];
        let count = GetClassNameW(handle as _, text.as_mut_ptr(), text.len() as i32);
        String::from_utf16_lossy(&text[..count.max(0) as usize])
    }
}

pub fn windows(executable: &Path) -> Vec<WindowIdentity> {
    struct Collection<'a> {
        executable: &'a Path,
        windows: Vec<WindowIdentity>,
    }
    unsafe extern "system" fn visit(
        handle: windows_sys::Win32::Foundation::HWND,
        data: LPARAM,
    ) -> i32 {
        let collection = unsafe { &mut *(data as *mut Collection<'_>) };
        if collection.windows.len() >= 256 {
            return 0;
        };
        if let Some(window) = identity(handle as usize, collection.executable) {
            collection.windows.push(window);
        }
        1
    }
    let mut collection = Collection {
        executable,
        windows: Vec::new(),
    };
    unsafe { EnumWindows(Some(visit), &mut collection as *mut _ as isize) };
    collection.windows
}

pub fn app_id(handle: usize) -> Option<String> {
    let _com = ComApartment::new().ok()?;
    unsafe {
        let properties: IPropertyStore = SHGetPropertyStoreForWindow(HWND(handle as _)).ok()?;
        let value = properties.GetValue(&PKEY_AppUserModel_ID).ok()?;
        let mut buffer = [0u16; 256];
        windows::Win32::System::Com::StructuredStorage::PropVariantToString(&value, &mut buffer)
            .ok()?;
        let length = buffer.iter().position(|v| *v == 0)?;
        String::from_utf16(&buffer[..length])
            .ok()
            .filter(|v| !v.is_empty())
    }
}

#[derive(Clone, Debug, Default)]
pub struct PageEvidence {
    pub page: Option<String>,
    pub address: Option<String>,
    pub add_available: bool,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchEvidence {
    #[serde(skip)]
    pub(crate) tabs: usize,
    #[serde(skip)]
    pub(crate) video: Option<String>,
    pub expected_origin: bool,
    pub source: &'static str,
    pub visible_documents: usize,
    pub address_bar_available: bool,
    pub document_value_available: bool,
    pub matching_documents: usize,
}
fn observe_document(evidence: &mut LaunchEvidence, document: Option<&str>) {
    if document.is_some_and(launch_origin) {
        evidence.matching_documents += 1;
        evidence.video = document.and_then(crate::routing::video_id);
    }
}
fn launch_origin(value: &str) -> bool {
    crate::routing::page_key(value).is_some() || value.starts_with("https://consent.youtube.com/")
}
fn select_launch_origin(document: Option<&str>, address: Option<&str>) -> (bool, &'static str) {
    if let Some(value) = document.filter(|value| !value.trim().is_empty()) {
        return (launch_origin(value.trim()), "DocumentValue");
    }
    if let Some(value) = address {
        let value = value.trim();
        let value = if value.contains("://") {
            value.to_string()
        } else {
            format!("https://{value}")
        };
        return (launch_origin(&value), "AddressBarWithVisibleDocument");
    }
    (false, "OriginUnavailable")
}
fn chromium_launch_origin(documents: usize, matches: usize) -> (bool, &'static str) {
    // Edge can expose another browser-owned web surface. A unique matching
    // outer document proves this owned app contains the launch target; this
    // rule never authorises native routing or keyboard hooks.
    (
        matches == 1,
        if documents == 1 {
            "DocumentValue"
        } else {
            "UniqueYouTubeDocument"
        },
    )
}

pub struct Automation {
    client: IUIAutomation,
    _com: ComApartment,
}
impl Automation {
    pub fn new() -> Result<Self> {
        let com = ComApartment::new()?;
        let client: IUIAutomation =
            unsafe { CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER) }
                .map_err(|_| RouterError::RoutingUnavailable)?;
        if let Ok(client2) = client.cast::<IUIAutomation2>() {
            unsafe {
                let _ = client2.SetConnectionTimeout(500);
                let _ = client2.SetTransactionTimeout(500);
            }
        }
        Ok(Self { client, _com: com })
    }
    fn root(&self, handle: usize) -> windows::core::Result<IUIAutomationElement> {
        unsafe { self.client.ElementFromHandle(HWND(handle as _)) }
    }
    fn by_id(
        &self,
        root: &IUIAutomationElement,
        id: &str,
    ) -> windows::core::Result<IUIAutomationElement> {
        unsafe {
            let condition = self
                .client
                .CreatePropertyCondition(UIA_AutomationIdPropertyId, &VARIANT::from(id))?;
            let element = root.FindFirst(TreeScope_Descendants, &condition)?;
            if !self.in_chrome(&element) {
                return Err(windows::core::Error::from_hresult(windows::core::HRESULT(
                    0x80004005u32 as i32,
                )));
            };
            Ok(element)
        }
    }
    fn in_chrome(&self, element: &IUIAutomationElement) -> bool {
        let Ok(walker) = (unsafe { self.client.ControlViewWalker() }) else {
            return false;
        };
        let mut current = Some(element.clone());
        for _ in 0..32 {
            let Some(element) = current else { return false };
            let Ok(kind) = (unsafe { element.CurrentControlType() }) else {
                return false;
            };
            if kind == UIA_DocumentControlTypeId {
                return false;
            };
            if kind == UIA_WindowControlTypeId {
                return true;
            };
            current = unsafe { walker.GetParentElement(&element) }.ok();
        }
        false
    }
    fn value(element: &IUIAutomationElement) -> Option<String> {
        unsafe {
            element
                .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                .ok()
                .and_then(|pattern| pattern.CurrentValue().ok())
                .map(|v| v.to_string())
                .filter(|value| !value.trim().is_empty())
        }
    }
    fn top_level(&self, element: &IUIAutomationElement, firefox: bool) -> bool {
        let Ok(walker) = (unsafe { self.client.ControlViewWalker() }) else {
            return false;
        };
        let mut parent = unsafe { walker.GetParentElement(element) };
        for _ in 0..32 {
            let Ok(current) = parent else { return false };
            let Ok(kind) = (unsafe { current.CurrentControlType() }) else {
                return false;
            };
            if kind == UIA_DocumentControlTypeId {
                return false;
            };
            if firefox
                && unsafe { current.CurrentAutomationId() }
                    .is_ok_and(|v| v == "tabbrowser-tabpanels")
            {
                return true;
            };
            if !firefox && kind == UIA_WindowControlTypeId {
                return true;
            };
            parent = unsafe { walker.GetParentElement(&current) };
        }
        false
    }
    pub fn inspect(&self, handle: usize, firefox: bool) -> Result<PageEvidence> {
        let operation = || -> windows::core::Result<PageEvidence> {
            let root = self.root(handle)?;
            let condition = unsafe {
                self.client.CreatePropertyCondition(
                    UIA_ControlTypePropertyId,
                    &VARIANT::from(UIA_DocumentControlTypeId.0),
                )
            }?;
            let documents = unsafe { root.FindAll(TreeScope_Descendants, &condition) }?;
            let count = unsafe { documents.Length() }?;
            if count > 256 {
                return Err(windows::core::Error::from_hresult(windows::core::HRESULT(
                    0x80004005u32 as i32,
                )));
            };
            let minimised = unsafe { IsIconic(handle as _) } != 0;
            let mut pages = Vec::new();
            for index in 0..count {
                let element = unsafe { documents.GetElement(index) }?;
                if !self.top_level(&element, firefox) {
                    continue;
                };
                let offscreen = unsafe { element.CurrentIsOffscreen() }?.as_bool();
                if !offscreen || minimised {
                    pages.push(Self::value(&element));
                }
            }
            let page = if pages.len() == 1 {
                pages.pop().flatten()
            } else {
                None
            };
            let address = self
                .by_id(&root, "urlbar-input")
                .ok()
                .and_then(|element| Self::value(&element));
            let add_available = self
                .by_id(&root, "taskbar-tabs-button")
                .is_ok_and(|button| {
                    unsafe { button.CurrentName() }.is_ok_and(|v| v == "Add tab to taskbar")
                        && unsafe { button.CurrentClassName() }
                            .is_ok_and(|v| v == "urlbar-page-action")
                        && unsafe { button.CurrentIsEnabled() }.is_ok_and(|v| v.as_bool())
                });
            Ok(PageEvidence {
                page,
                address,
                add_available,
            })
        };
        operation().map_err(|_| RouterError::RoutingUnavailable)
    }
    /// Ordinary launch evidence only. Firefox can omit the document ValuePattern;
    /// a visible document plus its real chrome address bar proves the launch target,
    /// not loaded page contents. Native routing deliberately does not use this fallback.
    pub fn inspect_launch(&self, handle: usize, firefox: bool) -> Result<LaunchEvidence> {
        let operation = || -> windows::core::Result<LaunchEvidence> {
            let condition = unsafe { self.client.CreateTrueCondition() }?;
            let mut pending = vec![self.root(handle)?];
            let mut evidence = LaunchEvidence {
                source: "OriginUnavailable",
                ..Default::default()
            };
            let mut document = None;
            let mut address = None;
            let mut address_count = 0;
            let mut count = 0;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while let Some(element) = pending.pop() {
                count += 1;
                if count > 512 || std::time::Instant::now() > deadline {
                    return Err(windows::core::Error::from_hresult(windows::core::HRESULT(
                        0x80004005u32 as i32,
                    )));
                }
                let kind = unsafe { element.CurrentControlType() }?;
                let bounds = unsafe { element.CurrentBoundingRectangle() }?;
                let visible = !unsafe { element.CurrentIsOffscreen() }?.as_bool()
                    && bounds.right > bounds.left
                    && bounds.bottom > bounds.top;
                if kind == UIA_DocumentControlTypeId {
                    if visible {
                        evidence.visible_documents += 1;
                        document = Self::value(&element).filter(|value| !value.trim().is_empty());
                        evidence.document_value_available |= document.is_some();
                        observe_document(&mut evidence, document.as_deref());
                    }
                    continue; // Page content cannot impersonate browser chrome.
                }
                if kind == UIA_TabItemControlTypeId {
                    evidence.tabs += 1;
                }
                if firefox
                    && visible
                    && [UIA_EditControlTypeId, UIA_ComboBoxControlTypeId].contains(&kind)
                    && unsafe { element.CurrentAutomationId() }? == "urlbar-input"
                    && unsafe { element.CurrentIsEnabled() }?.as_bool()
                {
                    address_count += 1;
                    address = Self::value(&element);
                }
                let children = unsafe { element.FindAll(TreeScope_Children, &condition) }?;
                let length = unsafe { children.Length() }?;
                if length < 0 || length as usize + pending.len() + count > 512 {
                    return Err(windows::core::Error::from_hresult(windows::core::HRESULT(
                        0x80004005u32 as i32,
                    )));
                }
                for index in 0..length {
                    pending.push(unsafe { children.GetElement(index) }?);
                }
            }
            evidence.address_bar_available = address_count == 1 && address.is_some();
            if !firefox {
                let (valid, source) =
                    chromium_launch_origin(evidence.visible_documents, evidence.matching_documents);
                evidence.expected_origin = valid;
                evidence.source = source;
            } else if evidence.visible_documents != 1 {
                evidence.source = "VisibleDocumentNotUnique";
            } else {
                let (valid, source) = select_launch_origin(
                    document.as_deref(),
                    if evidence.address_bar_available {
                        address.as_deref()
                    } else {
                        None
                    },
                );
                evidence.expected_origin = valid;
                evidence.source = source;
            }
            if !evidence.expected_origin {
                evidence.video = None;
            } else if firefox
                && document.is_none()
                && evidence.address_bar_available
                && let Some(value) = address
            {
                evidence.video = crate::routing::video_id(&value)
                    .or_else(|| crate::routing::video_id(&format!("https://{value}")));
            }
            Ok(evidence)
        };
        operation().map_err(|_| RouterError::RoutingUnavailable)
    }
    // YouTube exposes the seek bar as a slider measured in seconds. Never
    // substitute another range (volume, brightness, etc.) for elapsed time.
    pub(crate) fn playback_seconds(&self, handle: usize) -> Option<u32> {
        unsafe {
            let root = self.root(handle).ok()?;
            let condition = self
                .client
                .CreatePropertyCondition(
                    UIA_ControlTypePropertyId,
                    &VARIANT::from(UIA_SliderControlTypeId.0),
                )
                .ok()?;
            let sliders = root.FindAll(TreeScope_Descendants, &condition).ok()?;
            let count = sliders.Length().ok()?;
            if !(1..=32).contains(&count) {
                return None;
            }
            let mut position = None;
            for i in 0..count {
                let slider = sliders.GetElement(i).ok()?;
                if slider
                    .CurrentName()
                    .ok()?
                    .to_string()
                    .eq_ignore_ascii_case("Seek slider")
                {
                    if position.is_some() {
                        return None;
                    }
                    let range = slider
                        .GetCurrentPatternAs::<IUIAutomationRangeValuePattern>(
                            UIA_RangeValuePatternId,
                        )
                        .ok()?;
                    let seconds = range.CurrentValue().ok()?;
                    if !(1.0..=604800.0).contains(&seconds)
                        || seconds >= range.CurrentMaximum().ok()?
                    {
                        return None;
                    }
                    position = Some(seconds as u32);
                }
            }
            position
        }
    }

    pub fn invoke_add(
        &self,
        window: WindowIdentity,
        executable: &Path,
        expected: &crate::routing::PageKey,
        cancelled: impl Fn() -> bool,
        mark_attempt: impl FnOnce() -> bool,
    ) -> Result<()> {
        if cancelled()
            || !matches(window, executable)
            || class(window.handle) != "MozillaWindowClass"
        {
            return Err(RouterError::RoutingUnavailable);
        };
        let evidence = self.inspect(window.handle, true)?;
        if crate::routing::eligible(&evidence).as_ref() != Some(expected) {
            return Err(RouterError::RoutingUnavailable);
        };
        let root = self
            .root(window.handle)
            .map_err(|_| RouterError::RoutingUnavailable)?;
        let button = self
            .by_id(&root, "taskbar-tabs-button")
            .map_err(|_| RouterError::RoutingUnavailable)?;
        if !unsafe { button.CurrentName() }.is_ok_and(|name| name == "Add tab to taskbar")
            || !unsafe { button.CurrentClassName() }
                .is_ok_and(|class| class == "urlbar-page-action")
            || !unsafe { button.CurrentIsEnabled() }.is_ok_and(|enabled| enabled.as_bool())
        {
            return Err(RouterError::RoutingUnavailable);
        }
        if cancelled() || !matches(window, executable) {
            return Err(RouterError::RoutingUnavailable);
        };
        let pattern = unsafe {
            button.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
        }
        .map_err(|_| RouterError::RoutingUnavailable)?;
        if !ordinary_firefox(window, executable) || cancelled() || !mark_attempt() {
            return Err(RouterError::RoutingUnavailable);
        }
        // The provider may throw after accepting the action. From this point
        // the worker must await verification before issuing another conversion.
        let _ = unsafe { pattern.Invoke() };
        Ok(())
    }
    pub fn app_chrome(&self, handle: usize) -> Result<bool> {
        let root = self
            .root(handle)
            .map_err(|_| RouterError::RoutingUnavailable)?;
        let condition = unsafe { self.client.CreateTrueCondition() }
            .map_err(|_| RouterError::RoutingUnavailable)?;
        let mut pending = vec![root];
        let mut count = 0;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while let Some(element) = pending.pop() {
            count += 1;
            if count > 256 || std::time::Instant::now() > deadline {
                return Err(RouterError::RoutingUnavailable);
            };
            let kind = unsafe { element.CurrentControlType() }
                .map_err(|_| RouterError::RoutingUnavailable)?;
            if kind == UIA_DocumentControlTypeId {
                continue;
            }; // Never traverse page content as browser chrome.
            let bounds = unsafe { element.CurrentBoundingRectangle() }
                .map_err(|_| RouterError::RoutingUnavailable)?;
            let id = unsafe { element.CurrentAutomationId() }
                .map_err(|_| RouterError::RoutingUnavailable)?
                .to_string();
            let omnibox = id.to_ascii_lowercase().contains("omnibox")
                || (kind == UIA_EditControlTypeId
                    && unsafe { element.CurrentName() }
                        .map_err(|_| RouterError::RoutingUnavailable)?
                        == "Address and search bar");
            if omnibox
                && bounds.right > bounds.left
                && bounds.bottom > bounds.top
                && !unsafe { element.CurrentIsOffscreen() }
                    .map_err(|_| RouterError::RoutingUnavailable)?
                    .as_bool()
            {
                return Ok(false);
            };
            let children = unsafe { element.FindAll(TreeScope_Children, &condition) }
                .map_err(|_| RouterError::RoutingUnavailable)?;
            let length =
                unsafe { children.Length() }.map_err(|_| RouterError::RoutingUnavailable)?;
            if length < 0 || length as usize + pending.len() + count > 256 {
                return Err(RouterError::RoutingUnavailable);
            };
            for index in 0..length {
                pending.push(
                    unsafe { children.GetElement(index) }
                        .map_err(|_| RouterError::RoutingUnavailable)?,
                );
            }
        }
        Ok(true)
    }
}

/// Recheck immediately before applying a cosmetic change or invoking the
/// browser action. Firefox Taskbar Tabs have UUID application identifiers.
pub(crate) fn ordinary_firefox(window: WindowIdentity, executable: &Path) -> bool {
    matches(window, executable)
        && class(window.handle) == "MozillaWindowClass"
        && unsafe { IsWindowVisible(window.handle as _) } != 0
        && !app_id(window.handle)
            .as_deref()
            .is_some_and(crate::extensions::uuid)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ordinary_launch_fallback_never_overrides_a_known_document() {
        assert_eq!(
            select_launch_origin(Some("about:welcome"), Some("www.youtube.com/")),
            (false, "DocumentValue")
        );
        assert_eq!(
            select_launch_origin(Some("https://example.com/"), Some("www.youtube.com/")),
            (false, "DocumentValue")
        );
        assert_eq!(
            select_launch_origin(None, Some("www.youtube.com/")),
            (true, "AddressBarWithVisibleDocument")
        );
        assert_eq!(
            select_launch_origin(None, Some("www.youtube.com.evil/")),
            (false, "AddressBarWithVisibleDocument")
        );
        assert!(!launch_origin("https://consent.youtube.com.evil/"));
        assert!(!launch_origin("https://user@consent.youtube.com/"));
    }
    #[test]
    fn chromium_keeps_video_when_another_surface_is_visible() {
        let mut evidence = LaunchEvidence::default();
        observe_document(
            &mut evidence,
            Some("https://www.youtube.com/watch?v=aBc-123_456"),
        );
        observe_document(&mut evidence, Some("edge://sidebar"));
        assert_eq!(evidence.video.as_deref(), Some("aBc-123_456"));
        observe_document(
            &mut evidence,
            Some("https://www.youtube.com/watch?v=aBc-123_457"),
        );
        assert!(!chromium_launch_origin(3, evidence.matching_documents).0);
    }

    #[test]
    fn chromium_launch_needs_a_unique_matching_outer_document() {
        assert!(chromium_launch_origin(1, 1).0);
        assert!(chromium_launch_origin(2, 1).0);
        assert!(!chromium_launch_origin(2, 0).0);
        assert!(!chromium_launch_origin(2, 2).0);
    }
}
