//! Explicit, session-only waveform setup. Discovery never executes tools.
use crate::waveform::ScannerConfig;
use std::path::{Path, PathBuf};

fn find_tool(name: &str, packaged: &Path, path: &std::ffi::OsStr) -> Option<PathBuf> {
    std::iter::once(packaged.to_path_buf())
        .chain(std::env::split_paths(path))
        .filter(|directory| directory.is_absolute())
        .map(|directory| directory.join(name))
        .find(|candidate| {
            candidate.is_file()
                && crate::paths::normalise(&candidate.to_string_lossy()).is_ok()
                && crate::paths::no_redirected_ancestors(candidate).is_ok()
        })
}

pub fn discover_tools() -> std::result::Result<ScannerConfig, String> {
    let executable = std::env::current_exe().map_err(|_| "Cannot locate the Rust app.")?;
    let directory = executable
        .parent()
        .ok_or("Cannot locate the Rust app folder.")?;
    let packaged = directory.join("tools");
    let path = std::env::var_os("PATH").unwrap_or_default();
    let missing = "Audio scanning needs existing yt-dlp.exe and ffmpeg.exe. Place trusted copies in the app's tools folder, or on an absolute PATH directory, then retry. Nothing has been downloaded or enabled.";
    let tools = ScannerConfig {
        yt_dlp: find_tool("yt-dlp.exe", &packaged, &path).ok_or(missing)?,
        ffmpeg: find_tool("ffmpeg.exe", &packaged, &path).ok_or(missing)?,
        node: find_tool("node.exe", &packaged, &path),
    };
    tools.validate().map_err(|error| error.to_string())?;
    Ok(tools)
}

pub fn companion_path() -> std::result::Result<PathBuf, String> {
    let executable = std::env::current_exe().map_err(|_| "Cannot locate the Rust app.")?;
    let path = executable
        .parent()
        .ok_or("Cannot locate the Rust app folder.")?
        .join("assets")
        .join("waveform-companion.user.js");
    if !path.is_file() || crate::paths::no_redirected_ancestors(&path).is_err() {
        return Err("The waveform companion is missing or redirected. Rebuild the Rust distribution before importing it into Tampermonkey.".into());
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn discovery_does_not_search_relative_or_current_directories() {
        let absent = Path::new(r"Z:\missing-router-tools");
        assert!(
            find_tool(
                "router-impossible-test.exe",
                absent,
                std::ffi::OsStr::new(".;tools;")
            )
            .is_none()
        );
    }
}
