//! Everyday browser features, implemented once for both shells.
//!
//! Everything here is plain Rust with no GUI dependencies: bookmark import and
//! export, session recording (restore + crash detection), the recently-closed
//! list, custom search engines, per-site permission rules and the tab-search
//! matcher. The shells only do presentation.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------- bookmarks

pub(crate) fn html_unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let (entity, len) = match rest.find(';') {
            Some(end) if end <= 10 => (&rest[1..end], end + 1),
            _ => {
                out.push('&');
                rest = &rest[1..];
                continue;
            }
        };
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" | "#39" => Some('\''),
            "nbsp" => Some(' '),
            _ => None,
        };
        match decoded {
            Some(c) => out.push(c),
            None => {
                out.push('&');
                out.push_str(entity);
                out.push(';');
            }
        }
        rest = &rest[len..];
    }
    out.push_str(rest);
    out
}

pub(crate) fn attr_value(attrs: &str, name: &str) -> Option<String> {
    let lower = attrs.to_ascii_lowercase();
    let needle = name.to_ascii_lowercase();
    let idx = lower.find(&format!("{needle}="))?;
    let after = &attrs[idx + needle.len() + 1..];
    let (quote, rest) = match after.chars().next()? {
        c @ ('"' | '\'') => (c, &after[1..]),
        _ => return Some(after.split_whitespace().next()?.to_string()),
    };
    let end = rest.find(quote)?;
    Some(html_unescape(&rest[..end]))
}

/// Where Chrome keeps its bookmarks, if it is installed.
pub fn chrome_bookmarks_path() -> Option<PathBuf> {
    let candidates = if cfg!(windows) {
        vec![
            std::env::var_os("LOCALAPPDATA")
                .map(|b| PathBuf::from(b).join("Google/Chrome/User Data/Default/Bookmarks")),
            std::env::var_os("LOCALAPPDATA")
                .map(|b| PathBuf::from(b).join("Google/Chrome Beta/User Data/Default/Bookmarks")),
            std::env::var_os("LOCALAPPDATA")
                .map(|b| PathBuf::from(b).join("Chromium/User Data/Default/Bookmarks")),
        ]
    } else {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        vec![
            home.as_ref()
                .map(|h| h.join(".config/google-chrome/Default/Bookmarks")),
            home.as_ref()
                .map(|h| h.join(".config/chromium/Default/Bookmarks")),
            home.as_ref()
                .map(|h| h.join(".config/google-chrome-beta/Default/Bookmarks")),
        ]
    };
    candidates.into_iter().flatten().find(|p| p.is_file())
}

// ------------------------------------------------------------------ session

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct SessionState {
    pub version: u32,
    /// Set at startup and cleared only on a clean exit: a leftover `true` means
    /// the last run died, which is what makes crash recovery possible.
    pub dirty: bool,
    /// Open tabs, in order. Empty means "nothing to restore".
    pub tabs: Vec<String>,
    /// Recently closed URLs, newest last.
    pub closed: Vec<String>,
    /// Which tab was active.
    pub active: usize,
}

impl Default for SessionState {
    fn default() -> Self {
        Self {
            version: 1,
            dirty: false,
            tabs: Vec::new(),
            closed: Vec::new(),
            active: 0,
        }
    }
}

pub const MAX_CLOSED: usize = 20;

impl SessionState {
    pub fn path() -> PathBuf {
        crate::data_dir().join("session.json")
    }

    pub fn load() -> Self {
        std::fs::read_to_string(Self::path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> std::io::Result<()> {
        let tmp = Self::path().with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self)?)?;
        std::fs::rename(&tmp, Self::path())
    }

    pub fn push_closed(&mut self, url: &str) {
        if url.is_empty() {
            return;
        }
        self.closed.push(url.to_string());
        while self.closed.len() > MAX_CLOSED {
            self.closed.remove(0);
        }
    }

