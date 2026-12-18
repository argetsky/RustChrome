//! The bookmark tree: folders, sub-folders and their order.
//!
//! The top level of the tree is what the bookmarks bar shows. Nodes carry a
//! runtime id (never persisted) so the shells can address a node across
//! renders without holding a path that a concurrent move would invalidate.
//!
//! On disk the tree lives in `bookmarks-tree.json`. The pre-0.2.5 flat
//! `bookmarks.json` is only ever read, to migrate it: an older build that
//! still writes the flat file can never wipe the folders out, because it
//! cannot see them.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::data_dir;
use crate::store::{write_atomic, Bookmark};

/// Folders nested deeper than this are flattened into their parent on load
/// and import; it keeps every recursive walk bounded.
pub const MAX_DEPTH: usize = 32;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct BookmarkNode {
    #[serde(skip)]
    pub id: u64,
    pub title: String,
    /// `None` marks a folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<BookmarkNode>,
    /// The site's icon as a small image `data:` URL (see [`valid_icon`]).
    /// Filled once, the first time the bookmarked site is seen, and never
    /// refreshed afterwards: the file must not become a log of later visits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
}

impl BookmarkNode {
    pub fn link(title: &str, url: &str) -> Self {
        Self {
            id: 0,
            title: title.to_string(),
            url: Some(url.to_string()),
            children: Vec::new(),
            icon: None,
        }
    }

    pub fn folder(title: &str, children: Vec<BookmarkNode>) -> Self {
        Self {
            id: 0,
            title: title.to_string(),
            url: None,
            children,
            icon: None,
        }
    }

    pub fn is_folder(&self) -> bool {
        self.url.is_none()
    }
}

#[derive(Serialize, Deserialize)]
struct TreeFile {
    version: u32,
    items: Vec<BookmarkNode>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Bookmarks {
    items: Vec<BookmarkNode>,
    next_id: u64,
}

impl Default for Bookmarks {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

/// Largest icon kept with a bookmark. The UI stores 32px PNGs (a few KB);
/// anything bigger is not a favicon worth carrying in the file.
pub const MAX_ICON_LEN: usize = 24 * 1024;

/// An icon we are willing to store and render: a base64 raster `data:` URL of
/// bounded size. SVG is refused, so stored data can never carry markup.
pub fn valid_icon(src: &str) -> bool {
    const KINDS: [&str; 6] = ["png", "x-icon", "vnd.microsoft.icon", "gif", "jpeg", "webp"];
    let Some(rest) = src.strip_prefix("data:image/") else {
        return false;
    };
    let Some((kind, payload)) = rest.split_once(";base64,") else {
        return false;
    };
    src.len() <= MAX_ICON_LEN
        && KINDS.contains(&kind)
        && !payload.is_empty()
        && payload
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
}

/// The key icons are matched on: the host without a leading `www.`, so a
/// bookmark for `rust-lang.org` gets the icon of `www.rust-lang.org`.
pub fn icon_host(url: &str) -> Option<String> {
    let h = crate::url_host(url)?;
    Some(h.strip_prefix("www.").map(str::to_string).unwrap_or(h))
}

pub fn tree_path() -> PathBuf {
    data_dir().join("bookmarks-tree.json")
}

fn legacy_path() -> PathBuf {
    data_dir().join("bookmarks.json")
}

impl Bookmarks {
    pub fn new(items: Vec<BookmarkNode>) -> Self {
        let mut items = sanitize(items, 0);
        let mut next_id = 1;
        assign_ids(&mut items, &mut next_id);
        Self { items, next_id }
    }

    /// The tree file, else the legacy flat list, else nothing. Never fails.
    pub fn load() -> Self {
        if let Some(items) = std::fs::read_to_string(tree_path())
            .ok()
            .and_then(|s| serde_json::from_str::<TreeFile>(&s).ok())
            .map(|f| f.items)
        {
            return Self::new(items);
        }
        Self::from_legacy(
            std::fs::read_to_string(legacy_path())
                .ok()
                .and_then(|s| serde_json::from_str::<Vec<Bookmark>>(&s).ok())
                .unwrap_or_default(),
        )
    }

    pub fn from_legacy(flat: Vec<Bookmark>) -> Self {
        Self::new(
            flat.into_iter()
                .map(|b| BookmarkNode::link(&b.title, &b.url))
                .collect(),
        )
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(&TreeFile {
            version: 2,
            items: self.items.clone(),
        })
        .unwrap_or_default()
    }

    pub fn save(&self) -> std::io::Result<()> {
        write_atomic(&tree_path(), self.to_json().as_bytes())
    }

