//! Fail-closed routing decisions. URLs never enter logs or diagnostics.
use crate::window_access::{PageEvidence, WindowIdentity};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PageKey {
    path: String,
    query: Vec<(String, String)>,
}
// Split the raw query first: an escaped '&' or '=' is data, not a separator.
// Decode once and preserve literal '+' as in the desktop router.
fn query_component(raw: &str) -> Option<String> {
    let mut decoded = Vec::with_capacity(raw.len());
    let mut bytes = raw.bytes();
    while let Some(byte) = bytes.next() {
        decoded.push(if byte == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)?;
            let low = char::from(bytes.next()?).to_digit(16)?;
            (high * 16 + low) as u8
        } else {
            byte
        });
    }
    let value = String::from_utf8(decoded).ok()?;
    (!value.chars().any(char::is_control)).then_some(value)
}
pub fn page_key(value: &str) -> Option<PageKey> {
    if value.len() > 8192 || value.chars().any(|v| v.is_control() || v.is_whitespace()) {
        return None;
    };
    let origin = "https://www.youtube.com";
    if !value.get(..origin.len())?.eq_ignore_ascii_case(origin) {
        return None;
    };
    let rest = &value[origin.len()..];
    if !rest.is_empty()
        && !rest.starts_with('/')
        && !rest.starts_with('?')
        && !rest.starts_with('#')
    {
        return None;
    };
    let rest = rest.split('#').next()?;
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let path = path.trim_end_matches('/');
    let mut fields = BTreeMap::new();
    for entry in query.split('&') {
        let (name, value) = entry.split_once('=').unwrap_or((entry, ""));
        let name = query_component(name)?.to_ascii_lowercase();
        if matches!(name.as_str(), "v" | "list" | "search_query")
            && fields.insert(name, query_component(value)?).is_some()
        {
            return None;
        };
    }
    Some(PageKey {
        path: if path.is_empty() {
            "/".into()
        } else {
            path.into()
        },
        query: fields.into_iter().collect(),
    })
}
pub(crate) fn video_id(value: &str) -> Option<String> {
    let key = page_key(value)?;
    if key.path != "/watch" {
        return None;
    }
    key.query
        .into_iter()
        .find(|(k, _)| k == "v")
        .map(|(_, v)| v)
        .filter(|v| valid_video(v))
}

#[test]
fn resume_discards_unrelated_parameters_and_rejects_ambiguous_ids() {
    assert_eq!(
        video_id("https://www.youtube.com/watch?v=aBc-123_456&list=private&t=30").as_deref(),
        Some("aBc-123_456")
    );
    for url in [
        "https://www.youtube.com/watch?v=aBc-123_456&v=bBc-123_456",
        "https://www.youtube.com.example.org/watch?v=aBc-123_456",
        "https://www.youtube.com/watch?v=bad",
    ] {
        assert_eq!(video_id(url), None);
    }
}

