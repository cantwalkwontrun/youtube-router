//! Owner-draw the Router's own popup menus. Windows retains the menu tree,
//! command IDs, accessibility labels, focus, navigation and dismissal.
use std::{cell::RefCell, mem, ptr};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    UI::{Accessibility::*, Controls::*, HiDpi::*, WindowsAndMessaging::*},
};

const SURFACE: COLORREF = 0x202020;
const HOVER: COLORREF = 0x383838;
const RULE: COLORREF = 0x353535;
const TEXT: COLORREF = 0xf4f4f4;
const ICON: COLORREF = 0xdddddd;
const MUTED: COLORREF = 0x999999;
const STATUS: COLORREF = 0xc4c4c4;

// Shared code points in the Windows 11 Fluent and Windows 10 MDL2 fonts.
#[derive(Clone, Copy)]
#[repr(u16)]
pub(super) enum Glyph {
    Ready = 0xE930,
    Warning = 0xE7BA,
    Window = 0xE8A7,
    Profile = 0xE77B,
    Profiles = 0xE716,
    Settings = 0xE713,
    Audio = 0xE995,
    Extension = 0xEA86,
    Apps = 0xE71D,
    Startup = 0xE7E8,
    Refresh = 0xE72C,
    Update = 0xE896,
    Schedule = 0xE823,
    Repair = 0xE90F,
    Info = 0xE946,
    Copy = 0xE8C8,
    Log = 0xE9F9,
    Play = 0xE768,
    Stop = 0xE71A,
    Link = 0xE71B,
    Folder = 0xE838,
    Diagnostic = 0xE9D9,
    Exit = 0xE711,
    Check = 0xE73E,
    Chevron = 0xE76C,
}

/// Own a native popup until Windows takes ownership through its parent.
/// Keep the icon with the item rather than guessing from localised labels.
pub(super) struct Popup(HMENU);

impl Drop for Popup {
    fn drop(&mut self) {
        unsafe {
            DestroyMenu(self.0);
        }
    }
}

impl Popup {
    pub(super) fn new() -> Option<Self> {
        let menu = unsafe { CreatePopupMenu() };
        (!menu.is_null()).then(|| Self(menu))
    }

    pub(super) fn item(&self, id: usize, icon: Glyph, text: &str) {
        self.state(id, icon, text, MFS_ENABLED);
    }

    pub(super) fn state(&self, id: usize, icon: Glyph, text: &str, state: u32) {
        self.insert(id, icon, text, state, ptr::null_mut());
    }

    pub(super) fn submenu(&self, icon: Glyph, text: &str, child: Self) {
        if self.insert(0, icon, text, MFS_ENABLED, child.0) {
            mem::forget(child);
        }
    }

    fn insert(&self, id: usize, icon: Glyph, text: &str, state: u32, child: HMENU) -> bool {
        let mut label = crate::native::wide(text);
        let item = MENUITEMINFOW {
            cbSize: size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_STRING | MIIM_ID | MIIM_DATA | MIIM_STATE | MIIM_SUBMENU,
            wID: id as u32,
            dwTypeData: label.as_mut_ptr(),
            fState: state,
            dwItemData: icon as usize,
            hSubMenu: child,
            ..Default::default()
        };
        unsafe { InsertMenuItemW(self.0, u32::MAX, 1, &item) != 0 }
    }

    pub(super) fn separator(&self) {
        unsafe {
            AppendMenuW(self.0, MF_SEPARATOR, 0, ptr::null());
        }
    }
}

struct Row {
    first: bool,
    last: bool,
    label: Vec<u16>,
    glyph: u16,
    separator: bool,
    submenu: bool,
    status: bool,
}

struct Theme {
    rows: Vec<Row>,
    font: HFONT,
    symbols: HFONT,
    background: HBRUSH,
    dpi: i32,
    height: i32,
}

// Use indices rather than pointers in dwItemData. Menu callbacks are
// synchronous on this thread and the menu dies before its brush and font.
thread_local! {
    static ACTIVE: RefCell<Option<Theme>> = const { RefCell::new(None) };
}

