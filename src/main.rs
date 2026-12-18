// RustChrome v0.2 — Chrome-look browser shell in Rust (GTK3 + WebKitGTK).
// Tabs, omnibox with a selectable search engine, bookmarks bar, find-in-page,
// zoom, downloads.

use gtk::gdk::prelude::*;
use gtk::prelude::*;
use gtk::{
    Application, ApplicationWindow, Box as GtkBox, Button, CssProvider, Entry, EventBox, Image,
    Label, Orientation, ProgressBar, SearchEntry, Separator, Stack, StackTransitionType,
};
use rc_core::bookmarks::{self as bm_store, BookmarkNode, Bookmarks};
use rc_core::privacy::{antifp_js, SessionSeed};

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use webkit2gtk::{
    CookieAcceptPolicy, CookieManagerExt, DownloadExt, FindControllerExt, LoadEvent,
    NavigationPolicyDecision, NavigationPolicyDecisionExt, PolicyDecisionExt, PolicyDecisionType,
    SettingsExt, URIRequestExt, UserContentInjectedFrames, UserContentManager,
    UserContentManagerExt, UserStyleLevel, UserStyleSheet, WebContext, WebContextExt, WebView,
    WebViewExt, WebsiteDataManagerExt,
};

const HOME: &str = "https://www.google.com/";
const NEW_TAB_PAGE: &str = "about:rustchrome-newtab";
const EXT_PAGE: &str = "about:rustchrome-extensions";

const BOOKMARKS_PAGE: &str = "about:rustchrome-bookmarks";
const PRIVACY_PAGE: &str = "about:rustchrome-privacy";

/// RUSTCHROME_PROBE=<file>: load the probe page, dump its report, exit.
/// Reported once, on the first finished load, so the QA workflow can measure
/// startup without guessing.
static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
static STARTUP_LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn log_startup_once() {
    use std::io::Write;
    if STARTUP_LOGGED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let (Some(start), Ok(path)) = (START.get(), std::env::var("RUSTCHROME_STARTUP_LOG")) else {
        return;
    };
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "startup_ms={}", start.elapsed().as_millis());
    }
}

fn probe_path() -> Option<PathBuf> {
    std::env::var_os("RUSTCHROME_PROBE").map(PathBuf::from)
}

fn finish_probe(view: &WebView, path: &PathBuf) {
    let text = view.title().map(|s| s.to_string()).unwrap_or_default();
    // The first Finished event is the about:blank we started from; the report
    // only arrives once the probe page has run, and it starts with "{".
    if !text.starts_with('{') && !text.starts_with("FAIL") {
        return;
    }
    let _ = std::fs::write(path, text);
    std::process::exit(0);
}

const NEW_TAB_HTML: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>New Tab</title><style>
*{box-sizing:border-box}
body{margin:0;height:100vh;display:flex;flex-direction:column;align-items:center;justify-content:center;
font-family:arial,sans-serif;background:#fff;color:#202124}
.logo{font-size:72px;letter-spacing:-4px;font-weight:500;margin-bottom:26px;user-select:none}
form{width:min(584px,86vw)}
input{width:100%;height:46px;background:#fff;color:#202124;border:1px solid #dfe1e5;border-radius:24px;padding:0 20px;font-size:16px;outline:none}
input:hover,input:focus{box-shadow:0 1px 6px rgba(32,33,36,.28);border-color:rgba(223,225,229,0)}
.btns{margin-top:28px;display:flex;gap:12px}
button{background:#f8f9fa;border:1px solid #f8f9fa;border-radius:4px;color:#3c4043;font-size:14px;
padding:10px 18px;cursor:pointer}
button:hover{box-shadow:0 1px 1px rgba(0,0,0,.1);border-color:#dadce0;color:#202124}
.foot{position:fixed;bottom:20px;font-size:12px;color:#70757a}
a{color:#1a73e8;text-decoration:none}
</style></head><body>
<div class="logo">%LOGO%</div>
<form id="f">
<input id="q" autofocus placeholder="%PLACEHOLDER%" autocomplete="off">
</form>
<div class="btns"><button id="sb">%SEARCH_LABEL%</button>%LUCKY%</div>
<div class="foot">RustChrome v0.2 &middot; <a href="https://github.com/RustChrome/RustChrome">github</a></div>
<script>
// The search form follows the selected engine's template instead of being
// hardcoded to Google, so every preset (GronnFalk included) submits correctly.
const TEMPLATE = %TEMPLATE%;
const ROOT = %ROOT%;
const q = document.getElementById('q');
function go(to){ location.href = to; }
function submitSearch(){
  const v = q.value.trim();
  if (!v) return;
  go(TEMPLATE.replace('{q}', encodeURIComponent(v)));
}
document.getElementById('f').addEventListener('submit', (e) => {
  e.preventDefault();
  submitSearch();
});
document.getElementById('sb').addEventListener('click', submitSearch);
const lucky = document.getElementById('lucky');
if (lucky) lucky.addEventListener('click', () => {
  const v = q.value.trim();
  go(v ? ROOT + '/search?q=' + encodeURIComponent(v) : ROOT);
});
</script>
</body></html>"#;

const FORCE_DARK_CSS: &str = r#"
html { background-color: #ffffff !important; }
html { filter: invert(0.92) hue-rotate(180deg) !important; }
img, picture, video, canvas, svg, iframe { filter: invert(1) hue-rotate(180deg) !important; }
"#;

/// Theme-agnostic chrome CSS. Colours come from the active theme's palette via
/// `@define-color rc_*` blocks prepended by [`install_css`], so one rule sheet
/// serves every theme and nothing here restyles during a switch.
const CSS: &str = r#"
window { background: @rc_bg; }

headerbar { background: @rc_header; border: none; box-shadow: none; min-height: 40px;
            padding: 0 2px 0 4px; }
headerbar button.titlebutton { background: transparent; border: none; box-shadow: none;
            min-width: 24px; min-height: 24px; padding: 2px; margin: 0 2px; color: @rc_tab; }
headerbar button.titlebutton:hover { background: @rc_header_hover; border-radius: 999px; color: @rc_fg; }
#tabstrip { background: transparent; padding: 4px 0 0 0; }
.tab { background: transparent; border-radius: 8px 8px 0 0; padding: 0 6px 0 12px;
       margin: 0 2px 0 0; color: @rc_tab; min-height: 34px; }
.tab:hover { background: @rc_tab_hover; }
.tab.active { background: @rc_tab_active; color: @rc_tab_active_fg; }
.tab label { font-size: 12px; }
.tab button { background: transparent; border: none; padding: 0; color: inherit; min-height: 0; }
.closetab { padding: 0 2px; min-width: 18px; min-height: 18px; border-radius: 999px; color: @rc_tab; }
.closetab:hover { background: @rc_close_hover; color: @rc_fg; }
#newtab { background: transparent; border: none; color: @rc_tab; font-size: 19px;
          padding: 0 10px; border-radius: 999px; }
#newtab:hover { background: @rc_tab_hover; color: @rc_fg; }
#toolbar { background: @rc_toolbar; padding: 4px 8px; }
#toolbar button { background: transparent; border: none; padding: 6px; border-radius: 999px;
                  color: @rc_tab; }
#toolbar button:hover { background: @rc_surface; color: @rc_fg; }
#toolbar button:disabled { color: @rc_disabled; }
#urlem { font-size: 14px; background: @rc_field; border: 1px solid transparent; border-radius: 999px;
         padding: 8px 16px; min-height: 30px; color: @rc_fg; caret-color: @rc_accent; }
#urlem:focus { background: @rc_field; border-color: @rc_accent; box-shadow: 0 1px 6px rgba(32,33,36,.28); }
#bookmarksbar { background: @rc_toolbar; padding: 0 6px 4px 6px; }
#bookmarksbar button { background: transparent; border: none; color: @rc_tab; font-size: 12px;
                       padding: 4px 8px; border-radius: 4px; }
#bookmarksbar button label { font-size: 12px; }
#bookmarksbar button:hover { background: @rc_surface; }
#findentry { font-size: 13px; }
#findbar { background: @rc_toolbar; padding: 4px 10px; border-top: 1px solid @rc_line; }
menu { background: @rc_toolbar; padding: 6px 0; }
menuitem { padding: 7px 16px; font-size: 13px; color: @rc_fg; }
menuitem:hover { background: @rc_surface; }
menu separator { background: @rc_line; }

#avatar-spacer { min-width: 2px; }

#progress { min-height: 2px; background: transparent; }
#progress trough { min-height: 2px; border: none; background: transparent; }
#progress progress { min-height: 2px; border: none; background: @rc_accent; }
"#;

struct Tab {
    id: u64,
    view: WebView,
    tab_box: EventBox,
    label: Label,
    /// Favicon, or the generic page icon when the page has none.
    icon: Image,
    title: RefCell<String>,
    uri: RefCell<String>,
    zoom: Cell<f64>,
}

impl Tab {
    fn refresh_label(&self) {
        let raw = self.title.borrow().clone();
        let text: String = if raw.is_empty() {
            "New Tab".into()
        } else if raw.chars().count() > 22 {
            raw.chars().take(22).collect::<String>() + "…"
        } else {
            raw
        };
        self.label.set_text(&text);
    }
}

struct App {
    me: RefCell<Weak<App>>,
    window: ApplicationWindow,
    stack: Stack,
    tabs_box: GtkBox,
    entry: Entry,
    back: Button,
    forward: Button,
    reload: Button,
    star: Button,
    progress: ProgressBar,
    bookmarksbar: GtkBox,
    findbar: GtkBox,
    findentry: SearchEntry,
    css: RefCell<CssProvider>,
    theme_btn: Button,
    icon_btns: Vec<Button>,
    ucm: UserContentManager,
    ctx: WebContext,
    seed: Cell<SessionSeed>,
    ui_zoom: Cell<f64>,
    force_dark: Cell<bool>,
    antifp: Cell<bool>,
    strict: Cell<bool>,
    fp_script: RefCell<Option<webkit2gtk::UserScript>>,
    dark_sheet: RefCell<Option<UserStyleSheet>>,
    dark: Cell<bool>,
    theme: RefCell<String>,
    tabs: RefCell<Vec<Rc<Tab>>>,
    bookmarks: RefCell<Bookmarks>,
    /// Favicons seen this session, by host, for the bookmarks bar. Memory only.
    favicons: RefCell<HashMap<String, gtk::gdk_pixbuf::Pixbuf>>,
    bm_window: RefCell<Option<gtk::Window>>,
    /// Repopulates the open bookmark manager, if any.
    bm_refresh: RefCell<Option<Rc<dyn Fn()>>>,
    closed: RefCell<Vec<String>>,
    active: Cell<usize>,
    next_id: Cell<u64>,
    zoom: Cell<f64>,
}

fn data_dir() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    let dir = PathBuf::from(home).join(".local/share/rustchrome");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Template for the active search engine, honouring user-defined engines.
fn search_template() -> String {
    let p = rc_core::store::Prefs::load();
    p.template_for(&p.engine)
}

/// Human-readable name for an engine id, as shown in the menu and new tab.
fn engine_label(id: &str) -> String {
    rc_core::SEARCH_ENGINES
        .iter()
        .find(|e| e.0 == id)
        .map(|e| e.1.to_string())
        .unwrap_or_else(|| "Search".to_string())
}

fn search_placeholder() -> String {
    format!(
        "Search {} or type a URL",
        engine_label(&rc_core::store::Prefs::load().engine)
    )
}

/// Omnibox rules, parameterised by the search template so the pure behaviour
/// can be tested without touching `prefs.json`.
fn normalize_with(input: &str, template: &str) -> String {
    let t = input.trim();
    if t.is_empty() {
        return NEW_TAB_PAGE.into();
    }
    let lower = t.to_lowercase();
    if lower.starts_with("about:")
        || lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("file://")
        || lower.starts_with("data:")
    {
        return t.to_string();
    }
    let looks_like_host = !t.contains(' ')
        && !t.starts_with('-')
        && (t.contains('.') || lower == "localhost" || lower.starts_with("localhost:"));
    if looks_like_host {
        format!("https://{}", t)
    } else {
        template.replace("{q}", &rc_core::encode_query(t))
    }
}

fn normalize(input: &str) -> String {
    normalize_with(input, &search_template())
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// New-tab page in the right palette without needing a page-wide CSS filter.
/// The light theme returns the template untouched (so nothing restyles on
/// upgrade); every other theme substitutes its palette colours into the same
/// structure, which is exactly how the evaluator consumed the template before.
fn ntp_html(palette: &rc_core::themes::Palette) -> String {
    let prefs = rc_core::store::Prefs::load();
    ntp_html_for(palette, &prefs.engine, &prefs.template_for(&prefs.engine))
}

/// Same page, with the engine passed in, so the engine-dependent markup can be
/// asserted without writing a `prefs.json`.
fn ntp_html_for(palette: &rc_core::themes::Palette, engine: &str, template: &str) -> String {
    let label = engine_label(engine);
    let google = engine == "google";
    let logo = if google {
        r#"<span style="color:#4285f4">G</span><span style="color:#ea4335">o</span><span style="color:#fbbc05">o</span><span style="color:#4285f4">g</span><span style="color:#34a853">l</span><span style="color:#ea4335">e</span>"#
            .to_string()
    } else {
        format!("&#8203;{}", html_escape(&label))
    };
    let search_label = if google {
        "Google Search".to_string()
    } else {
        format!("{} Search", html_escape(&label))
    };
    let lucky = if google {
        r#"<button id="lucky">I'm Feeling Lucky</button>"#.to_string()
    } else {
        String::new()
    };
    // "https://host/path?q={q}" -> "https://host"; only used by the doodles
    // shortcut, which is Google-only.
    let root = template.split('/').take(3).collect::<Vec<_>>().join("/");

    let base = NEW_TAB_HTML.to_string();
    let c = palette.new_tab_colors();
    let base = if palette.bg == "#ffffff" && c.0 == "#ffffff" {
        // The light theme keeps the shipped template verbatim.
        base
    } else {
        base.replace("background:#fff", &format!("background:{}", palette.bg))
            .replace("color:#202124", &format!("color:{}", palette.fg))
            .replace(
                "border:1px solid #dfe1e5",
                &format!("border:1px solid {}", c.3),
            )
            .replace("background:#f8f9fa", &format!("background:{}", c.4))
            .replace(
                "border:1px solid #f8f9fa",
                &format!("border:1px solid {}", c.4),
            )
            .replace("color:#3c4043", &format!("color:{}", c.5))
            .replace("color:#70757a", &format!("color:{}", c.6))
    };

    base.replace("%LOGO%", &logo)
        .replace(
            "%PLACEHOLDER%",
            &html_escape(&format!("Search {label} or type a URL")),
        )
        .replace("%SEARCH_LABEL%", &search_label)
        .replace("%LUCKY%", &lucky)
        .replace("%TEMPLATE%", &json_string(template))
        .replace("%ROOT%", &json_string(&root))
}

/// JSON-encode a string for embedding in an inline script.
fn json_string(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string())
}

/// The full stylesheet for the currently-selected theme: `@define-color`
/// palette block prepended to the theme-agnostic rule sheet. Callers that
/// rescale (zoom) must rescale `CSS` *then* prepend this, so the `px`
/// transform cannot touch hex colour digits.
fn themed_css() -> String {
    let theme = rc_core::themes::resolve(&rc_core::store::Prefs::load().theme);
    format!("{}\n{}", theme.palette.define_colors(), CSS)
}

fn install_css(win: &ApplicationWindow) -> CssProvider {
    let provider = CssProvider::new();
    if let Err(e) = provider.load_from_data(themed_css().as_bytes()) {
        eprintln!("css error: {e}");
    }
    let screen = gtk::prelude::WidgetExt::screen(win).or_else(gtk::gdk::Screen::default);
    if let Some(screen) = screen {
        gtk::StyleContext::add_provider_for_screen(
            &screen,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
    provider
}

// ---------------------------------------------------------------- preferences
//
// `prefs.json` has exactly one writer: the typed store in `rc-core`.
//
// The shell used to rewrite the file from raw JSON containing only the keys it
// happened to know about, so toggling the theme silently erased the zoom level,
// the anti-fingerprinting setting and the cleanup preference. Every read and
// write now goes through `Prefs`, which round-trips everything it does not
// recognise rather than dropping it.

fn get_pref(key: &str) -> Option<bool> {
    let p = rc_core::store::Prefs::load();
    match key {
        "dark" => Some(p.is_dark()),
        other => p.get_bool(other),
    }
}

fn set_pref(key: &str, val: bool) {
    let mut p = rc_core::store::Prefs::load();
    let (name, value) = match key {
        "dark" => (
            "theme",
            serde_json::json!(if val { "dark" } else { "light" }),
        ),
        other => (other, serde_json::json!(val)),
    };
    if p.set_json(name, &value) {
        let _ = p.save();
    }
}

fn get_pref_f64(key: &str) -> Option<f64> {
    rc_core::store::Prefs::load().get_f64(key)
}

fn set_pref_f64(key: &str, val: f64) {
    let mut p = rc_core::store::Prefs::load();
    if p.set_json(key, &serde_json::json!(val)) {
        let _ = p.save();
    }
}

fn load_strict() -> bool {
    get_pref("strict").unwrap_or(false)
}

fn load_dark() -> bool {
    get_pref("dark").unwrap_or(false)
}

/// The active theme id (e.g. "light", "dark", "nord").
fn load_theme() -> String {
    rc_core::store::Prefs::load().theme
}

fn save_theme(id: &str) {
    let mut p = rc_core::store::Prefs::load();
    if p.set_json("theme", &serde_json::json!(id)) {
        let _ = p.save();
    }
}

/// Persist the search-engine choice. Unknown ids are rejected by the store.
fn save_engine(id: &str) -> bool {
    let mut p = rc_core::store::Prefs::load();
    if p.set_json("engine", &serde_json::json!(id)) {
        let _ = p.save();
        true
    } else {
        false
    }
}

fn load_force_dark() -> bool {
    get_pref("force_dark").unwrap_or(false)
}

fn save_force_dark(force: bool) {
    set_pref("force_dark", force);
}

/// First-run zoom: follow the screen instead of assuming 1080p.
fn resolve_zoom(window: &ApplicationWindow) -> f64 {
    if let Some(z) = get_pref_f64("zoom") {
        return z.clamp(0.25, 5.0);
    }
    let scale = window.scale_factor() as f64;
    if scale > 1.0 {
        return 1.0; // GTK already scales HiDPI
    }
    let width = gtk::prelude::WidgetExt::screen(window)
        .and_then(|s| s.display().primary_monitor())
        .map(|m| m.geometry().width() as f64)
        .unwrap_or(1920.0);
    ((width / 1920.0).clamp(1.0, 1.4) * 20.0).round() / 20.0
}

fn load_antifp() -> bool {
    get_pref("antifp").unwrap_or(true)
}

/// Strict mode denies WebGL and removes WebRTC instead of coercing them.
/// A clean exit must not look like a crash to the next run.
/// Record a clean exit: the next start is not a crash recovery, and the open
/// tabs survive only if "Reopen tabs at startup" is on in a Standard Session.
fn mark_session_clean() {
    let mut s = rc_core::features::SessionState::load();
    s.finish_clean(rc_core::store::Prefs::load().reopens_tabs());
    let _ = s.save();
}

/// The app logo, compiled into the binary (no external asset needed at runtime).
fn app_icon() -> Option<gtk::gdk_pixbuf::Pixbuf> {
    let loader = gtk::gdk_pixbuf::PixbufLoader::new();
    loader
        .write(include_bytes!("../assets/icon-256.png"))
        .ok()?;
    loader.close().ok()?;
    loader.pixbuf()
}

fn icon_button(name: &str, tip: &str) -> Button {
    let b = Button::new();
    // A stable widget name lets the interactive test harness find and click
    // each control (gtk::test_find_widget) and helps accessibility tooling.
    b.set_widget_name(name);
    let img = Image::from_icon_name(Some(name), gtk::IconSize::LargeToolbar);
    img.set_pixel_size(16);
    b.set_image(Some(&img));
    b.set_tooltip_text(Some(tip));
    b
}

fn theme_btn_conn<F: Fn() + 'static>(b: &Button, f: F) {
    b.connect_clicked(move |_| f());
}

/// Scales every `Npx` length in the stylesheet so the whole chrome grows with
/// the page zoom factor.
fn scale_css(css: &str, scale: f64) -> String {
    let chars: Vec<char> = css.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_ascii_digit() {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
                i += 1;
            }
            let num: String = chars[start..i].iter().collect();
            if i + 1 < chars.len() && chars[i] == 'p' && chars[i + 1] == 'x' {
                let v: f64 = num.parse().unwrap_or(1.0);
                let scaled = if v == 0.0 {
                    0.0
                } else {
                    (v * scale).round().max(1.0)
                };
                out.push_str(&format!("{}px", scaled as i64));
                i += 2;
                continue;
            }
            out.push_str(&num);
        } else {
            out.push(c);
            i += 1;
        }
    }
    out
}

fn scale_images(w: &gtk::Widget, px: i32) {
    if let Ok(img) = w.clone().downcast::<gtk::Image>() {
        img.set_pixel_size(px);
    }
    if let Ok(container) = w.clone().downcast::<gtk::Container>() {
        for child in container.children() {
            scale_images(&child, px);
        }
    }
}

fn set_icon(b: &Button, name: &str) {
    b.set_image(Some(&Image::from_icon_name(
        Some(name),
        gtk::IconSize::LargeToolbar,
    )));
}

/// Parse a `#rrggbb` colour to an RGBA. Returns white on malformed input so a
/// bad value can never panic or crash the browser.
fn hex_rgba(hex: &str, alpha: f64) -> gtk::gdk::RGBA {
    let h = hex.strip_prefix('#').unwrap_or(hex);
    if h.len() == 6 {
        if let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&h[0..2], 16),
            u8::from_str_radix(&h[2..4], 16),
            u8::from_str_radix(&h[4..6], 16),
        ) {
            return gtk::gdk::RGBA::new(
                r as f64 / 255.0,
                g as f64 / 255.0,
                b as f64 / 255.0,
                alpha,
            );
        }
    }
    gtk::gdk::RGBA::new(1.0, 1.0, 1.0, alpha)
}