    /// The top level, i.e. the bookmarks bar.
    pub fn items(&self) -> &[BookmarkNode] {
        &self.items
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn get(&self, id: u64) -> Option<&BookmarkNode> {
        find(&self.items, id)
    }

    /// The folder holding `id`; `None` both for the top level and for an
    /// unknown id, so check `get` first when the difference matters.
    pub fn parent_of(&self, id: u64) -> Option<u64> {
        parent_of(&self.items, id, None).flatten()
    }

    /// The first bookmark (depth-first, in display order) for `url`.
    pub fn find_url(&self, url: &str) -> Option<u64> {
        if url.is_empty() {
            return None;
        }
        find_url(&self.items, url)
    }

    pub fn contains_url(&self, url: &str) -> bool {
        self.find_url(url).is_some()
    }

    /// Every bookmark in display order, without folders.
    pub fn links(&self) -> Vec<Bookmark> {
        let mut out = Vec::new();
        collect_links(&self.items, &mut out);
        out
    }

    /// Every folder in display order with its depth, for folder pickers.
    pub fn folders(&self) -> Vec<(u64, String, usize)> {
        let mut out = Vec::new();
        collect_folders(&self.items, 0, &mut out);
        out
    }

    fn alloc(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn children_mut(&mut self, parent: Option<u64>) -> Option<&mut Vec<BookmarkNode>> {
        match parent {
            None => Some(&mut self.items),
            Some(p) => match find_mut(&mut self.items, p) {
                Some(n) if n.is_folder() => Some(&mut n.children),
                _ => None,
            },
        }
    }

    /// Append a bookmark to `parent` (top level for `None`). An unknown or
    /// non-folder parent falls back to the top level so nothing is lost.
    pub fn add_link(&mut self, parent: Option<u64>, title: &str, url: &str) -> u64 {
        let title = if title.trim().is_empty() { url } else { title };
        let mut node = BookmarkNode::link(title.trim(), url.trim());
        node.id = self.alloc();
        let id = node.id;
        match self.children_mut(parent) {
            Some(c) => c.push(node),
            None => self.items.push(node),
        }
        id
    }

    pub fn add_folder(&mut self, parent: Option<u64>, title: &str) -> u64 {
        let title = if title.trim().is_empty() {
            "New folder"
        } else {
            title.trim()
        };
        let mut node = BookmarkNode::folder(title, Vec::new());
        node.id = self.alloc();
        let id = node.id;
        match self.children_mut(parent) {
            Some(c) => c.push(node),
            None => self.items.push(node),
        }
        id
    }

    /// Bookmark `url` if it is not bookmarked anywhere, else remove every
    /// bookmark for it. Returns whether the page is bookmarked afterwards.
    pub fn toggle(&mut self, title: &str, url: &str) -> bool {
        if url.is_empty() {
            return false;
        }
        if self.contains_url(url) {
            while let Some(id) = self.find_url(url) {
                self.remove(id);
            }
            false
        } else {
            self.add_link(None, title, url);
            true
        }
    }

    pub fn rename(&mut self, id: u64, title: &str) -> bool {
        let title = title.trim();
        if title.is_empty() {
            return false;
        }
        match find_mut(&mut self.items, id) {
            Some(n) => {
                n.title = title.to_string();
                true
            }
            None => false,
        }
    }

    /// Change a bookmark's address. Folders have none, so they refuse.
    pub fn set_url(&mut self, id: u64, url: &str) -> bool {
        let url = url.trim();
        if url.is_empty() {
            return false;
        }
        match find_mut(&mut self.items, id) {
            Some(n) if !n.is_folder() => {
                if n.url.as_deref().and_then(icon_host) != icon_host(url) {
                    n.icon = None;
                }
                n.url = Some(url.to_string());
                true
            }
            _ => false,
        }
    }

    /// Give `icon` to every bookmark of `host` (see [`icon_host`]) that has
    /// none yet. Returns whether anything changed.
    pub fn fill_icon(&mut self, host: &str, icon: &str) -> bool {
        if host.is_empty() || !valid_icon(icon) {
            return false;
        }
        fill_icon(&mut self.items, host, icon)
    }

    /// Bookmarks matching what is being typed in the address bar, best first.
    /// Every word typed must appear in the title or the address. An address
    /// that starts with the text ranks first (typing "rus" finds
    /// rust-lang.org), then titles with a word starting with it, then any
    /// other match; shorter addresses win ties.
    pub fn suggest(&self, query: &str, limit: usize) -> Vec<Suggestion> {
        let q = query.trim().to_lowercase();
        if q.is_empty() || limit == 0 {
            return Vec::new();
        }
        let words: Vec<&str> = q.split_whitespace().collect();
        let mut hits: Vec<(u8, usize, Suggestion)> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut visit = Vec::new();
        collect_link_nodes(&self.items, &mut visit);
        for n in visit {
            let Some(url) = n.url.as_deref() else {
                continue;
            };
            if !seen.insert(url) {
                continue;
            }
            let title = n.title.to_lowercase();
            let bare = bare_url(url);
            if !words.iter().all(|w| title.contains(w) || bare.contains(w)) {
                continue;
            }
            let score = if bare.starts_with(&q) {
                0
            } else if title.starts_with(&q)
                || title
                    .split(|c: char| !c.is_alphanumeric())
                    .any(|t| t.starts_with(words[0]))
            {
                1
            } else if bare.contains(&q) {
                2
            } else {
                3
            };
            hits.push((
                score,
                bare.len(),
                Suggestion {
                    title: n.title.clone(),
                    url: url.to_string(),
                    icon: n.icon.clone(),
                },
            ));
        }
        hits.sort_by_key(|(score, len, _)| (*score, *len));
        hits.into_iter().take(limit).map(|(_, _, s)| s).collect()
    }

    /// Whether some bookmark of `host` still lacks an icon.
    pub fn wants_icon(&self, host: &str) -> bool {
        fn walk(nodes: &[BookmarkNode], host: &str) -> bool {
            nodes.iter().any(|n| {
                (n.icon.is_none() && n.url.as_deref().and_then(icon_host).as_deref() == Some(host))
                    || walk(&n.children, host)
            })
        }
        !host.is_empty() && walk(&self.items, host)
    }

    /// Remove a node; a folder goes with everything inside it.
    pub fn remove(&mut self, id: u64) -> Option<BookmarkNode> {
        take(&mut self.items, id)
    }

    /// Move `id` into `parent` (top level for `None`) at `index`, counted in
    /// the destination *before* the node is taken out. That is what a drop
    /// target naturally reports, so a move within the same list lands where
    /// the user dropped it. Refuses to move a folder into itself or into one
    /// of its descendants, and to move into something that is not a folder.
    pub fn move_to(&mut self, id: u64, parent: Option<u64>, index: usize) -> bool {
        if Some(id) == parent {
            return false;
        }
        let Some(node) = self.get(id) else {
            return false;
        };
        if let Some(p) = parent {
            if find(&node.children, p).is_some() {
                return false;
            }
            match self.get(p) {
                Some(n) if n.is_folder() => {}
                _ => return false,
            }
        }
        let old_parent = self.parent_of(id);
        let old_index = self
            .siblings(old_parent)
            .and_then(|s| s.iter().position(|n| n.id == id));
        let Some(node) = self.remove(id) else {
            return false;
        };
        let mut index = index;
        if old_parent == parent {
            if let Some(old) = old_index {
                if old < index {
                    index -= 1;
                }
            }
        }
        let Some(list) = self.children_mut(parent) else {
            // Unreachable after the checks above; put it back rather than lose it.
            self.items.push(node);
            return false;
        };
        let index = index.min(list.len());
        list.insert(index, node);
        true
    }

    fn siblings(&self, parent: Option<u64>) -> Option<&Vec<BookmarkNode>> {
        match parent {
            None => Some(&self.items),
            Some(p) => self.get(p).map(|n| &n.children),
        }
    }

    /// Merge an imported tree. Links whose URL is already bookmarked anywhere
    /// are skipped; a folder merges into an existing folder of the same name
    /// at the same level. Folders left empty are not created.
    /// Returns (added, skipped).
    pub fn merge(&mut self, incoming: Vec<BookmarkNode>) -> (usize, usize) {
        let incoming = sanitize(incoming, 0);
        let mut seen: std::collections::HashSet<String> =
            self.links().into_iter().map(|b| b.url).collect();
        let mut added = 0;
        let mut skipped = 0;
        let mut next = self.next_id;
        merge_into(
            &mut self.items,
            incoming,
            &mut seen,
            &mut added,
            &mut skipped,
            &mut next,
        );
        self.next_id = next;
        (added, skipped)
    }
}

/// One address-bar suggestion.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Suggestion {
    pub title: String,
    pub url: String,
    pub icon: Option<String>,
}

/// An address as people type it: lowercase, no scheme, no `www.`.
fn bare_url(url: &str) -> String {
    let l = url.trim().to_lowercase();
    let l = l
        .strip_prefix("https://")
        .or_else(|| l.strip_prefix("http://"))
        .unwrap_or(&l);
    l.strip_prefix("www.").unwrap_or(l).to_string()
}

fn collect_link_nodes<'a>(nodes: &'a [BookmarkNode], out: &mut Vec<&'a BookmarkNode>) {
    for n in nodes {
        if !n.is_folder() {
            out.push(n);
        }
        collect_link_nodes(&n.children, out);
    }
}

fn fill_icon(nodes: &mut [BookmarkNode], host: &str, icon: &str) -> bool {
    let mut changed = false;
    for n in nodes {
        if n.icon.is_none() && n.url.as_deref().and_then(icon_host).as_deref() == Some(host) {
            n.icon = Some(icon.to_string());
            changed = true;
        }
        changed |= fill_icon(&mut n.children, host, icon);
    }
    changed
}

fn sanitize(nodes: Vec<BookmarkNode>, depth: usize) -> Vec<BookmarkNode> {
    let mut out = Vec::new();
    for mut n in nodes {
        if !n.icon.as_deref().is_some_and(valid_icon) || n.is_folder() {
            n.icon = None;
        }
        if let Some(url) = &n.url {
            if url.trim().is_empty() {
                continue;
            }
            // A link never has children; keep any it was given as siblings.
            let kids = std::mem::take(&mut n.children);
            out.push(n);
            out.extend(sanitize(kids, depth));
        } else if depth >= MAX_DEPTH {
            out.extend(sanitize(n.children, depth));
        } else {
            n.children = sanitize(n.children, depth + 1);
            out.push(n);
        }
    }
    out
}

fn assign_ids(nodes: &mut [BookmarkNode], next: &mut u64) {
    for n in nodes {
        n.id = *next;
        *next += 1;
        assign_ids(&mut n.children, next);
    }
}

fn find(nodes: &[BookmarkNode], id: u64) -> Option<&BookmarkNode> {
    for n in nodes {
        if n.id == id {
            return Some(n);
        }
        if let Some(f) = find(&n.children, id) {
            return Some(f);
        }
    }
    None
}

fn find_mut(nodes: &mut [BookmarkNode], id: u64) -> Option<&mut BookmarkNode> {
    for n in nodes {
        if n.id == id {
            return Some(n);
        }
        if let Some(f) = find_mut(&mut n.children, id) {
            return Some(f);
        }
    }
    None
}

/// `Some(parent)` when found (with `parent` itself `None` at the top level).
fn parent_of(nodes: &[BookmarkNode], id: u64, parent: Option<u64>) -> Option<Option<u64>> {
    for n in nodes {
        if n.id == id {
            return Some(parent);
        }
        if let Some(p) = parent_of(&n.children, id, Some(n.id)) {
            return Some(p);
        }
    }
    None
}

fn find_url(nodes: &[BookmarkNode], url: &str) -> Option<u64> {
    for n in nodes {
        if n.url.as_deref() == Some(url) {
            return Some(n.id);
        }
        if let Some(f) = find_url(&n.children, url) {
            return Some(f);
        }
    }
    None
}

fn take(nodes: &mut Vec<BookmarkNode>, id: u64) -> Option<BookmarkNode> {
    if let Some(pos) = nodes.iter().position(|n| n.id == id) {
        return Some(nodes.remove(pos));
    }
    nodes.iter_mut().find_map(|n| take(&mut n.children, id))
}

fn collect_links(nodes: &[BookmarkNode], out: &mut Vec<Bookmark>) {
    for n in nodes {
        if let Some(url) = &n.url {
            out.push(Bookmark {
                title: n.title.clone(),
                url: url.clone(),
            });
        }
        collect_links(&n.children, out);
    }
}

fn collect_folders(nodes: &[BookmarkNode], depth: usize, out: &mut Vec<(u64, String, usize)>) {
    for n in nodes {
        if n.is_folder() {
            out.push((n.id, n.title.clone(), depth));
            collect_folders(&n.children, depth + 1, out);
        }
    }
}

fn merge_into(
    dest: &mut Vec<BookmarkNode>,
    incoming: Vec<BookmarkNode>,
    seen: &mut std::collections::HashSet<String>,
    added: &mut usize,
    skipped: &mut usize,
    next: &mut u64,
) {
    for n in incoming {
        match n.url {
            Some(url) => {
                if !seen.insert(url.clone()) {
                    *skipped += 1;
                    continue;
                }
                let mut link = BookmarkNode::link(&n.title, &url);
                link.icon = n.icon;
                link.id = *next;
                *next += 1;
                dest.push(link);
                *added += 1;
            }
            None => {
                let existing = dest
                    .iter()
                    .position(|d| d.is_folder() && d.title == n.title);
                let created = existing.is_none();
                let pos = existing.unwrap_or_else(|| {
                    let mut f = BookmarkNode::folder(&n.title, Vec::new());
                    f.id = *next;
                    *next += 1;
                    dest.push(f);
                    dest.len() - 1
                });
                merge_into(
                    &mut dest[pos].children,
                    n.children,
                    seen,
                    added,
                    skipped,
                    next,
                );
                if created && dest[pos].children.is_empty() {
                    dest.remove(pos);
                }
            }
        }
    }
}

// ------------------------------------------------------------------- import

/// Parse a Netscape bookmark file (Chrome, Edge and Firefox exports) keeping
/// its folders. The browser's own "bookmarks bar" folder is unwrapped into the
/// top level, which is our bar.
pub fn parse_netscape_tree(html: &str) -> Vec<BookmarkNode> {
    // ASCII lowercasing keeps byte offsets, so `lower` indexes `html`.
    let lower = html.to_ascii_lowercase();
    // (folder, unwrap-into-parent)
    let mut stack: Vec<(BookmarkNode, bool)> = vec![(BookmarkNode::folder("", Vec::new()), false)];
    let mut pos = 0;
    loop {
        let next = [
            lower[pos..].find("<h3").map(|i| (i, 0)),
            lower[pos..].find("<a ").map(|i| (i, 1)),
            lower[pos..].find("</dl").map(|i| (i, 2)),
        ]
        .into_iter()
        .flatten()
        .min_by_key(|(i, _)| *i);
        let Some((rel, kind)) = next else { break };
        let at = pos + rel;
        match kind {
            0 => {
                let Some(tag_end) = lower[at..].find('>').map(|i| at + i) else {
                    break;
                };
                let Some(close) = lower[tag_end..].find("</h3>").map(|i| tag_end + i) else {
                    break;
                };
                let attrs = &html[at + 3..tag_end];
                let title = crate::features::html_unescape(html[tag_end + 1..close].trim());
                let unwrap = attrs
                    .to_ascii_lowercase()
                    .contains("personal_toolbar_folder=\"true\"");
                if stack.len() <= MAX_DEPTH {
                    stack.push((BookmarkNode::folder(&title, Vec::new()), unwrap));
                }
                pos = close + 5;
            }
            1 => {
                let Some(tag_end) = lower[at..].find('>').map(|i| at + i) else {
                    break;
                };
                let Some(close) = lower[tag_end..].find("</a>").map(|i| tag_end + i) else {
                    break;
                };
                let attrs = &html[at + 3..tag_end];
                let href = crate::features::attr_value(attrs, "href");
                // Chrome, Edge and Firefox exports embed the favicon.
                let icon = crate::features::attr_value(attrs, "icon").filter(|i| valid_icon(i));
                let tags = crate::features::attr_value(attrs, "tags").unwrap_or_default();
                let title = crate::features::html_unescape(html[tag_end + 1..close].trim());
                if let Some(url) = href {
                    // A single tag like "unsorted" marks Firefox's "Unsorted
                    // Bookmarks" placeholder rather than a real bookmark.
                    if acceptable_url(&url) && !tags.eq_ignore_ascii_case("unsorted") {
                        let title = if title.is_empty() { url.clone() } else { title };
                        if let Some(top) = stack.last_mut() {
                            let mut link = BookmarkNode::link(&title, &url);
                            link.icon = icon;
                            top.0.children.push(link);
                        }
                    }
                }
                pos = close + 4;
            }
            _ => {
                close_folder(&mut stack);
                pos = at + 4;
            }
        }
    }
    // Unterminated folders (a truncated file) still keep their contents.
    while stack.len() > 1 {
        close_folder(&mut stack);
    }
    stack
        .pop()
        .map(|(root, _)| root.children)
        .unwrap_or_default()
}

/// Fold the innermost open folder into its parent. The root never closes, so
/// a stray `</DL>` cannot drop what was parsed so far.
fn close_folder(stack: &mut Vec<(BookmarkNode, bool)>) {
    if stack.len() < 2 {
        return;
    }
    let Some((folder, unwrap)) = stack.pop() else {
        return;
    };
    if let Some(parent) = stack.last_mut() {
        if unwrap {
            parent.0.children.extend(folder.children);
        } else if !folder.children.is_empty() {
            parent.0.children.push(folder);
        }
    }
}

fn acceptable_url(url: &str) -> bool {
    let l = url.trim().to_ascii_lowercase();
    !l.is_empty() && !l.starts_with("javascript:") && !l.starts_with("place:")
}

/// Parse Chrome's own profile `Bookmarks` JSON keeping its folders. The
/// bookmark bar's contents become the top level; "Other bookmarks" and
/// "Mobile bookmarks" stay folders.
pub fn parse_chrome_tree(json: &str) -> Vec<BookmarkNode> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    let Some(roots) = v.get("roots") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(bar) = roots.get("bookmark_bar") {
        out.extend(chrome_children(bar, 0));
    }
    for (key, fallback) in [("other", "Other bookmarks"), ("synced", "Mobile bookmarks")] {
        if let Some(node) = roots.get(key) {
            let kids = chrome_children(node, 0);
            if !kids.is_empty() {
                let name = node
                    .get("name")
                    .and_then(|n| n.as_str())
                    .filter(|n| !n.is_empty())
                    .unwrap_or(fallback);
                out.push(BookmarkNode::folder(name, kids));
            }
        }
    }
    out
}

fn chrome_children(node: &serde_json::Value, depth: usize) -> Vec<BookmarkNode> {
    let mut out = Vec::new();
    if depth > MAX_DEPTH {
        return out;
    }
    let Some(children) = node.get("children").and_then(|c| c.as_array()) else {
        return out;
    };
    for child in children {
        let name = child.get("name").and_then(|n| n.as_str()).unwrap_or("");
        if let Some(url) = child.get("url").and_then(|u| u.as_str()) {
            if acceptable_url(url) {
                out.push(BookmarkNode::link(
                    if name.is_empty() { url } else { name },
                    url,
                ));
            }
        } else {
            let kids = chrome_children(child, depth + 1);
            if !kids.is_empty() {
                out.push(BookmarkNode::folder(name, kids));
            }
        }
    }
    out
}

/// Read a bookmarks file, sniffing the format instead of trusting the
/// extension: exports are often saved without one, and Chrome's own file has
/// no extension at all.
pub fn parse_file(path: &std::path::Path) -> Result<Vec<BookmarkNode>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let lower = text.to_ascii_lowercase();
    let items = if text.trim_start().starts_with('{') {
        parse_chrome_tree(&text)
    } else if lower.contains("<a ") {
        parse_netscape_tree(&text)
    } else {
        return Err(format!(
            "{} is neither a Netscape bookmark file nor a Chrome Bookmarks JSON file",
            path.display()
        ));
    };
    if items.is_empty() {
        return Err(format!("no bookmarks found in {}", path.display()));
    }
    Ok(items)
}

