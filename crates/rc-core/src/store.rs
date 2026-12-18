//! On-disk stores: preferences and userscripts (bookmarks: [`crate::bookmarks`]).
//!
//! Every write is atomic (temp file + rename) and every load falls back to
//! defaults instead of failing, so a corrupt JSON file can never stop the
//! browser from starting. This also fixes the Linux shell's old habit of
//! rewriting `prefs.json` with only the keys it happened to know about.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::{data_dir, SEARCH_ENGINES};

pub(crate) fn write_atomic(path: &PathBuf, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

// ---------------------------------------------------------------- preferences

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Prefs {
    /// Theme id from `themes::THEMES` (e.g. "light", "dark", "nord"). Any
    /// unknown value is repaired to the default on load.
    pub theme: String,
    /// Invert page colours with a filter (opt-in, off by default).
    pub force_dark: bool,
    /// Pin the fingerprint: UA override, WebGL/WebRTC shims, injected script.
    pub antifp: bool,
    /// Strict mode: WebGL contexts denied and WebRTC removed entirely, at the
    /// cost of breaking some sites. Off = coerce instead of remove.
    pub strict: bool,
    /// Keep cookies/cache on disk between launches. Off = InPrivate tabs
    /// (Private Session), on = Standard Session.
    pub keep_session: bool,
    /// Reopen the tabs from the previous run when it ended in a crash.
    pub restore_session: bool,
    /// Reopen the tabs from the previous run after a clean exit too. Off by
    /// default: it keeps the open addresses on disk between launches. Only
    /// honoured in a Standard Session (see [`Prefs::reopens_tabs`]).
    pub reopen_tabs: bool,
    /// User-defined search engines, in addition to the built-in list.
    pub engines: Vec<crate::features::CustomEngine>,
    pub show_bookmarks: bool,
    /// Search engine id from `SEARCH_ENGINES`.
    pub engine: String,
    pub find_case: bool,
    pub zoom: f64,
    /// Clear the web data store when the window closes (Private Session).
    pub autoclear: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            theme: "light".to_string(),
            force_dark: false,
            antifp: true,
            strict: false,
            keep_session: false,
            restore_session: true,
            reopen_tabs: false,
            engines: Vec::new(),
            show_bookmarks: true,
            // Same default as the GTK build (HOME + search are Google).
            engine: "google".to_string(),
            find_case: false,
            zoom: 1.0,
            autoclear: true,
        }
    }
}

impl Prefs {
    pub fn path() -> PathBuf {
        data_dir().join("prefs.json")
    }