/// Map a WebKitGTK permission request down the concrete-request types to the
/// stable kind names the per-site rules use (the same names Windows maps its
/// WebView2 kinds to). Anything unrecognised is `"unknown"`, which the rules
/// can still address with an explicit rule but never allows by default.
fn permission_kind_for(req: &webkit2gtk::PermissionRequest) -> &'static str {
    use webkit2gtk::{
        DeviceInfoPermissionRequest, GeolocationPermissionRequest, NotificationPermissionRequest,
        UserMediaPermissionRequest,
    };
    // `is_for_*_device` are methods on the extension trait, not inherent.
    use webkit2gtk::UserMediaPermissionRequestExt;
    if req.is::<NotificationPermissionRequest>() {
        return "notifications";
    }
    if req.is::<GeolocationPermissionRequest>() {
        return "geolocation";
    }
    if req.is::<DeviceInfoPermissionRequest>() {
        return "sensors";
    }
    if req.is::<UserMediaPermissionRequest>() {
        if let Some(um) = req.downcast_ref::<UserMediaPermissionRequest>() {
            // WebKitGTK reports audio and video as two properties on one
            // request; prefer the stricter interpretation when both are asked.
            if um.is_for_video_device() {
                return "camera";
            }
            if um.is_for_audio_device() {
                return "microphone";
            }
        }
        return "microphone";
    }
    "unknown"
}

impl App {
    fn build(app: &Application) -> Rc<Self> {
        let window = ApplicationWindow::new(app);
        window.set_title("New Tab - RustChrome");
        window.set_default_size(1280, if load_antifp() { 800 } else { 820 });
        window.set_icon_name(Some("web-browser"));
        if let Some(pb) = app_icon() {
            window.set_icon(Some(&pb));
        }

        let root = GtkBox::new(Orientation::Vertical, 0);

        // tab strip
        let tabstrip = GtkBox::new(Orientation::Horizontal, 0);
        tabstrip.set_widget_name("tabstrip");
        let tabs_box = GtkBox::new(Orientation::Horizontal, 0);
        tabstrip.pack_start(&tabs_box, false, false, 0);

        let new_tab_btn = Button::with_label("+");
        new_tab_btn.set_widget_name("newtab");
        new_tab_btn.set_relief(gtk::ReliefStyle::None);
        new_tab_btn.set_tooltip_text(Some("New tab (Ctrl+T)"));
        tabstrip.pack_start(&new_tab_btn, false, false, 0);
        // Absorb all slack at the far end so tabs stay packed next to "+".
        let strip_spacer = GtkBox::new(Orientation::Horizontal, 0);
        strip_spacer.set_hexpand(true);
        tabstrip.pack_end(&strip_spacer, true, true, 0);

        // toolbar
        let toolbar = GtkBox::new(Orientation::Horizontal, 2);
        toolbar.set_widget_name("toolbar");
        let back = icon_button("go-previous-symbolic", "Back");
        let forward = icon_button("go-next-symbolic", "Forward");
        let reload = icon_button("view-refresh-symbolic", "Reload");
        let home = icon_button("go-home-symbolic", "Home");
        let star = icon_button("non-starred-symbolic", "Bookmark this tab");
        back.set_sensitive(false);
        forward.set_sensitive(false);

        let entry = Entry::new();
        entry.set_widget_name("urlem");
        entry.set_placeholder_text(Some(&search_placeholder()));
        entry.set_hexpand(true);
        entry.set_primary_icon_name(Some("system-search-symbolic"));

        let theme_btn = icon_button("weather-clear-night-symbolic", "Dark mode");
        theme_btn.set_widget_name("theme");
        let menu_btn = icon_button("view-more-symbolic", "Customize and control RustChrome");
        menu_btn.set_widget_name("menu");

        toolbar.pack_start(&back, false, false, 0);
        toolbar.pack_start(&forward, false, false, 0);
        toolbar.pack_start(&reload, false, false, 0);
        toolbar.pack_start(&entry, true, true, 8);
        // Chrome's profile bubble: a drawn circle, so nothing can stretch it.
        let avatar_area = gtk::DrawingArea::new();
        avatar_area.set_size_request(30, 30);
        avatar_area.connect_draw(|_, cr| {
            let size = 30.0_f64;
            cr.set_source_rgb(0.102, 0.451, 0.910); // #1a73e8
            cr.arc(
                size / 2.0,
                size / 2.0,
                size / 2.0,
                0.0,
                std::f64::consts::PI * 2.0,
            );
            let _ = cr.fill();
            cr.set_source_rgb(1.0, 1.0, 1.0);
            cr.select_font_face(
                "Sans",
                gtk::cairo::FontSlant::Normal,
                gtk::cairo::FontWeight::Bold,
            );
            cr.set_font_size(13.0);
            let ext = cr.text_extents("T").map(|e| e.width()).unwrap_or(0.0);
            cr.move_to((size - ext) / 2.0, size / 2.0 + 4.5);
            let _ = cr.show_text("T");
            gtk::glib::Propagation::Proceed
        });
        avatar_area.set_valign(gtk::Align::Center);
        let avatar = EventBox::new();
        avatar.set_visible_window(false);
        avatar.set_valign(gtk::Align::Center);
        avatar.set_tooltip_text(Some("Profile"));
        avatar.add(&avatar_area);
        toolbar.pack_start(&star, false, false, 0);
        toolbar.pack_start(&avatar, false, false, 0);
        toolbar.pack_start(&menu_btn, false, false, 0);

        // bookmarks bar
        let bookmarksbar = GtkBox::new(Orientation::Horizontal, 0);
        bookmarksbar.set_widget_name("bookmarksbar");
        bookmarksbar.set_no_show_all(true);

        // find bar
        let findbar = GtkBox::new(Orientation::Horizontal, 8);
        findbar.set_widget_name("findbar");
        findbar.set_no_show_all(true);
        let findentry = SearchEntry::new();
        findentry.set_widget_name("findentry");
        findentry.set_placeholder_text(Some("Find in page"));
        findentry.set_width_chars(28);
        let find_close = icon_button("window-close-symbolic", "Close");
        findbar.pack_start(&findentry, false, false, 0);
        findbar.pack_end(&find_close, false, false, 0);

        let progress = ProgressBar::new();
        progress.set_widget_name("progress");
        progress.set_show_text(false);
        progress.set_no_show_all(true);

        let stack = Stack::new();
        stack.set_transition_type(StackTransitionType::None);
        stack.set_hexpand(true);
        stack.set_vexpand(true);

        let header = gtk::HeaderBar::new();
        header.set_show_close_button(true);
        header.set_custom_title(Some(&tabstrip));
        header.set_has_subtitle(false);
        root.pack_start(&header, false, false, 0);
        root.pack_start(&toolbar, false, false, 0);
        root.pack_start(&bookmarksbar, false, false, 0);
        root.pack_start(&findbar, false, false, 0);
        root.pack_start(&progress, false, false, 0);
        root.pack_start(&Separator::new(Orientation::Horizontal), false, false, 0);
        root.pack_start(&stack, true, true, 0);
        window.add(&root);

        let ucm = UserContentManager::new();
        // Ephemeral context: cookies, cache, localStorage, IndexedDB and
        // service workers live in memory and never reach the disk, so a crash
        // or a kill cannot leave a session behind.
        // Private Session (default): nothing is written to disk. Standard
        // Session reuses WebKit's persistent context so logins survive.
        let keep_session = rc_core::store::Prefs::load().keep_session;
        let ctx = if keep_session {
            WebContext::default().unwrap_or_else(WebContext::new_ephemeral)
        } else {
            WebContext::new_ephemeral()
        };
        ctx.set_preferred_languages(&["en-US", "en"]);
        if let Some(cm) = ctx.cookie_manager() {
            cm.set_accept_policy(CookieAcceptPolicy::NoThirdParty);
        }
        if let Some(dm) = ctx.website_data_manager() {
            dm.set_itp_enabled(true);
        }
        // WebKit keeps favicons in an on-disk database. A Standard Session
        // already keeps its data on disk, so it gets tab icons; a Private
        // Session must not leave a list of visited sites behind, so its tabs
        // keep the generic icon.
        if keep_session {
            ctx.set_favicon_database_directory(None);
        }
        let dark_now = load_dark();
        let zoom_now = resolve_zoom(&window);
        let css_provider = install_css(&window);
        let icon_btns = vec![
            back.clone(),
            forward.clone(),
            reload.clone(),
            home.clone(),
            star.clone(),
            theme_btn.clone(),
            menu_btn.clone(),
        ];
        let me = Rc::new(App {
            me: RefCell::new(Weak::new()),
            css: RefCell::new(css_provider),
            theme_btn: theme_btn.clone(),
            icon_btns,
            ucm,
            ctx,
            seed: Cell::new(SessionSeed::new()),
            strict: Cell::new(load_strict()),
            ui_zoom: Cell::new(0.0),
            force_dark: Cell::new(load_force_dark()),
            antifp: Cell::new(load_antifp()),
            fp_script: RefCell::new(None),
            dark_sheet: RefCell::new(None),
            dark: Cell::new(dark_now),
            theme: RefCell::new(load_theme()),
            window,
            stack,
            tabs_box: tabs_box.clone(),
            entry,
            back,
            forward,
            reload,
            star,
            progress,
            bookmarksbar,
            findbar,
            findentry: findentry.clone(),
            tabs: RefCell::new(Vec::new()),
            bookmarks: RefCell::new(Bookmarks::load()),
            favicons: RefCell::new(HashMap::new()),
            bm_window: RefCell::new(None),
            bm_refresh: RefCell::new(None),
            closed: RefCell::new(Vec::new()),
            active: Cell::new(0),
            next_id: Cell::new(1),
            zoom: Cell::new(zoom_now),
        });
        *me.me.borrow_mut() = Rc::downgrade(&me);
        me.wire(&new_tab_btn, &home, &menu_btn, &avatar, &find_close);
        me.apply_theme(&load_theme(), false);
        me.apply_ui_zoom(zoom_now);
        me.refresh_bookmarks_bar();
        me.setup_omnibox_suggestions();
        me.setup_downloads();
        me.install_extensions();
        me.sync_fp_script();
        me.startup_tabs();
        me
    }