// ------------------------------------------------------------------- export

/// Netscape bookmark file with folders, readable by Chrome, Edge and Firefox.
pub fn export_netscape(b: &Bookmarks) -> String {
    let mut s = String::from(
        "<!DOCTYPE NETSCAPE-Bookmark-file-1>\n\
         <!-- This is an automatically generated file. Do not edit. -->\n\
         <META HTTP-EQUIV=\"Content-Type\" CONTENT=\"text/html; charset=UTF-8\">\n\
         <TITLE>Bookmarks</TITLE>\n<H1>Bookmarks</H1>\n<DL><p>\n",
    );
    export_nodes(&b.items, 1, &mut s);
    s.push_str("</DL><p>\n");
    s
}

fn export_nodes(nodes: &[BookmarkNode], depth: usize, s: &mut String) {
    let pad = "    ".repeat(depth);
    for n in nodes {
        match &n.url {
            Some(url) => {
                let icon = n
                    .icon
                    .as_deref()
                    .map(|i| format!(" ICON=\"{}\"", escape_attr(i)))
                    .unwrap_or_default();
                s.push_str(&format!(
                    "{pad}<DT><A HREF=\"{}\"{icon}>{}</A>\n",
                    escape_attr(url),
                    escape_text(&n.title)
                ))
            }
            None => {
                s.push_str(&format!(
                    "{pad}<DT><H3>{}</H3>\n{pad}<DL><p>\n",
                    escape_text(&n.title)
                ));
                export_nodes(&n.children, depth + 1, s);
                s.push_str(&format!("{pad}</DL><p>\n"));
            }
        }
    }
}

