//! Local, isolated WebView2 presentation for the first-run wizard.
//!
//! The embedded page cannot browse, download, open windows or request permissions.
//! Its bounded IPC queue is drained by the existing native window message loop;
//! callbacks never borrow the tray's UI state or call browser/profile operations.
use crate::{
    onboarding::{Command, Controller, Outcome},
    paths::{self, KnownRoots},
};
use raw_window_handle::{
    HandleError, HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle,
};
use serde_json::Value;
use std::{
    cell::{Cell, RefCell},
    num::NonZeroIsize,
    path::PathBuf,
    rc::Rc,
    sync::mpsc::{Receiver, sync_channel},
};
use webview2_com::{
    CapturePreviewCompletedHandler,
    Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
        ICoreWebView2Settings4,
    },
    WebResourceRequestedEventHandler,
};
use windows::{
    Win32::{
        Foundation::HGLOBAL,
        System::Com::{
            COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize, IStream, STATFLAG_NONAME,
            STATSTG, STREAM_SEEK_SET, StructuredStorage::CreateStreamOnHGlobal,
        },
    },
    core::{HSTRING, Interface},
};
use windows_sys::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{GetClientRect, IsWindow, PostMessageW, WM_APP},
};
use wry::{
    NewWindowResponse, PermissionResponse, Rect, WebContext, WebView, WebViewBuilder,
    WebViewBuilderExtWindows, WebViewExtWindows,
    dpi::{PhysicalPosition, PhysicalSize},
};

pub const HOST_MESSAGE: u32 = WM_APP + 24;
const MAX_COMMAND_BYTES: usize = 8192;
const MAX_PENDING_MESSAGES: usize = 16;
const MAX_PREVIEW_BYTES: u64 = 32 * 1024 * 1024;
static HTML: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    let font = include_bytes!("../assets/onboarding/roboto-latin-wght-normal.woff2");
    include_str!("../assets/onboarding/index.html")
        .replace("{{ROBOTO}}", &data_uri("font/woff2", font))
        .replace(
            "{{ROUTER_LOGO}}",
            include_str!("../assets/branding/router-tray.svg"),
        )
});

struct NativeParent(HWND);

impl HasWindowHandle for NativeParent {
    fn window_handle(&self) -> std::result::Result<WindowHandle<'_>, HandleError> {
        let handle = NonZeroIsize::new(self.0 as isize).ok_or(HandleError::Unavailable)?;
        // The native parent is owned by the UI thread and outlives its child WebView.
        Ok(unsafe {
            WindowHandle::borrow_raw(RawWindowHandle::Win32(Win32WindowHandle::new(handle)))
        })
    }
}

struct Apartment;