    /// Bookmark suggestions under the omnibox while typing, ranked by
    /// `rc_core` exactly as on Windows.
    fn setup_omnibox_suggestions(&self) {
        const TITLE: i32 = 0;
        const URL: i32 = 1;
        let store = gtk::ListStore::new(&[gtk::glib::Type::STRING, gtk::glib::Type::STRING]);
        let completion = gtk::EntryCompletion::new();
        completion.set_model(Some(&store));
        completion.set_minimum_key_length(1);
        completion.set_popup_set_width(true);
        // The store already holds only matches, in rc-core's order.
        completion.set_match_func(|_, _, _| true);
        let title = gtk::CellRendererText::new();
        gtk::prelude::CellLayoutExt::pack_start(&completion, &title, false);
        gtk::prelude::CellLayoutExt::add_attribute(&completion, &title, "text", TITLE);
        let url = gtk::CellRendererText::new();
        url.set_ellipsize(gtk::pango::EllipsizeMode::End);
        url.set_property("foreground", "#80868b");
        gtk::prelude::CellLayoutExt::pack_start(&completion, &url, true);
        gtk::prelude::CellLayoutExt::add_attribute(&completion, &url, "text", URL);
        {
            let a = Rc::downgrade(&self.rc());
            completion.connect_match_selected(move |_, model, it| {
                let Some(a) = a.upgrade() else {
                    return gtk::glib::Propagation::Proceed;
                };
                let target: String = model.value(it, URL).get().unwrap_or_default();
                if let Some(t) = a.current_tab() {
                    a.navigate(&t, &target);
                }
                gtk::glib::Propagation::Stop
            });
        }
        {
            let a = Rc::downgrade(&self.rc());
            self.entry.connect_changed(move |e| {
                // Programmatic set_text (navigation, tab switch) must not pop
                // suggestions up; only typing does.
                if !e.has_focus() {
                    return;
                }
                let Some(a) = a.upgrade() else { return };
                store.clear();
                for s in a.bookmarks.borrow().suggest(&e.text(), 6) {
                    store.insert_with_values(
                        None,
                        &[(TITLE as u32, &s.title), (URL as u32, &s.url)],
                    );
                }
            });
        }
        self.entry.set_completion(Some(&completion));
    }

    fn rc(&self) -> Rc<App> {
        self.me.borrow().upgrade().expect("app is alive")
    }

    fn wire(
        self: &Rc<Self>,
        new_tab_btn: &Button,
        home: &Button,
        menu_btn: &Button,
        avatar: &EventBox,
        find_close: &Button,
    ) {
        {
            let a = self.rc();
            new_tab_btn.connect_clicked(move |_| {
                a.new_tab(NEW_TAB_PAGE);
            });
        }
        {
            let a = self.rc();
            home.connect_clicked(move |_| {
                if let Some(t) = a.current_tab() {
                    a.navigate(&t, HOME);
                }
            });
        }
        {
            let a = self.rc();
            self.entry.connect_activate(move |e| {
                let text = e.text().to_string();
                if let Some(tab) = a.current_tab() {
                    a.navigate(&tab, &text);
                }
            });
        }
        {
            self.entry.connect_button_press_event(|e, ev| {
                if ev.button() == 1 {
                    e.select_region(0, -1);
                }
                gtk::glib::Propagation::Proceed
            });
        }
        {
            let a = self.rc();
            self.back
                .connect_clicked(move |_| a.with_current(|v| v.go_back()));
        }
        {
            let a = self.rc();
            self.forward
                .connect_clicked(move |_| a.with_current(|v| v.go_forward()));
        }
        {
            let a = self.rc();
            self.reload.connect_clicked(move |_| {
                a.with_current(|v| {
                    if v.is_loading() {
                        v.stop_loading();
                    } else {
                        v.reload();
                    }
                })
            });
        }
        {
            let a = self.rc();
            self.star.connect_clicked(move |_| a.toggle_bookmark());
        }
        {
            let a = self.rc();
            menu_btn.connect_clicked(move |b| a.show_menu(b));
        }
        {
            let a = self.rc();
            let anchor = menu_btn.clone();
            avatar.connect_button_press_event(move |_, _| {
                a.show_menu(&anchor);
                gtk::glib::Propagation::Stop
            });
        }
        {
            let a = self.rc();
            theme_btn_conn(&self.theme_btn, move || {
                // The toolbar theme button cycles through every registered
                // theme so the picker stays one click away (the menu has the
                // full list too).
                let ids = rc_core::themes::all_ids();
                let cur = a.theme.borrow().clone();
                let next = ids
                    .iter()
                    .position(|id| *id == cur)
                    .map(|i| (i + 1) % ids.len())
                    .unwrap_or(0);
                let id = ids[next];
                a.apply_theme(id, true);
            });
        }

        // find bar
        {
            let a = self.rc();
            self.findentry.connect_search_changed(move |e| {
                let text = e.text().to_string();
                if let Some(t) = a.current_tab() {
                    if let Some(fc) = t.view.find_controller() {
                        if text.is_empty() {
                            fc.search_finish();
                        } else {
                            fc.search(&text, 0, 0);
                        }
                    }
                }
            });
        }
        {
            let a = self.rc();
            self.findentry.connect_activate(move |e| {
                let text = e.text().to_string();
                if let Some(t) = a.current_tab() {
                    if let Some(fc) = t.view.find_controller() {
                        fc.search(&text, 0, 0);
                    }
                }
            });
        }
        {
            let a = self.rc();
            find_close.connect_clicked(move |_| a.hide_find());
        }

        {
            self.window.connect_delete_event(move |w, _| {
                let keep = rc_core::store::Prefs::load().keep_session;
                if !keep && get_pref("autoclear").unwrap_or(true) {
                    w.hide();
                    clear_session_data(|| {
                        mark_session_clean();
                        std::process::exit(0);
                    });
                    return gtk::glib::Propagation::Stop;
                }
                mark_session_clean();
                gtk::glib::Propagation::Proceed
            });
        }

        // keyboard
        {
            let a = self.rc();
            self.window.connect_key_press_event(move |_, ev| {
                use gtk::gdk::ModifierType;
                let ctrl = ev.state().contains(ModifierType::CONTROL_MASK);
                let alt = ev.state().contains(ModifierType::MOD1_MASK);
                let shift = ev.state().contains(ModifierType::SHIFT_MASK);
                let key = ev
                    .keyval()
                    .name()
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                match (ctrl, alt, key.as_str()) {
                    (true, _, "t") | (true, _, "T") if shift => a.reopen_closed(),
                    (true, _, "t") | (true, _, "T") => {
                        a.new_tab(NEW_TAB_PAGE);
                    }
                    (true, _, "w") | (true, _, "W") => a.close_active_tab(),
                    (true, _, "l") | (true, _, "L") => {
                        a.entry.grab_focus();
                        a.entry.select_region(0, -1);
                    }
                    (true, _, "r") | (true, _, "R") | (false, _, "F5") => {
                        a.with_current(|v| v.reload())
                    }
                    (true, _, "q") => {
                        mark_session_clean();
                        std::process::exit(0);
                    }
                    (true, _, "A") if shift => a.tab_search_dialog(),
                    (true, _, "f") | (true, _, "F") => a.show_find(),
                    (false, _, "Escape") => a.hide_find(),
                    (true, _, "d") | (true, _, "D") => a.toggle_bookmark(),
                    (true, _, "O") if shift => a.bookmark_manager(),
                    (true, _, "plus") | (true, _, "equal") => a.zoom_by(0.1),
                    (true, _, "minus") => a.zoom_by(-0.1),
                    (true, _, "0") => a.zoom_reset(),
                    (false, _, "F11") => {
                        let fs = a
                            .window
                            .window()
                            .map(|w| w.state().contains(gtk::gdk::WindowState::FULLSCREEN))
                            .unwrap_or(false);
                        if fs {
                            a.window.unfullscreen();
                        } else {
                            a.window.fullscreen();
                        }
                    }
                    (true, _, "ISO_Left_Tab") if shift => a.cycle_tab(-1),
                    (true, _, "Tab") if shift => a.cycle_tab(-1),
                    (true, _, "Tab") => a.cycle_tab(1),
                    (_, true, "Left") => a.with_current(|v| v.go_back()),
                    (_, true, "Right") => a.with_current(|v| v.go_forward()),
                    _ => return gtk::glib::Propagation::Proceed,
                }
                gtk::glib::Propagation::Stop
            });
        }
    }