fn escape_attr(s: &str) -> String {
    s.replace('&', "&amp;").replace('"', "&quot;")
}

fn escape_text(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Bookmarks {
        Bookmarks::new(vec![
            BookmarkNode::link("A", "https://a.test/"),
            BookmarkNode::folder(
                "Dev",
                vec![
                    BookmarkNode::link("Rust", "https://rust-lang.org/"),
                    BookmarkNode::folder("Docs", vec![BookmarkNode::link("D", "https://d.test/")]),
                ],
            ),
            BookmarkNode::link("B", "https://b.test/"),
        ])
    }

    fn titles(nodes: &[BookmarkNode]) -> Vec<&str> {
        nodes.iter().map(|n| n.title.as_str()).collect()
    }

    fn id_of(b: &Bookmarks, title: &str) -> u64 {
        fn walk(nodes: &[BookmarkNode], t: &str) -> Option<u64> {
            nodes.iter().find_map(|n| {
                (n.title == t)
                    .then_some(n.id)
                    .or_else(|| walk(&n.children, t))
            })
        }
        walk(b.items(), title).expect("title exists")
    }

    #[test]
    fn ids_are_unique_and_addressable() {
        let b = sample();
        let mut ids: Vec<u64> = vec![
            id_of(&b, "A"),
            id_of(&b, "Dev"),
            id_of(&b, "Rust"),
            id_of(&b, "Docs"),
            id_of(&b, "D"),
            id_of(&b, "B"),
        ];
        assert!(ids.iter().all(|i| *i != 0));
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 6);
        assert_eq!(
            b.get(id_of(&b, "Rust")).unwrap().url.as_deref(),
            Some("https://rust-lang.org/")
        );
        assert_eq!(b.parent_of(id_of(&b, "D")), Some(id_of(&b, "Docs")));
        assert_eq!(b.parent_of(id_of(&b, "A")), None);
    }

    #[test]
    fn legacy_flat_list_migrates_in_order() {
        let b = Bookmarks::from_legacy(vec![
            Bookmark {
                title: "One".into(),
                url: "https://1.test/".into(),
            },
            Bookmark {
                title: "Two".into(),
                url: "https://2.test/".into(),
            },
        ]);
        assert_eq!(titles(b.items()), ["One", "Two"]);
        assert!(b.items().iter().all(|n| !n.is_folder()));
    }

    #[test]
    fn tree_roundtrips_through_json() {
        let b = sample();
        let file: TreeFile = serde_json::from_str(&b.to_json()).unwrap();
        assert_eq!(file.version, 2);
        let back = Bookmarks::new(file.items);
        assert_eq!(back, b);
        // Ids are runtime state and are never written.
        assert!(!b.to_json().contains("\"id\""));
    }

    #[test]
    fn an_empty_folder_survives_serialisation() {
        let mut b = Bookmarks::default();
        b.add_folder(None, "Empty");
        let file: TreeFile = serde_json::from_str(&b.to_json()).unwrap();
        let back = Bookmarks::new(file.items);
        assert!(back.items()[0].is_folder());
    }

    #[test]
    fn toggle_adds_then_removes_everywhere() {
        let mut b = sample();
        assert!(b.contains_url("https://rust-lang.org/"));
        assert!(!b.toggle("Rust", "https://rust-lang.org/"));
        assert!(!b.contains_url("https://rust-lang.org/"));
        assert!(b.toggle("New", "https://new.test/"));
        assert_eq!(b.items().last().unwrap().title, "New");
        assert!(!b.toggle("x", ""), "an empty url is never bookmarked");
    }

    #[test]
    fn add_into_folder_and_fallback_to_top_level() {
        let mut b = sample();
        let dev = id_of(&b, "Dev");
        let id = b.add_link(Some(dev), "", "https://c.test/");
        assert_eq!(b.parent_of(id), Some(dev));
        assert_eq!(b.get(id).unwrap().title, "https://c.test/");
        // A link is not a folder: the new node lands at the top level.
        let a = id_of(&b, "A");
        let id = b.add_link(Some(a), "E", "https://e.test/");
        assert_eq!(b.parent_of(id), None);
        let f = b.add_folder(Some(dev), "  ");
        assert_eq!(b.get(f).unwrap().title, "New folder");
    }

    #[test]
    fn rename_and_set_url() {
        let mut b = sample();
        let dev = id_of(&b, "Dev");
        assert!(b.rename(dev, " Code "));
        assert_eq!(b.get(dev).unwrap().title, "Code");
        assert!(!b.rename(dev, "   "));
        assert!(!b.set_url(dev, "https://x.test/"), "a folder has no url");
        let a = id_of(&b, "A");
        assert!(b.set_url(a, "https://a2.test/"));
        assert!(b.contains_url("https://a2.test/"));
    }

    #[test]
    fn removing_a_folder_removes_its_contents() {
        let mut b = sample();
        b.remove(id_of(&b, "Dev"));
        assert_eq!(titles(b.items()), ["A", "B"]);
        assert!(!b.contains_url("https://d.test/"));
    }

    #[test]
    fn reorder_within_the_same_list() {
        let mut b = sample();
        let a = id_of(&b, "A");
        // Drop "A" after "B": index 3 counted before removal.
        assert!(b.move_to(a, None, 3));
        assert_eq!(titles(b.items()), ["Dev", "B", "A"]);
        let bb = id_of(&b, "B");
        assert!(b.move_to(bb, None, 0));
        assert_eq!(titles(b.items()), ["B", "Dev", "A"]);
        // Dropping a node back in its own slot changes nothing.
        let dev = id_of(&b, "Dev");
        assert!(b.move_to(dev, None, 1));
        assert_eq!(titles(b.items()), ["B", "Dev", "A"]);
        assert!(b.move_to(dev, None, 2));
        assert_eq!(titles(b.items()), ["B", "Dev", "A"]);
    }

    #[test]
    fn move_into_and_out_of_folders() {
        let mut b = sample();
        let a = id_of(&b, "A");
        let docs = id_of(&b, "Docs");
        assert!(b.move_to(a, Some(docs), 0));
        assert_eq!(b.parent_of(a), Some(docs));
        assert_eq!(titles(&b.get(docs).unwrap().children), ["A", "D"]);
        assert!(b.move_to(a, None, 99), "an index past the end appends");
        assert_eq!(titles(b.items()), ["Dev", "B", "A"]);
    }

    #[test]
    fn a_folder_cannot_move_into_itself_or_a_descendant() {
        let mut b = sample();
        let dev = id_of(&b, "Dev");
        let docs = id_of(&b, "Docs");
        let before = b.clone();
        assert!(!b.move_to(dev, Some(dev), 0));
        assert!(!b.move_to(dev, Some(docs), 0));
        assert!(!b.move_to(dev, Some(id_of(&b, "A")), 0), "not into a link");
        assert!(!b.move_to(9999, None, 0));
        assert_eq!(b, before, "a refused move changes nothing");
    }

    #[test]
    fn folders_lists_depth_first_with_depth() {
        let b = sample();
        let f: Vec<(String, usize)> = b.folders().into_iter().map(|(_, t, d)| (t, d)).collect();
        assert_eq!(f, [("Dev".to_string(), 0), ("Docs".to_string(), 1)]);
    }

    #[test]
    fn links_flatten_in_display_order() {
        let urls: Vec<String> = sample().links().into_iter().map(|l| l.url).collect();
        assert_eq!(
            urls,
            [
                "https://a.test/",
                "https://rust-lang.org/",
                "https://d.test/",
                "https://b.test/"
            ]
        );
    }

    #[test]
    fn sanitize_drops_empty_urls_and_hoists_children_of_links() {
        let mut odd = BookmarkNode::link("L", "https://l.test/");
        odd.children
            .push(BookmarkNode::link("K", "https://k.test/"));
        let b = Bookmarks::new(vec![BookmarkNode::link("Empty", "  "), odd]);
        assert_eq!(titles(b.items()), ["L", "K"]);
    }

    #[test]
    fn very_deep_nesting_is_flattened() {
        let mut node =
            BookmarkNode::folder("leaf", vec![BookmarkNode::link("x", "https://x.test/")]);
        for i in 0..100 {
            node = BookmarkNode::folder(&format!("f{i}"), vec![node]);
        }
        let b = Bookmarks::new(vec![node]);
        let max = b.folders().into_iter().map(|(_, _, d)| d).max().unwrap();
        assert!(max < MAX_DEPTH);
        assert!(b.contains_url("https://x.test/"));
    }

    const CHROME_EXPORT: &str = r#"<!DOCTYPE NETSCAPE-Bookmark-file-1>
