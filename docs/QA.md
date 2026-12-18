# Quality assurance

What RustChrome is tested against, what the numbers are, and what is known to be
broken. Everything below comes from a GitHub Actions run on a real operating
system — ubuntu-22.04 and windows-2022 — not from a developer machine.

Two workflows:

* `.github/workflows/ci.yml` — build, package, functional smoke test, privacy
  probe on both platforms.
* `.github/workflows/qa.yml` — the gates and the measurements: `cargo fmt
  --check`, `cargo clippy -- -D warnings`, `cargo test`, release build, `cargo
  audit`, a memory/idle-CPU/startup measurement, and a real-website
  compatibility run.

Nothing is skipped to obtain a green run. When a gate fails, the failure is
reported and the code is fixed.

## What is actually exercised

| Area | How | Platform |
|---|---|---|
| Clean compilation | `cargo build --release` with no warnings (`-D warnings` via clippy) | both |
| Formatting | `cargo fmt --all -- --check` | both |
| Unit tests | `cargo test` — core logic only | both |
| Dependency advisories | `cargo audit` against the RustSec database | both |
| Startup | the browser logs `startup_ms` itself, first finished load | both |
| Memory | summed RSS/working set of the whole process tree | both |
| Idle CPU | two samples five seconds apart, no interaction | both |
| Navigation, multi-tab, shutdown | smoke test: launch, create tab, navigate, verify status 0, exit 0 | both |
| Real websites | `RUSTCHROME_COMPAT` loads example.com, Wikipedia, Hacker News and rust-lang.org, records status and title — 4/4 loaded, correct titles | Windows only |
| Anti-fingerprinting | privacy probe, two fresh sessions, 18 invariants | both |
| Session cleanup | probe asserts storage is empty in a fresh session | both |

## Measurements

Run 42908753713, both jobs green. Four-core runners, software rendering, no GPU,
default start page.

| | Linux (ubuntu-22.04) | Windows (windows-2022) |
|---|---|---|
| Processes in the tree | 3 | 8 |
| Memory, whole tree | 474 MB | 306–313 MB |
| Memory, 5 s apart | unchanged | +7 MB |
| Idle CPU, 5 s window | ~0.4 % of one core | ~1.9 % of one core |
| Startup (first load finished) | 1.9 s | 7.8 s |
| Executable size | see CI artifact | 1.13 MB |

Read those honestly:

* **Summed resident memory overcounts.** Shared libraries and shared heap are
  counted once per process, so the true unique cost is lower than the total.
  Proportional set size would be the right metric and neither platform's shell
  makes it easy to get, so the number above is an upper bound on a sum, not a
  precise footprint.
* **The Linux figure is dominated by a fresh `google.com`.** A blank window
  measures much lower; the number here is "browser plus one real page".
* **Windows startup is 7.8 s on this hardware.** Almost all of it is WebView2
  runtime initialisation on a cold CI VM with no profile — the same build starts
  noticeably faster on a warm machine. It is not a good number, and it is the
  number we have.
* Both figures are software-rendered. Hardware compositing is untested.

## What is not covered

* **No GUI interaction.** Nothing clicks a button, opens a menu or types into the
  omnibox. The handlers are exercised through their code paths, not through the
  user interface. A broken menu item would not be caught.
* **No GTK shell tests.** `src/main.rs` has zero unit tests — the browser logic
  that lives there (tab bookmarks, zoom bookmarks, dialogs) is only covered by
  compilation.
* **Website compatibility runs on Windows only.** The Linux job has no
  equivalent mode yet.
* **No accessibility testing.** Linux CI logs an AT-SPI warning because no
  accessibility bus exists on the runner; that is the extent of what is known
  about a11y.
* **No certificate tests.** Certificate validation is the engine's; there is no
  code path that weakens it, but nothing verifies that either.
* **No long-running soak test.** Memory is sampled for ten seconds, not hours.
* **No GPU paths.** CI runs software rendering, so hardware compositing,
  hardware video decode and GPU WebGL behaviour are untested.

## Known bugs and unsupported features

Reported honestly. Nothing here is a roadmap promise.

### Bugs

1. **Linux ignores per-site permission rules.** The rules are stored and the
   Windows shell enforces them; the GTK shell still denies every permission
   request unconditionally.
2. **Linux has no settings UI for session mode or site rules.** Search engines are
   selectable from the main menu (persisted in `prefs.json`); the session-mode and
   site-rule preferences are read but have no control, so in practice Linux is
   always a Private Session.
3. **Recently-closed depth differs.** 20 entries in the shared core, 10 in the
   GTK shell's own list.
4. **Linux downloads have no manager.** A completion dialog only: no list, no
   cancel, no progress, no resume.
5. **Windows window title only updates on load.** It shows the active page
   title, but a tab switch does not refresh it until the next title change.
6. **No "restore session?" prompt.** Crash recovery is silent: if the last run
   ended badly and restore is enabled, the tabs come back without asking.
7. **Private Session on Windows is InPrivate tabs, not an ephemeral profile.**
   Page data is not persisted, but the user-data folder still exists on disk
   with its cache and GPU caches.
8. **Bookmark export has no "save as".** It always writes
   `rustchrome-bookmarks.html` to the Downloads folder. (Folders and drag and
   drop arrived in 0.2.5.)

### Fixes prepared for 0.2.4 (local, not published)

- **#11 (enhancement):** Added GronnFalk as a built-in search engine preset in `rc-core` (shared by Windows shell); the Linux shell now reads `prefs.engine`, gets a **Search engine** menu, and builds its new-tab form from the active engine template.
- **#12 (bug, Linux):** Ignore WebKit "Frame load interrupted" load failures to avoid false error pages when navigation is superseded/downloaded.
- **#13 (bug, Windows):** Removed literal `</style>` text from `chrome.html` comment and made theme injection use a concatenated closing tag to avoid layout breakage/parsing issues.
- **Verification (local):** `cargo fmt --check` passed; `cargo clippy --all-targets -- -D warnings` passed; `cargo test -p rc-core` passed (47 tests); shell tests passed (8, interactive GTK harness run with a display); Linux release build passed; privacy probe passed 18/18 checks. Windows build/tests are expected to be green in CI (see CI for authoritative cross-platform results).

### Unsupported, by design or by absence

* No GPU/hardware acceleration verification — untested, may be used or not
  depending on the engine.
* No extensions beyond userscripts. No Web Store, no `chrome.*` APIs.
* No password manager, no autofill, no sync, no accounts, no telemetry.
* No ad or tracker blocker. Neither engine exposes a request-blocking API here;
  tracking prevention (Windows) and ITP (Linux) are engine heuristics, not a
  blocker, and no blocked-request count is shown because none is available.
* No Tor integration and no claim of anonymity. IP address is untouched.
* No macOS or Android target.
* No PDF viewer beyond what the engine renders inline.
* Linux packaging is a tarball; no `.deb`, `.rpm`, Flatpak or AppImage is
  produced by CI.
