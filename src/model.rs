use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BrowserKind {
    Firefox,
    Zen,
    Chrome,
    Edge,
    Brave,
    Vivaldi,
    Opera,
    #[serde(rename = "Opera GX")]
    OperaGx,
}

impl BrowserKind {
    pub const ALL: [Self; 8] = [
        Self::Firefox,
        Self::Zen,
        Self::Chrome,
        Self::Edge,
        Self::Brave,
        Self::Vivaldi,
        Self::Opera,
        Self::OperaGx,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Self::Firefox => "Firefox",
            Self::Zen => "Zen",
            Self::Chrome => "Chrome",
            Self::Edge => "Edge",
            Self::Brave => "Brave",
            Self::Vivaldi => "Vivaldi",
            Self::Opera => "Opera",
            Self::OperaGx => "Opera GX",
        }
    }
    pub fn gecko(self) -> bool {
        matches!(self, Self::Firefox | Self::Zen)
    }
    pub fn opera(self) -> bool {
        matches!(self, Self::Opera | Self::OperaGx)
    }
    pub fn experimental(self) -> bool {
        matches!(self, Self::Brave | Self::Vivaldi) || self.opera()
    }
    pub fn app_window(self) -> bool {
        !self.gecko() && !self.opera()
    }
    pub fn executables(self) -> &'static [&'static str] {
        match self {
            Self::Firefox => &["firefox.exe"],
            Self::Zen => &["zen.exe"],
            Self::Chrome => &["chrome.exe"],
            Self::Edge => &["msedge.exe"],
            Self::Brave => &["brave.exe"],
            Self::Vivaldi => &["vivaldi.exe"],
            Self::Opera | Self::OperaGx => &["opera.exe", "launcher.exe"],
        }
    }
    pub fn products(self) -> &'static [&'static str] {
        match self {
            Self::Firefox => &["Firefox"],
            Self::Zen => &["Zen", "Zen Browser"],
            Self::Chrome => &["Google Chrome"],
            Self::Edge => &["Microsoft Edge"],
            Self::Brave => &["Brave", "Brave Browser"],
            Self::Vivaldi => &["Vivaldi", "Vivaldi Browser"],
            Self::Opera => &["Opera Internet Browser", "Opera Browser"],
            Self::OperaGx => &["Opera GX Internet Browser", "Opera GX Browser"],
        }
    }
    pub fn warning(self) -> &'static str {
        match self {
            Self::Firefox => {
                "Ordinary windows by default. Native routing and scoped Ctrl+T/Ctrl+N require a validated YouTube app in this profile and explicit native-mode selection. Hard refresh and other applications remain untouched."
            }
            Self::Zen => {
                "Zen routing (WIP) needs a new routing profile and a validated YouTube app. Use Add tab to taskbar on the YouTube homepage, then refresh. Other profiles launch only."
            }
            Self::Chrome | Self::Edge => {
                "Launch-only: opens an app-style YouTube window. No tab conversion or shortcut interception. Extensions remain those installed in this profile."
            }
            Self::Brave | Self::Vivaldi => {
                "WIP: app window and extensions need testing. No automatic tab routing or keyboard shortcuts."
            }
            Self::Opera | Self::OperaGx => {
                "WIP: regular window with a Router-created profile only. No automatic tab routing. Profile isolation and extensions need testing."
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct BrowserProfile {
    pub name: String,
    pub directory: PathBuf,
    pub user_data: PathBuf,
    pub chromium_name: Option<String>,
}

#[derive(Debug, Clone)]
pub struct BrowserInstallation {
    pub kind: BrowserKind,
    pub executable: PathBuf,
    pub profiles: Vec<BrowserProfile>,
}

// Same selection schema as the .NET router, but a separate storage location.
// Unknown/duplicate fields and integer browser enums are rejected by serde.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BrowserSelection {
    pub schema_version: u32,
    pub browser_kind: BrowserKind,
    pub executable_path: String,
    #[serde(deserialize_with = "read_profile_directory")]
    pub profile_directory: String,
    pub web_app_id: Option<String>,
}

// Old backups and saved setup steps can still contain the pre-rename path.
fn read_profile_directory<'de, D: serde::Deserializer<'de>>(reader: D) -> Result<String, D::Error> {
    let mut value = String::deserialize(reader)?;
    const OLD: &str = r"%LOCALAPPDATA%\YouTubeWindowRouterRustPrototype\BrowserProfiles\";
    if value
        .get(..OLD.len())
        .is_some_and(|prefix| prefix.replace('/', "\\").eq_ignore_ascii_case(OLD))
    {
        value.replace_range(
            ..OLD.len(),
            r"%LOCALAPPDATA%\YouTube Router\BrowserProfiles\",
        );
    }
    Ok(value)
}

#[test]
fn only_managed_profile_paths_move() {
    for (folder, expected) in [
        ("YouTubeWindowRouterRustPrototype", "YouTube Router"),
        (
            "YouTubeWindowRouterRustPrototype2",
            "YouTubeWindowRouterRustPrototype2",
        ),
    ] {
        let path = format!(r"%LOCALAPPDATA%\{folder}\BrowserProfiles\Zen\example");
        let reader = serde::de::value::StringDeserializer::<serde::de::value::Error>::new(path);
        assert_eq!(
            read_profile_directory(reader).unwrap(),
            format!(r"%LOCALAPPDATA%\{expected}\BrowserProfiles\Zen\example")
        );
    }
}

pub fn safe_label(value: &str, fallback: &str) -> String {
    let filtered: String = value
        .chars()
        .filter(|c| !c.is_control())
        .take(100)
        .collect();
    if filtered.trim().is_empty() {
        fallback.into()
    } else {
        filtered.trim().into()
    }
}

pub fn chromium_profile_name(value: &str) -> bool {
    value == "Default"
        || value
            .strip_prefix("Profile ")
            .is_some_and(|n| (1..=4).contains(&n.len()) && n.bytes().all(|c| c.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn profile_names_are_not_arguments_or_paths() {
        for good in ["Default", "Profile 1", "Profile 2345"] {
            assert!(chromium_profile_name(good));
        }
        for bad in [
            "Profile ",
            "Profile 12345",
            "..",
            "--app=x",
            "Profile ../",
            "Default\\Other",
            "Profile ١",
        ] {
            assert!(!chromium_profile_name(bad));
        }
    }
    #[test]
    fn labels_are_bounded_and_control_free() {
        assert_eq!(safe_label("\nHello\r", "Default"), "Hello");
        assert_eq!(safe_label("\0\n", "Default"), "Default");
        assert_eq!(safe_label(&"x".repeat(400), "Default").len(), 100);
    }
    #[test]
    fn capabilities_do_not_claim_native_routing() {
        for kind in BrowserKind::ALL {
            assert!(!kind.warning().is_empty());
        }
        assert!(BrowserKind::Firefox.warning().contains("validated"));
        for kind in BrowserKind::ALL {
            assert_eq!(kind.experimental(), kind.warning().starts_with("WIP"));
            assert_eq!(serde_json::to_value(kind).unwrap(), kind.name());
        }
    }
}