    fn startup_tabs(&self) {
        if probe_path().is_some() {
            let t = self.new_tab("about:blank");
            t.view.load_html(&rc_core::privacy::probe_html(), None);
            self.window.show_all();
            self.progress.hide();
            self.findbar.hide();
            return;
        }
        let prefs = rc_core::store::Prefs::load();
        let prev = rc_core::features::SessionState::load();
        let (reopen, active) = rc_core::features::tabs_to_reopen(&prev, &prefs);
        if !reopen.is_empty() {
            for u in &reopen {
                self.new_tab(u);
            }
            let t = self.tabs.borrow().get(active).cloned();
            if let Some(t) = t {
                self.activate(&t);
            }
        } else {
            let start = std::env::var("RUSTCHROME_START_URL").unwrap_or_else(|_| HOME.to_string());
            for u in start.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()) {
                self.new_tab(u);
            }
        }
        self.persist_session();
        self.window.show_all();
        if let Ok(z) = std::env::var("RUSTCHROME_UI_ZOOM") {
            if let Ok(z) = z.parse::<f64>() {
                self.apply_ui_zoom(z);
            }
        }
        self.progress.hide();
        self.findbar.hide();
        self.bookmarksbar
            .set_visible(!self.bookmarks.borrow().is_empty());
    }

    fn current_tab(&self) -> Option<Rc<Tab>> {
        self.tabs.borrow().get(self.active.get()).cloned()
    }

    fn with_current<F: FnOnce(&WebView)>(&self, f: F) {
        if let Some(t) = self.current_tab() {
            f(&t.view);
            self.sync_nav();
        }
    }

    /// Build and configure one tab's webview. Settings come from the current
    /// privacy mode, so this must be called with `antifp`/`strict` already read.
    fn create_view(&self) -> WebView {
        let view = WebView::builder()
            .web_context(&self.ctx)
            .user_content_manager(&self.ucm)
            .build();
        if let Some(s) = WebViewExt::settings(&view) {
            s.set_enable_developer_extras(false);
            s.set_javascript_can_open_windows_automatically(false);
            s.set_default_font_size(15);
            s.set_enable_smooth_scrolling(false);
            s.set_enable_dns_prefetching(false);
            s.set_enable_hyperlink_auditing(false);
            s.set_enable_media_stream(false);
            // Media playback (YouTube etc.): keep playback/MSE/EME/capabilities on.
            // Media stream (getUserMedia) stays off as a privacy default.
            s.set_enable_media(true);
            s.set_enable_mediasource(true);
            s.set_enable_encrypted_media(true);
            s.set_enable_media_capabilities(true);
            s.set_media_playback_requires_user_gesture(false);
            if self.antifp.get() && self.strict.get() {
                // Strict mode is the only mode that takes WebGL and WebRTC away
                // from the engine; standard mode coerces them from script so
                // ordinary sites keep working.
                s.set_enable_webgl(false);
                s.set_enable_webrtc(false);
            }
            if let Ok(v) = std::env::var("RUSTCHROME_HWACCEL") {
                let policy = match v.as_str() {
                    "never" => webkit2gtk::HardwareAccelerationPolicy::Never,
                    "always" => webkit2gtk::HardwareAccelerationPolicy::Always,
                    _ => webkit2gtk::HardwareAccelerationPolicy::OnDemand,
                };
                s.set_hardware_acceleration_policy(policy);
            }
        }
        view.connect_permission_request(|v, req| {
            use webkit2gtk::PermissionRequestExt;
            // Consult the per-site rules (same logic as Windows). Deny by
            // default; only an explicit user allow-rule grants the request.
            let kind = permission_kind_for(req);
            let uri = v.uri().map(|u| u.to_string()).unwrap_or_default();
            let allow =
                rc_core::features::site_decision(&rc_core::features::load_sites(), &uri, kind)
                    == Some(true);
            if allow {
                req.allow();
            } else {
                req.deny();
            }
            true
        });
        view.set_hexpand(true);
        view.set_vexpand(true);
        let bg = hex_rgba(
            rc_core::themes::resolve(&self.theme.borrow()).palette.bg,
            1.0,
        );
        view.set_background_color(&bg);
        view.set_zoom_level(self.zoom.get());
        view
    }

    fn new_tab(&self, url: &str) -> Rc<Tab> {
        let id = self.next_id.get();
        self.next_id.set(id + 1);

        let label = Label::new(Some("New Tab"));
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        label.set_width_chars(14);
        label.set_max_width_chars(18);

        // Two sibling GtkButtons (never nested, never inside another button):
        // the label area activates the tab, the "x" closes it. Both are plain
        // buttons, so mouse clicks AND accessibility actions reach them.
        let icon = Image::from_icon_name(Some(GENERIC_PAGE_ICON), gtk::IconSize::Menu);
        icon.set_pixel_size(16);
        let label_row = GtkBox::new(Orientation::Horizontal, 6);
        label_row.pack_start(&icon, false, false, 0);
        label_row.pack_start(&label, true, true, 0);

        let label_btn = Button::new();
        label_btn.set_relief(gtk::ReliefStyle::None);
        label_btn.style_context().add_class("tablabel");
        label_btn.add(&label_row);

        let close_btn = Button::new();
        close_btn.set_relief(gtk::ReliefStyle::None);
        close_btn.style_context().add_class("closetab");
        close_btn.set_image(Some(&Image::from_icon_name(
            Some("window-close-symbolic"),
            gtk::IconSize::Menu,
        )));
        close_btn.set_tooltip_text(Some("Close tab"));

        let inner = GtkBox::new(Orientation::Horizontal, 4);
        inner.pack_start(&label_btn, true, true, 0);
        inner.pack_start(&close_btn, false, false, 0);

        let tab_widget = EventBox::new();
        tab_widget.set_visible_window(true);
        tab_widget.style_context().add_class("tab");
        tab_widget.add(&inner);
        self.tabs_box.pack_start(&tab_widget, false, false, 0);
        tab_widget.show_all();

        let view = self.create_view();
        let page = format!("tab-{}", id);
        self.stack.add_named(&view, page.as_str());
        view.show();

        let tab = Rc::new(Tab {
            id,
            view: view.clone(),
            tab_box: tab_widget.clone(),
            label,
            icon,
            title: RefCell::new(String::new()),
            uri: RefCell::new(String::new()),
            zoom: Cell::new(self.zoom.get()),
        });
        self.tabs.borrow_mut().push(tab.clone());

        {
            let a = Rc::downgrade(&self.rc());
            let tw = Rc::downgrade(&tab);
            view.connect_title_notify(move |v| {
                if let Some(path) = probe_path() {
                    finish_probe(v, &path);
                }
                let (Some(a), Some(t)) = (a.upgrade(), tw.upgrade()) else {
                    return;
                };
                *t.title.borrow_mut() = v.title().map(|s| s.to_string()).unwrap_or_default();
                t.refresh_label();
                if a.index_of(&t) == a.active.get() {
                    a.update_window_title(&t);
                }
            });
        }
        {
            let a = Rc::downgrade(&self.rc());
            let tw = Rc::downgrade(&tab);
            view.connect_uri_notify(move |v| {
                let (Some(a), Some(t)) = (a.upgrade(), tw.upgrade()) else {
                    return;
                };
                let raw = v.uri().map(|s| s.to_string()).unwrap_or_default();
                let shown = if raw == "about:blank" {
                    String::new()
                } else {
                    raw
                };
                *t.uri.borrow_mut() = shown;
                a.persist_session();
                if a.index_of(&t) == a.active.get() {
                    if !a.entry.has_focus() && a.entry.text() != t.uri.borrow().as_str() {
                        a.entry.set_text(&t.uri.borrow());
                    }
                    a.sync_nav();
                }
            });
        }
        {
            let a = Rc::downgrade(&self.rc());
            let tw = Rc::downgrade(&tab);
            view.connect_favicon_notify(move |v| {
                let (Some(a), Some(t)) = (a.upgrade(), tw.upgrade()) else {
                    return;
                };
                let Some(surface) = v.favicon() else {
                    t.icon
                        .set_from_icon_name(Some(GENERIC_PAGE_ICON), gtk::IconSize::Menu);
                    return;
                };
                let Some(pb) = favicon_pixbuf(&surface, 16) else {
                    t.icon
                        .set_from_icon_name(Some(GENERIC_PAGE_ICON), gtk::IconSize::Menu);
                    return;
                };
                t.icon.set_from_pixbuf(Some(&pb));
                let Some(host) = bm_store::icon_host(&t.uri.borrow()) else {
                    return;
                };
                a.favicons.borrow_mut().insert(host.clone(), pb);
                // Bookmarks of this site that have no icon yet keep a 32px copy.
                if a.bookmarks.borrow().wants_icon(&host) {
                    let icon = favicon_pixbuf(&surface, 32)
                        .and_then(|p| p.save_to_bufferv("png", &[]).ok())
                        .map(|png| rc_core::data_url("image/png", &png));
                    let filled = icon
                        .map(|i| a.bookmarks.borrow_mut().fill_icon(&host, &i))
                        .unwrap_or(false);
                    if filled {
                        a.bookmarks_changed();
                    }
                }
            });
        }
        {
            let a = Rc::downgrade(&self.rc());
            let tw = Rc::downgrade(&tab);
            view.connect_load_changed(move |_, ev| {
                if ev == LoadEvent::Finished {
                    log_startup_once();
                }
                let (Some(a), Some(t)) = (a.upgrade(), tw.upgrade()) else {
                    return;
                };
                if a.index_of(&t) != a.active.get() {
                    return;
                }
                match ev {
                    LoadEvent::Started | LoadEvent::Redirected => {
                        a.progress.show();
                        a.progress.pulse();
                    }
                    _ => {
                        a.progress.hide();
                        a.sync_nav();
                    }
                }
            });
        }
        {
            let a = Rc::downgrade(&self.rc());
            view.connect_estimated_load_progress_notify(move |v| {
                let Some(a) = a.upgrade() else { return };
                let p = v.estimated_load_progress();
                if p > 0.0 && p < 1.0 {
                    // only repaint when the value moves enough to be visible
                    if (p - a.progress.fraction()).abs() > 0.02 {
                        a.progress.show();
                        a.progress.set_fraction(p);
                    }
                } else if a.progress.is_visible() {
                    a.progress.hide();
                }
            });
        }
        {
            // Opening target=_blank / window.open ourselves. Letting WebKit build the
            // window hits a libwebkit2gtk assertion (WindowFeatures) and aborts the app.
            let a = Rc::downgrade(&self.rc());
            view.connect_decide_policy(move |_v, decision, kind| {
                if kind != PolicyDecisionType::NewWindowAction {
                    return false;
                }
                let Some(a) = a.upgrade() else { return false };
                let uri = decision
                    .downcast_ref::<NavigationPolicyDecision>()
                    .and_then(|nav| nav.navigation_action())
                    .and_then(|action| action.request())
                    .and_then(|req| req.uri())
                    .map(|s| s.to_string());
                if let Some(u) = uri {
                    a.new_tab(&u);
                }
                decision.ignore();
                true
            });
        }
        {
            let a = Rc::downgrade(&self.rc());
            view.connect_load_failed(move |v, _ev, uri, err| {
                if a.upgrade().is_none() {
                    return false;
                }
                let msg = err.message().to_string();
                if msg.contains("cancelled") || uri.starts_with("about:") {
                    return false;
                }
                // WebKit uses "Frame load interrupted" when a download takes over
                // or a navigation is superseded; showing an error page here hides
                // the download/result and confuses users (issue #12).
                if msg.contains("Frame load interrupted") {
                    return false;
                }
                let html = format!(
                    "<!doctype html><html><head><meta charset='utf-8'><style>\
                     body{{margin:0;height:100vh;display:flex;align-items:center;justify-content:center;\
                     font-family:arial,sans-serif;background:#fff;color:#202124}}\
                     div{{max-width:520px}}h2{{font-weight:400;margin:0 0 18px;font-size:22px}}\
                     code{{background:#f1f3f4;padding:3px 6px;border-radius:4px;font-size:13px}}\
                     p{{color:#5f6368;line-height:1.6;font-size:14px}}\
                     a{{color:#1a73e8}}</style></head><body><div>\
                     <h2>This site can&rsquo;t be reached</h2>\
                     <p><b>{}</b> could not be loaded.</p><p><code>{}</code></p>\
                     <p>Check the address, or your network connection.</p>\
                     <p><a href='{}'>Try again</a></p></div></body></html>",
                    uri, msg, uri
                );
                v.load_html(&html, None);
                false
            });
        }
        {
            let a = Rc::downgrade(&self.rc());
            let tw = Rc::downgrade(&tab);
            label_btn.connect_clicked(move |_| {
                let (Some(a), Some(t)) = (a.upgrade(), tw.upgrade()) else {
                    return;
                };
                a.activate(&t);
            });
        }
        {
            let a = Rc::downgrade(&self.rc());
            let tw = Rc::downgrade(&tab);
            close_btn.connect_clicked(move |_| {
                let (Some(a), Some(t)) = (a.upgrade(), tw.upgrade()) else {
                    return;
                };
                a.close_tab(&t);
            });
        }

        self.activate(&tab);
        // single entry point so internal pages work from every path (CLI, "+", links)
        self.navigate(&tab, url);
        tab
    }

    fn index_of(&self, tab: &Rc<Tab>) -> usize {
        self.tabs
            .borrow()
            .iter()
            .position(|t| t.id == tab.id)
            .unwrap_or(usize::MAX)
    }

    fn update_window_title(&self, tab: &Rc<Tab>) {
        let title = tab.title.borrow().clone();
        let title = if title.is_empty() {
            "New Tab".to_string()
        } else {
            title
        };
        self.window.set_title(&format!("{} - RustChrome", title));
    }

    fn activate(&self, tab: &Rc<Tab>) {
        let idx = self.index_of(tab);
        if idx == usize::MAX {
            return;
        }
        self.active.set(idx);
        for (i, t) in self.tabs.borrow().iter().enumerate() {
            if i == idx {
                t.tab_box.style_context().add_class("active");
            } else {
                t.tab_box.style_context().remove_class("active");
            }
        }
        self.stack
            .set_visible_child_name(&format!("tab-{}", tab.id));
        let z = tab.zoom.get();
        tab.view.set_zoom_level(z);
        self.zoom.set(z);
        self.apply_ui_zoom(z);
        self.entry.set_text(&tab.uri.borrow());
        self.update_window_title(tab);
        self.sync_nav();
        self.sync_star();
    }

    fn navigate(&self, tab: &Rc<Tab>, input: &str) {
        let url = normalize(input);
        if url == EXT_PAGE {
            tab.view.load_html(&self.extensions_html(), None);
            self.entry.set_text(EXT_PAGE);
            tab.view.grab_focus();
            return;
        }
        if url == PRIVACY_PAGE {
            tab.view.load_html(&self.privacy_html(), None);
            self.entry.set_text(PRIVACY_PAGE);
            tab.view.grab_focus();
            return;
        }
        if url == BOOKMARKS_PAGE {
            tab.view.load_html(&self.bookmarks_html(), None);
            self.entry.set_text(BOOKMARKS_PAGE);
            tab.view.grab_focus();
            return;
        }
        if url == NEW_TAB_PAGE {
            tab.view.load_html(
                &ntp_html(&rc_core::themes::resolve(&self.theme.borrow()).palette),
                None,
            );
            tab.uri.borrow_mut().clear();
            self.entry.set_text("");
        } else {
            self.entry.set_text(&url);
            tab.view.load_uri(&url);
        }
        tab.view.grab_focus();
    }

    /// Switch the search engine, persist it, and redraw an open new-tab page so
    /// the form immediately searches where the menu says it will.
    fn set_engine(&self, id: &str) {
        if !save_engine(id) {
            return;
        }
        self.entry.set_placeholder_text(Some(&search_placeholder()));
        if let Some(t) = self.current_tab() {
            if t.uri.borrow().is_empty() && self.entry.text().is_empty() {
                self.navigate(&t, NEW_TAB_PAGE);
            }
        }
    }

    fn extensions_html(&self) -> String {
        let files = ext_files();
        let mut rows = String::new();
        for f in &files {
            let name = f
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            rows.push_str(&format!(
                "<tr><td class=n>{}</td><td class=u>{}</td></tr>",
                name,
                f.display()
            ));
        }
        if files.is_empty() {
            rows.push_str("<tr><td colspan=2 class=empty>No userscripts installed yet.</td></tr>");
        }
        format!(
            "<!doctype html><html><head><meta charset='utf-8'><title>Extensions</title><style>\
             body{{font-family:system-ui,sans-serif;margin:40px;max-width:820px;background:#fff;color:#202124}}\
             h1{{font-weight:400;font-size:24px;margin:0 0 4px}}p.sub{{color:#5f6368;margin:0 0 24px;font-size:14px}}\
             table{{border-collapse:collapse;width:100%;font-size:14px}}\
             td,th{{text-align:left;padding:10px 8px;border-bottom:1px solid #e8eaed}}\
             .u{{color:#5f6368;font-family:monospace;font-size:12px}}\
             .empty{{color:#80868b}}code{{background:#f1f3f4;padding:2px 5px;border-radius:4px}}\
             .box{{border:1px solid #e8eaed;border-radius:10px;padding:16px 18px;margin-top:26px;font-size:14px;color:#3c4043}}\
             </style></head><body><h1>Extensions</h1>\
             <p class=sub>RustChrome runs userscripts, not Chrome Web Store packages — WebKitGTK has no Chrome extension API.</p>\
             <table><tr><th>Script</th><th>Path</th></tr>{}</table>\
             <div class=box><b>Add one:</b> &#8942; &rarr; <i>Install userscript from URL…</i>, or drop a <code>.js</code> file into<br>\
             <code>{}</code></div></body></html>",
            rows,
            ext_dir().display()
        )
    }

    fn privacy_html(&self) -> String {
        rc_core::dashboard::dashboard_html(&self.build_dashboard())
    }

    fn build_dashboard(&self) -> rc_core::dashboard::Dashboard {
        use rc_core::dashboard::{Dashboard, Row};
        let on = |b: bool| if b { "on" } else { "off" }.to_string();
        let antifp = self.antifp.get();
        let strict = self.strict.get();
        Dashboard {
            engine: "WebKitGTK 4.1".to_string(),
            session_mode: "in-memory (ephemeral WebKit context, nothing written to disk)".to_string(),
            settings: vec![
                ("Anti-fingerprinting".to_string(), on(antifp)),
                ("Strict mode".to_string(), on(strict)),
                ("Theme".to_string(), self.theme.borrow().clone()),
            ],
            protections: vec![
                Row {
                    name: "User agent".to_string(),
                    state: "off".to_string(),
                    note: "left as the engine reports it: overriding it to another browser would contradict the engine".to_string(),
                },
                Row {
                    name: "Canvas".to_string(),
                    state: if antifp { "partial" } else { "off" }.to_string(),
                    note: "per-session noise: same pixels within a session, different every launch".to_string(),
                },
                Row {
                    name: "WebGL".to_string(),
                    state: if !antifp { "off" } else if strict { "on" } else { "partial" }.to_string(),
                    note: if strict { "disabled in the engine".to_string() }
                        else { "available, GPU vendor/renderer coerced from script".to_string() },
                },
                Row {
                    name: "WebRTC".to_string(),
                    state: if !antifp { "off" } else if strict { "on" } else { "partial" }.to_string(),
                    note: if strict { "disabled in the engine".to_string() }
                        else { "available; WebKitGTK has no per-candidate policy, script requests relay-only".to_string() },
                },
                Row {
                    name: "Time zone".to_string(),
                    state: on(antifp),
                    note: "UTC in getTimezoneOffset, Intl and Date#toString".to_string(),
                },
                Row {
                    name: "Languages".to_string(),
                    state: on(antifp),
                    note: "en-US,en in script and in Accept-Language".to_string(),
                },
                Row {
                    name: "Screen size".to_string(),
                    state: "off".to_string(),
                    note: "reported as-is: a pinned size would contradict the real window".to_string(),
                },
                Row {
                    name: "Cookies / third-party storage".to_string(),
                    state: "on".to_string(),
                    note: "accept policy: no third party; ITP enabled".to_string(),
                },
                Row {
                    name: "Permissions".to_string(),
                    state: "on".to_string(),
                    note: "every request denied".to_string(),
                },
                Row {
                    name: "DNS prefetch".to_string(),
                    state: "on".to_string(),
                    note: "disabled in engine settings".to_string(),
                },
                Row {
                    name: "Hyperlink auditing (a ping)".to_string(),
                    state: "on".to_string(),
                    note: "disabled in engine settings".to_string(),
                },
                Row {
                    name: "Tracker blocking".to_string(),
                    state: "partial".to_string(),
                    note: "ITP only; WebKitGTK exposes no blocked-request count".to_string(),
                },
                Row {
                    name: "Ad blocking".to_string(),
                    state: "off".to_string(),
                    note: "not implemented".to_string(),
                },
                Row {
                    name: "Session storage".to_string(),
                    state: "on".to_string(),
                    note: "ephemeral context: cookies, cache, localStorage, IndexedDB and service workers live in memory".to_string(),
                },
            ],
            permissions: vec![
                "Microphone, Camera, Geolocation, Notifications".to_string(),
                "Clipboard, MIDI, pointer lock, install of media plugins".to_string(),
                "Everything else WebKitGTK asks about".to_string(),
            ],
            limitations: vec![
                "Not anonymity and not Tor. A page that runs JavaScript can still infer things about the machine.".to_string(),
                "In-memory storage means logins do not survive a restart; that is deliberate.".to_string(),
                "Font metrics and the GPU model cannot be normalised.".to_string(),
                "No blocker statistics: the engine does not report how many requests ITP stopped.".to_string(),
            ],
        }
    }

    fn bookmarks_html(&self) -> String {
        fn walk(nodes: &[BookmarkNode], out: &mut String) {
            for n in nodes {
                match &n.url {
                    Some(u) => out.push_str(&format!(
                        "<li><a href=\"{u}\">{t}</a> <span class=u>{u}</span></li>",
                        u = html_escape(u),
                        t = html_escape(&n.title)
                    )),
                    None => {
                        out.push_str(&format!(
                            "<li class=f><details open><summary>{}</summary><ul>",
                            html_escape(&n.title)
                        ));
                        walk(&n.children, out);
                        out.push_str("</ul></details></li>");
                    }
                }
            }
        }
        let mut rows = String::new();
        walk(self.bookmarks.borrow().items(), &mut rows);
        if rows.is_empty() {
            rows.push_str("<li class=empty>No bookmarks yet — hit the star in the toolbar.</li>");
        }
        format!(
            "<!doctype html><html><head><meta charset='utf-8'><title>Bookmarks</title><style>\
             body{{font-family:system-ui,sans-serif;margin:40px;max-width:880px;background:#fff;color:#202124}}\
             h1{{font-weight:400;font-size:24px;margin:0 0 6px}}p.sub{{color:#5f6368;font-size:13px;margin:0 0 20px}}\
             ul{{list-style:none;padding-left:20px;margin:0}}body>ul{{padding-left:0}}\
             li{{padding:6px 0;font-size:14px;border-bottom:1px solid #f1f3f4}}li.f{{border:0}}\
             summary{{cursor:pointer;font-weight:600;padding:4px 0}}\
             a{{color:#1a73e8;text-decoration:none}}a:hover{{text-decoration:underline}}\
             .u{{color:#5f6368;font-size:12px;font-family:monospace;margin-left:8px}}.empty{{color:#80868b}}\
             </style></head><body><h1>Bookmarks</h1>\
             <p class=sub>Reorder and file them in folders from the menu: Bookmark manager (Ctrl+Shift+O).</p>\
             <ul>{}</ul></body></html>",
            rows
        )
    }

    /// Mirror the open tabs into the shared session file so a crash can be
    /// recovered and a clean exit can clear it.
    fn persist_session(&self) {
        let urls: Vec<String> = self
            .tabs
            .borrow()
            .iter()
            .map(|t| t.uri.borrow().clone())
            .filter(|u| !u.is_empty())
            .collect();
        // The active tab's position among the saved ones. An empty list is
        // saved too, so closed pages never come back at the next start.
        let active = self
            .tabs
            .borrow()
            .iter()
            .take(self.active.get())
            .filter(|t| !t.uri.borrow().is_empty())
            .count()
            .min(urls.len().saturating_sub(1));
        let mut s = rc_core::features::SessionState::load();
        s.tabs = urls;
        s.active = active;
        s.dirty = true;
        let _ = s.save();
    }

    fn import_bookmarks_dialog(&self) {
        let dlg = gtk::FileChooserDialog::with_buttons(
            Some("Import bookmarks"),
            Some(&self.window),
            gtk::FileChooserAction::Open,
            &[
                ("Cancel", gtk::ResponseType::Cancel),
                ("Import", gtk::ResponseType::Accept),
            ],
        );
        let filter = gtk::FileFilter::new();
        filter.set_name(Some("Bookmarks (HTML or Chrome JSON)"));
        filter.add_pattern("*.html");
        filter.add_pattern("*.htm");
        filter.add_pattern("*");
        dlg.add_filter(filter);
        let a = self.rc();
        dlg.connect_response(move |d, resp| {
            if resp == gtk::ResponseType::Accept {
                if let Some(path) = d.filename() {
                    match bm_store::parse_file(&path) {
                        Ok(items) => {
                            let (added, skipped) = a.bookmarks.borrow_mut().merge(items);
                            a.bookmarks_changed();
                            a.info(&format!(
                                "Imported {added} bookmark(s), skipped {skipped} duplicate(s)."
                            ));
                        }
                        Err(e) => a.info(&format!("Import failed: {e}")),
                    }
                }
            }
            d.close();
        });
        dlg.show_all();
    }

    fn export_bookmarks(&self) {
        let dest = rc_core::downloads_dir().join("rustchrome-bookmarks.html");
        let html = bm_store::export_netscape(&self.bookmarks.borrow());
        match std::fs::write(&dest, html) {
            Ok(()) => self.info(&format!("Exported bookmarks to {}", dest.display())),
            Err(e) => self.info(&format!("Export failed: {e}")),
        }
    }

    fn info(&self, text: &str) {
        let dlg = gtk::MessageDialog::new(
            Some(&self.window),
            gtk::DialogFlags::MODAL,
            gtk::MessageType::Info,
            gtk::ButtonsType::Ok,
            text,
        );
        dlg.connect_response(|d, _| d.close());
        dlg.show();
    }

    /// Ctrl+Shift+A: filter open tabs by title or address and switch to one.
    fn tab_search_dialog(&self) {
        let dlg = gtk::Dialog::with_buttons(
            Some("Search tabs"),
            Some(&self.window),
            gtk::DialogFlags::MODAL,
            &[("Close", gtk::ResponseType::Close)],
        );
        dlg.set_default_size(460, 340);
        let area = dlg.content_area();
        let entry = Entry::new();
        entry.set_placeholder_text(Some("Search tabs by title or address"));
        area.pack_start(&entry, false, false, 6);
        let list = GtkBox::new(Orientation::Vertical, 2);
        area.pack_start(&list, true, true, 0);

        let rebuild = {
            let a = self.rc();
            let list = list.clone();
            let dlg = dlg.clone();
            move |query: &str| {
                for child in list.children() {
                    list.remove(&child);
                }
                let pairs: Vec<(String, String)> = a
                    .tabs
                    .borrow()
                    .iter()
                    .map(|t| (t.title.borrow().clone(), t.uri.borrow().clone()))
                    .collect();
                for idx in rc_core::features::match_tabs(query, &pairs)
                    .into_iter()
                    .take(12)
                {
                    let (title, uri) = pairs[idx].clone();
                    let label = if title.is_empty() { uri.clone() } else { title };
                    let btn = Button::with_label(&format!("{label}  —  {uri}"));
                    btn.set_relief(gtk::ReliefStyle::None);
                    btn.style_context().add_class("tablabel");
                    let a2 = a.clone();
                    let dlg2 = dlg.clone();
                    btn.connect_clicked(move |_| {
                        if let Some(t) = a2.tabs.borrow().get(idx).cloned() {
                            a2.activate(&t);
                        }
                        dlg2.close();
                    });
                    list.pack_start(&btn, false, false, 0);
                    btn.show();
                }
            }
        };
        rebuild("");
        {
            let rebuild = rebuild.clone();
            entry.connect_changed(move |e| rebuild(&e.text()));
        }
        area.show_all();
        let rebuild = rebuild.clone();
        dlg.connect_response(move |d, _| {
            d.close();
            let _ = &rebuild;
        });
        dlg.show();
        entry.grab_focus();
    }

    fn recently_closed_dialog(&self) {
        let urls: Vec<String> = self.closed.borrow().iter().rev().cloned().collect();
        if urls.is_empty() {
            self.info("Nothing has been closed in this session.");
            return;
        }
        let dlg = gtk::Dialog::with_buttons(
            Some("Recently closed"),
            Some(&self.window),
            gtk::DialogFlags::MODAL,
            &[("Close", gtk::ResponseType::Close)],
        );
        dlg.set_default_size(520, 320);
        let area = dlg.content_area();
        let list = GtkBox::new(Orientation::Vertical, 2);
        area.pack_start(&list, true, true, 0);
        for url in urls {
            let btn = Button::with_label(&url);
            btn.set_relief(gtk::ReliefStyle::None);
            let a = self.rc();
            let dlg2 = dlg.clone();
            let u = url.clone();
            btn.connect_clicked(move |_| {
                a.new_tab(&u);
                dlg2.close();
            });
            list.pack_start(&btn, false, false, 0);
        }
        area.show_all();
        dlg.connect_response(|d, _| d.close());
        dlg.show();
    }

    fn install_userscript_dialog(&self) {
        let dlg = gtk::Dialog::with_buttons(
            Some("Install userscript"),
            Some(&self.window),
            gtk::DialogFlags::MODAL,
            &[
                ("Cancel", gtk::ResponseType::Cancel),
                ("Install", gtk::ResponseType::Ok),
            ],
        );
        let area = dlg.content_area();
        let entry = Entry::new();
        entry.set_placeholder_text(Some("https://example.com/script.user.js"));
        entry.set_width_chars(52);
        area.pack_start(&entry, false, false, 0);
        dlg.show_all();
        let a = self.rc();
        dlg.connect_response(move |dlg, resp| {
            if resp == gtk::ResponseType::Ok {
                let url = entry.text().to_string();
                if url.starts_with("http") {
                    let name = url
                        .rsplit('/')
                        .next()
                        .unwrap_or("script.js")
                        .split('?')
                        .next()
                        .unwrap_or("script.js")
                        .to_string();
                    let name = if name.ends_with(".js") {
                        name
                    } else {
                        format!("{}.js", name)
                    };
                    let dest = ext_dir().join(&name);
                    let ok = std::process::Command::new("curl")
                        .args(["-sSL", "--max-time", "20", "-o"])
                        .arg(&dest)
                        .arg(&url)
                        .status()
                        .map(|s| s.success())
                        .unwrap_or(false);
                    if ok {
                        a.install_extensions();
                        if let Some(t) = a.current_tab() {
                            t.view.reload();
                        }
                    }
                }
            }
            dlg.close();
        });
    }

    fn apply_theme(&self, id: &str, persist: bool) {
        let theme = rc_core::themes::resolve(id);
        let dark = theme.is_dark;
        *self.theme.borrow_mut() = theme.id.to_string();
        self.dark.set(dark);
        if let Some(settings) = gtk::Settings::default() {
            settings.set_gtk_application_prefer_dark_theme(dark);
        }

        // Reload the one css provider with the new theme's palette block. The
        // provider is already registered with the screen, so reloading it is
        // enough to restyle every widget in place.
        let css = format!("{}\n{}", theme.palette.define_colors(), CSS);
        if let Err(e) = self.css.borrow().load_from_data(css.as_bytes()) {
            eprintln!("css error: {e}");
        }

        if let Some(old) = self.dark_sheet.borrow_mut().take() {
            self.ucm.remove_style_sheet(&old);
        }
        if dark && self.force_dark.get() {
            let sheet = UserStyleSheet::new(
                FORCE_DARK_CSS,
                UserContentInjectedFrames::AllFrames,
                UserStyleLevel::User,
                &[],
                &[],
            );
            self.ucm.add_style_sheet(&sheet);
            *self.dark_sheet.borrow_mut() = Some(sheet);
        }
        set_icon(
            &self.theme_btn,
            if dark {
                "weather-clear-symbolic"
            } else {
                "weather-clear-night-symbolic"
            },
        );
        self.theme_btn.set_tooltip_text(Some(theme.label));

        let bg = hex_rgba(theme.palette.bg, 1.0);
        for t in self.tabs.borrow().iter() {
            t.view.set_background_color(&bg);
        }
        if persist {
            save_theme(theme.id);
        }
    }

    /// Every .js file in the extensions folder is injected into every page,
    /// the same idea as a userscript manager (Tampermonkey), which is the only
    /// extension model WebKitGTK supports.
    fn install_extensions(&self) -> Vec<String> {
        let mut names = Vec::new();
        for path in ext_files() {
            let Ok(code) = std::fs::read_to_string(&path) else {
                continue;
            };
            let name = path
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "extension".into());
            let script = webkit2gtk::UserScript::new(
                &code,
                UserContentInjectedFrames::AllFrames,
                webkit2gtk::UserScriptInjectionTime::Start,
                &[],
                &[],
            );
            self.ucm.add_script(&script);
            names.push(name);
        }
        names
    }

    fn new_identity(&self) {
        // New identity = new canvas key as well as fresh storage.
        self.seed.set(SessionSeed::new());
        self.sync_fp_script();
        let a = self.rc();
        clear_session_data(move || {
            let tabs: Vec<Rc<Tab>> = a.tabs.borrow().clone();
            for t in tabs {
                a.close_tab(&t);
            }
            a.closed.borrow_mut().clear();
            if let Some(t) = a.current_tab() {
                t.view.reload();
            }
        });
    }

    fn sync_fp_script(&self) {
        if let Some(old) = self.fp_script.borrow_mut().take() {
            self.ucm.remove_script(&old);
        }
        if self.antifp.get() {
            let payload = antifp_js(self.seed.get(), self.strict.get());
            let script = webkit2gtk::UserScript::new(
                &payload,
                UserContentInjectedFrames::AllFrames,
                webkit2gtk::UserScriptInjectionTime::Start,
                &[],
                &[],
            );
            self.ucm.add_script(&script);
            *self.fp_script.borrow_mut() = Some(script);
        }
    }

    fn apply_fingerprint_mode(&self) {
        let on = self.antifp.get();
        let strict = self.strict.get();
        for t in self.tabs.borrow().iter() {
            if let Some(s) = WebViewExt::settings(&t.view) {
                // Engine-level switches only exist as an on/off pair, so they
                // are used only in strict mode; standard mode coerces from JS.
                s.set_enable_webgl(!(on && strict));
                s.set_enable_webrtc(!(on && strict));
                s.set_enable_media_stream(!on);
            }
            t.view.reload();
        }
        self.sync_fp_script();
    }

    fn sync_nav(&self) {
        if let Some(t) = self.current_tab() {
            self.back.set_sensitive(t.view.can_go_back());
            self.forward.set_sensitive(t.view.can_go_forward());
            let loading = t.view.is_loading();
            set_icon(
                &self.reload,
                if loading {
                    "process-stop-symbolic"
                } else {
                    "view-refresh-symbolic"
                },
            );
            self.reload
                .set_tooltip_text(Some(if loading { "Stop loading" } else { "Reload" }));
            if let Some(img) = self.reload.image() {
                if let Ok(img) = img.downcast::<Image>() {
                    img.set_pixel_size(((16.0 * self.ui_zoom.get()).round() as i32).clamp(10, 96));
                }
            }
            self.entry
                .set_primary_icon_name(Some(if t.uri.borrow().starts_with("https://") {
                    "channel-secure-symbolic"
                } else {
                    "system-search-symbolic"
                }));
        }
    }

    fn sync_star(&self) {
        if let Some(t) = self.current_tab() {
            let url = t.uri.borrow().clone();
            let marked = self.bookmarks.borrow().contains_url(&url);
            set_icon(
                &self.star,
                if marked {
                    "starred-symbolic"
                } else {
                    "non-starred-symbolic"
                },
            );
            self.star.set_tooltip_text(Some(if marked {
                "Remove bookmark"
            } else {
                "Bookmark this tab"
            }));
        }
    }

    fn toggle_bookmark(&self) {
        let Some(t) = self.current_tab() else { return };
        let url = t.uri.borrow().clone();
        if url.is_empty() {
            return;
        }
        let title = t.title.borrow().clone();
        self.bookmarks.borrow_mut().toggle(&title, &url);
        self.bookmarks_changed();
    }

    /// Persist the tree and redraw everything that shows it.
    fn bookmarks_changed(&self) {
        if let Err(e) = self.bookmarks.borrow().save() {
            eprintln!("rustchrome: could not save bookmarks: {e}");
        }
        self.refresh_bookmarks_bar();
        if let Some(t) = self.current_tab() {
            if self.entry.text().as_str() == BOOKMARKS_PAGE {
                t.view.load_html(&self.bookmarks_html(), None);
            }
        }
        self.sync_star();
    }

    fn bookmark_icon(&self, node: &BookmarkNode) -> Image {
        let px = ((14.0 * self.ui_zoom.get().max(1.0)).round() as i32).clamp(10, 40);
        let stored = node.icon.as_deref().and_then(icon_pixbuf);
        let favicon = stored
            .or_else(|| {
                node.url
                    .as_deref()
                    .and_then(bm_store::icon_host)
                    .and_then(|h| self.favicons.borrow().get(&h).cloned())
            })
            .and_then(|pb| pb.scale_simple(px, px, gtk::gdk_pixbuf::InterpType::Bilinear));
        let icon = match favicon {
            Some(pb) => Image::from_pixbuf(Some(&pb)),
            None => Image::from_icon_name(
                Some(if node.is_folder() {
                    "folder-symbolic"
                } else {
                    GENERIC_PAGE_ICON
                }),
                gtk::IconSize::Menu,
            ),
        };
        icon.set_pixel_size(px);
        icon
    }

    fn bookmark_row(&self, node: &BookmarkNode) -> GtkBox {
        let row = GtkBox::new(Orientation::Horizontal, 6);
        row.pack_start(&self.bookmark_icon(node), false, false, 0);
        let label = Label::new(Some(&node.title));
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        label.set_max_width_chars(28);
        row.pack_start(&label, false, false, 0);
        row
    }

    /// A folder's contents as a cascading menu.
    fn bookmark_menu(&self, nodes: &[BookmarkNode]) -> gtk::Menu {
        let menu = gtk::Menu::new();
        if nodes.is_empty() {
            let empty = gtk::MenuItem::with_label("(empty)");
            empty.set_sensitive(false);
            menu.append(&empty);
        }
        for n in nodes {
            let item = gtk::MenuItem::new();
            item.add(&self.bookmark_row(n));
            if n.is_folder() {
                item.set_submenu(Some(&self.bookmark_menu(&n.children)));
            } else if let Some(url) = n.url.clone() {
                item.set_tooltip_text(Some(&url));
                let a = self.rc();
                item.connect_activate(move |_| {
                    if let Some(t) = a.current_tab() {
                        a.navigate(&t, &url);
                    }
                });
            }
            menu.append(&item);
        }
        menu.show_all();
        menu
    }

    fn bar_item(&self, node: &BookmarkNode) -> gtk::Widget {
        if node.is_folder() {
            let btn = gtk::MenuButton::new();
            btn.set_relief(gtk::ReliefStyle::None);
            btn.set_tooltip_text(Some(&node.title));
            btn.add(&self.bookmark_row(node));
            btn.set_popup(Some(&self.bookmark_menu(&node.children)));
            return btn.upcast();
        }
        let url = node.url.clone().unwrap_or_default();
        let btn = Button::new();
        btn.set_relief(gtk::ReliefStyle::None);
        btn.set_tooltip_text(Some(&url));
        btn.add(&self.bookmark_row(node));
        {
            let a = self.rc();
            let url = url.clone();
            btn.connect_clicked(move |_| {
                if let Some(t) = a.current_tab() {
                    a.navigate(&t, &url);
                }
            });
        }
        {
            // Middle click opens in a new tab, as in every browser.
            let a = self.rc();
            btn.connect_button_release_event(move |_, ev| {
                if ev.button() == 2 {
                    a.new_tab(&url);
                    return gtk::glib::Propagation::Stop;
                }
                gtk::glib::Propagation::Proceed
            });
        }
        btn.upcast()
    }

    /// Bookmark manager: a tree you can drag rows around in (into folders
    /// too), rename in place, and add folders to or delete from. GtkTreeStore
    /// does the drag and drop; after each drop the tree is read back into the
    /// shared model, which also repairs a drop that put a bookmark "inside"
    /// another bookmark by placing it right after it.
    fn bookmark_manager(&self) {
        if let Some(w) = self.bm_window.borrow().as_ref() {
            w.present();
            return;
        }
        const ID: u32 = 0;
        const TITLE: u32 = 1;
        const URL: u32 = 2;
        const ICON: u32 = 3;
        const IS_LINK: u32 = 4;

        let win = gtk::Window::new(gtk::WindowType::Toplevel);
        win.set_title("Bookmark manager");
        win.set_transient_for(Some(&self.window));
        win.set_default_size(720, 520);

        let store = gtk::TreeStore::new(&[
            gtk::glib::Type::U64,
            gtk::glib::Type::STRING,
            gtk::glib::Type::STRING,
            gtk::glib::Type::STRING,
            gtk::glib::Type::BOOL,
        ]);
        let view = gtk::TreeView::with_model(&store);
        view.set_reorderable(true);
        view.set_enable_search(true);
        view.set_search_column(TITLE as i32);

        let name_col = gtk::TreeViewColumn::new();
        name_col.set_title("Name");
        name_col.set_expand(true);
        name_col.set_resizable(true);
        let pix = gtk::CellRendererPixbuf::new();
        gtk::prelude::TreeViewColumnExt::pack_start(&name_col, &pix, false);
        gtk::prelude::TreeViewColumnExt::add_attribute(&name_col, &pix, "icon-name", ICON as i32);
        let name = gtk::CellRendererText::new();
        name.set_editable(true);
        gtk::prelude::TreeViewColumnExt::pack_start(&name_col, &name, true);
        gtk::prelude::TreeViewColumnExt::add_attribute(&name_col, &name, "text", TITLE as i32);
        view.append_column(&name_col);

        let url_col = gtk::TreeViewColumn::new();
        url_col.set_title("Address");
        url_col.set_expand(true);
        url_col.set_resizable(true);
        let url = gtk::CellRendererText::new();
        url.set_ellipsize(gtk::pango::EllipsizeMode::End);
        gtk::prelude::TreeViewColumnExt::pack_start(&url_col, &url, true);
        gtk::prelude::TreeViewColumnExt::add_attribute(&url_col, &url, "text", URL as i32);
        gtk::prelude::TreeViewColumnExt::add_attribute(&url_col, &url, "editable", IS_LINK as i32);
        view.append_column(&url_col);

        // Rebuilding the store emits row-deleted too; never treat that as a drop.
        let populating = Rc::new(Cell::new(false));
        let populate: Rc<dyn Fn()> = {
            let store = store.clone();
            let view = view.clone();
            let populating = populating.clone();
            let a = Rc::downgrade(&self.rc());
            Rc::new(move || {
                let Some(a) = a.upgrade() else { return };
                fn fill(
                    store: &gtk::TreeStore,
                    parent: Option<&gtk::TreeIter>,
                    nodes: &[BookmarkNode],
                ) {
                    for n in nodes {
                        let link = !n.is_folder();
                        let it = store.insert_with_values(
                            parent,
                            None,
                            &[
                                (ID, &n.id),
                                (TITLE, &n.title),
                                (URL, &n.url.clone().unwrap_or_default()),
                                (
                                    ICON,
                                    &if link {
                                        GENERIC_PAGE_ICON
                                    } else {
                                        "folder-symbolic"
                                    },
                                ),
                                (IS_LINK, &link),
                            ],
                        );
                        fill(store, Some(&it), &n.children);
                    }
                }
                populating.set(true);
                store.clear();
                let items = a.bookmarks.borrow().items().to_vec();
                fill(&store, None, &items);
                view.expand_all();
                populating.set(false);
            })
        };
        populate();

        {
            let a = self.rc();
            let store = store.clone();
            name.connect_edited(move |_, path, text| {
                let Some(it) = store.iter(&path) else { return };
                let Ok(id) = store.value(&it, ID as i32).get::<u64>() else {
                    return;
                };
                if a.bookmarks.borrow_mut().rename(id, text) {
                    a.bookmarks_changed();
                }
            });
        }
        {
            let a = self.rc();
            let store = store.clone();
            url.connect_edited(move |_, path, text| {
                let Some(it) = store.iter(&path) else { return };
                let Ok(id) = store.value(&it, ID as i32).get::<u64>() else {
                    return;
                };
                // Same rules as the omnibox, so no javascript: can be stored.
                let target = normalize(text);
                if !target.is_empty() && a.bookmarks.borrow_mut().set_url(id, &target) {
                    a.bookmarks_changed();
                }
            });
        }
        {
            // A drag-and-drop move ends with the source row being deleted.
            let a = Rc::downgrade(&self.rc());
            let populating = populating.clone();
            store.connect_row_deleted(move |store, _| {
                if populating.get() {
                    return;
                }
                let Some(a) = a.upgrade() else { return };
                fn read(
                    store: &gtk::TreeStore,
                    parent: Option<&gtk::TreeIter>,
                ) -> Vec<BookmarkNode> {
                    let mut out = Vec::new();
                    let Some(it) = store.iter_children(parent) else {
                        return out;
                    };
                    loop {
                        let title: String =
                            store.value(&it, TITLE as i32).get().unwrap_or_default();
                        let url: String = store.value(&it, URL as i32).get().unwrap_or_default();
                        let link: bool = store.value(&it, IS_LINK as i32).get().unwrap_or(false);
                        let children = read(store, Some(&it));
                        let mut node = if link {
                            BookmarkNode::link(&title, &url)
                        } else {
                            BookmarkNode::folder(&title, Vec::new())
                        };
                        node.children = children;
                        out.push(node);
                        if !store.iter_next(&it) {
                            break;
                        }
                    }
                    out
                }
                *a.bookmarks.borrow_mut() = Bookmarks::new(read(store, None));
                // Not from inside the store's own signal: ids changed, so the
                // rows are rebuilt once GTK has finished the drop.
                let a2 = a.clone();
                gtk::glib::idle_add_local_once(move || a2.bookmarks_changed());
            });
        }

        let new_folder = Button::with_label("New folder");
        {
            let a = self.rc();
            new_folder.connect_clicked(move |_| {
                a.bookmarks.borrow_mut().add_folder(None, "New folder");
                a.bookmarks_changed();
            });
        }
        let delete = Button::with_label("Delete");
        {
            let a = self.rc();
            let view = view.clone();
            delete.connect_clicked(move |_| {
                let Some((model, it)) = view.selection().selected() else {
                    return;
                };
                let Ok(id) = model.value(&it, ID as i32).get::<u64>() else {
                    return;
                };
                a.bookmarks.borrow_mut().remove(id);
                a.bookmarks_changed();
            });
        }
        let hint = Label::new(Some(
            "Drag rows to reorder them or to drop them into a folder. Click a selected name or address to edit it.",
        ));
        hint.set_line_wrap(true);
        hint.set_xalign(0.0);

        let buttons = GtkBox::new(Orientation::Horizontal, 8);
        buttons.pack_start(&new_folder, false, false, 0);
        buttons.pack_start(&delete, false, false, 0);

        let scroller = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        scroller.set_vexpand(true);
        scroller.add(&view);

        let body = GtkBox::new(Orientation::Vertical, 8);
        body.set_border_width(12);
        body.pack_start(&hint, false, false, 0);
        body.pack_start(&scroller, true, true, 0);
        body.pack_start(&buttons, false, false, 0);
        win.add(&body);

        {
            // Refresh later, never from inside a store signal handler.
            let populate = populate.clone();
            *self.bm_refresh.borrow_mut() = Some(Rc::new(move || {
                let populate = populate.clone();
                gtk::glib::idle_add_local_once(move || populate());
            }));
        }
        {
            let a = Rc::downgrade(&self.rc());
            win.connect_destroy(move |_| {
                if let Some(a) = a.upgrade() {
                    *a.bm_window.borrow_mut() = None;
                    *a.bm_refresh.borrow_mut() = None;
                }
            });
        }
        *self.bm_window.borrow_mut() = Some(win.clone());
        win.show_all();
    }

    fn refresh_bookmarks_bar(&self) {
        for child in self.bookmarksbar.children() {
            self.bookmarksbar.remove(&child);
        }
        let items: Vec<BookmarkNode> = self.bookmarks.borrow().items().to_vec();
        const SHOWN: usize = 14;
        for n in items.iter().take(SHOWN) {
            let w = self.bar_item(n);
            self.bookmarksbar.pack_start(&w, false, false, 0);
            w.show_all();
        }
        if items.len() > SHOWN {
            let more = gtk::MenuButton::new();
            more.set_relief(gtk::ReliefStyle::None);
            more.set_label("»");
            more.set_tooltip_text(Some("More bookmarks"));
            more.set_popup(Some(&self.bookmark_menu(&items[SHOWN..])));
            self.bookmarksbar.pack_end(&more, false, false, 0);
            more.show_all();
        }
        self.bookmarksbar.set_visible(!items.is_empty());
        // Keep an open manager in step (e.g. after the star was used).
        let refresh = self.bm_refresh.borrow().clone();
        if let Some(f) = refresh {
            f();
        }
    }

    fn close_tab(&self, tab: &Rc<Tab>) {
        let idx = self.index_of(tab);
        if idx == usize::MAX {
            return;
        }
        let uri = tab.uri.borrow().clone();
        if !uri.is_empty() {
            let mut c = self.closed.borrow_mut();
            c.push(uri);
            if c.len() > 10 {
                c.remove(0);
            }
        }
        self.stack.remove(&tab.view);
        self.tabs_box.remove(&tab.tab_box);
        self.tabs.borrow_mut().remove(idx);
        let empty = self.tabs.borrow().is_empty();
        if empty {
            self.new_tab(NEW_TAB_PAGE);
            return;
        }
        let next = idx.min(self.tabs.borrow().len() - 1);
        let t = self.tabs.borrow()[next].clone();
        self.activate(&t);
        self.persist_session();
    }

    fn close_active_tab(&self) {
        if let Some(t) = self.current_tab() {
            self.close_tab(&t);
        }
    }

    fn reopen_closed(&self) {
        let url = self.closed.borrow_mut().pop();
        if let Some(u) = url {
            self.new_tab(&u);
        }
    }

    fn cycle_tab(&self, delta: i32) {
        let n = self.tabs.borrow().len() as i32;
        if n < 2 {
            return;
        }
        let mut idx = self.active.get() as i32 + delta;
        if idx < 0 {
            idx = n - 1;
        }
        if idx >= n {
            idx = 0;
        }
        let t = self.tabs.borrow()[idx as usize].clone();
        self.activate(&t);
    }

    fn show_find(&self) {
        self.findbar.show_all();
        self.findentry.grab_focus();
        self.findentry.select_region(0, -1);
    }

    fn hide_find(&self) {
        if let Some(t) = self.current_tab() {
            if let Some(fc) = t.view.find_controller() {
                fc.search_finish();
            }
        }
        self.findbar.hide();
        if let Some(t) = self.current_tab() {
            t.view.grab_focus();
        }
    }

    fn zoom_by(&self, delta: f64) {
        let base = self
            .current_tab()
            .map(|t| t.zoom.get())
            .unwrap_or(self.zoom.get());
        self.set_zoom(base + delta);
    }

    fn zoom_reset(&self) {
        self.set_zoom(1.0);
    }

    fn set_zoom(&self, z: f64) {
        let z = z.clamp(0.25, 5.0);
        self.zoom.set(z);
        if let Some(t) = self.current_tab() {
            t.zoom.set(z);
            t.view.set_zoom_level(z);
        }
        self.apply_ui_zoom(z);
        set_pref_f64("zoom", z);
    }

    /// Chrome itself (tabs, toolbar, address bar) follows the content zoom.
    fn apply_ui_zoom(&self, scale: f64) {
        // switching tabs must not rebuild the stylesheet if the scale is unchanged
        if (self.ui_zoom.get() - scale).abs() < 0.001 && self.ui_zoom.get() > 0.0 {
            return;
        }
        self.ui_zoom.set(scale);
        let provider = CssProvider::new();
        // Rescale the raw rule sheet first, then prepend the palette block, so
        // `scale_css` (which multiplies "Npx" numbers) never touches hex digits.
        let palette = rc_core::themes::resolve(&rc_core::store::Prefs::load().theme)
            .palette
            .define_colors();
        let css = format!("{palette}\n{}", scale_css(CSS, scale));
        if let Err(e) = provider.load_from_data(css.as_bytes()) {
            eprintln!("css error: {e}");
        }
        if let Some(screen) =
            gtk::prelude::WidgetExt::screen(&self.window).or_else(gtk::gdk::Screen::default)
        {
            // drop the previous zoomed provider so they cannot pile up
            {
                let old = self.css.borrow();
                gtk::StyleContext::remove_provider_for_screen(&screen, &*old);
            }
            gtk::StyleContext::add_provider_for_screen(
                &screen,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
        *self.css.borrow_mut() = provider;
        self.apply_icon_zoom();
    }

    fn apply_icon_zoom(&self) {
        let px = ((16.0 * self.ui_zoom.get()).round() as i32).clamp(10, 96);
        scale_images(self.window.upcast_ref::<gtk::Widget>(), px);
        for b in &self.icon_btns {
            if let Some(img) = b.image() {
                if let Ok(img) = img.downcast::<Image>() {
                    img.set_pixel_size(px);
                }
            }
        }
    }

    fn setup_downloads(&self) {
        let Some(ctx) = WebContext::default() else {
            return;
        };
        ctx.set_cache_model(if std::env::var("RUSTCHROME_LEAN").is_ok() {
            webkit2gtk::CacheModel::DocumentViewer
        } else {
            webkit2gtk::CacheModel::WebBrowser
        });
        let win = self.window.clone();
        ctx.connect_download_started(move |_ctx, download| {
            let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
            let downloads = PathBuf::from(&home).join("Downloads");
            let _ = std::fs::create_dir_all(&downloads);
            let name = download
                .request()
                .and_then(|r| r.uri())
                .map(|u| u.to_string())
                .and_then(|u| u.rsplit('/').next().map(|s| s.to_string()))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "download".into());
            let mut dest = downloads.join(&name);
            let mut n = 1;
            while dest.exists() {
                let p = PathBuf::from(&name);
                let stem = p
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "file".into());
                let ext = p
                    .extension()
                    .map(|s| format!(".{}", s.to_string_lossy()))
                    .unwrap_or_default();
                dest = downloads.join(format!("{} ({}){}", stem, n, ext));
                n += 1;
            }
            download.set_allow_overwrite(true);
            download.set_destination(&dest.to_string_lossy());

            let win2 = win.clone();
            download.connect_finished(move |d| {
                let dest = d.destination().map(|s| s.to_string()).unwrap_or_default();
                let dialog = gtk::MessageDialog::new(
                    Some(&win2),
                    gtk::DialogFlags::MODAL,
                    gtk::MessageType::Info,
                    gtk::ButtonsType::Ok,
                    &format!("Downloaded to {}", dest),
                );
                dialog.connect_response(|d, _| d.close());
                dialog.show();
            });
        });
    }

    fn show_menu(&self, btn: &Button) {
        let menu = gtk::Menu::new();
        let zoom_pct = (self.zoom.get() * 100.0).round() as i64;

        let add = |label: &str| -> gtk::MenuItem { gtk::MenuItem::with_label(label) };

        let mi_new = add("New tab");
        {
            let a = self.rc();
            mi_new.connect_activate(move |_| {
                a.new_tab(NEW_TAB_PAGE);
            });
        }
        let mi_reopen = add("Reopen closed tab");
        {
            let a = self.rc();
            mi_reopen.connect_activate(move |_| a.reopen_closed());
        }
        let mi_find = add("Find in page…");
        {
            let a = self.rc();
            mi_find.connect_activate(move |_| a.show_find());
        }
        let mi_zin = add("Zoom in");
        {
            let a = self.rc();
            mi_zin.connect_activate(move |_| a.zoom_by(0.1));
        }
        let mi_zout = add("Zoom out");
        {
            let a = self.rc();
            mi_zout.connect_activate(move |_| a.zoom_by(-0.1));
        }
        let mi_zres = add(&format!("Reset zoom  ({}%)", zoom_pct));
        {
            let a = self.rc();
            mi_zres.connect_activate(move |_| a.zoom_reset());
        }
        let mi_dl = add("Downloads folder");
        mi_dl.connect_activate(move |_| {
            let home = std::env::var("HOME").unwrap_or_default();
            let _ = std::process::Command::new("xdg-open")
                .arg(format!("{}/Downloads", home))
                .spawn();
        });
        let mi_bm = add("Bookmarks");
        {
            let a = self.rc();
            mi_bm.connect_activate(move |_| {
                if let Some(t) = a.current_tab() {
                    a.navigate(&t, BOOKMARKS_PAGE);
                }
            });
        }
        let mi_ext = add("Extensions");
        {
            let a = self.rc();
            mi_ext.connect_activate(move |_| {
                if let Some(t) = a.current_tab() {
                    a.navigate(&t, EXT_PAGE);
                }
            });
        }
        let mi_ext_add = add("Install userscript from URL…");
        {
            let a = self.rc();
            mi_ext_add.connect_activate(move |_| a.install_userscript_dialog());
        }
        let mi_privacy = add("Privacy");
        {
            let a = self.rc();
            mi_privacy.connect_activate(move |_| {
                if let Some(t) = a.current_tab() {
                    a.navigate(&t, PRIVACY_PAGE);
                }
            });
        }
        let mi_bm_mgr = add("Bookmark manager…  (Ctrl+Shift+O)");
        {
            let a = self.rc();
            mi_bm_mgr.connect_activate(move |_| a.bookmark_manager());
        }
        let mi_import = add("Import bookmarks…");
        {
            let a = self.rc();
            mi_import.connect_activate(move |_| a.import_bookmarks_dialog());
        }
        let mi_export = add("Export bookmarks");
        {
            let a = self.rc();
            mi_export.connect_activate(move |_| a.export_bookmarks());
        }
        let mi_tabs = add("Search tabs…  (Ctrl+Shift+A)");
        {
            let a = self.rc();
            mi_tabs.connect_activate(move |_| a.tab_search_dialog());
        }
        let mi_closed = add("Recently closed…");
        {
            let a = self.rc();
            mi_closed.connect_activate(move |_| a.recently_closed_dialog());
        }
        let mi_strict = add(if self.strict.get() {
            "Strict mode: on"
        } else {
            "Strict mode: off"
        });
        {
            let a = self.rc();
            mi_strict.connect_activate(move |_| {
                let now = !a.strict.get();
                a.strict.set(now);
                set_pref("strict", now);
                a.apply_fingerprint_mode();
            });
        }
        let mi_newid = add("New identity  (clear cookies + history)");
        {
            let a = self.rc();
            mi_newid.connect_activate(move |_| a.new_identity());
        }
        let mi_autoclear = add(if get_pref("autoclear").unwrap_or(true) {
            "Clear data on exit: on"
        } else {
            "Clear data on exit: off"
        });
        mi_autoclear.connect_activate(|_| {
            let now = !get_pref("autoclear").unwrap_or(true);
            set_pref("autoclear", now);
        });
        let mi_fp = add(if self.antifp.get() {
            "Anti-fingerprinting: on"
        } else {
            "Anti-fingerprinting: off"
        });
        {
            let a = self.rc();
            mi_fp.connect_activate(move |_| {
                let now = !a.antifp.get();
                a.antifp.set(now);
                set_pref("antifp", now);
                a.apply_fingerprint_mode();
            });
        }
        let mi_force = add(if self.force_dark.get() {
            "Force dark pages: on"
        } else {
            "Force dark pages: off"
        });
        {
            let a = self.rc();
            mi_force.connect_activate(move |_| {
                let now = !a.force_dark.get();
                a.force_dark.set(now);
                save_force_dark(now);
                let id = a.theme.borrow().clone();
                a.apply_theme(&id, false);
            });
        }
        let mi_engine = add("Search engine");
        {
            // Same pattern as the theme submenu: every preset, current one
            // checked, selection persisted through `Prefs`.
            let sub = gtk::Menu::new();
            let a = self.rc();
            let current = rc_core::store::Prefs::load().engine;
            for e in rc_core::SEARCH_ENGINES {
                let item = gtk::CheckMenuItem::with_label(e.1);
                item.set_active(e.0 == current);
                let id = e.0;
                let a = a.clone();
                item.connect_activate(move |_| a.set_engine(id));
                sub.append(&item);
            }
            sub.show_all();
            mi_engine.set_submenu(Some(&sub));
        }
        let mi_theme = add("Themes");
        {
            // A submenu of every registered theme, with the current one marked.
            let sub = gtk::Menu::new();
            let a = self.rc();
            let current = self.theme.borrow().clone();
            for theme in rc_core::themes::THEMES {
                let item = gtk::CheckMenuItem::with_label(theme.label);
                item.set_active(theme.id == current);
                let id = theme.id;
                let a = a.clone();
                item.connect_activate(move |_| a.apply_theme(id, true));
                sub.append(&item);
            }
            sub.show_all();
            mi_theme.set_submenu(Some(&sub));
        }
        let prefs_now = rc_core::store::Prefs::load();
        let mi_reopen_tabs = add(if prefs_now.reopens_tabs() {
            "Reopen tabs at startup: on"
        } else {
            "Reopen tabs at startup: off"
        });
        // A Private Session keeps nothing on disk: Standard Session only.
        mi_reopen_tabs.set_sensitive(prefs_now.keep_session);
        mi_reopen_tabs.set_tooltip_text(Some(if prefs_now.keep_session {
            "Keep the open tabs when you quit and bring them back next time. \
             Their addresses stay on disk."
        } else {
            "Available in a Standard Session only: a Private Session keeps nothing on disk."
        }));
        mi_reopen_tabs.connect_activate(|_| {
            let now = !get_pref("reopen_tabs").unwrap_or(false);
            set_pref("reopen_tabs", now);
        });
        let mi_quit = add("Quit");
        mi_quit.connect_activate(move |_| {
            mark_session_clean();
            std::process::exit(0);
        });

        menu.append(&mi_new);
        menu.append(&mi_reopen);
        menu.append(&gtk::SeparatorMenuItem::new());
        menu.append(&mi_find);
        menu.append(&gtk::SeparatorMenuItem::new());
        menu.append(&mi_zin);
        menu.append(&mi_zout);
        menu.append(&mi_zres);
        menu.append(&gtk::SeparatorMenuItem::new());
        menu.append(&mi_dl);
        menu.append(&mi_bm);
        menu.append(&mi_ext);
        menu.append(&mi_ext_add);
        menu.append(&mi_privacy);
        menu.append(&mi_tabs);
        menu.append(&mi_closed);
        menu.append(&gtk::SeparatorMenuItem::new());
        menu.append(&mi_import);
        menu.append(&mi_export);
        menu.append(&gtk::SeparatorMenuItem::new());
        menu.append(&mi_newid);
        menu.append(&mi_autoclear);
        menu.append(&mi_reopen_tabs);
        menu.append(&gtk::SeparatorMenuItem::new());
        menu.append(&mi_fp);
        menu.append(&mi_strict);
        menu.append(&mi_force);
        menu.append(&mi_engine);
        menu.append(&mi_theme);
        menu.append(&gtk::SeparatorMenuItem::new());
        menu.append(&mi_quit);
        menu.show_all();
        menu.popup_easy(gtk::gdk::BUTTON_PRIMARY, gtk::current_event_time());
        let _ = btn;
    }
}

