use crate::{
    Result, RouterError,
    model::*,
    native,
    paths::{self, KnownRoots},
};
use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

const MAX_PROFILES: usize = 64;
pub fn read_bounded(path: &Path, maximum: usize) -> Result<Vec<u8>> {
    paths::no_redirected_ancestors(path)?;
    let file = File::open(path).map_err(|_| RouterError::StorageUnavailable)?;
    if file
        .metadata()
        .map_err(|_| RouterError::StorageUnavailable)?
        .len()
        > maximum as u64
    {
        return Err(RouterError::MetadataInvalid);
    }
    let mut bytes = Vec::new();
    file.take(maximum as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| RouterError::StorageUnavailable)?;
    if bytes.len() > maximum {
        Err(RouterError::MetadataInvalid)
    } else {
        Ok(bytes)
    }
}

// Value's default map visitor accepts repeated JSON keys. Reject them at every
// depth so a conflicting profile-cache entry cannot select a different path.
struct StrictValue(Value);
impl<'de> Deserialize<'de> for StrictValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct StrictVisitor;
        impl<'de> Visitor<'de> for StrictVisitor {
            type Value = StrictValue;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("unambiguous JSON")
            }
            fn visit_bool<E: de::Error>(self, value: bool) -> std::result::Result<Self::Value, E> {
                Ok(StrictValue(Value::Bool(value)))
            }
            fn visit_i64<E: de::Error>(self, value: i64) -> std::result::Result<Self::Value, E> {
                Ok(StrictValue(value.into()))
            }
            fn visit_u64<E: de::Error>(self, value: u64) -> std::result::Result<Self::Value, E> {
                Ok(StrictValue(value.into()))
            }
            fn visit_f64<E: de::Error>(self, value: f64) -> std::result::Result<Self::Value, E> {
                serde_json::Number::from_f64(value)
                    .map(|n| StrictValue(Value::Number(n)))
                    .ok_or_else(|| E::custom("invalid number"))
            }
            fn visit_str<E: de::Error>(self, value: &str) -> std::result::Result<Self::Value, E> {
                Ok(StrictValue(value.into()))
            }
            fn visit_string<E: de::Error>(
                self,
                value: String,
            ) -> std::result::Result<Self::Value, E> {
                Ok(StrictValue(value.into()))
            }
            fn visit_unit<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(StrictValue(Value::Null))
            }
            fn visit_none<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(StrictValue(Value::Null))
            }
            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut sequence: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut result = Vec::new();
                while let Some(StrictValue(value)) = sequence.next_element()? {
                    result.push(value);
                }
                Ok(StrictValue(Value::Array(result)))
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut result = Map::new();
                while let Some((key, StrictValue(value))) =
                    map.next_entry::<String, StrictValue>()?
                {
                    if result.insert(key, value).is_some() {
                        return Err(de::Error::custom("duplicate field"));
                    }
                }
                Ok(StrictValue(Value::Object(result)))
            }
        }
        deserializer.deserialize_any(StrictVisitor)
    }
}
pub fn strict_json(bytes: &[u8]) -> Result<Value> {
    serde_json::from_slice::<StrictValue>(bytes)
        .map(|v| v.0)
        .map_err(|_| RouterError::MetadataInvalid)
}

pub fn identity_matches(kind: BrowserKind, path: &Path, identity: &(String, String)) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    kind.executables()
        .iter()
        .any(|expected| name.eq_ignore_ascii_case(expected))
        && kind
            .products()
            .iter()
            .any(|expected| identity.0.eq_ignore_ascii_case(expected))
        && kind
            .executables()
            .iter()
            .any(|expected| identity.1.eq_ignore_ascii_case(expected))
}

