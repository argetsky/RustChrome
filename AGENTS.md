# AGENTS.md

Guidance for coding agents working in this repository. Humans should start with
`README.md` and `CONTRIBUTING.md`; this file condenses what an agent needs to
make a correct, mergeable change.

## What this is

RustChrome is a small, privacy-first, Chrome-familiar browser written in Rust.
It is a thin shell over the platform web engine, not a Blink fork:

* **Linux**: GTK3 + WebKitGTK 4.1 (`src/main.rs`, root package `rustchrome`)
* **Windows**: Win32 + Microsoft Edge WebView2 (`crates/rc-windows`, package `rustchrome-win`, binary `rustchrome.exe`)
* **Shared core**: `crates/rc-core`, platform-neutral, **no GUI dependencies**

Current version: see `Cargo.toml` (0.2.4 published; 0.2.5 in progress, notes in
`docs/releases/0.2.5.md`, version numbers not bumped yet). License: MIT.

## Layout

| Path | Contents |
| --- | --- |
| `src/main.rs` | Linux shell (~3.4k lines, one file): window, tabs, menus, dialogs, `shell_tests` |
| `crates/rc-core/src/lib.rs` | navigation allow-list, omnibox parsing, `SEARCH_ENGINES`, data directories |
| `crates/rc-core/src/store.rs` | atomic JSON stores (`write_atomic`): typed `Prefs`, legacy flat bookmarks, userscripts |
| `crates/rc-core/src/bookmarks.rs` | bookmark tree (`Bookmarks`): folders, moves, merge, icons, omnibox `suggest`, Chrome/Netscape import and export |
| `crates/rc-core/src/features.rs` | session records (`SessionState`, `tabs_to_reopen`), tab search, site rules (`site_decision`), custom engines |
| `crates/rc-core/src/privacy.rs` | injected anti-fingerprinting payloads and the probe script |
| `crates/rc-core/src/themes.rs` | curated themes and the shared semantic `Palette` |
| `crates/rc-core/src/dashboard.rs` | the single privacy-dashboard renderer |
| `crates/rc-windows/src/app.rs` | Windows tabs, navigation, error-page decision, favicons, bookmarks bar/manager bridge, downloads, permissions, layout |
| `crates/rc-windows/src/{window,webview,chrome,privacy,downloads,pages}.rs` | Win32 window, WebView2 lifecycle, HTML UI bridge, WebView2 settings, download policy, new-tab/error pages |
| `crates/rc-windows/assets/chrome.html` | the Windows browser UI (tab strip, toolbar, menus, panels, bookmark manager) as HTML/CSS/JS |
| `scripts/` | `privacy_check.py` (probe invariants), `measure.sh` / `measure.ps1`, `publish-wiki.sh` |
| `docs/` | architecture, privacy, QA, security review, performance, release process, release notes, wiki sources |
| `rel2/` … `rel9/` | legacy committed release artifacts; **do not read, edit or add to** (see `DECISIONS.md` D8) |

## Build and test

Linux (needs `libgtk-3-dev`, `libwebkit2gtk-4.1-dev`):

```bash
cargo build --release                 # -> target/release/rustchrome
cargo test --all-targets              # GTK tests need a display: xvfb-run -a dbus-run-session -- cargo test --all-targets
```

Windows (MSVC toolchain, WebView2 Runtime). The root package depends on GTK and
**does not build on Windows**, so always select packages explicitly:

```powershell
cargo build --release -p rustchrome-win   # -> target\release\rustchrome.exe
cargo test -p rc-core
cargo test -p rustchrome-win
cargo clippy -p rc-core -p rustchrome-win --all-targets -- -D warnings
```

`.cargo/config.toml` links the C runtime statically for the MSVC target; CI fails
if the exe imports the dynamic CRT. Do not remove it.

### Gates (all required, none may be skipped)

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
cargo audit
```

CI (`.github/workflows/ci.yml`) builds, packages, smoke-tests and runs the
privacy probe on ubuntu-22.04 and windows-2022. QA (`.github/workflows/qa.yml`)
runs fmt, clippy, tests, `cargo audit`, measurements and a website
compatibility run. Never disable a check or add `#[ignore]` to get a green run.

GTK display-dependent tests in `src/main.rs` skip themselves when `CI` is set.
The Linux shell has essentially no other automated coverage: if you change
`src/main.rs`, state what you ran by hand.

### Runtime switches useful for verification

