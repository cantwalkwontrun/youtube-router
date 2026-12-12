use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BrowserKind {
    Firefox,
    Zen,
    Chrome,
    Edge,
    Brave,
    Opera,
}

impl BrowserKind {
    pub const ALL: [Self; 6] = [
        Self::Firefox,
        Self::Zen,
        Self::Chrome,
        Self::Edge,
        Self::Brave,
        Self::Opera,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Self::Firefox => "Firefox",
            Self::Zen => "Zen",
            Self::Chrome => "Chrome",
            Self::Edge => "Edge",
            Self::Brave => "Brave",
            Self::Opera => "Opera",
        }
    }
    pub fn gecko(self) -> bool {
        matches!(self, Self::Firefox | Self::Zen)
    }
    pub fn executables(self) -> &'static [&'static str] {
        match self {
            Self::Firefox => &["firefox.exe"],
            Self::Zen => &["zen.exe"],
            Self::Chrome => &["chrome.exe"],
            Self::Edge => &["msedge.exe"],
            Self::Brave => &["brave.exe"],
            Self::Opera => &["opera.exe", "launcher.exe"],
        }
    }
    pub fn products(self) -> &'static [&'static str] {
        match self {
            Self::Firefox => &["Firefox"],
            Self::Zen => &["Zen", "Zen Browser"],
            Self::Chrome => &["Google Chrome"],
            Self::Edge => &["Microsoft Edge"],
            Self::Brave => &["Brave", "Brave Browser"],
            Self::Opera => &[
                "Opera Internet Browser",
                "Opera Browser",
                "Opera GX Internet Browser",
            ],
        }
    }
    pub fn warning(self) -> &'static str {
        match self {
            Self::Firefox => {
                "Ordinary windows by default. Native routing and scoped Ctrl+T/Ctrl+N require a validated YouTube app in this profile and explicit native-mode selection. Hard refresh and other applications remain untouched."
            }
            Self::Zen => {
                "Ordinary or validated native-app launching. Automatic routing and shortcut interception remain disabled for Zen because synchronised tab ownership is not verified."
            }
            Self::Chrome | Self::Edge => {
                "Launch-only: opens an app-style YouTube window. No tab conversion or shortcut interception. Extensions remain those installed in this profile."
            }
            Self::Brave => {
                "Experimental app-style launch; browser-specific behaviour requires testing. No routing or input hooks."
            }
            Self::Opera => {
                "Discovery only: launching is disabled because its profile/app-mode behaviour is not verified."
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
    pub profile_directory: String,
    pub web_app_id: Option<String>,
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
        assert!(BrowserKind::Opera.warning().contains("disabled"));
    }
}