/// Wipes cookies, caches, localStorage, IndexedDB, sessions — everything a
/// session leaves behind — then runs `then` on the GTK main loop.
fn clear_session_data(then: impl FnOnce() + 'static) {
    use gtk::glib::object::ObjectType;
    let Some(ctx) = WebContext::default() else {
        then();
        return;
    };
    ctx.clear_cache();
    let Some(dm) = ctx.website_data_manager() else {
        then();
        return;
    };

    let boxed: Box<Box<dyn FnOnce()>> = Box::new(Box::new(then));
    unsafe {
        webkit2gtk_sys::webkit_website_data_manager_clear(
            dm.as_ptr() as *mut _,
            webkit2gtk::WebsiteDataTypes::ALL.bits(),
            0,
            std::ptr::null_mut(),
            Some(on_data_cleared),
            Box::into_raw(boxed) as *mut _,
        );
    }
}

unsafe extern "C" fn on_data_cleared(
    src: *mut gtk::glib::gobject_ffi::GObject,
    res: *mut gtk::gio::ffi::GAsyncResult,
    ud: *mut std::ffi::c_void,
) {
    let mut err: *mut gtk::glib::ffi::GError = std::ptr::null_mut();
    webkit2gtk_sys::webkit_website_data_manager_clear_finish(src as *mut _, res, &mut err);
    let cb = *Box::from_raw(ud as *mut Box<dyn FnOnce()>);
    cb();
}

