//! Keep free-form browser, profile and error strings out of logs by construction.
use crate::{
    Result, RouterError,
    paths::{self, KnownRoots},
};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::PathBuf,
};
use windows_sys::Win32::System::{
    SystemInformation::GetLocalTime,
    Time::{GetTimeZoneInformation, TIME_ZONE_ID_INVALID},
};

#[derive(Clone, Copy, Debug)]
pub(crate) enum Event {
    Started,
    Stopped,
    ProfileChanged,
    LaunchRequested,
    LaunchFailed,
    RoutingActive,
    RoutingUnavailable,
    RoutingRecovered,
    RoutingStalled,
}

fn timestamp() -> String {
    let mut time = Default::default();
    let mut zone = Default::default();
    // Both functions write to caller-owned, correctly sized output structures.
    let mode = unsafe { GetTimeZoneInformation(&mut zone) };
    unsafe { GetLocalTime(&mut time) };
    let offset = match mode {
        TIME_ZONE_ID_INVALID => String::from("local"),
        _ => {
            let bias = -zone.Bias
                - match mode {
                    2 => zone.DaylightBias,
                    1 => zone.StandardBias,
                    _ => 0,
                };
            format!(
                "{}{:02}:{:02}",
                if bias < 0 { '-' } else { '+' },
                bias.abs() / 60,
                bias.abs() % 60
            )
        }
    };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03} {offset}",
        time.wYear,
        time.wMonth,
        time.wDay,
        time.wHour,
        time.wMinute,
        time.wSecond,
        time.wMilliseconds
    )
}

fn write_event(roots: &KnownRoots, event: Event) -> Result<PathBuf> {
    let directory = roots.prototype_directory()?;
    let path = directory.join("router.log");
    paths::no_redirected_ancestors(&path)?;
    fs::create_dir_all(&directory).map_err(|_| RouterError::StorageUnavailable)?;
    paths::no_redirected_ancestors(&path)?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|_| RouterError::StorageUnavailable)?;
    writeln!(
        file,
        "[{}] privacy-v1 {} {event:?}",
        timestamp(),
        env!("CARGO_PKG_VERSION")
    )
    .map_err(|_| RouterError::StorageUnavailable)?;
    Ok(path)
}

pub(crate) fn record(event: Event) {
    // Log availability must never interrupt restoration or shutdown.
    let _ = KnownRoots::system().and_then(|roots| write_event(&roots, event));
}

pub(crate) fn log_path() -> Result<PathBuf> {
    let path = KnownRoots::system()?
        .prototype_directory()?
        .join("router.log");
    paths::no_redirected_ancestors(&path)?;
    if !path.is_file() {
        return Err(RouterError::StorageUnavailable);
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn log_includes_only_typed_events_and_timestamps() {
        let dir = crate::test_support::FixtureDirectory::new();
        let roots = KnownRoots(vec![("%LOCALAPPDATA%", dir.0.clone())]);
        let path = write_event(&roots, Event::RoutingActive).unwrap();
        write_event(&roots, Event::Stopped).unwrap();
        let log = fs::read_to_string(&path).unwrap();
        assert_eq!(log.lines().count(), 2);
        assert!(log.contains("privacy-v1") && log.contains("RoutingActive"));
        assert!(!log.contains('\\') && !log.contains("://"));
        fs::remove_file(path).unwrap();
        fs::remove_dir(roots.prototype_directory().unwrap()).unwrap();
    }
}