impl Drop for Theme {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.font);
            DeleteObject(self.symbols);
            DeleteObject(self.background);
        }
    }
}

fn high_contrast() -> bool {
    let mut hc = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    unsafe {
        SystemParametersInfoW(SPI_GETHIGHCONTRAST, hc.cbSize, (&raw mut hc).cast(), 0) == 0
            || hc.dwFlags & HCF_HIGHCONTRASTON != 0
    }
}

fn symbol_font(dpi: u32) -> Option<HFONT> {
    unsafe {
        let dc = CreateCompatibleDC(ptr::null_mut());
        if dc.is_null() {
            return None;
        }
        let result = ["Segoe Fluent Icons", "Segoe MDL2 Assets"]
            .into_iter()
            .find_map(|face| {
                let mut spec = LOGFONTW {
                    lfHeight: -(16 * dpi as i32 / 96),
                    lfQuality: ANTIALIASED_QUALITY,
                    lfCharSet: DEFAULT_CHARSET,
                    ..Default::default()
                };
                for (dest, unit) in spec.lfFaceName.iter_mut().zip(face.encode_utf16()) {
                    *dest = unit;
                }
                let font = CreateFontIndirectW(&spec);
                if font.is_null() {
                    return None;
                }
                let old = SelectObject(dc, font);
                let mut actual = [0u16; 32];
                let n = GetTextFaceW(dc, actual.len() as i32, actual.as_mut_ptr());
                SelectObject(dc, old);
                if n > 0 && actual == spec.lfFaceName {
                    Some(font)
                } else {
                    DeleteObject(font);
                    None
                }
            });
        DeleteDC(dc);
        result
    }
}

impl Theme {
    fn new(dpi: u32) -> Option<Self> {
        let mut metrics = NONCLIENTMETRICSW {
            cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
            ..Default::default()
        };
        unsafe {
            if SystemParametersInfoForDpi(
                SPI_GETNONCLIENTMETRICS,
                metrics.cbSize,
                (&raw mut metrics).cast(),
                0,
                dpi,
            ) == 0
            {
                return None;
            }
            let font = CreateFontIndirectW(&metrics.lfMenuFont);
            if font.is_null() {
                return None;
            }
            let Some(symbols) = symbol_font(dpi) else {
                DeleteObject(font);
                return None;
            };
            let background = CreateSolidBrush(SURFACE);
            if background.is_null() {
                DeleteObject(symbols);
                DeleteObject(font);
                return None;
            }
            Some(Self {
                rows: Vec::new(),
                font,
                symbols,
                background,
                dpi: dpi as i32,
                height: metrics.iMenuHeight.max(metrics.lfMenuFont.lfHeight.abs()),
            })
        }
    }

    fn px(&self, logical: i32) -> i32 {
        (logical * self.dpi + 48) / 96
    }

    fn style(&mut self, menu: HMENU) {
        unsafe {
            let info = MENUINFO {
                cbSize: size_of::<MENUINFO>() as u32,
                fMask: MIM_BACKGROUND,
                hbrBack: self.background,
                ..Default::default()
            };
            if SetMenuInfo(menu, &info) == 0 {
                return;
            }
            let count = GetMenuItemCount(menu);
            for position in 0..count {
                let mut label = vec![0u16; 512];
                let mut item = MENUITEMINFOW {
                    cbSize: size_of::<MENUITEMINFOW>() as u32,
                    fMask: MIIM_FTYPE | MIIM_STRING | MIIM_SUBMENU | MIIM_DATA | MIIM_ID,
                    dwTypeData: label.as_mut_ptr(),
                    cch: label.len() as u32,
                    ..Default::default()
                };
                if GetMenuItemInfoW(menu, position as u32, 1, &mut item) == 0 {
                    continue;
                }
                label.truncate(item.cch as usize);
                let submenu = !item.hSubMenu.is_null();
                if submenu {
                    self.style(item.hSubMenu);
                }
                let separator = item.fType & MFT_SEPARATOR != 0;
                self.rows.push(Row {
                    first: position == 0,
                    last: position == count - 1,
                    label,
                    glyph: item.dwItemData as u16,
                    status: item.wID == 0 && !submenu && !separator,
                    separator,
                    submenu,
                });
                item.fMask = MIIM_FTYPE | MIIM_DATA;
                item.fType |= MFT_OWNERDRAW;
                item.dwItemData = self.rows.len();
                SetMenuItemInfoW(menu, position as u32, 1, &item);
            }
        }
    }

