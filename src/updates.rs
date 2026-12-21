//! Only the public stable release is queried. Never execute URLs or commands from release notes.
use crate::paths::{KnownRoots, no_redirected_ancestors};
use std::{
    fs,
    os::windows::process::CommandExt,
    path::PathBuf,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::System::{
    SystemInformation::GetSystemDirectoryW, Threading::CREATE_NO_WINDOW,
};

#[derive(Debug)]
pub(super) struct Release {
    pub tag: String,
    pub notes: String,
    digest: String,
}

fn version(s: &str) -> Option<[u32; 3]> {
    let mut parts = s.split('.');
    let mut v = [0; 3];
    for part in &mut v {
        let n = parts.next()?;
        *part = n.parse().ok()?;
        if n != part.to_string() {
            return None;
        }
    }
    parts.next().is_none().then_some(v)
}

fn parse(bytes: &[u8], current: &str) -> Option<Option<Release>> {
    let data: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    if data["draft"].as_bool()? || data["prerelease"].as_bool()? {
        return None;
    }
    let tag = data["tag_name"].as_str()?;
    if version(tag.strip_prefix('v')?)? <= version(current)? {
        return Some(None);
    }
    let name = format!("YouTube-Router-{tag}-win-x64.zip");
    let asset = data["assets"]
        .as_array()?
        .iter()
        .find(|a| a["name"] == name)?;
    let hash = asset["digest"].as_str()?.strip_prefix("sha256:")?;
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let notes = data["body"]
        .as_str()
        .unwrap_or("")
        .split("### Install")
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .take(600)
        .collect::<String>();
    Some(Some(Release {
        tag: tag.into(),
        notes: notes.trim().into(),
        digest: hash.into(),
    }))
}

fn system_tool(name: &str) -> Option<Command> {
    let mut buf = [0; 512];
    let len = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if len == 0 || len >= buf.len() {
        return None;
    }
    let mut cmd = Command::new(PathBuf::from(String::from_utf16(&buf[..len]).ok()?).join(name));
    cmd.creation_flags(CREATE_NO_WINDOW);
    Some(cmd)
}

pub(super) fn check() -> Option<Option<Release>> {
    let result = system_tool("curl.exe")?
        .args([
            "-q",
            "-fsS",
            "--max-time",
            "20",
            "--max-filesize",
            "1048576",
            "https://api.github.com/repos/cantwalkwontrun/youtube-router/releases/latest",
        ])
        .output()
        .ok()?;
    if !result.status.success() {
        return None;
    }
    parse(&result.stdout, env!("CARGO_PKG_VERSION"))
}

fn updater_shell() -> Option<Command> {
    let mut shell = system_tool(r"WindowsPowerShell\v1.0\powershell.exe")?;
    // Let Windows PowerShell discover its own modules even when launched from pwsh.
    shell
        .env_remove("PSModulePath")
        .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"]);
    Some(shell)
}

pub(super) fn install(release: &Release, session: &str) -> Option<std::process::Child> {
    let path = std::env::current_exe().ok()?;
    no_redirected_ancestors(&path).ok()?;
    updater_shell()?
        .current_dir(path.parent()?)
        .env("YTR_SESSION", session)
        .env("YTR_TAG", &release.tag)
        .env("YTR_DIGEST", &release.digest)
        .env("YTR_PID", std::process::id().to_string())
        .arg(include_str!("../scripts/Update.ps1"))
        .spawn()
        .ok()
}

fn preference() -> Option<PathBuf> {
    let path = KnownRoots::system()
        .ok()?
        .prototype_directory()
        .ok()?
        .join("update-checks");
    no_redirected_ancestors(&path).ok()?;
    Some(path)
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
pub(super) fn last_check() -> Option<u64> {
    match fs::read_to_string(preference()?) {
        Ok(v) => v.parse().ok(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(0),
        _ => None,
    }
}
pub(super) fn due(last: u64) -> bool {
    now().checked_sub(last).is_none_or(|age| age >= 86400)
}
pub(super) fn save(enabled: bool) -> Option<()> {
    let path = preference()?;
    fs::create_dir_all(path.parent()?).ok()?;
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = fs::File::create_new(&temp).ok()?;
    use std::io::Write;
    let value = if enabled {
        now().to_string()
    } else {
        "off".into()
    };
    let written = file.write_all(value.as_bytes());
    drop(file);
    if written.is_err() || crate::native::atomic_replace(&temp, &path).is_err() {
        let _ = fs::remove_file(temp);
        return None;
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updater_discovers_windows_checksum_module() {
        let mut shell = updater_shell().unwrap();
        assert!(
            shell
                .get_envs()
                .any(|(key, value)| key == "PSModulePath" && value.is_none())
        );
        let output = shell
            .arg("$ErrorActionPreference = 'Stop'; (Get-FileHash -LiteralPath 'Cargo.toml' -Algorithm SHA256).Hash")
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output.stderr);
        assert_eq!(String::from_utf8(output.stdout).unwrap().trim().len(), 64);
    }
    #[test]
    fn stable_upgrade_only() {
        let mut data = serde_json::json!({"draft":false,"prerelease":false,"tag_name":"v0.10.0","assets":[{"name":"YouTube-Router-v0.10.0-win-x64.zip","digest":format!("sha256:{}","a".repeat(64))}]});
        let read = |d: &serde_json::Value, v: &str| parse(d.to_string().as_bytes(), v);
        assert!(read(&data, "0.9.9").unwrap().is_some());
        assert!(read(&data, "0.10.0").unwrap().is_none());
        assert!(read(&data, "1.0.0").unwrap().is_none());
        data["assets"][0]["digest"] = "sha256:123".into();
        assert!(read(&data, "0.9.9").is_none());
        for bad in [
            "1.2.3-beta",
            "1.2.3/..",
            "1.2",
            "1.2.03",
            "1.2.3.4",
            "1.2.+3",
        ] {
            assert!(version(bad).is_none())
        }
        assert!(due(0));
        assert!(!due(now()));
    }
    #[test]
    #[ignore = "live GitHub API"]
    fn public_feed() {
        check().expect("GitHub release metadata");
    }
}
