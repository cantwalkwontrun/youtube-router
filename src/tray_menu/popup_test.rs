//! Exercise USER32's actual popup frame on a private, non-interactive desktop.
use super::*;
use crate::native::wide;
use std::cell::Cell;
use windows_sys::Win32::System::{
    LibraryLoader::GetModuleHandleW, StationsAndDesktops::*, Threading::GetCurrentThreadId,
};

thread_local! {static RESULT:Cell<bool>=const{Cell::new(false)};}
unsafe extern "system" fn inspect(hwnd: HWND, _: LPARAM) -> i32 {
    unsafe {
        if crate::window_access::class(hwnd as usize) != "#32768" || IsWindowVisible(hwnd) == 0 {
            return 1;
        }
        let mut rect = RECT::default();
        GetWindowRect(hwnd, &mut rect);
        let region = CreateRectRgn(0, 0, 0, 0);
        let kind = GetWindowRgn(hwnd, region);
        let w = rect.right - rect.left;
        let h = rect.bottom - rect.top;
        let mut bounds = RECT::default();
        GetRgnBox(region, &mut bounds);
        let visible_gap = 500 - (rect.top + bounds.bottom);
        let ok = (1..=10).contains(&visible_gap)
            && kind == COMPLEXREGION
            && PtInRegion(region, 2, 2) == 0
            && PtInRegion(region, w - 3, h - 3) == 0
            && PtInRegion(region, w / 2, h / 2) != 0;
        eprintln!("native popup: {w}x{h}, region {kind}, visible gap {visible_gap}px");
        RESULT.set(ok);
        DeleteObject(region);
        0
    }
}
unsafe extern "system" fn owner(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_TIMER {
            EnumThreadWindows(GetCurrentThreadId(), Some(inspect), 0);
            EndMenu();
            return 0;
        }
        if matches!(msg, WM_MEASUREITEM | WM_DRAWITEM) && handle(msg, lp) {
            return 1;
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

#[test]
fn native_popup_frame_is_rounded() {
    std::thread::spawn(|| unsafe {
        let previous = GetThreadDesktop(GetCurrentThreadId());
        let desktop = CreateDesktopW(
            wide(format!("RouterPopupTest{}", std::process::id())).as_ptr(),
            ptr::null(),
            ptr::null(),
            0,
            DESKTOP_CREATEMENU
                | DESKTOP_CREATEWINDOW
                | DESKTOP_READOBJECTS
                | DESKTOP_WRITEOBJECTS
                | DESKTOP_ENUMERATE,
            ptr::null(),
        );
        assert!(!desktop.is_null());
        assert_ne!(SetThreadDesktop(desktop), 0);
        let class = wide("RouterPopupTest");
        let instance = GetModuleHandleW(ptr::null());
        let def = WNDCLASSW {
            lpfnWndProc: Some(owner),
            hInstance: instance,
            lpszClassName: class.as_ptr(),
            ..Default::default()
        };
        assert_ne!(RegisterClassW(&def), 0);
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            ptr::null(),
            WS_POPUP,
            0,
            0,
            16,
            16,
            ptr::null_mut(),
            ptr::null_mut(),
            instance,
            ptr::null(),
        );
        assert!(!hwnd.is_null());
        let menu = Popup::new().unwrap();
        menu.item(1, Glyph::Window, "New YouTube window");
        menu.item(2, Glyph::Exit, "Exit");
        assert_ne!(SetTimer(hwnd, 42, 400, None), 0);
        let mut point = POINT { x: 100, y: 520 };
        let flags = anchor(
            &mut point,
            RECT {
                left: 0,
                top: 0,
                right: 800,
                bottom: 500,
            },
        );
        track_at(hwnd, menu, point, flags);
        DestroyWindow(hwnd);
        UnregisterClassW(class.as_ptr(), instance);
        SetThreadDesktop(previous);
        CloseDesktop(desktop);
        assert!(RESULT.get());
    })
    .join()
    .unwrap();
}