    fn measure(&self, row: &Row, item: &mut MEASUREITEMSTRUCT) {
        if row.separator {
            item.itemHeight = self.px(9) as u32;
            item.itemWidth = 1;
            return;
        }
        let mut rect = RECT::default();
        unsafe {
            let dc = GetDC(ptr::null_mut());
            if !dc.is_null() {
                let previous = SelectObject(dc, self.font);
                DrawTextW(
                    dc,
                    row.label.as_ptr(),
                    row.label.len() as i32,
                    &mut rect,
                    DT_CALCRECT | DT_SINGLELINE,
                );
                SelectObject(dc, previous);
                ReleaseDC(ptr::null_mut(), dc);
            }
        }
        item.itemWidth = (rect.right + self.px(90)).clamp(self.px(256), self.px(440)) as u32;
        let padding = self.px(5) * (i32::from(row.first) + i32::from(row.last));
        item.itemHeight =
            ((self.height.max(rect.bottom) + self.px(10)).max(self.px(34)) + padding) as u32;
    }

    fn outline(&self, width: i32, height: i32) -> HRGN {
        // Inset the native one-pixel menu frame. GDI excludes the far edge.
        unsafe { CreateRoundRectRgn(1, 1, width, height, self.px(20), self.px(20)) }
    }

    fn round_popups(&self) {
        // Windows can buffer WM_DRAWITEM in a memory DC with no HWND. Find
        // the native popup frames on this menu thread instead.
        unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> i32 {
            unsafe { (&*(data as *const Theme)).round_popup(hwnd) };
            1
        }
        unsafe {
            EnumThreadWindows(
                windows_sys::Win32::System::Threading::GetCurrentThreadId(),
                Some(visit),
                self as *const _ as LPARAM,
            );
        }
    }