fn known_executables(kind: BrowserKind, roots: &KnownRoots) -> Vec<PathBuf> {
    let names: &[&str] = match kind {
        BrowserKind::Firefox => &[r"Mozilla Firefox\firefox.exe"],
        BrowserKind::Zen => &[r"Zen Browser\zen.exe"],
        BrowserKind::Chrome => &[r"Google\Chrome\Application\chrome.exe"],
        BrowserKind::Edge => &[r"Microsoft\Edge\Application\msedge.exe"],
        BrowserKind::Brave => &[r"BraveSoftware\Brave-Browser\Application\brave.exe"],
        BrowserKind::Vivaldi => &[r"Vivaldi\Application\vivaldi.exe"],
        BrowserKind::Opera => &[
            r"Programs\Opera\opera.exe",
            r"Opera\opera.exe",
            r"Programs\Opera\launcher.exe",
            r"Opera\launcher.exe",
        ],
        BrowserKind::OperaGx => &[
            r"Programs\Opera GX\opera.exe",
            r"Opera GX\opera.exe",
            r"Programs\Opera GX\launcher.exe",
            r"Opera GX\launcher.exe",
        ],
    };
    ["%ProgramFiles%", "%ProgramFiles(x86)%", "%LOCALAPPDATA%"]
        .iter()
        .filter_map(|token| roots.root(token).ok())
        .flat_map(|root| names.iter().map(move |name| root.join(name)))
        .collect()
}

fn profile_root(kind: BrowserKind, roots: &KnownRoots) -> Result<PathBuf> {
    let (token, relative) = match kind {
        BrowserKind::Firefox => ("%APPDATA%", r"Mozilla\Firefox"),
        BrowserKind::Zen => ("%APPDATA%", "zen"),
        BrowserKind::Chrome => ("%LOCALAPPDATA%", r"Google\Chrome\User Data"),
        BrowserKind::Edge => ("%LOCALAPPDATA%", r"Microsoft\Edge\User Data"),
        BrowserKind::Brave => ("%LOCALAPPDATA%", r"BraveSoftware\Brave-Browser\User Data"),
        BrowserKind::Vivaldi => ("%LOCALAPPDATA%", r"Vivaldi\User Data"),
        BrowserKind::Opera | BrowserKind::OperaGx => return Err(RouterError::UnsupportedBrowser),
    };
    Ok(roots.root(token)?.join(relative))
}

pub fn parse_gecko_ini(text: &str, root: &Path) -> Vec<BrowserProfile> {
    let mut result = Vec::new();
    let mut values = HashMap::new();
    let mut active = false;
    let mut sections = 0;
    let mut ambiguous = false;
    let flush = |values: &HashMap<String, String>,
                 ambiguous: bool,
                 result: &mut Vec<BrowserProfile>| {
        if ambiguous || result.len() >= MAX_PROFILES {
            return;
        }
        let (Some(path), Some(relative)) = (values.get("Path"), values.get("IsRelative")) else {
            return;
        };
        let directory = match relative.as_str() {
            "1" if !path.starts_with(['\\', '/']) && !path.contains(':') => {
                paths::normalise(&root.join(path).to_string_lossy())
            }
            "0" => paths::normalise(path),
            _ => return,
        };
        let Ok(directory) = directory else {
            return;
        };
        if relative == "1" && !paths::within(&directory, root) {
            return;
        }
        if result
            .iter()
            .any(|profile| paths::equal(&profile.directory, &directory))
        {
            return;
        }
        result.push(BrowserProfile {
            name: safe_label(
                values.get("Name").map(String::as_str).unwrap_or(""),
                "Browser profile",
            ),
            user_data: directory.clone(),
            directory,
            chromium_name: None,
        });
    };
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with('[') && line.ends_with(']') {
            if active {
                flush(&values, ambiguous, &mut result);
            }
            sections += 1;
            if sections > MAX_PROFILES * 2 {
                break;
            }
            values.clear();
            ambiguous = false;
            active = line[1..line.len() - 1].starts_with("Profile");
        } else if active
            && !line.starts_with([';', '#'])
            && let Some((key, value)) = line.split_once('=')
        {
            ambiguous |= values
                .insert(key.trim().into(), value.trim().into())
                .is_some();
        }
    }
    if active {
        flush(&values, ambiguous, &mut result);
    }
    result
}

fn usable_profile(profile: &BrowserProfile, roots: &KnownRoots) -> bool {
    profile.directory.is_dir()
        && roots.encode(&profile.directory).is_ok()
        && paths::no_redirected_ancestors(&profile.directory).is_ok()
}

