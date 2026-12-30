//! Profile-local extension settings. Inventory is read only on user request.
use crate::{
    Result, RouterError,
    discovery::{read_bounded, strict_json},
    model::safe_label,
};
use std::{collections::HashSet, path::Path};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionEntry {
    pub id: String,
    pub name: String,
    pub settings_url: Option<String>,
}

pub fn uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| {
            if [8, 13, 18, 23].contains(&index) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

fn options_url(value: &str, identifier: &str) -> Option<String> {
    if !uuid(identifier)
        || value.is_empty()
        || value.len() > 2048
        || value.chars().any(|c| c.is_control() || c.is_whitespace())
        || value.contains('\\')
        || value.starts_with("//")
    {
        return None;
    }
    let origin = format!("moz-extension://{}/", identifier.to_ascii_lowercase());
    if value.contains(':') {
        let lower = value.to_ascii_lowercase();
        return lower.starts_with(&origin).then(|| value.to_string());
    }
    Some(format!("{origin}{}", value.trim_start_matches('/')))
}

pub fn parse(inventory: &[u8], prefs: Option<&str>) -> Result<Vec<ExtensionEntry>> {
    let value = strict_json(inventory)?;
    let addons = value
        .get("addons")
        .and_then(|v| v.as_array())
        .filter(|v| v.len() <= 512)
        .ok_or(RouterError::MetadataInvalid)?;
    let mut identifiers = serde_json::Map::new();
    if let Some(prefs) = prefs {
        for line in prefs.lines() {
            if let Some(text) = line
                .trim()
                .strip_prefix("user_pref(\"extensions.webextensions.uuids\", ")
                .and_then(|v| v.strip_suffix(");"))
            {
                identifiers.clear();
                if let Ok(inner) = serde_json::from_str::<String>(text)
                    && let Ok(serde_json::Value::Object(map)) = strict_json(inner.as_bytes())
                {
                    identifiers = map;
                }
            }
        }
    }
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    // Gecko can retain a disabled copy of the same extension in another scope.
    // Prefer active options regardless of inventory order.
    let mut ordered: Vec<_> = addons.iter().collect();
    ordered.sort_by_key(|addon| addon.get("active").and_then(|v| v.as_bool()) != Some(true));
    for addon in ordered {
        let Some(id) = addon
            .get("id")
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty() && v.len() <= 256 && !v.chars().any(char::is_control))
        else {
            continue;
        };
        if addon.get("type").and_then(|v| v.as_str()) != Some("extension") {
            continue;
        };
        let Some(options) = addon
            .get("optionsURL")
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty())
        else {
            continue;
        };
        if !seen.insert(id) {
            continue;
        }
        let standalone = addon.get("active").and_then(|v| v.as_bool()) == Some(true)
            && addon.get("optionsType").and_then(|v| v.as_i64()) == Some(3);
        let settings_url = if standalone {
            identifiers
                .get(id)
                .and_then(|v| v.as_str())
                .and_then(|identifier| options_url(options, identifier))
        } else {
            None
        };
        result.push(ExtensionEntry {
            id: id.into(),
            name: safe_label(
                addon
                    .get("defaultLocale")
                    .and_then(|v| v.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or(id),
                "Extension",
            ),
            settings_url,
        });
    }
    result.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then(a.id.cmp(&b.id))
    });
    Ok(result)
}

pub fn load(profile: &Path) -> Result<Vec<ExtensionEntry>> {
    let inventory = read_bounded(&profile.join("extensions.json"), 16 * 1024 * 1024)?;
    let prefs = read_bounded(&profile.join("prefs.js"), 16 * 1024 * 1024)
        .ok()
        .and_then(|v| String::from_utf8(v).ok());
    parse(&inventory, prefs.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    const UUID: &str = "01234567-89ab-cdef-0123-456789abcdef";
    #[test]
    fn only_same_extension_origin_can_be_opened() {
        assert_eq!(
            options_url("options.html", UUID).unwrap(),
            format!("moz-extension://{UUID}/options.html")
        );
        for value in [
            "https://example.com/",
            "//example.com/",
            "moz-extension://other/options.html",
            "moz-extension://01234567-89ab-cdef-0123-456789abcdef:80/",
            "moz-extension://user@01234567-89ab-cdef-0123-456789abcdef/",
            "options\\file.html",
            "-profile something",
        ] {
            assert!(options_url(value, UUID).is_none(), "{value}");
        }
    }
    #[test]
    fn active_options_win_over_stale_duplicates_in_either_order() {
        let mapping = format!(r#"{{"test":"{UUID}"}}"#);
        let prefs = format!(
            "user_pref(\"extensions.webextensions.uuids\", {});",
            serde_json::to_string(&mapping).unwrap()
        );
        let active = r#"{"id":"test","type":"extension","optionsURL":"options.html","active":true,"optionsType":3}"#;
        let stale = r#"{"id":"test","type":"extension","optionsURL":"old.html","active":false}"#;
        for (a, b) in [(active, stale), (stale, active)] {
            let input = format!(r#"{{"addons":[{a},{b}]}}"#);
            let entries = parse(input.as_bytes(), Some(&prefs)).unwrap();
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].settings_url, options_url("options.html", UUID));
        }
    }
    #[test]
    fn active_standalone_pages_and_embedded_fallback_are_distinct() {
        let input = br#"{"addons":[{"id":"test","type":"extension","optionsURL":"options.html","active":true,"optionsType":3,"defaultLocale":{"name":"Example"}},{"id":"embedded","type":"extension","optionsURL":"options.html","active":true,"optionsType":5}]}"#;
        let mapping = format!(r#"{{"test":"{UUID}"}}"#);
        let prefs = format!(
            "user_pref(\"extensions.webextensions.uuids\", {});",
            serde_json::to_string(&mapping).unwrap()
        );
        let entries = parse(input, Some(&prefs)).unwrap();
        assert_eq!(entries.len(), 2);
        assert!(
            entries
                .iter()
                .find(|v| v.id == "test")
                .unwrap()
                .settings_url
                .is_some()
        );
        assert!(
            entries
                .iter()
                .find(|v| v.id == "embedded")
                .unwrap()
                .settings_url
                .is_none()
        );
        assert!(parse(br#"{"addons":[],"addons":[]}"#, None).is_err());
    }
    #[test]
    fn disabled_and_missing_uuid_settings_fall_back_safely() {
        for active in [true, false] {
            let input = format!(
                r#"{{"addons":[{{"id":"x","type":"extension","optionsURL":"page.html","active":{active},"optionsType":3}}]}}"#
            );
            assert!(
                parse(input.as_bytes(), None).unwrap()[0]
                    .settings_url
                    .is_none()
            );
        }
        assert!(!uuid("--app=example"));
    }
}