    fn round_popup(&self, hwnd: HWND) {
        unsafe {
            let mut class = [0u16; 16];
            if hwnd.is_null()
                || GetClassNameW(hwnd, class.as_mut_ptr(), 16) != 6
                || !class[..6].iter().copied().eq("#32768".encode_utf16())
            {
                return;
            }
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect) == 0 {
                return;
            }
            let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
            let mut bounds = RECT::default();
            if w <= 2
                || h <= 2
                || (GetWindowRgnBox(hwnd, &mut bounds) == COMPLEXREGION
                    && bounds.left == 1
                    && bounds.top == 1
                    && bounds.right == w - 1
                    && bounds.bottom == h - 1)
            {
                return;
            }
            let region = self.outline(w, h);
            // On success Windows owns the region until the popup is destroyed.
            if !region.is_null() && SetWindowRgn(hwnd, region, 1) == 0 {
                DeleteObject(region);
            }
        }
    }

    fn draw(&self, row: &Row, item: &DRAWITEMSTRUCT) {
        let dc = item.hDC;
        let mut rect = item.rcItem;
        let disabled = item.itemState & (ODS_DISABLED | ODS_GRAYED) != 0;
        let hover = !disabled && !row.separator && item.itemState & ODS_SELECTED != 0;
        unsafe {
            let saved = SaveDC(dc);
            if saved == 0 {
                return;
            }
            let brush = GetStockObject(DC_BRUSH);
            SetDCBrushColor(dc, SURFACE);
            FillRect(dc, &rect, brush);
            if row.separator {
                rect.top = (rect.top + rect.bottom) / 2;
                rect.bottom = rect.top + self.px(1);
                rect.left += self.px(13);
                rect.right -= self.px(13);
                SetDCBrushColor(dc, RULE);
                FillRect(dc, &rect, brush);
            } else {
                if row.first {
                    rect.top += self.px(5);
                }
                if row.last {
                    rect.bottom -= self.px(5);
                }
                if hover {
                    SetDCBrushColor(dc, HOVER);
                    let highlight = RECT {
                        left: rect.left + self.px(6),
                        top: rect.top + self.px(1),
                        right: rect.right - self.px(6),
                        bottom: rect.bottom - self.px(1),
                    };
                    FillRect(dc, &highlight, brush);
                }
                let foreground = if row.status {
                    STATUS
                } else if disabled {
                    MUTED
                } else {
                    TEXT
                };
                let icon = if disabled || hover { foreground } else { ICON };
                SetBkMode(dc, TRANSPARENT as i32);
                SelectObject(dc, self.symbols);
                SetTextColor(dc, icon);
                let flags = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX;
                let mut leading = rect;
                leading.left += self.px(12);
                leading.right = rect.left + self.px(34);
                DrawTextW(dc, &row.glyph, 1, &mut leading, flags | DT_CENTER);
                if row.submenu || item.itemState & ODS_CHECKED != 0 {
                    let mut end = rect;
                    end.left = rect.right - self.px(33);
                    end.right -= self.px(10);
                    let glyph = if row.submenu {
                        Glyph::Chevron
                    } else {
                        Glyph::Check
                    } as u16;
                    DrawTextW(dc, &glyph, 1, &mut end, flags | DT_CENTER);
                }
                SelectObject(dc, self.font);
                SetTextColor(dc, foreground);
                rect.left += self.px(44);
                rect.right -= self.px(37);
                DrawTextW(
                    dc,
                    row.label.as_ptr(),
                    row.label.len() as i32,
                    &mut rect,
                    DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
                );
            }
            RestoreDC(dc, saved);
        }
    }
}

/// Called only with menu messages and non-null Win32 message structures.
pub(super) unsafe fn handle(msg: u32, lp: LPARAM) -> bool {
    ACTIVE.with(|slot| {
        let Ok(current) = slot.try_borrow() else {
            return false;
        };
        let Some(theme) = current.as_ref() else {
            return false;
        };
        match msg {
            WM_MEASUREITEM => {
                let item = unsafe { &mut *(lp as *mut MEASUREITEMSTRUCT) };
                if item.CtlType != ODT_MENU {
                    return false;
                }
                let Some(row) = theme.rows.get(item.itemData.wrapping_sub(1)) else {
                    return false;
                };
                theme.measure(row, item);
            }
            WM_DRAWITEM => {
                let item = unsafe { &*(lp as *const DRAWITEMSTRUCT) };
                if item.CtlType != ODT_MENU {
                    return false;
                }
                let Some(row) = theme.rows.get(item.itemData.wrapping_sub(1)) else {
                    return false;
                };
                if row.first {
                    theme.round_popups();
                }
                theme.draw(row, item);
                if row.submenu {
                    // USER32 paints a second (black) arrow after WM_DRAWITEM.
                    // Clip only this item's trailing gutter for that final pass.
                    let r = item.rcItem;
                    unsafe {
                        ExcludeClipRect(item.hDC, r.right - theme.px(36), r.top, r.right, r.bottom);
                    }
                }
            }
            _ => return false,
        }
        true
    })
}

// Anchor the edge nearest the taskbar, not the cursor inside it.
fn anchor(point: &mut POINT, work: RECT) -> u32 {
    // Physical pixels, not DPI-scaled: allow for the inset popup frame.
    let gap = 6;
    let mut flags = TPM_WORKAREA;
    if point.y >= work.bottom {
        point.y = work.bottom - gap;
        flags |= TPM_BOTTOMALIGN;
    } else if point.y < work.top {
        point.y = work.top + gap;
    }
    if point.x >= work.right {
        point.x = work.right - gap;
        flags |= TPM_RIGHTALIGN;
    } else if point.x < work.left {
        point.x = work.left + gap;
    }
    flags
}