fn gecko_profiles(root: &Path, roots: &KnownRoots) -> Vec<BrowserProfile> {
    let mut profiles = read_bounded(&root.join("profiles.ini"), 256 * 1024)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .map(|text| parse_gecko_ini(&text, root))
        .unwrap_or_default();
    // Native taskbar app profiles can be omitted from profiles.ini. Recognise
    // only direct, existing children with a taskbar registry. Native mode
    // additionally requires a verified registration and matching shortcut.
    if let Ok(children) = std::fs::read_dir(root.join("Profiles")) {
        for entry in children.flatten().take(MAX_PROFILES) {
            let directory = entry.path();
            if directory.join("taskbartabs/taskbartabs.json").is_file()
                && !profiles
                    .iter()
                    .any(|p| paths::equal(&p.directory, &directory))
            {
                profiles.push(BrowserProfile {
                    name: "YouTube app profile".into(),
                    user_data: directory.clone(),
                    directory,
                    chromium_name: None,
                });
            }
        }
    }
    profiles.retain(|profile| usable_profile(profile, roots));
    profiles.truncate(MAX_PROFILES);
    profiles
}

fn chromium_profiles(root: &Path, roots: &KnownRoots) -> Vec<BrowserProfile> {
    let mut names: HashMap<String, String> = HashMap::new();
    if let Ok(bytes) = read_bounded(&root.join("Local State"), 2 * 1024 * 1024)
        && let Ok(value) = strict_json(&bytes)
        && let Some(cache) = value
            .pointer("/profile/info_cache")
            .and_then(Value::as_object)
    {
        for (key, value) in cache.iter().take(MAX_PROFILES) {
            if chromium_profile_name(key) {
                names.insert(
                    key.clone(),
                    safe_label(
                        value.get("name").and_then(Value::as_str).unwrap_or(key),
                        key,
                    ),
                );
            }
        }
    }
    names.entry("Default".into()).or_insert("Default".into());
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten().take(MAX_PROFILES * 4) {
            if let Some(name) = entry
                .file_name()
                .to_str()
                .filter(|name| chromium_profile_name(name))
            {
                names.entry(name.into()).or_insert(name.into());
            }
        }
    }
    let mut profiles: Vec<_> = names
        .into_iter()
        .map(|(name, label)| BrowserProfile {
            directory: root.join(&name),
            name: label,
            user_data: root.into(),
            chromium_name: Some(name),
        })
        .filter(|profile| usable_profile(profile, roots))
        .collect();
    profiles.sort_by(|a, b| a.chromium_name.cmp(&b.chromium_name));
    profiles.truncate(MAX_PROFILES);
    profiles
}

