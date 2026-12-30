//! Taskbar pin checks run independently of release checks.
use super::*;

enum PinResult {
    Checked(bool),
    Repaired(Result<()>),
}
thread_local! {
    static PIN_JOB: RefCell<Option<std::thread::JoinHandle<PinResult>>> = const { RefCell::new(None) };
    static PIN_MISMATCH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn check_pin(repair: bool) {
    let started = PIN_JOB.with(|slot| {
        let mut job = slot.borrow_mut();
        if job.is_some() {
            return false;
        }
        *job = std::thread::Builder::new()
            .spawn(move || {
                if repair {
                    PinResult::Repaired(shell_integration::repair_taskbar_pin())
                } else {
                    PinResult::Checked(shell_integration::taskbar_pin_mismatch())
                }
            })
            .ok();
        job.is_some()
    });
    if repair && !started {
        message(
            "The taskbar check is busy or unavailable. Try again shortly.",
            MB_ICONWARNING,
        );
    }
}

pub(super) fn poll_pin() {
    let Some(job) = PIN_JOB.with(|slot| {
        let mut job = slot.borrow_mut();
        if job.as_ref().is_some_and(|thread| thread.is_finished()) {
            job.take()
        } else {
            None
        }
    }) else {
        return;
    };
    match job.join() {
        Ok(PinResult::Checked(mismatch)) => {
            if !PIN_MISMATCH.with(|state| state.replace(mismatch)) && mismatch {
                let mut data = notification(window(), ptr::null_mut());
                data.uFlags = NIF_INFO;
                data.dwInfoFlags = NIIF_WARNING;
                let title = wide("YouTube may appear twice on your taskbar");
                let detail = wide(
                    "The Router shortcut does not match your default YouTube app. Right-click the Router tray icon and choose Repair taskbar shortcut.",
                );
                data.szInfoTitle[..title.len()].copy_from_slice(&title);
                data.szInfo[..detail.len()].copy_from_slice(&detail);
                unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
            }
        }
        Ok(PinResult::Repaired(Ok(()))) => {
            PIN_MISMATCH.with(|state| state.set(false));
            message(
                "The matching Router shortcut is ready. If Explorer opened, pin the selected shortcut to your taskbar. If Windows still shows two icons, unpin the old Router shortcut and pin the matching one again.",
                MB_ICONINFORMATION,
            );
        }
        Ok(PinResult::Repaired(Err(error))) => notify_error(error),
        Err(_) => message(
            "The taskbar shortcut check could not finish. Choose Refresh browsers to try again.",
            MB_ICONWARNING,
        ),
    }
}

pub(super) fn mismatch() -> bool {
    PIN_MISMATCH.with(|state| state.get())
}