fn popup_position(point: &mut POINT) -> u32 {
    unsafe {
        let monitor = MonitorFromPoint(*point, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut info) == 0 {
            return TPM_WORKAREA;
        }
        // Overflow icons live in a separate flyout, sometimes far above the tray.
        // Locate Explorer's taskbar on this monitor even when it isn't under the cursor.
        for class in ["Shell_TrayWnd", "Shell_SecondaryTrayWnd"] {
            let name = crate::native::wide(class);
            let mut bar = ptr::null_mut();
            loop {
                bar = FindWindowExW(ptr::null_mut(), bar, name.as_ptr(), ptr::null());
                if bar.is_null() {
                    break;
                }
                let mut rect = RECT::default();
                if MonitorFromWindow(bar, MONITOR_DEFAULTTONULL) == monitor
                    && GetWindowRect(bar, &mut rect) != 0
                    && rect.right > rect.left
                    && rect.bottom > rect.top
                {
                    return anchor_to_bar(point, info.rcMonitor, info.rcWork, rect);
                }
            }
        }
        anchor(point, info.rcWork)
    }
}

fn anchor_to_bar(point: &mut POINT, screen: RECT, mut work: RECT, bar: RECT) -> u32 {
    if bar.right - bar.left > bar.bottom - bar.top {
        if bar.top - screen.top < screen.bottom - bar.bottom {
            work.top = work.top.max(bar.bottom);
            point.y = work.top - 1;
        } else {
            work.bottom = work.bottom.min(bar.top);
            point.y = work.bottom;
        }
    } else if bar.left - screen.left < screen.right - bar.right {
        work.left = work.left.max(bar.right);
        point.x = work.left - 1;
    } else {
        work.right = work.right.min(bar.left);
        point.x = work.right;
    }
    anchor(point, work)
}

/// Takes ownership of a freshly constructed popup and its submenus.
pub(super) fn track(owner: HWND, menu: Popup) -> i32 {
    unsafe {
        let mut point: POINT = mem::zeroed();
        GetCursorPos(&mut point);
        let position = popup_position(&mut point);
        track_at(owner, menu, point, position)
    }
}

fn track_at(owner: HWND, menu: Popup, point: POINT, position: u32) -> i32 {
    unsafe {
        SetForegroundWindow(owner);
        let themed = !high_contrast()
            && ACTIVE.with(|slot| {
                if slot.borrow().is_some() {
                    return false;
                }
                let Some(mut theme) = Theme::new(GetDpiForWindow(owner).max(96)) else {
                    return false;
                };
                theme.style(menu.0);
                slot.replace(Some(theme));
                true
            });
        let id = TrackPopupMenu(
            menu.0,
            TPM_RETURNCMD | TPM_RIGHTBUTTON | position,
            point.x,
            point.y,
            0,
            owner,
            ptr::null(),
        );
        drop(menu);
        if themed {
            ACTIVE.with(|slot| slot.take());
        }
        PostMessageW(owner, WM_NULL, 0, 0);
        id
    }
}

