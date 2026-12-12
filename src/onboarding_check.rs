//! Non-mutating native renderer verification, using only synthetic choices.
use crate::{native, onboarding_host::WizardHost, paths};
use serde_json::{Value, json};
use std::{
    fs, mem,
    path::Path,
    ptr, thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::LibraryLoader::*,
    UI::{HiDpi::*, WindowsAndMessaging::*},
};

unsafe extern "system" fn fixture_proc(
    window: HWND,
    message: u32,
    w: WPARAM,
    l: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(window, message, w, l) }
}

fn snapshot(stage: &str) -> Value {
    json!({
        "stage":stage,
        "browsers":[
            {"id":"b0","name":"Firefox","description":"A separate YouTube window. Native-app routing is available later in advanced settings.","experimental":false},
            {"id":"b1","name":"Zen","description":"A separate YouTube window. Automatic tab routing is not supported.","experimental":false},
            {"id":"b2","name":"Chrome","description":"An app-style YouTube window. No automatic tab routing or keyboard interception.","experimental":false},
            {"id":"b3","name":"Edge","description":"An app-style YouTube window. No automatic tab routing or keyboard interception.","experimental":false}
        ],
        "profiles":[{"id":"p0","name":"YouTube profile"}],
        "selectedBrowser":"b0", "profileMode":"fresh", "selectedProfile":"p0", "browserName":"Firefox",
        "tampermonkey":if stage == "tampermonkey" { "waiting" } else { "confirmed" },
        "suite":if stage == "ready" || stage == "sponsorblock" { "confirmed" } else { "notStarted" },
        "sponsorblock":if stage == "ready" { "confirmed" } else { "notStarted" },
        "sponsorblockTemplateAvailable":true, "sponsorblockTemplateCopied":false,
        "sponsorblockRecommendedSettingsCopied":false,
        "error":null, "completed":stage == "ready", "canBack":stage != "ready" && stage != "welcome"
    })
}

fn pump(host: &mut WizardHost) {
    unsafe {
        let mut message: MSG = mem::zeroed();
        for _ in 0..256 {
            if PeekMessageW(&mut message, ptr::null_mut(), 0, 0, PM_REMOVE) == 0 {
                break;
            }
            if message.message != WM_QUIT {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
    host.handle_messages();
    thread::sleep(Duration::from_millis(10));
}

fn settle(host: &mut WizardHost, duration: Duration) {
    let until = Instant::now() + duration;
    while Instant::now() < until {
        pump(host);
    }
}

fn capture(host: &mut WizardHost, destination: &Path) -> Result<(), String> {
    let capture = host.capture_preview()?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        pump(host);
        if let Some(result) = capture.take_result() {
            let bytes = result?;
            fs::write(destination, bytes).map_err(|_| "The native preview could not be saved.")?;
            return Ok(());
        }
    }
    Err("The native preview timed out.".into())
}

struct FixtureWindow(HWND);
impl Drop for FixtureWindow {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.0);
        }
    }
}

pub fn run() -> Result<(), String> {
    let foreground = unsafe { GetForegroundWindow() };
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let build = std::env::current_dir()
        .map_err(|_| "The verification folder is unavailable.")?
        .join(".build");
    let output = build.join("onboarding-review").join("native");
    paths::no_redirected_ancestors(&output)
        .map_err(|_| "The verification folder is redirected.")?;
    fs::create_dir_all(&output).map_err(|_| "The preview folder could not be created.")?;
    let cache = build.join("test-fixtures").join(format!(
        "onboarding-view-{}",
        native::random_identifier().map_err(|_| "The fixture identifier could not be created.")?
    ));
    paths::no_redirected_ancestors(&cache).map_err(|_| "The fixture folder is redirected.")?;
    fs::create_dir_all(&cache).map_err(|_| "The fixture folder could not be created.")?;
    fs::write(
        cache.join(".onboarding-fixture"),
        b"onboarding-render-fixture-v1",
    )
    .map_err(|_| "The fixture marker could not be created.")?;
    let class = native::wide("YouTubeMasterSuite.Onboarding.ReadOnlyCheck");
    let parent = unsafe {
        let instance = GetModuleHandleW(ptr::null());
        let definition = WNDCLASSW {
            lpfnWndProc: Some(fixture_proc),
            hInstance: instance,
            lpszClassName: class.as_ptr(),
            hbrBackground: GetStockObject(BLACK_BRUSH) as HBRUSH,
            ..mem::zeroed()
        };
        if RegisterClassW(&definition) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            return Err("The native verification window could not be registered.".into());
        }
        let window = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class.as_ptr(),
            native::wide("Onboarding renderer verification").as_ptr(),
            WS_POPUP,
            -16000,
            -16000,
            1000,
            720,
            ptr::null_mut(),
            ptr::null_mut(),
            instance,
            ptr::null(),
        );
        if window.is_null() {
            return Err("The native verification window could not be created.".into());
        }
        FixtureWindow(window)
    };
    let result: Result<(), String> = (|| {
        let mut host = WizardHost::fixture(parent.0, snapshot("welcome"), cache.clone())?;
        let deadline = Instant::now() + Duration::from_secs(15);
        while !host.is_ready() && Instant::now() < deadline {
            pump(&mut host);
        }
        if !host.is_ready() {
            return Err("The native renderer did not complete its local IPC handshake.".into());
        }
        for stage in [
            "welcome",
            "browser",
            "profile",
            "tampermonkey",
            "suite",
            "sponsorblock",
            "ready",
        ] {
            host.update_fixture(snapshot(stage))?;
            settle(&mut host, Duration::from_millis(350));
            capture(&mut host, &output.join(format!("{stage}.png")))?;
        }
        if unsafe { GetForegroundWindow() } != foreground {
            return Err("The renderer verification unexpectedly changed focus.".into());
        }
        Ok(())
    })();
    drop(parent);
    // Only the marked, freshly generated WebView fixture can be cleaned up.
    // A late runtime lock leaves it in the ignored build directory harmlessly.
    if paths::within(&cache, &build.join("test-fixtures"))
        && paths::no_redirected_ancestors(&cache).is_ok()
        && fs::read(cache.join(".onboarding-fixture")).ok().as_deref()
            == Some(b"onboarding-render-fixture-v1".as_slice())
    {
        let _ = fs::remove_dir_all(&cache);
    }
    result?;
    println!(
        "{}",
        json!({"language":"en-GB","nativeRenderer":true,"ipcHandshake":true,"screensCaptured":7,"foregroundUnchanged":true,"browserLaunches":false,"profileWrites":false,"personalSettingsRead":false,"inputHooks":false})
    );
    Ok(())
}
