use super::*;
use crate::native::wide;
use std::ptr;
use windows_sys::Win32::{
    Foundation::*,
    Graphics::{Dwm::*, Gdi::*},
    System::LibraryLoader::GetModuleHandleW,
    UI::{HiDpi::*, WindowsAndMessaging::*},
};

fn document(current: &str, next: &str, notes: &str) -> String {
    let data = serde_json::json!({"current":current,"next":next,"notes":if notes.is_empty() {"A new version of YouTube Router is available from GitHub."}else{notes}});
    let json = data
        .to_string()
        .replace('<', "\\u003c")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    include_str!("../../assets/onboarding/update.html")
        .replace(
            "{{ROBOTO}}",
            &data_uri(
                "font/woff2",
                include_bytes!("../../assets/onboarding/roboto-latin-wght-normal.woff2"),
            ),
        )
        .replace(
            "{{ROUTER_LOGO}}",
            include_str!("../../assets/branding/router-tray.svg"),
        )
        .replace("{{RELEASE}}", &json)
}

struct Frame(HWND);
impl Drop for Frame {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.0);
        }
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_CLOSE {
            ShowWindow(hwnd, SW_HIDE);
            return 0;
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

// Release the WebView before its native window, context and COM apartment.
pub(crate) struct Dialog {
    view: WebView,
    _context: WebContext,
    _apartment: Apartment,
    frame: Frame,
    response: Rc<Cell<Option<bool>>>,
}

impl Dialog {
    pub(crate) fn new(owner: HWND, tag: &str, notes: &str) -> Result<Self, String> {
        let directory = KnownRoots::system()
            .and_then(|r| r.prototype_directory())
            .map_err(|e| e.message())?
            .join("update-webview");
        let class = wide("YouTubeRouter.Update");
        unsafe {
            let instance = GetModuleHandleW(ptr::null());
            let def = WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: instance,
                lpszClassName: class.as_ptr(),
                hCursor: LoadCursorW(ptr::null_mut(), IDC_ARROW),
                ..Default::default()
            };
            if RegisterClassW(&def) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err("Window class unavailable".into());
            }
            let mut point = POINT::default();
            GetCursorPos(&mut point);
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST), &mut info) == 0 {
                return Err("Display unavailable".into());
            }
            let area = info.rcWork;
            let style = WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
            let hwnd = CreateWindowExW(
                0,
                class.as_ptr(),
                wide("YouTube Router").as_ptr(),
                style,
                area.left,
                area.top,
                100,
                100,
                owner,
                ptr::null_mut(),
                instance,
                ptr::null(),
            );
            if hwnd.is_null() {
                return Err("Window unavailable".into());
            }
            let frame = Frame(hwnd);
            let dpi = GetDpiForWindow(hwnd).max(96);
            let mut rect = RECT {
                right: 556 * dpi as i32 / 96,
                bottom: 424 * dpi as i32 / 96,
                ..Default::default()
            };
            AdjustWindowRectExForDpi(&mut rect, style, 0, 0, dpi);
            let w = (rect.right - rect.left).min(area.right - area.left - 16);
            let h = (rect.bottom - rect.top).min(area.bottom - area.top - 16);
            SetWindowPos(
                hwnd,
                ptr::null_mut(),
                (area.left + area.right - w) / 2,
                (area.top + area.bottom - h) / 2,
                w,
                h,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
            for (key, value) in [
                (DWMWA_USE_IMMERSIVE_DARK_MODE, 1u32),
                (DWMWA_CAPTION_COLOR, 0x1c1919),
            ] {
                DwmSetWindowAttribute(hwnd, key as u32, (&raw const value).cast(), 4);
            }
            let icon = SendMessageW(owner, WM_GETICON, ICON_BIG as usize, 0);
            SendMessageW(hwnd, WM_SETICON, ICON_BIG as usize, icon);
            let dialog = Self::build(
                frame,
                directory,
                &document(concat!("v", env!("CARGO_PKG_VERSION")), tag, notes),
            )?;
            ShowWindow(hwnd, SW_SHOW);
            SetForegroundWindow(hwnd);
            let _ = dialog.view.focus();
            Ok(dialog)
        }
    }

    fn build(frame: Frame, directory: PathBuf, html: &str) -> Result<Self, String> {
        let response = Rc::new(Cell::new(None));
        let owner = unsafe { GetWindow(frame.0, GW_OWNER) };
        let decision = response.clone();
        let (view, context, apartment) = local_view(
            frame.0,
            directory,
            html,
            (25, 25, 28, 255),
            move |_, body, _| {
                if decision.get().is_none() {
                    match body {
                        "install" => decision.set(Some(true)),
                        "later" => decision.set(Some(false)),
                        _ => {}
                    }
                    if !owner.is_null() {
                        unsafe {
                            PostMessageW(owner, UPDATE_RESPONSE, 0, 0);
                        }
                    }
                }
            },
        )?;
        Ok(Self {
            view,
            _context: context,
            _apartment: apartment,
            frame,
            response,
        })
    }
    pub(crate) fn decision(&self) -> Option<bool> {
        if unsafe { IsWindowVisible(self.frame.0) } == 0 {
            Some(false)
        } else {
            self.response.get()
        }
    }
}