impl Apartment {
    fn new() -> Result<Self, String> {
        // Fail closed if the caller uses an incompatible COM apartment. Balance
        // only our successful initialisation; Wry manages its own COM calls.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
            .ok()
            .map_err(|_| "The setup window requires its native UI thread.".to_string())?;
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

enum HostMessage {
    Ready,
    Command(Command),
}

fn local_message(source: &str, body: &[u8], embedded_uri: Option<&str>) -> Option<HostMessage> {
    if (source != "about:blank" && Some(source) != embedded_uri) || body.len() > MAX_COMMAND_BYTES {
        return None;
    }
    match Command::parse(body).ok()? {
        Command::Ready => Some(HostMessage::Ready),
        command => Some(HostMessage::Command(command)),
    }
}

// Recent WebView2 versions report NavigateToString's first navigation as this
// exact data URI rather than about:blank. Derive it from the embedded bytes;
// never permit arbitrary data URLs, even on that first navigation.
fn embedded_document_uri(html: &str) -> String {
    data_uri("text/html;charset=utf-8", html.as_bytes())
}

fn data_uri(mime: &str, bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut uri = String::with_capacity(37 + bytes.len().div_ceil(3) * 4);
    uri.push_str(&format!("data:{mime};base64,"));
    for chunk in bytes.chunks(3) {
        let first = chunk[0];
        let second = chunk.get(1).copied().unwrap_or(0);
        let third = chunk.get(2).copied().unwrap_or(0);
        uri.push(ALPHABET[(first >> 2) as usize] as char);
        uri.push(ALPHABET[(((first & 3) << 4) | (second >> 4)) as usize] as char);
        uri.push(if chunk.len() > 1 {
            ALPHABET[(((second & 15) << 2) | (third >> 6)) as usize] as char
        } else {
            '='
        });
        uri.push(if chunk.len() > 2 {
            ALPHABET[(third & 63) as usize] as char
        } else {
            '='
        });
    }
    uri
}

fn serialised_update(snapshot: &impl serde::Serialize) -> Result<String, String> {
    let json = serde_json::to_string(snapshot)
        .map_err(|_| "The setup view could not be prepared.".to_string())?
        .replace('<', "\\u003c")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    Ok(format!("window.masterSuite.update({json});"))
}

fn bounds(width: i32, height: i32) -> Result<Rect, String> {
    if !(1..=8192).contains(&width) || !(1..=8192).contains(&height) {
        return Err("The setup window size is invalid.".into());
    }
    Ok(Rect {
        position: PhysicalPosition::new(0, 0).into(),
        size: PhysicalSize::new(width as u32, height as u32).into(),
    })
}

/// Kept on the native UI thread. Drop this before destroying its parent HWND.
pub struct WizardHost {
    // Declaration order deliberately releases COM WebView objects before the
    // context and the apartment guard.
    webview: WebView,
    _context: WebContext,
    controller: Option<Controller>,
    fixture_snapshot: Option<Value>,
    receiver: Receiver<HostMessage>,
    ready: bool,
    commands_suspended: bool,
    _apartment: Apartment,
}

pub(crate) mod update_dialog;

fn local_view(
    parent: HWND,
    data_directory: PathBuf,
    html: &str,
    background: wry::RGBA,
    callback: impl Fn(&str, &str, &str) + 'static,
) -> Result<(WebView, WebContext, Apartment), String> {
    if unsafe { IsWindow(parent) } == 0 || html.len() >= 2 * 1024 * 1024 {
        return Err("The setup window could not be initialised.".into());
    }
    let data_directory = paths::normalise(&data_directory.to_string_lossy())
        .map_err(|error| error.message().to_string())?;
    paths::no_redirected_ancestors(&data_directory).map_err(|error| error.message().to_string())?;
    std::fs::create_dir_all(&data_directory)
        .map_err(|_| "The isolated setup view could not be created.".to_string())?;
    paths::no_redirected_ancestors(&data_directory).map_err(|error| error.message().to_string())?;
    let apartment = Apartment::new()?;
    let mut context = WebContext::new(Some(data_directory));
    let parent_handle = NativeParent(parent);
    let mut client = windows_sys::Win32::Foundation::RECT::default();
    if unsafe { GetClientRect(parent, &mut client) } == 0 {
        return Err("The setup window dimensions are unavailable.".into());
    }
    let initial_navigation = Rc::new(Cell::new(true));
    let embedded_uri = Rc::new(embedded_document_uri(html));
    let navigation_uri = embedded_uri.clone();
    let webview = WebViewBuilder::new_with_web_context(&mut context)
            .with_html(html)
            .with_bounds(bounds(client.right.max(1), client.bottom.max(1))?)
            .with_background_color(background)
            .with_incognito(true)
            .with_devtools(false)
            .with_clipboard(false)
            .with_autoplay(false)
            .with_general_autofill_enabled(false)
            .with_hotkeys_zoom(false)
            .with_back_forward_navigation_gestures(false)
            .with_browser_accelerator_keys(false)
            .with_default_context_menus(false)
            .with_browser_extensions_enabled(false)
            // Do not inherit Wry's default switch that disables SmartScreen.
            .with_additional_browser_args(
                "--disable-features=msWebOOUI,msPdfOOUI --disable-background-networking --no-first-run --disable-component-update --disable-sync --lang=en-GB",
            )
            .with_navigation_handler(move |url| {
                (url == "about:blank" || url == *navigation_uri)
                    && initial_navigation.replace(false)
            })
            .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
            .with_permission_handler(|_| PermissionResponse::Deny)
            .with_download_started_handler(|_, _| false)
            .with_drag_drop_handler(|_| true)
            .with_ipc_handler(move |request| {
                let source = request.uri().to_string();
                if source == "about:blank" || source == *embedded_uri {
                    callback(&source, request.body(), &embedded_uri);
                }
            })
            .build_as_child(&parent_handle)
            .map_err(|_| {
                "The modern setup window could not start. Check that Microsoft Edge WebView2 Runtime is installed, or open advanced settings.".to_string()
            })?;
    harden_webview(&webview)?;
    Ok((webview, context, apartment))
}

impl WizardHost {
    pub fn new(parent: HWND, roots: KnownRoots) -> Result<Self, String> {
        let data_directory = roots
            .prototype_directory()
            .map_err(|error| error.message().to_string())?
            .join("onboarding-webview");
        Self::build(parent, data_directory, Some(Controller::new(roots)), None)
    }

    /// A no-effects presentation fixture: no discovery, profile or browser actions.
    pub fn fixture(parent: HWND, snapshot: Value, data_directory: PathBuf) -> Result<Self, String> {
        Self::build(parent, data_directory, None, Some(snapshot))
    }

    fn build(
        parent: HWND,
        data_directory: PathBuf,
        controller: Option<Controller>,
        fixture_snapshot: Option<Value>,
    ) -> Result<Self, String> {
        let (sender, receiver) = sync_channel(MAX_PENDING_MESSAGES);
        let (webview, context, apartment) = local_view(
            parent,
            data_directory,
            &HTML,
            (13, 15, 22, 255),
            move |source, body, uri| {
                let Some(message) = local_message(source, body.as_bytes(), Some(uri)) else {
                    return;
                };
                if sender.try_send(message).is_ok() {
                    // Never synchronously re-enter the parent window or its UI
                    // RefCell from a WebView callback.
                    unsafe { PostMessageW(parent, HOST_MESSAGE, 0, 0) };
                }
            },
        )?;
        Ok(Self {
            webview,
            _context: context,
            controller,
            fixture_snapshot,
            receiver,
            ready: false,
            commands_suspended: false,
            _apartment: apartment,
        })
    }

    pub fn handle_messages(&mut self) -> Outcome {
        let mut outcome = Outcome::None;
        for _ in 0..MAX_PENDING_MESSAGES {
            let Ok(message) = self.receiver.try_recv() else {
                break;
            };
            match message {
                HostMessage::Ready => {
                    self.ready = true;
                    let _ = self.update();
                }
                HostMessage::Command(command) if self.ready && !self.commands_suspended => {
                    if let Some(controller) = &mut self.controller {
                        outcome = controller.dispatch(command);
                        if matches!(outcome, Outcome::Finished | Outcome::Advanced) {
                            self.commands_suspended = true;
                            let _ = self.update();
                            // A terminal action cannot also process stale queued
                            // commands against a newly launched/hidden interface.
                            while self.receiver.try_recv().is_ok() {}
                            break;
                        }
                        let _ = self.update();
                    }
                }
                HostMessage::Command(_) => (),
            }
        }
        outcome
    }

    fn update(&self) -> Result<(), String> {
        let script = if let Some(controller) = &self.controller {
            serialised_update(&controller.snapshot())?
        } else if let Some(snapshot) = &self.fixture_snapshot {
            serialised_update(snapshot)?
        } else {
            return Err("The setup view has no state.".into());
        };
        self.webview
            .evaluate_script(&script)
            .map_err(|_| "The setup view could not be updated.".to_string())
    }

    pub fn is_ready(&self) -> bool {
        self.ready
    }

    pub fn report_error(&mut self, error: String) -> Result<(), String> {
        self.commands_suspended = false;
        if self.ready {
            while self.receiver.try_recv().is_ok() {}
        }
        if let Some(controller) = &mut self.controller {
            controller.report_error(error);
        }
        if self.ready { self.update() } else { Ok(()) }
    }

    /// Re-arm only when the user explicitly opens setup again. A terminal
    /// command stays suspended during native launch, preventing duplicate windows
    /// from double-clicks or callbacks delivered by a nested native message loop.
    pub fn resume(&mut self) -> Result<(), String> {
        self.commands_suspended = false;
        if self.ready {
            while self.receiver.try_recv().is_ok() {}
            self.update()
        } else {
            // Construction may already have queued the page's only Ready
            // handshake. Do not discard it while first showing/focusing setup.
            Ok(())
        }
    }

    pub fn reload_controller(&mut self, roots: KnownRoots) -> Result<(), String> {
        self.commands_suspended = false;
        if self.ready {
            while self.receiver.try_recv().is_ok() {}
        }
        if self.controller.is_some() {
            self.controller = Some(Controller::new(roots));
        }
        if self.ready { self.update() } else { Ok(()) }
    }

    pub fn showing_profiles(&self) -> bool {
        self.controller
            .as_ref()
            .map(Controller::showing_profiles)
            .unwrap_or_else(|| {
                self.fixture_snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.get("stage"))
                    .and_then(Value::as_str)
                    == Some("profiles")
            })
    }

    pub fn show_profiles(&mut self) -> Result<(), String> {
        self.commands_suspended = false;
        if let Some(controller) = &mut self.controller {
            controller.show_profiles();
        }
        if self.ready { self.update() } else { Ok(()) }
    }

    pub fn update_fixture(&mut self, snapshot: Value) -> Result<(), String> {
        if self.controller.is_some() {
            return Err("Fixture updates are unavailable in the setup wizard.".into());
        }
        self.fixture_snapshot = Some(snapshot);
        if self.ready { self.update() } else { Ok(()) }
    }

    pub fn set_bounds(&self, width: i32, height: i32) -> Result<(), String> {
        self.webview
            .set_bounds(bounds(width, height)?)
            .map_err(|_| "The setup window could not be resized.".to_string())
    }

    pub fn set_visible(&self, visible: bool) -> Result<(), String> {
        self.webview
            .set_visible(visible)
            .map_err(|_| "The setup window visibility could not be changed.".to_string())
    }

    pub fn focus(&self) -> Result<(), String> {
        self.webview
            .focus()
            .map_err(|_| "The setup window could not receive focus.".to_string())
    }

    /// Native WebView2 PNG capture, with no desktop capture or browser launch.
    /// The UI message loop must continue pumping until `take_result` completes.
    pub fn capture_preview(&self) -> Result<CapturePreview, String> {
        capture_view(&self.webview)
    }
}

fn capture_view(view: &WebView) -> Result<CapturePreview, String> {
    let stream = unsafe { CreateStreamOnHGlobal(HGLOBAL::default(), true) }
        .map_err(|_| "The setup preview could not be allocated.".to_string())?;
    let state = Rc::new(RefCell::new(None));
    let callback_state = state.clone();
    let callback_stream = stream.clone();
    let callback = CapturePreviewCompletedHandler::create(Box::new(move |status| {
        let result = status
            .map_err(|_| "The native setup preview did not complete.".to_string())
            .and_then(|()| preview_bytes(&callback_stream));
        *callback_state.borrow_mut() = Some(result);
        Ok(())
    }));
    unsafe {
        view.webview().CapturePreview(
            COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
            &stream,
            &callback,
        )
    }
    .map_err(|_| "The native setup preview could not start.".to_string())?;
    Ok(CapturePreview { state })
}

fn harden_webview(view: &WebView) -> Result<(), String> {
    let result = (|| -> windows::core::Result<()> {
        let webview = view.webview();
        let environment = view.environment();
        unsafe {
            let settings = webview.Settings()?;
            settings.SetAreHostObjectsAllowed(false)?;
            settings.SetIsBuiltInErrorPageEnabled(false)?;
            // On an unsupported runtime, do not silently enable password saving.
            settings
                .cast::<ICoreWebView2Settings4>()?
                .SetIsPasswordAutosaveEnabled(false)?;
            webview.AddWebResourceRequestedFilter(
                &HSTRING::from("*"),
                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
            )?;
            let mut registration = 0;
            webview.add_WebResourceRequested(
                &WebResourceRequestedEventHandler::create(Box::new(move |_, arguments| {
                    if let Some(arguments) = arguments {
                        let response = environment.CreateWebResourceResponse(
                            None,
                            403,
                            &HSTRING::from("Blocked"),
                            &HSTRING::from("Content-Length: 0\r\nCache-Control: no-store"),
                        )?;
                        arguments.SetResponse(&response)?;
                    }
                    Ok(())
                })),
                &mut registration,
            )?;
        }
        Ok(())
    })();
    result.map_err(|_| "The setup view's security controls could not be applied.".to_string())
}

type PreviewResult = Result<Vec<u8>, String>;

pub struct CapturePreview {
    state: Rc<RefCell<Option<PreviewResult>>>,
}

impl CapturePreview {
    pub fn take_result(&self) -> Option<PreviewResult> {
        self.state.borrow_mut().take()
    }
}

fn preview_bytes(stream: &IStream) -> Result<Vec<u8>, String> {
    let mut stat = STATSTG::default();
    unsafe { stream.Stat(&mut stat, STATFLAG_NONAME) }
        .map_err(|_| "The setup preview size is unavailable.".to_string())?;
    if stat.cbSize == 0 || stat.cbSize > MAX_PREVIEW_BYTES {
        return Err("The setup preview exceeds its size limit.".into());
    }
    unsafe { stream.Seek(0, STREAM_SEEK_SET, None) }
        .map_err(|_| "The setup preview could not be read.".to_string())?;
    let mut bytes = vec![0; stat.cbSize as usize];
    let mut read = 0;
    unsafe {
        stream.Read(
            bytes.as_mut_ptr().cast(),
            bytes.len() as u32,
            Some(&mut read),
        )
    }
    .ok()
    .map_err(|_| "The setup preview could not be read.".to_string())?;
    if read as usize != bytes.len() || !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err("The native setup preview is incomplete.".into());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::onboarding::{ProfileMode, SponsorBlockState, Stage, SuiteState, TampermonkeyState};
    use serde_json::json;
    use std::{
        ptr,
        sync::{Arc, Mutex},
        thread,
        time::{Duration, Instant},
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
        TranslateMessage, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW,
    };

    struct FixtureWindow(HWND);

    impl FixtureWindow {
        fn new() -> Self {
            let class = crate::native::wide("STATIC");
            let title = crate::native::wide("Isolated onboarding IPC fixture");
            let window = unsafe {
                CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    class.as_ptr(),
                    title.as_ptr(),
                    WS_OVERLAPPEDWINDOW,
                    -30000,
                    -30000,
                    1000,
                    760,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null(),
                )
            };
            assert!(!window.is_null(), "The hidden fixture parent must exist.");
            Self(window)
        }
    }