    pub fn take_closed(&mut self) -> Option<String> {
        self.closed.pop()
    }

    /// Record a clean exit. The open tabs are kept only when they are to be
    /// reopened next time; otherwise nothing of them stays on disk.
    pub fn finish_clean(&mut self, keep_tabs: bool) {
        self.dirty = false;
        if !keep_tabs {
            self.tabs.clear();
            self.active = 0;
        }
    }
}

/// True when the previous run ended badly and there is something to restore.
pub fn crashed(prev: &SessionState) -> bool {
    prev.dirty && !prev.tabs.is_empty()
}

/// Most tabs a start reopens; a runaway session must not open hundreds.
pub const MAX_REOPENED: usize = 20;

/// The tabs a new start opens, and which of them is active: every tab of the
/// last run when "Reopen tabs at startup" is on in a Standard Session, or
/// after a crash when "Restore tabs after a crash" is on; none otherwise.
pub fn tabs_to_reopen(prev: &SessionState, prefs: &crate::store::Prefs) -> (Vec<String>, usize) {
    let wanted = prefs.reopens_tabs() || (prefs.restore_session && crashed(prev));
    if !wanted {
        return (Vec::new(), 0);
    }
    let tabs: Vec<String> = prev
        .tabs
        .iter()
        .filter(|u| !u.trim().is_empty())
        .take(MAX_REOPENED)
        .cloned()
        .collect();
    let active = prev.active.min(tabs.len().saturating_sub(1));
    (tabs, active)
}

// --------------------------------------------------------------- tab search

/// Rank tabs for the Ctrl+Shift+A palette: title hits beat URL hits, and a
/// prefix match beats a scattered one. Empty query returns them in order.
pub fn match_tabs(query: &str, tabs: &[(String, String)]) -> Vec<usize> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return (0..tabs.len()).collect();
    }
    let mut scored: Vec<(i32, usize)> = Vec::new();
    for (i, (title, url)) in tabs.iter().enumerate() {
        let t = title.to_ascii_lowercase();
        let u = url.to_ascii_lowercase();
        let score = if t.starts_with(&q) {
            100
        } else if t.contains(&q) {
            80
        } else if u.starts_with(&q) {
            60
        } else if u.contains(&q) {
            40
        } else {
            continue;
        };
        scored.push((score, i));
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, i)| i).collect()
}

// ------------------------------------------------------------- search engines

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct CustomEngine {
    pub id: String,
    pub label: String,
    /// Template with `{q}` where the query goes.
    pub template: String,
}

/// Turn whatever the user typed into a usable template.
pub fn normalize_engine_template(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    if t.contains("{q}") {
        return Some(t.to_string());
    }
    // "https://example.com/search?q=" -> append the placeholder.
    if t.starts_with("http://") || t.starts_with("https://") {
        if t.ends_with('=') || t.ends_with('?') || t.ends_with('&') {
            return Some(format!("{t}{{q}}"));
        }
        return Some(format!("{t}{{}}{{q}}"));
    }
    None
}

pub fn resolve_template(id: &str, custom: &[CustomEngine]) -> String {
    if let Some(c) = custom.iter().find(|e| e.id == id) {
        return c.template.clone();
    }
    crate::search_template(id).to_string()
}

// ----------------------------------------------------------- per-site rules

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SiteRule {
    /// Host, matched against the site and its subdomains.
    pub host: String,
    /// "camera", "microphone", "geolocation", "notifications", "clipboard",
    /// "sensors", "autoplay", "downloads", "files", "midi", "windows",
    /// "unknown".
    pub kind: String,
    pub allow: bool,
}

pub fn sites_path() -> PathBuf {
    crate::data_dir().join("sites.json")
}

pub fn load_sites() -> Vec<SiteRule> {
    std::fs::read_to_string(sites_path())
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<SiteRule>>(&s).ok())
        .unwrap_or_default()
}