pub(crate) fn valid_video(id: &str) -> bool {
    id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub fn same_page(address: &str, document: &str) -> bool {
    let candidate = if address.contains("://") {
        address.trim().to_string()
    } else {
        format!("https://{}", address.trim())
    };
    page_key(document).is_some_and(|key| page_key(&candidate) == Some(key))
}
pub fn eligible(evidence: &PageEvidence) -> Option<PageKey> {
    if !evidence.add_available {
        return None;
    };
    let document = evidence.page.as_deref()?;
    if !same_page(evidence.address.as_deref()?, document) {
        return None;
    };
    page_key(document)
}

pub struct StabilityGate {
    candidates: HashMap<WindowIdentity, (PageKey, u64)>,
    attempts: HashMap<(WindowIdentity, PageKey), Option<u64>>,
}
impl Default for StabilityGate {
    fn default() -> Self {
        Self::new()
    }
}
impl StabilityGate {
    pub fn new() -> Self {
        Self {
            candidates: HashMap::new(),
            attempts: HashMap::new(),
        }
    }
    pub fn observe(&mut self, window: WindowIdentity, evidence: &PageEvidence, now: u64) -> bool {
        let Some(key) = eligible(evidence) else {
            self.candidates.remove(&window);
            return false;
        };
        if self.attempts.contains_key(&(window, key.clone())) {
            self.invalidate(window);
            return false;
        };
        match self.candidates.get(&window) {
            Some((previous, first)) if previous == &key => now.saturating_sub(*first) >= 225,
            _ => {
                if self.candidates.len() < 256 || self.candidates.contains_key(&window) {
                    self.candidates.insert(window, (key, now));
                }
                false
            }
        }
    }
    pub fn invalidate(&mut self, window: WindowIdentity) {
        self.candidates.remove(&window);
    }
    pub fn mark(&mut self, window: WindowIdentity, key: PageKey) -> bool {
        if self.attempts.len() >= 1024 || self.attempts.contains_key(&(window, key.clone())) {
            return false;
        };
        self.attempts.insert((window, key), None);
        true
    }
    pub fn reconcile(&mut self, windows: &HashSet<WindowIdentity>, now: u64) {
        self.candidates.retain(|window, _| windows.contains(window));
        self.attempts.retain(|(window, _), absent| {
            if windows.contains(window) {
                *absent = None;
                return true;
            };
            let first = *absent.get_or_insert(now);
            now.saturating_sub(first) < 30000
        });
    }
}

pub fn intercept_shortcut(
    key: u32,
    ctrl: bool,
    shift: bool,
    alt: bool,
    windows: bool,
    injected: bool,
    verified: bool,
) -> bool {
    [0x54, 0x4e].contains(&key) && ctrl && !shift && !alt && !windows && !injected && verified
}

#[cfg(test)]
mod tests {
    use super::*;
    fn window() -> WindowIdentity {
        WindowIdentity {
            handle: 1,
            process: 2,
            thread: 3,
            process_created: 4,
        }
    }
    fn evidence() -> PageEvidence {
        PageEvidence {
            page: Some("https://www.youtube.com/watch?v=one".into()),
            address: Some("www.youtube.com/watch?v=one".into()),
            add_available: true,
        }
    }
    #[test]
    fn origin_and_semantic_identity_are_exact() {
        assert!(same_page(
            "www.youtube.com/watch?v=one&feature=test",
            "https://www.youtube.com/watch?v=one"
        ));
        for bad in [
            "https://www.youtube.com.evil/watch?v=one",
            "http://www.youtube.com/watch?v=one",
            "https://user@www.youtube.com/watch?v=one",
            "https://www.youtube.com:443/watch?v=one",
            "https://youtu.be/one",
            "https://www.youtube.com/watch?v=one&v=two",
            "https://www.youtube.com/ watch",
        ] {
            assert!(page_key(bad).is_none(), "{bad}");
        }
        assert!(!same_page(
            "www.youtube.com/watch?v=two",
            "https://www.youtube.com/watch?v=one"
        ));
        assert!(!same_page(
            "www.youtube.com/watch?v=one&list=a",
            "https://www.youtube.com/watch?v=one&list=b"
        ));
    }
    #[test]
    fn encoded_parameters_do_not_hide_a_different_video() {
        let first = "https://www.youtube.com/watch?%76=one";
        assert!(!same_page(first, "https://www.youtube.com/watch?%76=two"));
        assert!(same_page(first, "https://www.youtube.com/watch/?V=%6Fne"));
        assert!(!same_page(first, "https://www.youtube.com/watch?v=One"));
        for suffix in ["&v=x", "&%56=y", "&%=z", "&list=%ff", "&list=%00"] {
            assert!(page_key(&format!("{first}{suffix}")).is_none());
        }
        assert!(!same_page(
            "https://www.youtube.com/results?search_query=a%26list%3Db",
            "https://www.youtube.com/results?search_query=a&list=b"
        ));
    }
    #[test]
    fn attempted_page_interrupts_stability() {
        let mut gate = StabilityGate::new();
        let a = evidence();
        let mut b = a.clone();
        b.page = Some("https://www.youtube.com/feed/history".into());
        b.address = b.page.clone();
        assert!(gate.mark(window(), eligible(&b).unwrap()));
        assert!(!gate.observe(window(), &a, 0));
        assert!(!gate.observe(window(), &b, 150));
        assert!(!gate.observe(window(), &a, 250));
        assert!(gate.observe(window(), &a, 475));
    }
    #[test]
    fn preflight_failure_can_retry_after_fresh_evidence() {
        let mut gate = StabilityGate::new();
        let first = evidence();
        assert!(!gate.observe(window(), &first, 0));
        assert!(gate.observe(window(), &first, 250));
        gate.invalidate(window());
        assert!(!gate.observe(window(), &first, 500));
        assert!(gate.observe(window(), &first, 750));
        assert!(gate.mark(window(), eligible(&first).unwrap()));
        gate.invalidate(window());
        assert!(!gate.observe(window(), &first, 1000));
        assert!(!gate.observe(window(), &first, 1500));
    }
    #[test]
    fn missing_changed_or_hidden_page_never_certifies_a_candidate() {
        let mut gate = StabilityGate::new();
        let first = evidence();
        assert!(!gate.observe(window(), &first, 10));
        assert!(!gate.observe(window(), &first, 200));
        assert!(gate.observe(window(), &first, 235));
        for field in 0..3 {
            let mut invalid = first.clone();
            match field {
                0 => invalid.page = None,
                1 => invalid.address = None,
                _ => invalid.add_available = false,
            };
            assert!(!gate.observe(window(), &invalid, 500));
            assert!(!gate.observe(window(), &first, 600));
        }
    }
    #[test]
    fn attempt_is_recorded_before_ambiguous_invocation_and_not_retried() {
        let mut gate = StabilityGate::new();
        let first = evidence();
        let key = eligible(&first).unwrap();
        assert!(gate.mark(window(), key.clone()));
        assert!(!gate.mark(window(), key));
        assert!(!gate.observe(window(), &first, 10000));
        gate.reconcile(&HashSet::new(), 10000);
        gate.reconcile(&HashSet::new(), 39999);
        assert!(!gate.observe(window(), &first, 40000));
        gate.reconcile(&HashSet::new(), 40000);
        assert!(!gate.observe(window(), &first, 40000));
        assert!(gate.observe(window(), &first, 40225));
    }
    #[test]
    fn hard_refresh_and_all_other_shortcuts_remain_native() {
        assert!(intercept_shortcut(
            0x54, true, false, false, false, false, true
        ));
        assert!(intercept_shortcut(
            0x4e, true, false, false, false, false, true
        ));
        for key in [0x52, 0x74, 0x48, 0x57] {
            assert!(!intercept_shortcut(
                key, true, false, false, false, false, true
            ));
        }
        assert!(!intercept_shortcut(
            0x52, true, true, false, false, false, true
        ));
        for flag in 0..5 {
            assert!(!intercept_shortcut(
                0x54,
                flag != 0,
                flag == 1,
                flag == 2,
                flag == 3,
                flag == 4,
                true
            ));
        }
        assert!(!intercept_shortcut(
            0x54, true, false, false, false, false, false
        ));
    }
    #[test]
    fn identity_reuse_does_not_inherit_stability() {
        let mut gate = StabilityGate::new();
        let first = evidence();
        assert!(!gate.observe(window(), &first, 0));
        let mut changed = window();
        changed.process_created += 1;
        assert!(!gate.observe(changed, &first, 500));
        assert!(gate.observe(changed, &first, 725));
    }
}