pub fn discover(roots: &KnownRoots) -> Vec<BrowserInstallation> {
    let mut catalog = Vec::new();
    let mut seen = HashSet::new();
    for kind in BrowserKind::ALL {
        let candidates = kind
            .executables()
            .iter()
            .flat_map(|name| native::registry_executables(name))
            .filter_map(|path| paths::normalise(&path).ok())
            .chain(known_executables(kind, roots));
        for executable in candidates.take(64) {
            let key = executable.to_string_lossy().to_ascii_lowercase();
            if !executable.is_file()
                || roots.encode(&executable).is_err()
                || paths::no_redirected_ancestors(&executable).is_err()
                || seen.contains(&key)
            {
                continue;
            }
            let Some(identity) = native::executable_identity(&executable) else {
                continue;
            };
            if !identity_matches(kind, &executable, &identity) {
                continue;
            }
            // Opera's personal and GX side profiles aren't Chromium profile
            // directories. Only offer explicitly marked Router profiles there.
            let mut profiles = match profile_root(kind, roots) {
                Ok(root) if kind.gecko() => gecko_profiles(&root, roots),
                Ok(root) => chromium_profiles(&root, roots),
                Err(_) if kind.opera() => Vec::new(),
                Err(_) => continue,
            };
            // Owned profiles do not modify the browser's standard profile registry.
            let owned = crate::owned_profiles::discover(kind, roots);
            profiles.retain(|p| {
                !owned
                    .iter()
                    .any(|o| paths::equal(&o.directory, &p.directory))
            });
            profiles.extend(owned);
            seen.insert(key);
            catalog.push(BrowserInstallation {
                kind,
                executable,
                profiles,
            });
        }
    }
    catalog
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn json_rejects_duplicate_properties_at_all_depths() {
        for invalid in [
            r#"{"a":1,"a":2}"#,
            r#"{"cache":{"x":0,"x":1}}"#,
            r#"[{"k":0,"k":null}]"#,
        ] {
            assert!(strict_json(invalid.as_bytes()).is_err());
        }
        assert!(strict_json(br#"{"good":[null,true,1,-2,1.5,"text"]}"#).is_ok());
    }
    #[test]
    fn ini_paths_cannot_escape_or_select_ambiguous_sections() {
        let root = Path::new(r"C:\Users\Example\AppData\Roaming\Mozilla\Firefox");
        let ini = "[Profile0]\nName=Personal\nIsRelative=1\nPath=Profiles/good\n[Profile1]\nIsRelative=1\nPath=../outside\n[Profile2]\nIsRelative=1\nPath=Profiles/a\nPath=Profiles/b\n";
        let profiles = parse_gecko_ini(ini, root);
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].name, "Personal");
        assert!(paths::within(&profiles[0].directory, root));
    }
    #[test]
    fn ini_needs_explicit_relative_mode_and_deduplicates() {
        let root = Path::new(r"C:\Browser");
        let ini = "[Profile0]\nIsRelative=1\nPath=Profiles/a\n[Profile1]\nIsRelative=1\nPath=Profiles/a\n[Profile2]\nPath=Profiles/missing\n";
        assert_eq!(parse_gecko_ini(ini, root).len(), 1);
    }
    #[test]
    fn opera_editions_use_distinct_metadata_and_never_scan_personal_profiles() {
        let roots = KnownRoots(vec![
            ("%LOCALAPPDATA%", PathBuf::from(r"C:\Local")),
            ("%APPDATA%", PathBuf::from(r"C:\Roaming")),
        ]);
        let regular = ("Opera Internet Browser".into(), "opera.exe".into());
        let gx = ("Opera GX Internet Browser".into(), "opera.exe".into());
        let path = Path::new(r"C:\Local\Programs\Opera GX\opera.exe");
        assert!(identity_matches(BrowserKind::OperaGx, path, &gx));
        assert!(!identity_matches(BrowserKind::Opera, path, &gx));
        assert!(!identity_matches(BrowserKind::OperaGx, path, &regular));
        assert!(identity_matches(
            BrowserKind::Opera,
            Path::new(r"C:\Local\Programs\Opera\opera.exe"),
            &regular
        ));
        assert!(known_executables(BrowserKind::OperaGx, &roots).contains(&path.to_path_buf()));
        for kind in [BrowserKind::Opera, BrowserKind::OperaGx] {
            assert!(profile_root(kind, &roots).is_err());
        }
        assert_eq!(
            profile_root(BrowserKind::Vivaldi, &roots).unwrap(),
            PathBuf::from(r"C:\Local\Vivaldi\User Data")
        );
        assert!(identity_matches(
            BrowserKind::Vivaldi,
            Path::new(r"C:\Local\Vivaldi\Application\vivaldi.exe"),
            &("Vivaldi".into(), "vivaldi.exe".into())
        ));
    }

    #[test]
    fn executable_name_alone_is_not_browser_identity() {
        assert!(identity_matches(
            BrowserKind::Firefox,
            Path::new(r"C:\Browser\firefox.exe"),
            &("Firefox".into(), "firefox.exe".into())
        ));
        assert!(!identity_matches(
            BrowserKind::Firefox,
            Path::new(r"C:\Browser\firefox.exe"),
            &("Unknown".into(), "firefox.exe".into())
        ));
        assert!(!identity_matches(
            BrowserKind::Firefox,
            Path::new(r"C:\Browser\fake.exe"),
            &("Firefox".into(), "firefox.exe".into())
        ));
    }

    #[test]
    fn bounded_reads_accept_the_limit_and_reject_larger_files() {
        let fixture = crate::test_support::FixtureDirectory::new();
        let path = fixture.0.join("bounded.bin");
        std::fs::write(&path, [0u8; 32]).unwrap();
        assert_eq!(read_bounded(&path, 32).unwrap().len(), 32);
        assert_eq!(
            read_bounded(&path, 31).unwrap_err(),
            RouterError::MetadataInvalid
        );
    }

    #[test]
    fn metadata_rejects_trailing_content_and_excessive_nesting() {
        assert!(strict_json(br#"{"profile":{}} garbage"#).is_err());
        let nested = format!("{}0{}", "[".repeat(200), "]".repeat(200));
        assert!(strict_json(nested.as_bytes()).is_err());
    }
}