#[cfg(test)]
mod popup_test;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overflow_icon_anchors_to_the_visible_bar_even_with_auto_hide() {
        let screen = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        let bar = RECT {
            top: 1020,
            ..screen
        };
        for work in [
            screen,
            RECT {
                bottom: 1020,
                ..screen
            },
        ] {
            let mut point = POINT { x: -250, y: 800 };
            let flags = anchor_to_bar(&mut point, screen, work, bar);
            assert_eq!(flags, TPM_WORKAREA | TPM_BOTTOMALIGN);
            assert_eq!(point.x, -250);
            assert!((1..=10).contains(&(bar.top - point.y)));
        }
    }

    #[test]
    fn popup_clears_each_taskbar_edge_on_a_secondary_monitor() {
        let work = RECT {
            left: -1880,
            top: 40,
            right: -40,
            bottom: 1040,
        };
        for (x, y, expected_x, expected_y, alignment) in [
            (-200, 1060, -200, 1034, TPM_BOTTOMALIGN),
            (-200, 20, -200, 46, 0),
            (-1900, 500, -1874, 500, 0),
            (-20, 500, -46, 500, TPM_RIGHTALIGN),
            (-200, 500, -200, 500, 0),
        ] {
            let mut point = POINT { x, y };
            assert_eq!(anchor(&mut point, work), TPM_WORKAREA | alignment);
            assert_eq!((point.x, point.y), (expected_x, expected_y));
        }
    }

    #[test]
    fn popup_outline_clips_corners_but_keeps_the_content() {
        for dpi in [96, 144, 192] {
            let theme = Theme::new(dpi).unwrap();
            let (w, h) = (theme.px(256), theme.px(80));
            unsafe {
                let region = theme.outline(w, h);
                assert!(!region.is_null());
                let mut bounds = RECT::default();
                assert_eq!(GetRgnBox(region, &mut bounds), COMPLEXREGION);
                assert_eq!(
                    (bounds.left, bounds.top, bounds.right, bounds.bottom),
                    (1, 1, w - 1, h - 1)
                );
                for x in [2, w - 3] {
                    for y in [2, h - 3] {
                        assert_eq!(PtInRegion(region, x, y), 0);
                    }
                    assert_ne!(PtInRegion(region, x, h / 2), 0);
                }
                assert_ne!(PtInRegion(region, w / 2, 2), 0);
                DeleteObject(region);
            }
        }
    }

    #[test]
    fn tray_and_flyouts_have_supported_icons_and_bounded_width() {
        let mut theme = Theme::new(144).unwrap();
        let profile = crate::profile_registry::NamedSetup {
            id: "test".into(),
            name: "Long profile & name ".repeat(12),
            selection: crate::model::BrowserSelection {
                schema_version: 1,
                browser_kind: crate::model::BrowserKind::Firefox,
                executable_path: String::new(),
                profile_directory: String::new(),
                web_app_id: None,
            },
            appearance: Default::default(),
        };
        let extension = crate::extensions::ExtensionEntry {
            id: "example".into(),
            name: "Example extension".into(),
            settings_url: None,
        };
        let menu = crate::tray::tray_popup(
            "Firefox routing active",
            true,
            crate::shell_integration::ShortcutState::Owned,
            false,
            &[profile],
            &[extension],
        )
        .unwrap();
        theme.style(menu.0);
        assert_eq!(theme.rows.iter().filter(|r| r.submenu).count(), 3);
        let mut icons = vec![
            Glyph::Check as u16,
            Glyph::Chevron as u16,
            Glyph::Warning as u16,
            Glyph::Stop as u16,
        ];
        for row in theme.rows.iter().filter(|r| !r.separator) {
            icons.push(row.glyph);
            let mut size = MEASUREITEMSTRUCT::default();
            theme.measure(row, &mut size);
            assert!(size.itemWidth <= theme.px(440) as u32);
        }
        unsafe {
            let dc = CreateCompatibleDC(ptr::null_mut());
            let old = SelectObject(dc, theme.symbols);
            let mut indices = vec![0; icons.len()];
            let count = GetGlyphIndicesW(
                dc,
                icons.as_ptr(),
                icons.len() as i32,
                indices.as_mut_ptr(),
                GGI_MARK_NONEXISTING_GLYPHS,
            );
            SelectObject(dc, old);
            DeleteDC(dc);
            assert_eq!(count, icons.len() as u32);
            for (icon, index) in icons.iter().zip(indices) {
                assert!(!matches!(index, 0 | 0xffff), "Missing U+{icon:04X}");
            }
        }
    }

    #[test]
    fn dark_menu_keeps_submenus_commands_and_state() {
        let mut theme = Theme::new(96).unwrap();
        let root = Popup::new().unwrap();
        let child = Popup::new().unwrap();
        child.item(201, Glyph::Profile, "A && B");
        root.state(0, Glyph::Ready, "Ready", MFS_DISABLED);
        root.separator();
        root.submenu(Glyph::Profile, "Open profile", child);
        root.state(202, Glyph::Startup, "Start with Windows", MFS_CHECKED);
        theme.style(root.0);
        unsafe {
            let child = GetSubMenu(root.0, 2);
            assert!(!child.is_null());
            assert_eq!(GetMenuItemID(child, 0), 201);
            assert_eq!(GetMenuItemID(root.0, 3), 202);
            assert_ne!(GetMenuState(root.0, 3, MF_BYPOSITION) & MF_CHECKED, 0);
            assert_ne!(GetMenuState(root.0, 0, MF_BYPOSITION) & MF_GRAYED, 0);
            assert_ne!(GetMenuState(child, 0, MF_BYPOSITION) & MF_OWNERDRAW, 0);
            assert_eq!(theme.rows.len(), 5);
            assert!(theme.rows[0].status);
            assert!(theme.rows[1].separator);
            assert!(theme.rows[3].submenu);
            assert_eq!(theme.rows[2].glyph, Glyph::Profile as u16);
            assert_eq!(String::from_utf16(&theme.rows[2].label).unwrap(), "A && B");
            let mut name = [0u16; 64];
            let len = GetMenuStringW(root.0, 3, name.as_mut_ptr(), 64, MF_BYPOSITION);
            assert_eq!(
                String::from_utf16(&name[..len as usize]).unwrap(),
                "Start with Windows"
            );
        }
    }

    #[test]
    fn native_draw_uses_dark_colours_and_scales_at_high_dpi() {
        unsafe {
            let screen = GetDC(ptr::null_mut());
            let dc = CreateCompatibleDC(screen);
            let bitmap = CreateCompatibleBitmap(screen, 960, 140);
            ReleaseDC(ptr::null_mut(), screen);
            let old = SelectObject(dc, bitmap);
            let mut last_height = 0;
            for dpi in [96, 144, 192] {
                let theme = Theme::new(dpi).unwrap();
                let mut row = Row {
                    first: false,
                    last: false,
                    label: "A && B".encode_utf16().collect(),
                    glyph: Glyph::Profile as u16,
                    status: false,
                    separator: false,
                    submenu: false,
                };
                let mut size = MEASUREITEMSTRUCT::default();
                theme.measure(&row, &mut size);
                assert!(size.itemHeight > last_height);
                last_height = size.itemHeight;
                let mut draw = DRAWITEMSTRUCT {
                    hDC: dc,
                    rcItem: RECT {
                        left: 0,
                        top: 0,
                        right: size.itemWidth as i32,
                        bottom: size.itemHeight as i32,
                    },
                    ..Default::default()
                };
                for (state, colour) in [
                    (0, SURFACE),
                    (ODS_SELECTED | ODS_CHECKED, HOVER),
                    (ODS_SELECTED | ODS_DISABLED, SURFACE),
                ] {
                    draw.itemState = state;
                    theme.draw(&row, &draw);
                    assert_eq!(GetPixel(dc, 1, 1), SURFACE);
                    assert_eq!(GetPixel(dc, theme.px(6), theme.px(1)), colour);
                    assert_eq!(GetPixel(dc, theme.px(9), draw.rcItem.bottom / 2), colour);
                    for (left, right, ink) in [
                        (theme.px(12), theme.px(34), true),
                        (theme.px(44), theme.px(90), true),
                        (
                            draw.rcItem.right - theme.px(33),
                            draw.rcItem.right - theme.px(10),
                            state & ODS_CHECKED != 0,
                        ),
                    ] {
                        assert_eq!(
                            (left..right).any(|x| (theme.px(5)..draw.rcItem.bottom - theme.px(5))
                                .any(|y| GetPixel(dc, x, y) != colour)),
                            ink
                        );
                    }
                }
                row.separator = true;
                theme.draw(&row, &draw);
                assert_eq!(GetPixel(dc, theme.px(20), draw.rcItem.bottom / 2), RULE);
            }
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
        }
    }
}
