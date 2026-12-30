//! UI-thread ownership of update checks, offers and installer handoff.
use super::*;

enum UpdateJob {
    Checking(
        std::thread::JoinHandle<Option<Option<updates::Release>>>,
        bool,
    ),
    Opening,
    Offer(
        updates::Release,
        Box<onboarding_host::update_dialog::Dialog>,
    ),
    Installing(std::process::Child, String),
}
thread_local! {
    static JOB: RefCell<Option<UpdateJob>>=const{ RefCell::new(None) };
    static NEXT_CHECK: std::cell::Cell<Option<std::time::Instant>>=const{std::cell::Cell::new(None)};
}
pub(super) fn check_updates(manual: bool) {
    let busy = JOB.with(|slot| {
        let mut job = slot.borrow_mut();
        match job.as_mut() {
            Some(UpdateJob::Checking(_, requested)) => {
                *requested |= manual;
                true
            }
            Some(_) => true,
            None => {
                *job = std::thread::Builder::new()
                    .spawn(updates::check)
                    .ok()
                    .map(|thread| UpdateJob::Checking(thread, manual));
                job.is_none()
            }
        }
    });
    if busy && manual {
        message(
            "An update is already in progress or could not be started.",
            MB_ICONINFORMATION,
        );
    }
}
pub(super) fn poll_updates() {
    let job = JOB.with(|slot| slot.take());
    match job {
        None => {
            let now = std::time::Instant::now();
            if NEXT_CHECK.with(|at| at.get().is_some_and(|t| now < t)) {
                return;
            }
            NEXT_CHECK.with(|at| at.set(Some(now + std::time::Duration::from_secs(900))));
            if updates::last_check().is_some_and(updates::due) && updates::save(true).is_some() {
                check_updates(false);
            }
        }
        Some(UpdateJob::Opening) => {
            JOB.with(|slot| slot.replace(Some(UpdateJob::Opening)));
        }
        Some(UpdateJob::Offer(release, dialog)) => {
            let Some(install) = dialog.decision() else {
                JOB.with(|slot| slot.replace(Some(UpdateJob::Offer(release, dialog))));
                return;
            };
            drop(dialog);
            if install {
                if let Ok(session) = native::random_identifier()
                    && let Some(child) = updates::install(&release, &session)
                {
                    JOB.with(|slot| slot.replace(Some(UpdateJob::Installing(child, session))));
                } else {
                    message("Unable to start the updater.", MB_ICONWARNING);
                }
            }
        }
        Some(UpdateJob::Installing(mut child, session)) => {
            match child.try_wait() {
                Ok(None) => {
                    JOB.with(|slot| slot.replace(Some(UpdateJob::Installing(child, session))))
                }
                _ => {
                    message(
                        "Update failed. Check your connection and folder permissions. The Router is still running.",
                        MB_ICONWARNING,
                    );
                    None
                }
            };
        }
        Some(UpdateJob::Checking(thread, manual)) => {
            if !thread.is_finished() {
                JOB.with(|slot| slot.replace(Some(UpdateJob::Checking(thread, manual))));
                return;
            }
            let result = thread.join().ok().flatten();
            if !manual && updates::last_check().is_none() {
                return;
            }
            match result {
                Some(Some(release)) if manual => {
                    JOB.with(|slot| slot.replace(Some(UpdateJob::Opening)));
                    let Some(_guard) = WizardActivity::begin() else {
                        JOB.with(|slot| slot.take());
                        return;
                    };
                    match onboarding_host::update_dialog::Dialog::new(
                        window(),
                        &release.tag,
                        &release.notes,
                    ) {
                        Ok(dialog) => {
                            JOB.with(|slot| {
                                slot.replace(Some(UpdateJob::Offer(release, Box::new(dialog))))
                            });
                        }
                        Err(_) => {
                            JOB.with(|slot| slot.take());
                            message(
                                "Could not display the update. Check Microsoft Edge WebView2 Runtime or download the release from GitHub.",
                                MB_ICONWARNING,
                            );
                        }
                    }
                }
                Some(Some(release)) => {
                    let mut data = notification(window(), ptr::null_mut());
                    data.uFlags = NIF_INFO;
                    data.dwInfoFlags = NIIF_INFO;
                    let title = wide(format!("YouTube Router {} available", release.tag));
                    data.szInfoTitle[..title.len()].copy_from_slice(&title);
                    let text = format!("Choose Check for updates to install.\n{}", release.notes);
                    for (out, c) in data.szInfo.iter_mut().take(254).zip(text.encode_utf16()) {
                        *out = c;
                    }
                    unsafe {
                        Shell_NotifyIconW(NIM_MODIFY, &data);
                    }
                }
                Some(None) if manual => message(
                    concat!(
                        "YouTube Router v",
                        env!("CARGO_PKG_VERSION"),
                        " is up to date."
                    ),
                    MB_ICONINFORMATION,
                ),
                None if manual => message(
                    "Could not check GitHub for a compatible release. Please retry later.",
                    MB_ICONWARNING,
                ),
                _ => {}
            }
        }
    }
}

pub(super) fn installation_session() -> Option<String> {
    JOB.with(|slot| match slot.try_borrow().ok()?.as_ref() {
        Some(UpdateJob::Installing(_, id)) if id.len() == 32 => Some(id.clone()),
        _ => None,
    })
}

pub(super) fn shutdown() {
    // Drop the dialog outside the borrow: destruction can re-enter the message loop.
    drop(JOB.with(|slot| slot.take()));
}
