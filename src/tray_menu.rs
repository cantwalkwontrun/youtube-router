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
const RULE: COLORREF = 0x484848;
const TEXT: COLORREF = 0xf5f5f5;
const MUTED: COLORREF = 0xaaaaaa;

struct Row {
    label: Vec<u16>,
    separator: bool,
    submenu: bool,
}
struct Theme {
    rows: Vec<Row>,
    font: HFONT,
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
            let background = CreateSolidBrush(SURFACE);
            if background.is_null() {
                DeleteObject(font);
                return None;
            }
            Some(Self {
                rows: Vec::new(),
                font,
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
            for position in 0..GetMenuItemCount(menu) {
                let mut label = vec![0u16; 512];
                let mut item = MENUITEMINFOW {
                    cbSize: size_of::<MENUITEMINFOW>() as u32,
                    fMask: MIIM_FTYPE | MIIM_STRING | MIIM_SUBMENU,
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
                    label,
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
        item.itemWidth = (rect.right + self.px(56)).clamp(self.px(195), self.px(440)) as u32;
        item.itemHeight = (self.height.max(rect.bottom) + self.px(10)).max(self.px(32)) as u32;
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
            SetDCBrushColor(dc, if hover { HOVER } else { SURFACE });
            FillRect(dc, &rect, brush);
            if row.separator {
                rect.top = (rect.top + rect.bottom) / 2;
                rect.bottom = rect.top + self.px(1);
                rect.left += self.px(10);
                rect.right -= self.px(10);
                SetDCBrushColor(dc, RULE);
                FillRect(dc, &rect, brush);
            } else {
                SelectObject(dc, self.font);
                SetBkMode(dc, TRANSPARENT as i32);
                SetTextColor(dc, if disabled { MUTED } else { TEXT });
                let flags = DT_SINGLELINE | DT_VCENTER;
                if item.itemState & ODS_CHECKED != 0 {
                    let mut check = rect;
                    check.right = rect.left + self.px(30);
                    DrawTextW(dc, &('✓' as u16), 1, &mut check, flags | DT_CENTER);
                }
                if row.submenu {
                    let mut arrow = rect;
                    arrow.left = rect.right - self.px(32);
                    DrawTextW(dc, &('›' as u16), 1, &mut arrow, flags | DT_CENTER);
                }
                rect.left += self.px(30);
                rect.right -= self.px(26);
                DrawTextW(
                    dc,
                    row.label.as_ptr(),
                    row.label.len() as i32,
                    &mut rect,
                    flags | DT_END_ELLIPSIS,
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
                theme.draw(row, item);
            }
            _ => return false,
        }
        true
    })
}

/// Takes ownership of a freshly constructed popup and its submenus.
pub(super) unsafe fn track(owner: HWND, menu: HMENU) -> i32 {
    unsafe {
        let mut point: POINT = mem::zeroed();
        GetCursorPos(&mut point);
        SetForegroundWindow(owner);
        let themed = !high_contrast()
            && ACTIVE.with(|slot| {
                if slot.borrow().is_some() {
                    return false;
                }
                let Some(mut theme) = Theme::new(GetDpiForWindow(owner).max(96)) else {
                    return false;
                };
                theme.style(menu);
                slot.replace(Some(theme));
                true
            });
        let id = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            point.x,
            point.y,
            0,
            owner,
            ptr::null(),
        );
        DestroyMenu(menu);
        if themed {
            ACTIVE.with(|slot| slot.take());
        }
        PostMessageW(owner, WM_NULL, 0, 0);
        id
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::wide;

    #[test]
    fn dark_menu_keeps_submenus_commands_and_state() {
        unsafe {
            let root = CreatePopupMenu();
            let child = CreatePopupMenu();
            assert!(!root.is_null() && !child.is_null());
            AppendMenuW(child, MF_STRING, 201, wide("A && B").as_ptr());
            AppendMenuW(root, MF_GRAYED, 0, wide("Ready").as_ptr());
            AppendMenuW(root, MF_SEPARATOR, 0, ptr::null());
            AppendMenuW(
                root,
                MF_POPUP,
                child as usize,
                wide("Open profile").as_ptr(),
            );
            AppendMenuW(root, MF_CHECKED, 202, wide("Start with Windows").as_ptr());
            let mut theme = Theme::new(96).unwrap();
            theme.style(root);
            assert_eq!(GetSubMenu(root, 2), child);
            assert_eq!(GetMenuItemID(child, 0), 201);
            assert_eq!(GetMenuItemID(root, 3), 202);
            assert_ne!(GetMenuState(root, 3, MF_BYPOSITION) & MF_CHECKED, 0);
            assert_ne!(GetMenuState(root, 0, MF_BYPOSITION) & MF_GRAYED, 0);
            assert_ne!(GetMenuState(child, 0, MF_BYPOSITION) & MF_OWNERDRAW, 0);
            assert_eq!(theme.rows.len(), 5);
            assert!(theme.rows[1].separator);
            assert!(theme.rows[3].submenu);
            assert_eq!(String::from_utf16(&theme.rows[2].label).unwrap(), "A && B");
            let mut name = [0u16; 64];
            let len = GetMenuStringW(root, 3, name.as_mut_ptr(), 64, MF_BYPOSITION);
            assert_eq!(
                String::from_utf16(&name[..len as usize]).unwrap(),
                "Start with Windows"
            );
            DestroyMenu(root);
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
                    label: "A && B".encode_utf16().collect(),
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
                    assert_eq!(GetPixel(dc, 1, 1), colour);
                    assert!(
                        (theme.px(30)..theme.px(90))
                            .any(|x| (1..draw.rcItem.bottom).any(|y| GetPixel(dc, x, y) != colour))
                    );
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
