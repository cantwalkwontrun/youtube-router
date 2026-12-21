#![windows_subsystem = "windows"]
use router_core::{
    activation, discovery, launch, paths::KnownRoots, shell_integration, startup::Intent, store,
    tray,
};
use std::{ffi::OsString, process::ExitCode};

fn validate_browser() -> router_core::Result<()> {
    let roots = KnownRoots::system()?;
    let saved = store::load(&roots)?.ok_or(router_core::RouterError::InvalidSelection)?;
    launch::validate_selection(&saved, &discovery::discover(&roots), &roots)?;
    Ok(())
}

fn main() -> ExitCode {
    std::panic::set_hook(Box::new(|_| {}));
    let args: Vec<OsString> = std::env::args_os().skip(1).take(3).collect();
    let result = match args.as_slice() {
        [arg] if arg == "--health" => {
            return ExitCode::from(if activation::request_control(false) {
                0
            } else {
                3
            });
        }
        [arg] if arg == "--stop-for-update" || arg == "--restore-update" => {
            return ExitCode::from(
                if activation::request_update_control(arg == "--restore-update") {
                    0
                } else {
                    2
                },
            );
        }
        [arg] if arg == "--stop" => {
            return ExitCode::from(
                if activation::request_control(true)
                    || router_core::native::PrototypeMutex::acquire().is_ok()
                {
                    0
                } else {
                    2
                },
            );
        }
        [arg] if arg == "--open" => {
            return ExitCode::from(if activation::request_existing() { 0 } else { 2 });
        }
        [arg] if arg == "--validate-browser" => validate_browser(),
        [arg] if arg == "--ui-self-test" => tray::check_hidden_ui(),
        [arg] if arg == "--install-startup" || arg == "--remove-startup" => {
            shell_integration::set_startup(arg == "--install-startup")
        }
        _ => {
            let Ok(intent) = Intent::parse(args) else {
                return ExitCode::from(64);
            };
            let silent = matches!(intent, Intent::Background | Intent::Route);
            let result = tray::run_with_intent(intent);
            if !silent && let Err(error) = result {
                tray::notify_error(error)
            }
            result
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}