| Switch | Platform | Effect |
| --- | --- | --- |
| `--smoke-test` + `RUSTCHROME_SMOKE_OUT=<file>` | Windows | launch, navigate, write `OK ...`, exit 0 |
| `--privacy-probe <file>` | Windows | write probe JSON for `scripts/privacy_check.py` |
| `RUSTCHROME_PROBE=<file>` | Linux | same, via environment |
| `RUSTCHROME_COMPAT=<file>` | both | load the compatibility site list, record status/title |
| `RUSTCHROME_START_URL` | both | comma-separated start URLs |
| `RUSTCHROME_STARTUP_LOG`, `RUSTCHROME_HWACCEL`, `RUSTCHROME_LEAN`, `RUSTCHROME_UI_ZOOM`, `RUSTCHROME_STRICT_UI` | see source | diagnostics and tuning |

Privacy probe check: run two fresh sessions, then
`python scripts/privacy_check.py probe1.json probe2.json`.

## Architecture rules

Read `DECISIONS.md` before structural changes; decisions are appended, never
silently rewritten.

1. **Behaviour goes in `rc-core`, with tests.** Shells only render it and wire it
   to their engine. Nothing in `rc-core` may know what a window is.
2. **Two shells, never one abstraction.** No `Browser` trait over GTK and Win32,
   no `#[cfg]` soup. Share data and logic, not widgets.
3. **`prefs.json` has exactly one writer**, the typed `Prefs` store in `rc-core`.
   Every write goes through `write_atomic`; corrupt files fall back to defaults.
4. **The privacy dashboard is rendered only by `rc-core::dashboard`.**
5. **The UI webview only shows our own document.** Content navigations go through
   `rc_core::is_allowed_navigation`.
6. **Theme colours live once**, in `rc-core/src/themes.rs`. Linux renders them as
   GTK `@define-color` blocks; Windows injects `html[data-theme]` blocks into
   `chrome.html`. Light/Dark must stay identical to 0.2.2 (a test enforces it).
7. **Threading.** Linux: single GTK main loop, per-tab `Rc<RefCell<…>>`; keep
   borrows short and never call into the widget tree while holding one.
   Windows: COM, apartment-threaded, everything on the UI thread through
   `with_app`; failures are counted (`DROPPED_MESSAGES`, `BOUNDS_FAILURES`), not
   swallowed.
8. In `chrome.html`, never write a literal `</style>` (even in a comment): theme
   injection relies on finding the real closing tag (issue #13).
9. **Bookmarks are a tree in `bookmarks-tree.json`** (D12). The flat
   `bookmarks.json` is read only once, to migrate, and is never written, so an
   older build cannot wipe folders. Node ids are runtime-only and never
   persisted. The Windows bookmark manager lives in the trusted UI webview, not
   in a content page, so page scripts cannot post bookmark edits.
10. **Windows error page** (`app.rs`): shown only for real network failures,
    never over content that already rendered, and never for a navigation that a
    newer one superseded (each tab tracks its latest `NavigationId`). Internal
    `data:` pages never become the tab's address, so they cannot be bookmarked
    or saved in the session. Keep this logic in tested pure functions.

## Product rules (non-negotiable)

* No telemetry, analytics, crash reporting or update pings. Ever.
* No new network traffic at startup.
* No new dependency without a written reason in the pull request.
* No fake or placeholder functionality; no default-on placeholder flags.
* User agents stay honest per engine (WebKitGTK = WebKit, WebView2 = Chromium).
* Privacy is the boot state: permissions denied by default, Strict mode
  neutralises WebGL/WebRTC, canvas noise is per session (D6).
* A Private Session keeps nothing on disk: no favicon database on Linux, and
  "Reopen tabs at startup" only works in a Standard Session
  (`Prefs::reopens_tabs`). Favicons never cost an extra request; a bookmark's
  icon is stored once and never refreshed.
* Never claim anonymity. RustChrome does not hide the IP and is not Tor.

Any change to fingerprinting, permissions, storage or session cleanup must:
update `docs/PRIVACY.md`, add a probe check to `scripts/privacy_check.py` if it
is observable from a page, and not break the compatibility run.

## Docs to keep in sync

| When you… | Update |
| --- | --- |
| change behaviour or fix a bug | `docs/releases/<version>.md`, `docs/QA.md` if a known bug changes |
| make an architectural choice | append to `DECISIONS.md` |
| find or resolve debt | `TECHNICAL_DEBT.md` |
| change verified project state | `PROJECT_STATUS.md` |
| bump the version | all of `Cargo.toml`, `crates/rc-core/Cargo.toml`, `crates/rc-windows/Cargo.toml` and `VERSION` in `ci.yml` (see `docs/RELEASE.md`) |

Generated output (`dist/`, `rel*/`, `dist_qa*/`, `fmt_out/`, `.wiki-work/`) is
never committed. Releases are published only on the maintainer's explicit
approval.

## Commits

Conventional style: `<type>(<scope>): <subject>`, imperative, at most 50
characters, no trailing period (e.g. `fix(linux): ignore interrupted frame loads`).
One logical change per commit. Pull requests follow
`.github/pull_request_template.md`, including how the change was tested on each
platform.