    impl Drop for FixtureWindow {
        fn drop(&mut self) {
            unsafe { DestroyWindow(self.0) };
        }
    }

    fn pump_until(host: &mut WizardHost, done: impl Fn(&WizardHost) -> bool) -> Outcome {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut outcome = Outcome::None;
        loop {
            let mut message = MSG::default();
            for _ in 0..256 {
                if unsafe { PeekMessageW(&mut message, ptr::null_mut(), 0, 0, PM_REMOVE) } == 0 {
                    break;
                }
                unsafe {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
            let update = host.handle_messages();
            if !matches!(update, Outcome::None) {
                outcome = update;
            }
            if done(host) {
                return outcome;
            }
            assert!(
                Instant::now() < deadline,
                "Native onboarding IPC timed out."
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn wait_for_initial_ready_message(parent: HWND) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let mut message = MSG::default();
            for _ in 0..256 {
                if unsafe { PeekMessageW(&mut message, ptr::null_mut(), 0, 0, PM_REMOVE) } == 0 {
                    break;
                }
                if message.hwnd == parent && message.message == HOST_MESSAGE {
                    // The real page callback has enqueued Ready, but the host
                    // deliberately has not drained it. This reproduces setup
                    // focusing immediately after WebView construction.
                    return;
                }
                unsafe {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
            assert!(
                Instant::now() < deadline,
                "The initial Ready post timed out."
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn evaluate(host: &mut WizardHost, script: &str) -> Value {
        let result = Arc::new(Mutex::new(None));
        let callback_result = result.clone();
        host.webview
            .evaluate_script_with_callback(script, move |value| {
                *callback_result.lock().unwrap() = Some(value);
            })
            .unwrap();
        pump_until(host, |_| result.lock().unwrap().is_some());
        let value = result.lock().unwrap().take().unwrap();
        serde_json::from_str(&value).unwrap()
    }

    fn stage(host: &WizardHost) -> Stage {
        host.controller.as_ref().unwrap().snapshot().stage
    }

    fn click(host: &mut WizardHost, selector: &str) {
        let selector = serde_json::to_string(selector).unwrap();
        let script = format!(
            "(() => {{ const element = document.querySelector({selector}); if (!element || element.disabled || element.hidden) return false; element.click(); return true; }})()"
        );
        assert_eq!(evaluate(host, &script), true);
        // Native command handling queues another asynchronous JS render. This
        // readback runs after it, rather than clicking a still-disabled control.
        assert_eq!(
            evaluate(
                host,
                "document.getElementById('main').getAttribute('aria-busy')"
            ),
            "false"
        );
    }

    #[test]
    fn native_webview_ipc_completes_the_wizard_without_real_browser_effects() {
        for skip_extras in [true, false] {
            let fixture = crate::test_support::FixtureDirectory::new();
            let window = FixtureWindow::new();
            let mut host = WizardHost::build(
                window.0,
                fixture.0.join("webview-ipc"),
                Some(Controller::fixture()),
                None,
            )
            .unwrap();
            wait_for_initial_ready_message(window.0);
            assert!(!host.is_ready());
            host.resume().unwrap();
            pump_until(&mut host, WizardHost::is_ready);
            assert_eq!(stage(&host), Stage::Browser);
            assert_eq!(
                evaluate(&mut host, "document.documentElement.lang"),
                "en-GB"
            );
            assert_eq!(
                evaluate(&mut host, "document.getElementById('continue').disabled"),
                true
            );
            assert_eq!(
                evaluate(&mut host, "document.getElementById('browser').hidden"),
                false
            );
            click(&mut host, "#browser-list button");
            assert_eq!(
                host.controller
                    .as_ref()
                    .unwrap()
                    .snapshot()
                    .selected_browser
                    .as_deref(),
                Some("b0")
            );
            click(&mut host, "#continue");
            assert_eq!(stage(&host), Stage::Profile);
            click(&mut host, "#fresh-profile");
            assert_eq!(
                host.controller.as_ref().unwrap().snapshot().profile_mode,
                Some(ProfileMode::Fresh)
            );
            click(&mut host, "#continue");
            assert_eq!(stage(&host), Stage::Tampermonkey);
            if skip_extras {
                click(&mut host, "#skip");
                assert_eq!(stage(&host), Stage::SponsorBlock);
            } else {
                click(&mut host, "#continue"); // Fake backend records store opening.
                assert_eq!(
                    host.controller.as_ref().unwrap().snapshot().tampermonkey,
                    TampermonkeyState::Waiting
                );
                click(&mut host, "#continue"); // Installation check, also in memory.
                assert_eq!(
                    host.controller.as_ref().unwrap().snapshot().tampermonkey,
                    TampermonkeyState::Unknown
                );
                click(&mut host, "#tm-confirm");
                assert_eq!(stage(&host), Stage::Suite);
                click(&mut host, "#continue"); // Fake script installer opening.
                assert_eq!(
                    host.controller.as_ref().unwrap().snapshot().suite,
                    SuiteState::Waiting
                );
                click(&mut host, "#continue"); // User confirmation, not auto-detection.
            }
            assert_eq!(stage(&host), Stage::SponsorBlock);
            if skip_extras {
                click(&mut host, "#skip");
            } else {
                click(&mut host, "#continue");
                assert_eq!(
                    host.controller.as_ref().unwrap().snapshot().sponsorblock,
                    SponsorBlockState::Waiting
                );
                click(&mut host, "#continue");
                assert_eq!(
                    host.controller.as_ref().unwrap().snapshot().sponsorblock,
                    SponsorBlockState::Unknown
                );
                click(&mut host, "#sb-confirm");
                assert_eq!(stage(&host), Stage::SponsorBlock);
                assert_eq!(
                    evaluate(&mut host, "document.getElementById('sb-template').hidden"),
                    false
                );
                click(
                    &mut host,
                    "[data-command='copySponsorBlockRecommendedSettings']",
                );
                assert!(
                    host.controller
                        .as_ref()
                        .unwrap()
                        .snapshot()
                        .sponsorblock_recommended_settings_copied
                );
                click(&mut host, "#sb-current-style > summary");
                click(&mut host, "[data-command='copySponsorBlockSettings']");
                assert!(
                    host.controller
                        .as_ref()
                        .unwrap()
                        .snapshot()
                        .sponsorblock_template_copied
                ); // Fake backend only: the real clipboard is unchanged.
                assert!(
                    !host
                        .controller
                        .as_ref()
                        .unwrap()
                        .snapshot()
                        .sponsorblock_recommended_settings_copied
                );
                click(&mut host, "#continue");
            }
            assert_eq!(stage(&host), Stage::Ready);
            let snapshot = host.controller.as_ref().unwrap().snapshot();
            assert_eq!(
                snapshot.tampermonkey,
                if skip_extras {
                    TampermonkeyState::Skipped
                } else {
                    TampermonkeyState::Confirmed
                }
            );
            assert_eq!(
                snapshot.suite,
                if skip_extras {
                    SuiteState::Skipped
                } else {
                    SuiteState::Confirmed
                }
            );
            assert!(!snapshot.completed);
            assert_eq!(
                snapshot.sponsorblock,
                if skip_extras {
                    SponsorBlockState::Skipped
                } else {
                    SponsorBlockState::Confirmed
                }
            );
            assert_eq!(
                evaluate(
                    &mut host,
                    "document.getElementById('continue-label').textContent"
                ),
                "Open YouTube"
            );
            click(&mut host, "#continue");
            assert!(host.controller.as_ref().unwrap().snapshot().completed);
            assert!(host.commands_suspended);
            // Duplicate/stale IPC cannot launch twice while the parent performs its
            // terminal action. It must explicitly re-arm this view on reopening.
            host.webview
                .evaluate_script("window.ipc.postMessage('{\"type\":\"finish\"}');")
                .unwrap();
            assert_eq!(evaluate(&mut host, "true"), true);
            assert!(host.commands_suspended);
            host.resume().unwrap();
            assert!(!host.commands_suspended);
            assert_eq!(
                evaluate(&mut host, "document.getElementById('ready').hidden"),
                false
            );
            // Dropping host first closes only this private WebView. Neither fake
            // browser paths nor any personal profile has been opened or written.
            drop(host);
            drop(window);
        }
    }

    #[test]
    fn native_webview_profile_manager_uses_only_the_in_memory_backend() {
        let fixture = crate::test_support::FixtureDirectory::new();
        let window = FixtureWindow::new();
        let mut host = WizardHost::build(
            window.0,
            fixture.0.join("webview-manager"),
            Some(Controller::fixture()),
            None,
        )
        .unwrap();
        wait_for_initial_ready_message(window.0);
        host.resume().unwrap();
        pump_until(&mut host, WizardHost::is_ready);
        click(&mut host, "#manage-profiles");
        assert_eq!(stage(&host), Stage::Profiles);
        assert_eq!(
            evaluate(&mut host, "document.documentElement.lang"),
            "en-GB"
        );
        assert_eq!(
            evaluate(
                &mut host,
                "document.querySelectorAll('.managed-card').length"
            ),
            2
        );

        click(&mut host, "[data-manager-action='renameManagedProfile']");
        evaluate(
            &mut host,
            "document.getElementById('manager-name').value = 'Native manager fixture'; true",
        );
        click(&mut host, "#manager-rename button[type='submit']");
        assert_eq!(
            host.controller
                .as_ref()
                .unwrap()
                .snapshot()
                .managed_profiles[0]
                .name,
            "Native manager fixture"
        );
        assert_eq!(
            evaluate(
                &mut host,
                "document.getElementById('manager-rename').hidden"
            ),
            true
        );
        click(
            &mut host,
            "[data-manager-action='defaultManagedProfile']:not(:disabled)",
        );
        assert!(
            host.controller
                .as_ref()
                .unwrap()
                .snapshot()
                .managed_profiles[1]
                .is_default
        );
        click(
            &mut host,
            "[data-manager-action='createManagedProfileShortcuts']",
        );
        click(&mut host, "[data-manager-action='openManagedProfile']");
        click(&mut host, "#manager-startup");
        assert_eq!(
            host.controller.as_ref().unwrap().snapshot().startup_state,
            crate::shell_integration::ShortcutState::Owned
        );

        // Exercise an owned-data removal request only against the fixture's
        // in-memory records. No native confirmation or filesystem operation runs.
        click(&mut host, "#managed-list input[type='checkbox']");
        click(&mut host, "#manager-delete");
        assert_eq!(
            host.controller
                .as_ref()
                .unwrap()
                .snapshot()
                .managed_profiles
                .len(),
            1
        );
        assert_eq!(
            evaluate(
                &mut host,
                "document.getElementById('manager-selected').textContent"
            ),
            "0 selected"
        );

        // Capture the real isolated WebView surface into memory, not the desktop.
        let preview = host.capture_preview().unwrap();
        let captured = RefCell::new(None);
        pump_until(&mut host, |_| {
            if let Some(result) = preview.take_result() {
                *captured.borrow_mut() = Some(result.unwrap());
                true
            } else {
                false
            }
        });
        let bytes = captured.into_inner().unwrap();
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(bytes.len() > 100);
        click(&mut host, "#back");
        assert_eq!(stage(&host), Stage::Browser);
        click(&mut host, "#manage-profiles");
        click(&mut host, "[data-command='newManagedProfile']");
        assert_eq!(stage(&host), Stage::Browser);
        assert!(!host.controller.as_ref().unwrap().snapshot().completed);
        drop(host);
        drop(window);
    }

    #[test]
    fn ipc_is_bounded_and_only_from_the_local_document() {
        assert!(matches!(
            local_message("about:blank", br#"{"type":"ready"}"#, None),
            Some(HostMessage::Ready)
        ));
        for source in [
            "https://www.youtube.com/",
            "https://example.test/",
            "about:blank#other",
            "file:///C:/fixture.html",
            "null",
            "",
        ] {
            assert!(local_message(source, br#"{"type":"ready"}"#, None).is_none());
        }
        for body in [
            br#"{"type":"ready","extra":true}"#.as_slice(),
            br#"{"type":"openUrl","url":"https://example.test"}"#.as_slice(),
            br#"{"type":"next","script":"bad"}"#.as_slice(),
            b"not json".as_slice(),
        ] {
            assert!(local_message("about:blank", body, None).is_none());
        }
        assert!(local_message("about:blank", &vec![b' '; MAX_COMMAND_BYTES + 1], None).is_none());
        assert!(matches!(
            local_message("about:blank", br#"{"type":"next"}"#, None),
            Some(HostMessage::Command(_))
        ));
    }

    #[test]
    fn navigate_to_string_only_accepts_the_exact_embedded_document() {
        for (plain, base64) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(
                embedded_document_uri(plain),
                format!("data:text/html;charset=utf-8;base64,{base64}")
            );
        }
        let embedded = embedded_document_uri(&HTML);
        assert!(matches!(
            local_message(&embedded, br#"{"type":"ready"}"#, Some(&embedded)),
            Some(HostMessage::Ready)
        ));
        assert!(
            local_message(
                "data:text/html,<script>bad()</script>",
                br#"{"type":"ready"}"#,
                Some(&embedded)
            )
            .is_none()
        );
        assert!(
            local_message(
                &(embedded.clone() + "#other"),
                br#"{"type":"ready"}"#,
                Some(&embedded)
            )
            .is_none()
        );
    }

    #[test]
    fn state_is_json_not_executable_markup() {
        let text = "</script><script>alert(1)</script>\u{2028}\u{2029}\"\\";
        let script = serialised_update(&json!({"error": text})).unwrap();
        assert!(!script.contains('<'));
        assert!(!script.contains('\u{2028}'));
        assert!(!script.contains('\u{2029}'));
        let payload = script
            .strip_prefix("window.masterSuite.update(")
            .unwrap()
            .strip_suffix(");")
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(payload).unwrap()["error"],
            text
        );
    }

    #[test]
    fn bounds_are_physical_and_bounded() {
        assert!(bounds(1000, 760).is_ok());
        for (width, height) in [(0, 760), (1000, 0), (-1, 600), (8193, 600)] {
            assert!(bounds(width, height).is_err());
        }
    }

    #[test]
    fn packaged_document_is_local_and_sets_british_english() {
        assert!(HTML.len() < 2 * 1024 * 1024);
        assert!(HTML.contains("data:font/woff2;base64,d09GMg"));
        assert!(!HTML.contains("{{ROUTER_LOGO}}"));
        assert!(HTML.contains("lang=\"en-GB\""));
        assert!(HTML.contains("Content-Security-Policy"));
        assert!(HTML.contains("default-src 'none'"));
        assert!(HTML.contains("connect-src 'none'"));
        assert!(!HTML.contains("<iframe"));
        assert!(!HTML.contains("<script src="));
    }
}