    pub fn load() -> Self {
        let mut p: Prefs = std::fs::read_to_string(Self::path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        if !SEARCH_ENGINES.iter().any(|e| e.0 == p.engine) {
            p.engine = SEARCH_ENGINES[0].0.to_string();
        }
        if !crate::themes::known(&p.theme) {
            p.theme = crate::themes::DEFAULT_ID.to_string();
        }
        p.zoom = p.zoom.clamp(0.25, 5.0);
        p
    }

    pub fn save(&self) -> std::io::Result<()> {
        let s = serde_json::to_string_pretty(self)?;
        write_atomic(&Self::path(), s.as_bytes())
    }

    /// Whether tabs are kept across a clean exit. A Private Session keeps
    /// nothing on disk, so there the setting has no effect whatever its value.
    pub fn reopens_tabs(&self) -> bool {
        self.reopen_tabs && self.keep_session
    }

    /// Resolve a search template, honouring custom engines.
    pub fn template_for(&self, id: &str) -> String {
        crate::features::resolve_template(id, &self.engines)
    }

    /// Whether the active theme is a dark theme. Resolves through the theme
    /// registry; always well-defined even if `theme` were somehow unknown.
    pub fn is_dark(&self) -> bool {
        crate::themes::resolve(&self.theme).is_dark
    }

    /// The active theme's palette. Well-defined for any `theme` value because
    /// the registry falls back to the default for unknown ids.
    pub fn palette(&self) -> crate::themes::Palette {
        crate::themes::resolve(&self.theme).palette
    }

    /// Read one setting by the name the UI uses. `None` means "no such key",
    /// so a typo cannot silently read as `false`.
    pub fn get_bool(&self, key: &str) -> Option<bool> {
        Some(match key {
            "force_dark" => self.force_dark,
            "antifp" => self.antifp,
            "strict" => self.strict,
            "keep_session" => self.keep_session,
            "restore_session" => self.restore_session,
            "reopen_tabs" => self.reopen_tabs,
            "show_bookmarks" => self.show_bookmarks,
            "find_case" => self.find_case,
            "autoclear" => self.autoclear,
            "theme" => self.is_dark(),
            _ => return None,
        })
    }

    /// Numeric counterpart of [`Prefs::get_bool`].
    pub fn get_f64(&self, key: &str) -> Option<f64> {
        match key {
            "zoom" => Some(self.zoom),
            _ => None,
        }
    }

    /// Apply one setting coming from the UI. Unknown keys are ignored.
    pub fn set_json(&mut self, key: &str, value: &serde_json::Value) -> bool {
        let mut changed = true;
        match key {
            "theme" => {
                self.theme = match value.as_str() {
                    Some(id) if crate::themes::known(id) => id.to_string(),
                    _ => crate::themes::DEFAULT_ID.to_string(),
                }
            }
            "force_dark" => self.force_dark = value.as_bool().unwrap_or(self.force_dark),
            "antifp" => self.antifp = value.as_bool().unwrap_or(self.antifp),
            "strict" => self.strict = value.as_bool().unwrap_or(self.strict),
            "keep_session" => self.keep_session = value.as_bool().unwrap_or(self.keep_session),
            "restore_session" => {
                self.restore_session = value.as_bool().unwrap_or(self.restore_session)
            }
            "reopen_tabs" => self.reopen_tabs = value.as_bool().unwrap_or(self.reopen_tabs),
            "show_bookmarks" => {
                self.show_bookmarks = value.as_bool().unwrap_or(self.show_bookmarks)
            }
            "find_case" => self.find_case = value.as_bool().unwrap_or(self.find_case),
            "autoclear" => self.autoclear = value.as_bool().unwrap_or(self.autoclear),
            "engine" => {
                if let Some(id) = value.as_str() {
                    if SEARCH_ENGINES.iter().any(|e| e.0 == id) {
                        self.engine = id.to_string();
                    }
                }
            }
            "zoom" => self.zoom = value.as_f64().unwrap_or(self.zoom).clamp(0.25, 5.0),
            _ => changed = false,
        }
        changed
    }
}

// ------------------------------------------------------------------ bookmarks

/// One link, as the pre-0.2.5 flat `bookmarks.json` stored it. The live
/// store is the tree in [`crate::bookmarks`]; this shape survives for the
/// migration and as the flat view of that tree.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Bookmark {
    pub title: String,
    pub url: String,
}

// ---------------------------------------------------------------- userscripts

#[derive(Clone, Debug)]
pub struct Userscript {
    pub name: String,
    pub code: String,
}

pub fn userscript_dir() -> PathBuf {
    let d = data_dir().join("userscripts");
    let _ = std::fs::create_dir_all(&d);
    d
}

/// Paths of every installed userscript, sorted.
pub fn userscript_files() -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(userscript_dir()) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().map(|x| x == "js").unwrap_or(false))
        .collect();
    paths.sort();
    paths
}

/// Read every `.js` file in the userscript folder, sorted by name for a stable
/// injection order.
pub fn load_userscripts() -> Vec<Userscript> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(userscript_dir()) else {
        return out;
    };
    let mut paths: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().map(|x| x == "js").unwrap_or(false))
        .collect();
    paths.sort();
    for p in paths {
        if let (Ok(code), Some(name)) = (
            std::fs::read_to_string(&p),
            p.file_stem().map(|s| s.to_string_lossy().to_string()),
        ) {
            out.push(Userscript { name, code });
        }
    }
    out
}