pub fn save_sites(rules: &[SiteRule]) -> std::io::Result<()> {
    let tmp = sites_path().with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(rules)?)?;
    std::fs::rename(&tmp, sites_path())
}

/// Host of a URL, lowercased, without a port.
pub fn host_of(url: &str) -> Option<String> {
    let (_, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority
        .rsplit_once('@')
        .map(|(_, h)| h)
        .unwrap_or(authority);
    let host = host_port.split(':').next().unwrap_or("");
    if host.is_empty() {
        None
    } else {
        Some(host.to_ascii_lowercase())
    }
}

fn host_matches(rule_host: &str, site: &str) -> bool {
    site == rule_host || site.ends_with(&format!(".{rule_host}"))
}

/// `Some(true)` allow, `Some(false)` deny, `None` no rule (caller decides).
pub fn site_decision(rules: &[SiteRule], url: &str, kind: &str) -> Option<bool> {
    let host = host_of(url)?;
    rules
        .iter()
        .filter(|r| r.kind == kind && host_matches(&r.host, &host))
        .max_by_key(|r| r.host.len())
        .map(|r| r.allow)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHROME_HTML: &str = r#"<!DOCTYPE NETSCAPE-Bookmark-file-1>
<DL><p>
    <DT><A HREF="https://example.com/" ADD_DATE="1">Example &amp; Co</A>
    <DT><A HREF="https://rust-lang.org/">Rust</A>
    <DT><A HREF="javascript:alert(1)">bad</A>
</DL><p>"#;

    const FIREFOX_HTML: &str = r#"<!DOCTYPE NETSCAPE-Bookmark-file-1>
<DL><p>
    <DT><H3>Menu</H3>
    <DL><p>
        <DT><A HREF="https://news.ycombinator.com/">Hacker News</A>
        <DT><A HREF="place:sort=8&amp;maxresults=10" TAGS="unsorted">Recent</A>
    </DL><p>
</DL><p>"#;

    #[test]
    fn parses_chrome_export() {
        let items = crate::bookmarks::parse_netscape_tree(CHROME_HTML);
        assert_eq!(items.len(), 2, "javascript: entries must be dropped");
        assert_eq!(items[0].url.as_deref(), Some("https://example.com/"));
        assert_eq!(items[0].title, "Example & Co");
    }

    #[test]
    fn parses_firefox_export() {
        let items = crate::bookmarks::parse_netscape_tree(FIREFOX_HTML);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "Menu");
        let hn = &items[0].children;
        assert_eq!(hn.len(), 1, "the unsorted place: entry is dropped");
        assert_eq!(hn[0].title, "Hacker News");
        assert_eq!(hn[0].url.as_deref(), Some("https://news.ycombinator.com/"));
    }

    #[test]
    fn crash_detection() {
        let mut s = SessionState {
            dirty: true,
            tabs: vec!["https://a".into()],
            ..Default::default()
        };
        assert!(crashed(&s));
        s.dirty = false;
        assert!(!crashed(&s));
    }

    fn prefs(reopen: bool, restore: bool) -> crate::store::Prefs {
        crate::store::Prefs {
            reopen_tabs: reopen,
            keep_session: true,
            restore_session: restore,
            ..Default::default()
        }
    }

    #[test]
    fn clean_exit_keeps_tabs_only_when_they_will_reopen() {
        let mut s = SessionState {
            dirty: true,
            tabs: vec!["https://a/".into(), "https://b/".into()],
            active: 1,
            ..Default::default()
        };
        let mut kept = s.clone();
        kept.finish_clean(true);
        assert!(!kept.dirty);
        assert_eq!(kept.tabs.len(), 2);
        assert_eq!(kept.active, 1);
        s.finish_clean(false);
        assert!(!s.dirty);
        assert!(s.tabs.is_empty(), "nothing stays on disk by default");
    }

    #[test]
    fn which_tabs_reopen() {
        let clean = SessionState {
            dirty: false,
            tabs: vec!["https://a/".into(), "https://b/".into()],
            active: 1,
            ..Default::default()
        };
        let crash = SessionState {
            dirty: true,
            ..clean.clone()
        };
        // Default prefs: only a crash brings tabs back.
        assert!(tabs_to_reopen(&clean, &prefs(false, true)).0.is_empty());
        assert_eq!(tabs_to_reopen(&crash, &prefs(false, true)).0.len(), 2);
        assert!(tabs_to_reopen(&crash, &prefs(false, false)).0.is_empty());
        // Reopen at startup: after a clean exit too, active tab preserved.
        assert_eq!(
            tabs_to_reopen(&clean, &prefs(true, false)),
            (vec!["https://a/".to_string(), "https://b/".to_string()], 1)
        );
        // ...but never in a Private Session.
        let private = crate::store::Prefs {
            keep_session: false,
            ..prefs(true, false)
        };
        assert!(tabs_to_reopen(&clean, &private).0.is_empty());
    }

    #[test]
    fn reopen_is_capped_and_survives_a_bad_active_index() {
        let many = SessionState {
            tabs: (0..50).map(|i| format!("https://t/{i}")).collect(),
            active: 999,
            ..Default::default()
        };
        let (tabs, active) = tabs_to_reopen(&many, &prefs(true, false));
        assert_eq!(tabs.len(), MAX_REOPENED);
        assert_eq!(active, MAX_REOPENED - 1);
        let empty = SessionState::default();
        assert_eq!(tabs_to_reopen(&empty, &prefs(true, true)), (vec![], 0));
    }

    #[test]
    fn closed_list_is_capped() {
        let mut s = SessionState::default();
        for i in 0..(MAX_CLOSED + 5) {
            s.push_closed(&format!("https://x/{i}"));
        }
        assert_eq!(s.closed.len(), MAX_CLOSED);
        assert_eq!(
            s.take_closed().unwrap(),
            format!("https://x/{}", MAX_CLOSED + 4)
        );
    }

    #[test]
    fn tab_search_ranks_title_before_url() {
        let tabs = vec![
            ("Rust".to_string(), "https://rust-lang.org".to_string()),
            ("Other".to_string(), "https://example.com/rust".to_string()),
            ("Unrelated".to_string(), "https://nope.test".to_string()),
        ];
        let hits = match_tabs("rust", &tabs);
        assert_eq!(hits, vec![0, 1]);
        assert_eq!(match_tabs("", &tabs).len(), 3);
        assert!(match_tabs("zzz", &tabs).is_empty());
    }

    #[test]
    fn engine_templates() {
        assert_eq!(
            normalize_engine_template("https://s.test/?q={q}").unwrap(),
            "https://s.test/?q={q}"
        );
        assert_eq!(
            normalize_engine_template("https://s.test/search?q=").unwrap(),
            "https://s.test/search?q={q}"
        );
        assert!(normalize_engine_template("not a url").is_none());
    }

    #[test]
    fn site_rules_match_subdomains_and_most_specific_wins() {
        let rules = vec![
            SiteRule {
                host: "example.com".into(),
                kind: "camera".into(),
                allow: true,
            },
            SiteRule {
                host: "meet.example.com".into(),
                kind: "camera".into(),
                allow: false,
            },
        ];
        assert_eq!(
            site_decision(&rules, "https://example.com/x", "camera"),
            Some(true)
        );
        assert_eq!(
            site_decision(&rules, "https://a.meet.example.com/x", "camera"),
            Some(false)
        );
        assert_eq!(site_decision(&rules, "https://other.test", "camera"), None);
        assert_eq!(
            site_decision(&rules, "https://example.com", "microphone"),
            None
        );
    }

    #[test]
    fn host_parsing() {
        assert_eq!(
            host_of("https://user:pw@Example.COM:8443/a"),
            Some("example.com".into())
        );
        assert_eq!(host_of("about:blank"), None);
    }
}