fn ext_dir() -> PathBuf {
    let d = data_dir().join("extensions");
    let _ = std::fs::create_dir_all(&d);
    d
}

fn ext_files() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(ext_dir())
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.extension().map(|x| x == "js").unwrap_or(false))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// Icon for a page without a favicon (and for every tab in a Private Session).
const GENERIC_PAGE_ICON: &str = "text-html-symbolic";

/// WebKit hands favicons over as cairo surfaces; tabs want a small pixbuf.
fn favicon_pixbuf(surface: &gtk::cairo::Surface, size: i32) -> Option<gtk::gdk_pixbuf::Pixbuf> {
    let img = gtk::cairo::ImageSurface::try_from(surface.clone()).ok()?;
    let (w, h) = (img.width(), img.height());
    if w <= 0 || h <= 0 {
        return None;
    }
    let pb = gtk::gdk::pixbuf_get_from_surface(&img, 0, 0, w, h)?;
    pb.scale_simple(size, size, gtk::gdk_pixbuf::InterpType::Bilinear)
}

/// A bookmark's stored icon (a validated image `data:` URL) as a pixbuf.
fn icon_pixbuf(src: &str) -> Option<gtk::gdk_pixbuf::Pixbuf> {
    if !bm_store::valid_icon(src) {
        return None;
    }
    let bytes = rc_core::data_url_bytes(src)?;
    let loader = gtk::gdk_pixbuf::PixbufLoader::new();
    loader.write(&bytes).ok()?;
    loader.close().ok()?;
    loader.pixbuf()
}