pub(crate) const UPDATE_RESPONSE: u32 = WM_APP + 31;
#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    fn wait<T>(mut result: impl FnMut() -> Option<T>) -> T {
        let until = Instant::now() + Duration::from_secs(12);
        loop {
            if let Some(value) = result() {
                return value;
            }
            assert!(Instant::now() < until, "Update preview timed out");
            unsafe {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    #[test]
    fn release_text_cannot_insert_markup() {
        let page = document("v1", "v2", "</script><img src=x>\n\n  \"quotes\"");
        assert!(!page.contains("<img"));
        assert!(page.contains(include_str!("../../assets/branding/router-tray.svg")));
        assert!(page.contains("\\u003c/script>"));
    }
    #[test]
    fn native_webview_update_choices() {
        let fixture = crate::test_support::FixtureDirectory::new();
        for (choice, expected) in [
            ("document.querySelector('#later').click()", false),
            (
                "document.dispatchEvent(new KeyboardEvent('keydown',{key:'Escape'}))",
                false,
            ),
            ("document.querySelector('#install').click()", true),
        ] {
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    wide("STATIC").as_ptr(),
                    ptr::null(),
                    WS_POPUP,
                    -30000,
                    -30000,
                    556,
                    424,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null(),
                )
            };
            assert!(!hwnd.is_null());
            let text = "The tray menu now opens clear of the taskbar so Exit stays visible. Menus and submenus have rounded corners, while the highlighted row stays rectangular.\n\nExit now asks YouTube windows opened by the current Router session to close. Router leaves pre-existing windows and windows it cannot identify alone. Updating still keeps your browser windows open.";
            let html = document("v0.3.1", "v0.3.2", text);
            let dialog = Dialog::build(Frame(hwnd), fixture.0.join("update-view"), &html).unwrap();
            wait(|| {
                let (tx, rx) = std::sync::mpsc::channel();
                dialog.view.evaluate_script_with_callback("!!document.querySelector('#next') && document.querySelector('#next').textContent.includes('v0.3.2')",move |v|{let _=tx.send(v=="true");}).unwrap();
                wait(|| rx.try_recv().ok()).then_some(())
            });
            if expected && std::env::var_os("ROUTER_UPDATE_PREVIEW").is_some() {
                let preview = capture_view(&dialog.view).unwrap();
                std::fs::write(
                    ".build/whats-new.png",
                    wait(|| preview.take_result()).unwrap(),
                )
                .unwrap();
            }
            dialog
                .view
                .evaluate_script(&format!(
                    "{choice}; document.querySelector('#install').click()"
                ))
                .unwrap();
            assert_eq!(wait(|| dialog.response.get()), expected);
        }
    }
}