<DL><p>
    <DT><H3 ADD_DATE="1" PERSONAL_TOOLBAR_FOLDER="true">Bookmarks bar</H3>
    <DL><p>
        <DT><A HREF="https://example.com/">Example &amp; Co</A>
        <DT><H3>Work</H3>
        <DL><p>
            <DT><A HREF="https://jira.test/">Jira</A>
            <DT><H3>Empty</H3>
            <DL><p>
            </DL><p>
        </DL><p>
        <DT><A HREF="javascript:alert(1)">bad</A>
    </DL><p>
    <DT><H3>Other bookmarks</H3>
    <DL><p>
        <DT><A HREF="https://other.test/">Other</A>
    </DL><p>
</DL><p>"#;

    #[test]
    fn netscape_import_keeps_folders_and_unwraps_the_bar() {
        let t = parse_netscape_tree(CHROME_EXPORT);
        assert_eq!(titles(&t), ["Example & Co", "Work", "Other bookmarks"]);
        assert!(t[1].is_folder());
        assert_eq!(
            titles(&t[1].children),
            ["Jira"],
            "empty folders and javascript: are dropped"
        );
        assert_eq!(t[2].children[0].url.as_deref(), Some("https://other.test/"));
    }

    #[test]
    fn netscape_import_survives_a_truncated_file() {
        let t = parse_netscape_tree(
            "<DL><p><DT><H3>F</H3><DL><p><DT><A HREF=\"https://f.test/\">F1</A>",
        );
        assert_eq!(titles(&t), ["F"]);
        assert_eq!(titles(&t[0].children), ["F1"]);
    }

    #[test]
    fn chrome_profile_import_keeps_folders() {
        let json = r#"{"roots":{
            "bookmark_bar":{"children":[
                {"type":"url","name":"A","url":"https://a.test/"},
                {"type":"folder","name":"F","children":[
                    {"type":"url","name":"B","url":"https://b.test/"}]}]},
            "other":{"name":"Other bookmarks","children":[
                {"type":"url","name":"O","url":"https://o.test/"}]},
            "synced":{"children":[]}}}"#;
        let t = parse_chrome_tree(json);
        assert_eq!(titles(&t), ["A", "F", "Other bookmarks"]);
        assert_eq!(titles(&t[1].children), ["B"]);
    }

    #[test]
    fn merge_skips_known_urls_and_reuses_folders() {
        let mut b = sample();
        let (added, skipped) = b.merge(vec![
            BookmarkNode::link("A again", "https://a.test/"),
            BookmarkNode::folder(
                "Dev",
                vec![
                    BookmarkNode::link("Rust", "https://rust-lang.org/"),
                    BookmarkNode::link("Crates", "https://crates.io/"),
                ],
            ),
            BookmarkNode::folder(
                "Dupes only",
                vec![BookmarkNode::link("B", "https://b.test/")],
            ),
            BookmarkNode::link("New", "https://new.test/"),
        ]);
        assert_eq!((added, skipped), (2, 3));
        assert_eq!(
            titles(b.items()),
            ["A", "Dev", "B", "New"],
            "no empty folder is created"
        );
        let dev = id_of(&b, "Dev");
        assert_eq!(
            titles(&b.get(dev).unwrap().children),
            ["Rust", "Docs", "Crates"]
        );
        let crates = id_of(&b, "Crates");
        assert_eq!(b.parent_of(crates), Some(dev));
    }

    #[test]
    fn merge_keeps_an_existing_empty_folder() {
        let mut b = Bookmarks::default();
        b.add_folder(None, "Keep");
        b.merge(vec![BookmarkNode::folder(
            "Keep",
            vec![BookmarkNode::link("x", "https://x.test/")],
        )]);
        b.merge(vec![BookmarkNode::folder("Keep", vec![])]);
        assert_eq!(titles(b.items()), ["Keep"]);
        assert_eq!(b.items()[0].children.len(), 1);
    }

    fn urls(s: Vec<Suggestion>) -> Vec<String> {
        s.into_iter().map(|s| s.url).collect()
    }

    #[test]
    fn suggestions_rank_address_prefix_first() {
        let b = Bookmarks::new(vec![
            BookmarkNode::link("The Rust book", "https://doc.rust-lang.org/book/"),
            BookmarkNode::folder(
                "Dev",
                vec![BookmarkNode::link("Rust", "https://www.rust-lang.org/")],
            ),
            BookmarkNode::link("Trust and safety", "https://example.com/trust"),
            BookmarkNode::link("Nothing", "https://nothing.test/"),
        ]);
        assert_eq!(
            urls(b.suggest("rus", 10)),
            [
                "https://www.rust-lang.org/",
                "https://doc.rust-lang.org/book/",
                "https://example.com/trust"
            ],
            "address prefix (ignoring www.), then title word, then anywhere"
        );
        assert_eq!(
            urls(b.suggest("RUST book", 10)),
            ["https://doc.rust-lang.org/book/"]
        );
        assert_eq!(b.suggest("rus", 1).len(), 1);
        assert!(b.suggest("   ", 10).is_empty());
        assert!(b.suggest("zzz", 10).is_empty());
    }

    #[test]
    fn suggestions_skip_folders_and_duplicate_urls() {
        let b = Bookmarks::new(vec![
            BookmarkNode::folder("Rust", vec![BookmarkNode::link("A", "https://a.test/")]),
            BookmarkNode::link("Rust one", "https://r.test/"),
            BookmarkNode::link("Rust two", "https://r.test/"),
        ]);
        let s = b.suggest("rust", 10);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].title, "Rust one");
    }

    const ICON: &str = "data:image/png;base64,iVBORw0KGgo=";

    #[test]
    fn icons_are_validated() {
        assert!(valid_icon(ICON));
        assert!(valid_icon("data:image/x-icon;base64,AAAB"));
        assert!(
            !valid_icon("data:image/svg+xml;base64,PHN2Zz4="),
            "no markup"
        );
        assert!(!valid_icon("https://a.test/favicon.ico"), "no remote fetch");
        assert!(!valid_icon("data:image/png;base64,\"onerror=x"));
        assert!(!valid_icon("data:image/png;base64,"));
        let big = format!("data:image/png;base64,{}", "A".repeat(MAX_ICON_LEN));
        assert!(!valid_icon(&big));
    }

    #[test]
    fn icon_host_ignores_www() {
        assert_eq!(
            icon_host("https://www.Rust-lang.org/x").as_deref(),
            Some("rust-lang.org")
        );
        assert_eq!(
            icon_host("https://rust-lang.org/").as_deref(),
            Some("rust-lang.org")
        );
        assert_eq!(icon_host("file:///x"), None);
    }

    #[test]
    fn icons_are_filled_once_and_survive_a_reload() {
        let mut b = sample();
        assert!(b.wants_icon("rust-lang.org"));
        assert!(!b.fill_icon("rust-lang.org", "javascript:alert(1)"));
        assert!(b.fill_icon("rust-lang.org", ICON));
        let rust = id_of(&b, "Rust");
        assert_eq!(b.get(rust).unwrap().icon.as_deref(), Some(ICON));
        assert!(!b.wants_icon("rust-lang.org"));
        // Never refreshed: a later visit must not rewrite the file.
        let other = "data:image/png;base64,AAAA";
        assert!(!b.fill_icon("rust-lang.org", other));
        assert_eq!(b.get(rust).unwrap().icon.as_deref(), Some(ICON));
        let file: TreeFile = serde_json::from_str(&b.to_json()).unwrap();
        assert_eq!(Bookmarks::new(file.items), b);
    }

    #[test]
    fn changing_the_site_drops_the_icon() {
        let mut b = sample();
        b.fill_icon("a.test", ICON);
        let a = id_of(&b, "A");
        b.set_url(a, "https://a.test/other");
        assert!(b.get(a).unwrap().icon.is_some(), "same site keeps it");
        b.set_url(a, "https://elsewhere.test/");
        assert!(b.get(a).unwrap().icon.is_none());
    }

    #[test]
    fn invalid_stored_icons_are_dropped_on_load() {
        let mut n = BookmarkNode::link("A", "https://a.test/");
        n.icon = Some("data:image/svg+xml;base64,PHN2Zz4=".into());
        let mut f = BookmarkNode::folder("F", vec![]);
        f.icon = Some(ICON.into());
        let b = Bookmarks::new(vec![n, f]);
        assert!(b.items().iter().all(|n| n.icon.is_none()));
    }

    #[test]
    fn import_and_export_carry_icons() {
        let html = format!(
            "<DL><p><DT><A HREF=\"https://a.test/\" ICON_URI=\"https://a.test/f.ico\" ICON=\"{ICON}\">A</A>\
             <DT><A HREF=\"https://b.test/\" ICON=\"data:image/svg+xml;base64,PHN2Zz4=\">B</A></DL><p>"
        );
        let t = parse_netscape_tree(&html);
        assert_eq!(t[0].icon.as_deref(), Some(ICON));
        assert_eq!(t[1].icon, None, "svg is refused");
        let b = Bookmarks::new(t);
        let back = Bookmarks::new(parse_netscape_tree(&export_netscape(&b)));
        assert_eq!(back, b);
        let mut m = Bookmarks::default();
        m.merge(b.items().to_vec());
        assert_eq!(
            m.items()[0].icon.as_deref(),
            Some(ICON),
            "merge keeps icons"
        );
    }

    #[test]
    fn export_roundtrips_with_folders() {
        let mut b = sample();
        let a = id_of(&b, "A");
        b.rename(a, "Quote \" & <tag>");
        b.set_url(a, "https://a.test/?x=1&y=2");
        let html = export_netscape(&b);
        let back = Bookmarks::new(parse_netscape_tree(&html));
        assert_eq!(back, b);
    }
}