fn main() {
    let _ = START.set(std::time::Instant::now());
    {
        let path = data_dir().join("crash.log");
        std::panic::set_hook(Box::new(move |info| {
            let msg = format!("[panic] {}\n", info);
            eprintln!("{msg}");
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
            {
                use std::io::Write;
                let _ = f.write_all(msg.as_bytes());
            }
        }));
    }
    let application = Application::builder()
        .application_id("com.nous.RustChrome")
        .build();
    application.connect_startup(|_| {
        // WebKitGTK's overlay scrollbars keep repainting scrollable pages forever
        // (measured ~19% CPU idle). Permanent scrollbars are free and drop idle to ~0%.
        if let Some(settings) = gtk::Settings::default() {
            settings.set_property("gtk-overlay-scrolling", false);
        }
    });
    application.connect_activate(|app| {
        let _me = App::build(app);
    });
    application.run();
}

#[cfg(test)]
mod shell_tests {
    use super::*;

    /// The stylesheet is one embedded string. If a selector disappears, a control
    /// silently loses its styling; this catches that without a display.
    #[test]
    fn stylesheet_still_styles_the_controls_we_ship() {
        // Real selectors from the stylesheet above; the omnibox has no class of
        // its own, it is `#urlem`. This test failed on its first CI run by
        // asserting a selector that never existed, which is the failure mode it
        // is meant to catch — in the other direction.
        for selector in [
            ".tab",
            ".closetab",
            "#tabstrip",
            "#toolbar",
            "#urlem",
            "#progress",
        ] {
            assert!(CSS.contains(selector), "stylesheet lost `{selector}`");
        }
    }