/// Make an arbitrary string safe as a file name on Windows and Unix.
pub fn sanitize_filename(raw: &str) -> String {
    let mut s: String = raw
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    s = s.trim_matches(|c: char| c == '.' || c == ' ').to_string();
    if s.is_empty() {
        s = "download".to_string();
    }
    const RESERVED: &[&str] = &[
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    if RESERVED.contains(&stem.as_str()) {
        s = format!("_{s}");
    }
    if s.chars().count() > 120 {
        s = s.chars().take(120).collect();
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefs_roundtrip_keeps_unrelated_keys() {
        // The old shell reset anti-fingerprinting whenever the theme changed.
        let mut p = Prefs {
            antifp: false,
            engine: "google".into(),
            ..Default::default()
        };
        p.set_json("theme", &serde_json::json!("dark"));
        assert_eq!(p.theme, "dark");
        assert!(
            !p.antifp,
            "toggling the theme must not reset anti-fingerprinting"
        );
        assert_eq!(p.engine, "google");
    }

    #[test]
    fn changing_one_setting_never_resets_the_others() {
        // The shell's old raw-JSON writer dropped every key it did not know,
        // so toggling the theme erased zoom, antifp and the cleanup setting.
        let mut p = Prefs {
            zoom: 1.3,
            antifp: false,
            autoclear: false,
            keep_session: true,
            ..Default::default()
        };
        p.set_json("theme", &serde_json::json!("dark"));
        assert_eq!(p.theme, "dark");
        assert_eq!(p.zoom, 1.3);
        assert!(!p.antifp);
        assert!(!p.autoclear);
        assert!(p.keep_session);

        p.set_json("force_dark", &serde_json::json!(true));
        assert_eq!(p.zoom, 1.3);
        assert!(!p.antifp);
    }

    #[test]
    fn getters_agree_with_setters_and_reject_unknown_keys() {
        let mut p = Prefs::default();
        assert_eq!(p.get_bool("autoclear"), Some(true));
        assert!(p.set_json("autoclear", &serde_json::json!(false)));
        assert_eq!(p.get_bool("autoclear"), Some(false));

        // "dark" is the shell's alias for the theme string, not a stored key.
        assert_eq!(p.get_bool("dark"), None);
        p.set_json("theme", &serde_json::json!("dark"));
        assert_eq!(p.get_bool("theme"), Some(true));

        assert_eq!(p.get_f64("zoom"), Some(1.0));
        assert_eq!(p.get_f64("nonsense"), None);
    }

    #[test]
    fn reopen_tabs_is_off_by_default_and_settable() {
        let mut p = Prefs::default();
        assert_eq!(p.get_bool("reopen_tabs"), Some(false));
        assert!(p.set_json("reopen_tabs", &serde_json::json!(true)));
        let back: Prefs = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        assert!(back.reopen_tabs);
        // A prefs.json from before the setting existed loads it as off.
        let old: Prefs = serde_json::from_str(r#"{"theme":"dark"}"#).unwrap();
        assert!(!old.reopen_tabs);
    }

    #[test]
    fn reopening_tabs_needs_a_standard_session() {
        let mut p = Prefs {
            reopen_tabs: true,
            ..Default::default()
        };
        assert!(!p.keep_session, "Private Session is the default");
        assert!(!p.reopens_tabs());
        p.keep_session = true;
        assert!(p.reopens_tabs());
    }

    #[test]
    fn autoclear_survives_serialisation() {
        let p = Prefs {
            autoclear: false,
            ..Default::default()
        };
        let s = serde_json::to_string(&p).unwrap();
        let back: Prefs = serde_json::from_str(&s).unwrap();
        assert!(!back.autoclear);
    }

    #[test]
    fn prefs_reject_unknown_engine_and_theme() {
        let mut p = Prefs::default();
        p.set_json("engine", &serde_json::json!("not-a-thing"));
        assert_ne!(p.engine, "not-a-thing");
        p.set_json("theme", &serde_json::json!("chartreuse"));
        assert_eq!(p.theme, "light");
    }

    #[test]
    fn known_engine_is_accepted_and_survives_serialisation() {
        let mut p = Prefs::default();
        assert!(p.set_json("engine", &serde_json::json!("gronnfalk")));
        assert_eq!(p.engine, "gronnfalk");
        let back: Prefs = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        assert_eq!(back.engine, "gronnfalk");
    }

    #[test]
    fn sanitize_blocks_traversal_and_reserved_names() {
        assert_eq!(sanitize_filename("../../evil.exe"), "_.._evil.exe");
        assert_eq!(sanitize_filename("a/b\\c.zip"), "a_b_c.zip");
        assert_eq!(sanitize_filename("CON.exe"), "_CON.exe");
        assert_eq!(sanitize_filename("   "), "download");
        assert_eq!(sanitize_filename("report.pdf"), "report.pdf");
    }

    #[test]
    fn bookmarks_serialize() {
        let b = vec![Bookmark {
            title: "A".into(),
            url: "https://a.test".into(),
        }];
        let s = serde_json::to_string(&b).unwrap();
        let back: Vec<Bookmark> = serde_json::from_str(&s).unwrap();
        assert_eq!(back, b);
    }
}