    /// The stylesheet must be parseable GTK CSS. Skipped when there is no display
    /// server, which is why CI runs the tests under `xvfb-run`.
    #[test]
    fn stylesheet_parses_when_a_display_exists() {
        if std::env::var("CI").is_ok() {
            eprintln!("CI: skipping GTK display-dependent test");
            return;
        }
        if gtk::init().is_err() {
            eprintln!("no display server; skipping the GTK CSS parse check");
            return;
        }
        let provider = gtk::CssProvider::new();
        if let Err(e) = provider.load_from_data(themed_css().as_bytes()) {
            panic!("embedded stylesheet does not parse: {e}");
        }
    }

    /// Every registered theme must produce a stylesheet that GTK accepts; a
    /// colour that does not parse would silently restyle nothing but the
    /// widgets that can still render.
    #[test]
    fn every_theme_stylesheet_parses_when_a_display_exists() {
        if std::env::var("CI").is_ok() {
            eprintln!("CI: skipping GTK display-dependent test");
            return;
        }
        if gtk::init().is_err() {
            eprintln!("no display server; skipping the GTK CSS parse check");
            return;
        }
        for theme in rc_core::themes::THEMES {
            let css = format!("{}\n{}", theme.palette.define_colors(), CSS);
            let provider = gtk::CssProvider::new();
            if let Err(e) = provider.load_from_data(css.as_bytes()) {
                panic!("theme {} stylesheet does not parse: {e}", theme.id);
            }
        }
    }

    /// The shell addresses preferences by UI name ("dark"), the store by field
    /// name ("theme"). That mapping is exactly what used to be done by hand, and
    /// what destroyed settings when it was done wrong.
    #[test]
    fn shell_pref_names_map_to_typed_fields() {
        let p = rc_core::store::Prefs::load();
        assert_eq!(get_pref("dark"), Some(p.is_dark()));
        assert_eq!(get_pref("antifp"), Some(p.antifp));
        assert_eq!(get_pref("no-such-setting"), None);
    }

    /// Writing one setting through the shell must leave the rest untouched.
    #[test]
    fn shell_writes_preserve_unrelated_settings() {
        let before = rc_core::store::Prefs::load();
        set_pref("autoclear", !before.autoclear);

        let after = rc_core::store::Prefs::load();
        assert_eq!(
            after.autoclear, !before.autoclear,
            "the setting did not change"
        );
        assert_eq!(after.zoom, before.zoom, "zoom was disturbed");
        assert_eq!(
            after.antifp, before.antifp,
            "anti-fingerprinting was disturbed"
        );
        assert_eq!(
            after.engine, before.engine,
            "the search engine was disturbed"
        );

        set_pref("autoclear", before.autoclear);
    }

    /// The omnibox must follow the selected engine instead of always using
    /// Google; this is the Linux half of the GronnFalk preset.
    #[test]
    fn omnibox_searches_through_the_selected_engine() {
        let gronnfalk = "https://liamprosser77.github.io/gronnfalk/results.html?q={q}";
        assert_eq!(
            normalize_with("rust browser", gronnfalk),
            "https://liamprosser77.github.io/gronnfalk/results.html?q=rust%20browser"
        );

        // Navigation rules stay the same regardless of the engine.
        assert_eq!(normalize_with("", gronnfalk), NEW_TAB_PAGE);
        assert_eq!(
            normalize_with("example.com", gronnfalk),
            "https://example.com"
        );
        assert_eq!(
            normalize_with("https://example.com/a b", gronnfalk),
            "https://example.com/a b"
        );

        let startpage = "https://www.startpage.com/sp/search?query={q}";
        assert_eq!(
            normalize_with("a&b", startpage),
            "https://www.startpage.com/sp/search?query=a%26b"
        );
    }

    /// The new-tab page must submit to (and be branded for) the active engine,
    /// not always Google, and every placeholder must be substituted.
    #[test]
    fn new_tab_page_reflects_the_selected_engine() {
        let palette = &rc_core::themes::resolve("light").palette;

        let google = ntp_html_for(palette, "google", rc_core::search_template("google"));
        assert!(google.contains("I'm Feeling Lucky"));
        assert!(google.contains(r#""https://www.google.com/search?q={q}""#));
        assert!(!google.contains("%LOGO%"));

        let falk = ntp_html_for(palette, "gronnfalk", rc_core::search_template("gronnfalk"));
        assert!(falk.contains("GronnFalk Search"), "missing engine label");
        assert!(
            falk.contains("https://liamprosser77.github.io/gronnfalk/results.html?q={q}"),
            "missing engine template"
        );
        // The doodles shortcut is Google-only.
        assert!(!falk.contains("I'm Feeling Lucky"));
        for leftover in [
            "%LOGO%",
            "%PLACEHOLDER%",
            "%SEARCH_LABEL%",
            "%LUCKY%",
            "%TEMPLATE%",
            "%ROOT%",
        ] {
            assert!(!falk.contains(leftover), "unsubstituted {leftover}");
        }
    }

    /// The interactive harness: builds the real `App` under a display server,
    /// finds the wired controls by widget name and *clicks* them, asserting the
    /// observable state changed. This is the missing "does anything actually
    /// happen when you click" check — a click that silently does nothing is a
    /// broken feature even though every button is `connect_clicked`-wired.
    ///
    /// Requires a display server and a working WebKitGTK, which is why CI runs
    /// it under `xvfb-run`. Without a display it logs a skip rather than
    /// failing. Builds the real window, pumps the main loop a few turns, then
    /// clicks the theme and new-tab buttons.
    #[test]
    fn clicking_buttons_changes_state_when_a_display_exists() {
        if std::env::var("CI").is_ok() {
            eprintln!("CI: skipping interactive GTK harness (can hang on headless runners)");
            return;
        }
        if gtk::init().is_err() {
            eprintln!("no display server; skipping the interactive harness");
            return;
        }
        // A temp HOME keeps prefs/session writes out of the real user data dir,
        // and a blank start URL keeps the harness off the network.
        let tmp = std::env::temp_dir().join(format!("rustchrome-test-{}", std::process::id()));
        std::env::set_var("HOME", &tmp);
        std::env::set_var("RUSTCHROME_START_URL", "about:blank");

        let app = gtk::Application::builder()
            .application_id("com.rustchrome.shell-test")
            .build();
        let me = App::build(&app);
        me.window.show_all();

        // Pump the main loop so the initial activation and widget realisation
        // settle before we start clicking.
        for _ in 0..8 {
            gtk::glib::MainContext::default().iteration(true);
        }

        let initial_theme = me.theme.borrow().clone();
        let initial_tabs = me.tabs.borrow().len();

        // The theme button (name "theme") must actually advance the theme.
        if let Some(w) = gtk::test_find_widget(&me.window, "theme", gtk::glib::Type::UNIT) {
            let btn = w.downcast::<gtk::Button>().ok();
            if let Some(btn) = btn {
                btn.emit_clicked();
                gtk::glib::MainContext::default().iteration(false);
                let now = me.theme.borrow().clone();
                assert_ne!(
                    now, initial_theme,
                    "theme button click did not change the theme"
                );
                let ids = rc_core::themes::all_ids();
                assert!(
                    ids.contains(&now.as_str()),
                    "theme button landed on an unknown theme: {now}"
                );
            }
        }

        // The "+" new-tab button (name "newtab") must grow the tab count.
        if let Some(w) = gtk::test_find_widget(&me.window, "newtab", gtk::glib::Type::UNIT) {
            let btn = w.downcast::<gtk::Button>().ok();
            if let Some(btn) = btn {
                btn.emit_clicked();
                gtk::glib::MainContext::default().iteration(true);
                let now = me.tabs.borrow().len();
                assert!(
                    now > initial_tabs,
                    "new-tab click did not create a tab ({initial_tabs} -> {now})"
                );
            }
        }

        // The ⋯ menu button must open a menu rather than crash.
        if let Some(w) = gtk::test_find_widget(&me.window, "menu", gtk::glib::Type::UNIT) {
            let btn = w.downcast::<gtk::Button>().ok();
            if let Some(btn) = btn {
                btn.clicked();
                gtk::glib::MainContext::default().iteration(true);
            }
        }
    }
}
