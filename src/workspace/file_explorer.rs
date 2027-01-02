//! Native GPUI file tree explorer sidebar for [`Workspace`].
//!
//! Docks cleanly outside the editor's pane split tree (left or right), with
//! Liquid Glass / beveled or flat chrome, drag-to-resize handle, native `gix`
//! git status & `.gitignore` dimming (zero `git` subprocesses), LSP diagnostic
//! rollups, live filesystem watching, inline create/rename, right-click context
//! menu, top delete confirmation sheet, live `/` filtering, and full keyboard
//! navigation (`↑`/`↓`/`←`/`→`, `j`/`k`/`h`/`l`, `Enter`, `a`/`A`/`r`/`d`/`.`,
//! `Esc`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::{
    AnyElement, ClipboardItem, ColorExt, Context, FocusHandle, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, ParentElement, Pixels, Point, ScrollHandle, SharedString, Size,
    Styled, Window, div, prelude::*, px,
};
use notify_debouncer_mini::notify::RecursiveMode;
use notify_debouncer_mini::{DebounceEventResult, DebouncedEventBatch, Debouncer, new_debouncer};

use crate::settings::{FileExplorerPosition, Settings};
use crate::theme::Theme;
use crate::util::HideConsole;

use super::{Colors, Workspace};

pub(super) const DEFAULT_EXPLORER_WIDTH: f32 = 248.0;
const MIN_EXPLORER_WIDTH: f32 = 170.0;
const MAX_EXPLORER_WIDTH: f32 = 520.0;
const EXPLORER_ROW_HEIGHT: f32 = 26.0;

type ExplorerAction = Box<dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>)>;
type ExplorerSimpleAction = Box<dyn Fn(&mut Workspace, &mut Context<Workspace>)>;

/// Commands dispatched from Scheme / Editor to the owning [`Workspace`]'s
/// native file explorer sidebar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileExplorerCommand {
    Toggle,
    Focus,
    RevealActive,
    OpenRoot(PathBuf),
}

/// Git worktree/index status for a file or rolled up onto an ancestor folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitFileStatus {
    Conflicted,
    Modified,
    Added,
    Untracked,
    Deleted,
}

impl GitFileStatus {
    fn rank(self) -> u8 {
        match self {
            Self::Conflicted => 5,
            Self::Modified => 4,
            Self::Deleted => 3,
            Self::Added => 2,
            Self::Untracked => 1,
        }
    }

    pub(crate) fn badge(self) -> &'static str {
        match self {
            Self::Conflicted => "!",
            Self::Modified => "M",
            Self::Added => "A",
            Self::Untracked => "U",
            Self::Deleted => "D",
        }
    }

    fn merge(a: Option<Self>, b: Self) -> Self {
        match a {
            Some(prev) if prev.rank() >= b.rank() => prev,
            _ => b,
        }
    }

    fn from_xy(x: char, y: char) -> Option<Self> {
        if matches!((x, y), ('U', _) | (_, 'U') | ('A', 'A') | ('D', 'D')) {
            Some(Self::Conflicted)
        } else if x == '?' && y == '?' {
            Some(Self::Untracked)
        } else if x == 'M' || y == 'M' {
            Some(Self::Modified)
        } else if x == 'A' {
            Some(Self::Added)
        } else if x == 'D' || y == 'D' {
            Some(Self::Deleted)
        } else {
            None
        }
    }
}

/// One visible row in the flattened file tree.
#[derive(Clone, Debug)]
pub struct FileTreeEntry {
    pub path: PathBuf,
    pub name: String,
    pub depth: usize,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub expanded: bool,
    pub ignored: bool,
    pub hidden: bool,
    pub git_status: Option<GitFileStatus>,
}

/// Active inline text input inside the file tree (new file, new folder, or rename).
#[derive(Clone, Debug)]
pub(super) enum InlineEditKind {
    NewFile { parent: PathBuf },
    NewFolder { parent: PathBuf },
    Rename { target: PathBuf, is_dir: bool },
}

#[derive(Clone, Debug)]
pub(super) struct ExplorerInlineEdit {
    pub kind: InlineEditKind,
    pub text: String,
    /// Char index within `text`.
    pub cursor: usize,
}

impl ExplorerInlineEdit {
    fn new(kind: InlineEditKind, initial: String) -> Self {
        let cursor = initial.chars().count();
        Self {
            kind,
            text: initial,
            cursor,
        }
    }

    fn byte_index(&self, char_idx: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_idx)
            .map(|(b, _)| b)
            .unwrap_or(self.text.len())
    }

    fn insert_str(&mut self, s: &str) {
        let clean: String = s
            .chars()
            .filter(|&c| !crate::util::is_line_break(c) && !c.is_control())
            .collect();
        if clean.is_empty() {
            return;
        }
        let b = self.byte_index(self.cursor);
        self.text.insert_str(b, &clean);
        self.cursor += clean.chars().count();
    }

    fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let end = self.byte_index(self.cursor);
        let start = self.byte_index(self.cursor - 1);
        self.text.replace_range(start..end, "");
        self.cursor -= 1;
    }

    fn delete(&mut self) {
        let len = self.text.chars().count();
        if self.cursor >= len {
            return;
        }
        let start = self.byte_index(self.cursor);
        let end = self.byte_index(self.cursor + 1);
        self.text.replace_range(start..end, "");
    }

    fn split_at_cursor(&self) -> (&str, &str) {
        let b = self.byte_index(self.cursor);
        self.text.split_at(b)
    }
}

/// Floating right-click menu inside the file tree explorer.
#[derive(Clone, Debug)]
pub(super) struct ExplorerContextMenu {
    pub position: Point<Pixels>,
    /// `(path, is_dir)` of the clicked row, or `None` for empty space (root).
    pub target: Option<(PathBuf, bool)>,
}

/// Top confirmation sheet for deleting a file or directory from the explorer.
#[derive(Clone, Debug)]
pub(super) struct ExplorerDeleteConfirm {
    pub target: PathBuf,
    pub is_dir: bool,
    /// `0` = Cancel (safe default), `1` = Delete.
    pub selected: usize,
}

/// Output of a background directory + git status scan.
#[derive(Clone, Debug)]
pub(crate) struct TreeScanResult {
    pub root: PathBuf,
    pub branch: String,
    pub entries: Vec<FileTreeEntry>,
}

/// State owned by [`Workspace`] for the native GPUI file tree explorer.
pub(super) struct FileExplorerState {
    pub open: bool,
    pub focus_handle: FocusHandle,
    pub root: PathBuf,
    pub branch: String,
    pub width: f32,
    pub resizing: bool,
    pub resize_origin_x: f32,
    pub resize_start_width: f32,
    pub expanded: HashSet<PathBuf>,
    pub entries: Vec<FileTreeEntry>,
    pub selected: Option<PathBuf>,
    pub scroll_handle: ScrollHandle,
    pub filter: String,
    pub filter_active: bool,
    pub show_hidden_override: Option<bool>,
    pub inline_edit: Option<ExplorerInlineEdit>,
    pub context_menu: Option<ExplorerContextMenu>,
    pub delete_confirm: Option<ExplorerDeleteConfirm>,
    pub status_error: Option<String>,
    /// Active tab-group ID when the explorer root was last synced or set.
    last_tab_group_id: Option<u64>,
    refresh_seq: u64,
    watcher: Option<Debouncer<notify_debouncer_mini::notify::RecommendedWatcher>>,
    watcher_task: Option<gpui::Task<()>>,
    watched_dirs: HashSet<PathBuf>,
}

impl FileExplorerState {
    pub(super) fn new(cx: &mut Context<Workspace>) -> Self {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self {
            open: false,
            focus_handle: cx.focus_handle(),
            root: cwd,
            branch: String::new(),
            width: DEFAULT_EXPLORER_WIDTH,
            resizing: false,
            resize_origin_x: 0.0,
            resize_start_width: DEFAULT_EXPLORER_WIDTH,
            expanded: HashSet::new(),
            entries: Vec::new(),
            selected: None,
            scroll_handle: ScrollHandle::new(),
            filter: String::new(),
            filter_active: false,
            show_hidden_override: None,
            inline_edit: None,
            context_menu: None,
            delete_confirm: None,
            status_error: None,
            last_tab_group_id: None,
            refresh_seq: 0,
            watcher: None,
            watcher_task: None,
            watched_dirs: HashSet::new(),
        }
    }

    pub(super) fn show_hidden(&self, settings: &Settings) -> bool {
        self.show_hidden_override
            .unwrap_or_else(|| settings.file_explorer_show_hidden())
    }

    /// Visible entries after applying the active `/` filter (if any).
    pub(super) fn visible_entries(&self) -> Vec<&FileTreeEntry> {
        let q = self.filter.trim().to_ascii_lowercase();
        if q.is_empty() {
            return self.entries.iter().collect();
        }
        self.entries
            .iter()
            .filter(|e| {
                e.name.to_ascii_lowercase().contains(&q)
                    || e.path
                        .strip_prefix(&self.root)
                        .ok()
                        .is_some_and(|rel| rel.to_string_lossy().to_ascii_lowercase().contains(&q))
            })
            .collect()
    }

    /// Target directory for "New File" / "New Folder" based on current selection.
    pub(super) fn context_dir(&self) -> PathBuf {
        if let Some(sel) = &self.selected
            && let Some(entry) = self.entries.iter().find(|e| &e.path == sel)
        {
            if entry.is_dir {
                return entry.path.clone();
            }
            if let Some(parent) = entry.path.parent() {
                return parent.to_path_buf();
            }
        }
        self.root.clone()
    }

    fn stop_watcher(&mut self) {
        self.watcher = None;
        self.watcher_task = None;
        self.watched_dirs.clear();
    }
}

// --- Pure filesystem & git helpers -------------------------------------------

/// Discover the project root enclosing `start` (preferring a `.git` root, else
/// common project markers like `Cargo.toml` / `package.json`, else `start`).
pub(crate) fn discover_project_root(start: &Path) -> PathBuf {
    let dir = if start.is_file() {
        start.parent().unwrap_or(start)
    } else {
        start
    };
    let canonical = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if let Ok(repo) = gix::discover(&canonical)
        && let Some(workdir) = repo.workdir()
    {
        return std::fs::canonicalize(workdir).unwrap_or_else(|_| workdir.to_path_buf());
    }
    const MARKERS: &[&str] = &[
        "Cargo.toml",
        "package.json",
        "pyproject.toml",
        "go.mod",
        "flake.nix",
        "Makefile",
    ];
    let mut cur = canonical.as_path();
    loop {
        if MARKERS.iter().any(|m| cur.join(m).exists()) {
            return cur.to_path_buf();
        }
        let Some(parent) = cur.parent() else {
            break;
        };
        cur = parent;
    }
    canonical
}

/// All ancestor directories strictly inside `root` needed to reveal `target`.
pub(crate) fn ancestor_dirs_between(root: &Path, target: &Path) -> Vec<PathBuf> {
    let norm_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let norm_target = std::fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
    let Ok(rel) = norm_target.strip_prefix(&norm_root) else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    let mut cur = norm_root;
    let components: Vec<_> = rel.components().collect();
    if components.len() <= 1 {
        return dirs;
    }
    for comp in &components[..components.len() - 1] {
        cur = cur.join(comp.as_os_str());
        dirs.push(cur.clone());
    }
    dirs
}

/// Map a file name to a Lucide SVG asset path in `assets/icons/`.
pub(crate) fn file_icon_for_name(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "dockerfile" | "makefile" | "gnumakefile" | "justfile" | "cmakelists.txt"
    ) {
        return "icons/file-code.svg";
    }
    if matches!(
        lower.as_str(),
        "readme" | "license" | "copying" | "changelog" | "authors"
    ) {
        return "icons/file-text.svg";
    }
    let ext = Path::new(&lower)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    match ext {
        "rs" | "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "go" | "py" | "js" | "mjs" | "cjs"
        | "ts" | "tsx" | "jsx" | "java" | "kt" | "kts" | "swift" | "cs" | "php" | "rb" | "sh"
        | "bash" | "zsh" | "fish" | "scm" | "el" | "lisp" | "clj" | "ml" | "mli" | "hs" | "zig"
        | "lua" | "nix" | "sql" | "html" | "htm" | "css" | "scss" | "sass" | "vue" | "svelte"
        | "proto" | "hcl" | "tf" | "ex" | "exs" | "erl" | "r" | "jl" | "dart" | "scala" => {
            "icons/file-code.svg"
        }
        "json" | "jsonc" | "toml" | "yaml" | "yml" | "xml" | "ini" | "cfg" | "conf" | "lock"
        | "env" => "icons/braces.svg",
        "csv" | "tsv" | "xlsx" | "xls" | "ods" => "icons/grid.svg",
        "png" | "jpg" | "jpeg" | "gif" | "svg" | "webp" | "ico" | "bmp" | "heic" | "heif" => {
            "icons/image.svg"
        }
        "md" | "markdown" | "org" | "txt" | "rst" | "adoc" | "tex" | "log" => "icons/file-text.svg",
        _ => "icons/file.svg",
    }
}

/// Choose a non-colliding sibling path when duplicating `src` (`foo.rs` -> `foo copy.rs`).
pub(crate) fn duplicate_target_path(src: &Path) -> PathBuf {
    let parent = src.parent().unwrap_or_else(|| Path::new("."));
    let stem = src.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
    let ext = src.extension().and_then(|e| e.to_str());
    let candidate = |suffix: &str| match ext {
        Some(e) if !e.is_empty() => parent.join(format!("{stem}{suffix}.{e}")),
        _ => parent.join(format!("{stem}{suffix}")),
    };
    let first = candidate(" copy");
    if !first.exists() {
        return first;
    }
    for n in 2..=999 {
        let next = candidate(&format!(" copy {n}"));
        if !next.exists() {
            return next;
        }
    }
    candidate(" copy-new")
}

/// Build a `.gitignore` matcher rooted at `root` (plus repo `.git/info/exclude`
/// if present) without spawning any `git` subprocess.
fn build_gitignore(root: &Path) -> Option<ignore::gitignore::Gitignore> {
    let mut builder = ignore::gitignore::GitignoreBuilder::new(root);
    let mut added = false;
    let root_ignore = root.join(".gitignore");
    if root_ignore.is_file() {
        let _ = builder.add(&root_ignore);
        added = true;
    }
    if let Ok(repo) = gix::discover(root) {
        let exclude = repo.git_dir().join("info/exclude");
        if exclude.is_file() {
            let _ = builder.add(&exclude);
            added = true;
        }
        if let Some(wd) = repo.workdir() {
            let wd_ignore = wd.join(".gitignore");
            if wd_ignore.is_file() && wd_ignore != root_ignore {
                let _ = builder.add(&wd_ignore);
                added = true;
            }
        }
    }
    if !added {
        return None;
    }
    builder.build().ok()
}

/// Scan `root` + any `expanded` subdirectories, attaching native `gix` git
/// status (including directory rollups) and `.gitignore` dimming. Safe to run
/// on a background thread.
pub(crate) fn scan_file_tree(
    root: &Path,
    expanded: &HashSet<PathBuf>,
    show_hidden: bool,
) -> TreeScanResult {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut branch = String::new();
    let mut file_git: HashMap<PathBuf, GitFileStatus> = HashMap::new();
    let mut dir_git: HashMap<PathBuf, GitFileStatus> = HashMap::new();

    if let Ok(repo) = gix::discover(&root) {
        branch = repo
            .head_name()
            .ok()
            .flatten()
            .map(|n| n.shorten().to_string())
            .unwrap_or_default();
        if let Some(workdir) = repo.workdir() {
            let workdir = std::fs::canonicalize(workdir).unwrap_or_else(|_| workdir.to_path_buf());
            if let Ok(status_entries) = crate::git::gix_status_entries(&repo) {
                for se in status_entries {
                    let Some(st) = GitFileStatus::from_xy(se.x, se.y) else {
                        continue;
                    };
                    let rel = se.path.trim_end_matches('/');
                    let full = workdir.join(rel);
                    file_git
                        .entry(full.clone())
                        .and_modify(|prev| *prev = GitFileStatus::merge(Some(*prev), st))
                        .or_insert(st);
                    let mut anc = full.parent();
                    while let Some(dir) = anc {
                        dir_git
                            .entry(dir.to_path_buf())
                            .and_modify(|prev| *prev = GitFileStatus::merge(Some(*prev), st))
                            .or_insert(st);
                        if dir == root || dir == workdir {
                            break;
                        }
                        anc = dir.parent();
                    }
                }
            }
        }
    }

    let gitignore = build_gitignore(&root);
    let mut entries = Vec::new();
    collect_dir_entries(
        &root,
        0,
        expanded,
        show_hidden,
        gitignore.as_ref(),
        &file_git,
        &dir_git,
        false,
        &mut entries,
    );

    TreeScanResult {
        root,
        branch,
        entries,
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_dir_entries(
    dir: &Path,
    depth: usize,
    expanded: &HashSet<PathBuf>,
    show_hidden: bool,
    gitignore: Option<&ignore::gitignore::Gitignore>,
    file_git: &HashMap<PathBuf, GitFileStatus>,
    dir_git: &HashMap<PathBuf, GitFileStatus>,
    parent_ignored: bool,
    out: &mut Vec<FileTreeEntry>,
) {
    // Guard against pathological symlink loops.
    if depth > 32 {
        return;
    }
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<(String, PathBuf, bool, bool)> = Vec::new();
    for entry in read_dir.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".git" {
            continue;
        }
        let hidden = name.starts_with('.');
        if hidden && !show_hidden {
            continue;
        }
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path).ok();
        let is_symlink = meta.as_ref().is_some_and(|m| m.file_type().is_symlink());
        let is_dir = if is_symlink {
            std::fs::metadata(&path).is_ok_and(|m| m.is_dir())
        } else {
            meta.as_ref().is_some_and(|m| m.is_dir())
        };
        children.push((name, path, is_dir, is_symlink));
    }

    children.sort_by(|a, b| {
        b.2.cmp(&a.2)
            .then_with(|| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()))
            .then_with(|| a.0.cmp(&b.0))
    });

    for (name, path, is_dir, is_symlink) in children {
        let hidden = name.starts_with('.');
        let ignored = parent_ignored
            || gitignore
                .is_some_and(|gi| gi.matched_path_or_any_parents(&path, is_dir).is_ignore());
        let is_expanded = is_dir && expanded.contains(&path);
        let git_status = if ignored {
            None
        } else if is_dir {
            dir_git.get(&path).copied()
        } else {
            file_git.get(&path).copied()
        };
        out.push(FileTreeEntry {
            path: path.clone(),
            name,
            depth,
            is_dir,
            is_symlink,
            expanded: is_expanded,
            ignored,
            hidden,
            git_status,
        });
        if is_expanded && !is_symlink {
            collect_dir_entries(
                &path,
                depth + 1,
                expanded,
                show_hidden,
                gitignore,
                file_git,
                dir_git,
                ignored,
                out,
            );
        }
    }
}

/// Reveal `path` in the OS file manager (Finder on macOS, Explorer on Windows,
/// xdg-open on Linux).
fn reveal_in_os_file_manager(path: &Path) {
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open")
            .arg("-R")
            .arg(path)
            .hide_console()
            .spawn();
    }
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("explorer")
            .arg(format!("/select,{}", path.display()))
            .hide_console()
            .spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let dir = if path.is_dir() {
            path
        } else {
            path.parent().unwrap_or(path)
        };
        let _ = std::process::Command::new("xdg-open")
            .arg(dir)
            .hide_console()
            .spawn();
    }
}

/// Validate a single path component for inline New File / New Folder / Rename.
fn validate_entry_name(name: &str) -> Result<&str, &'static str> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("Name cannot be empty");
    }
    if trimmed == "." || trimmed == ".." {
        return Err("Invalid name");
    }
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains('\0') {
        return Err("Name cannot contain path separators");
    }
    Ok(trimmed)
}

// --- Workspace lifecycle & actions -------------------------------------------

impl Workspace {
    /// Drain any [`FileExplorerCommand`]s queued by Scheme or `Editor`.
    pub(super) fn drain_file_explorer_commands(&mut self, cx: &mut Context<Self>) {
        let cmds = self
            .editor
            .update(cx, |ed, _| ed.take_file_explorer_commands());
        for cmd in cmds {
            match cmd {
                FileExplorerCommand::Toggle => self.toggle_file_explorer(None, cx),
                FileExplorerCommand::Focus => self.open_and_focus_file_explorer(None, cx),
                FileExplorerCommand::RevealActive => self.reveal_active_in_file_explorer(None, cx),
                FileExplorerCommand::OpenRoot(root) => {
                    self.open_file_explorer_at(root, None, cx);
                }
            }
        }
    }

    /// Resolve the default explorer root for the active tab group:
    /// - When the active tab group's directory comes from a live terminal
    ///   (focused or sibling pane), preserve that terminal's exact CWD so the
    ///   explorer matches what a terminal in the tab group opens to by default.
    /// - When it comes from a local file (or falls back to startup cwd), walk
    ///   up to the enclosing project root (falling back to the directory itself).
    fn default_explorer_root(&self, cx: &Context<Self>) -> PathBuf {
        let (dir, is_terminal) = self.editor.read(cx).active_explorer_directory_source();
        if is_terminal {
            std::fs::canonicalize(&dir).unwrap_or(dir)
        } else {
            discover_project_root(&dir)
        }
    }

    /// Re-root the open file explorer to `root`, resetting stale tree state when
    /// switching to a different root directory, and expanding/selecting the
    /// active local file if it lives under `root`.
    fn apply_explorer_root_for_active_tab(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        let root_changed = self.file_explorer.root != root;
        if root_changed {
            self.file_explorer.root = root.clone();
            self.file_explorer.expanded.clear();
            self.file_explorer.selected = None;
            self.file_explorer.inline_edit = None;
            self.file_explorer.context_menu = None;
            self.file_explorer.delete_confirm = None;
            self.file_explorer.filter.clear();
            self.file_explorer.filter_active = false;
            self.file_explorer.status_error = None;
        }
        if let Some(active_file) = self.editor.read(cx).active_file_path() {
            let canonical = std::fs::canonicalize(&active_file).unwrap_or(active_file);
            if canonical.starts_with(&root) {
                for anc in ancestor_dirs_between(&root, &canonical) {
                    self.file_explorer.expanded.insert(anc);
                }
                self.file_explorer.selected = Some(canonical);
            }
        }
    }

    /// Keep an open file explorer aligned with the newly selected local tab
    /// group's directory when the user switches workspace tab groups.
    pub(super) fn sync_file_explorer_to_tab_group(&mut self, cx: &mut Context<Self>) {
        if !self.file_explorer.open {
            return;
        }
        let current_tab_group_id = self.editor.read(cx).active_tab_group_id();
        if current_tab_group_id == self.file_explorer.last_tab_group_id {
            return;
        }
        self.file_explorer.last_tab_group_id = current_tab_group_id;
        if !self.editor.read(cx).active_workspace_is_local() {
            return;
        }
        let root = self.default_explorer_root(cx);
        if root != self.file_explorer.root {
            self.apply_explorer_root_for_active_tab(root, cx);
            self.refresh_file_explorer(cx);
        }
    }

    /// Toggle the native file explorer sidebar open or closed.
    pub fn toggle_file_explorer(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        if self.file_explorer.open {
            self.close_file_explorer(window, cx);
        } else {
            self.open_and_focus_file_explorer(window, cx);
        }
    }

    /// Open the native file explorer (if closed) and focus it.
    pub fn open_and_focus_file_explorer(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let was_open = self.file_explorer.open;
        if !was_open {
            let root = self.default_explorer_root(cx);
            self.file_explorer.last_tab_group_id = self.editor.read(cx).active_tab_group_id();
            self.file_explorer.open = true;
            self.apply_explorer_root_for_active_tab(root, cx);
            self.refresh_file_explorer(cx);
        }
        if let Some(win) = window {
            win.focus(&self.file_explorer.focus_handle, cx);
        } else {
            self.pending_focus_explorer = true;
        }
        cx.notify();
    }

    /// Open the explorer rooted at `root`.
    pub fn open_file_explorer_at(
        &mut self,
        root: PathBuf,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let canonical = std::fs::canonicalize(&root).unwrap_or(root);
        self.file_explorer.last_tab_group_id = self.editor.read(cx).active_tab_group_id();
        if self.file_explorer.root != canonical {
            self.file_explorer.root = canonical;
            self.file_explorer.expanded.clear();
            self.file_explorer.selected = None;
        }
        self.file_explorer.open = true;
        self.refresh_file_explorer(cx);
        if let Some(win) = window {
            win.focus(&self.file_explorer.focus_handle, cx);
        } else {
            self.pending_focus_explorer = true;
        }
        cx.notify();
    }

    /// Open the explorer (if needed), expand ancestors of the active file, and
    /// select & scroll it into view.
    pub fn reveal_active_in_file_explorer(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let Some(active_file) = self.editor.read(cx).active_file_path() else {
            self.open_and_focus_file_explorer(window, cx);
            return;
        };
        let canonical_file = std::fs::canonicalize(&active_file).unwrap_or(active_file);
        let root =
            if self.file_explorer.open && canonical_file.starts_with(&self.file_explorer.root) {
                self.file_explorer.root.clone()
            } else {
                discover_project_root(&canonical_file)
            };
        self.file_explorer.last_tab_group_id = self.editor.read(cx).active_tab_group_id();
        self.file_explorer.root = root.clone();
        self.file_explorer.open = true;
        for anc in ancestor_dirs_between(&root, &canonical_file) {
            self.file_explorer.expanded.insert(anc);
        }
        self.file_explorer.selected = Some(canonical_file);
        self.file_explorer.filter.clear();
        self.file_explorer.filter_active = false;
        self.refresh_file_explorer(cx);
        if let Some(win) = window {
            win.focus(&self.file_explorer.focus_handle, cx);
        } else {
            self.pending_focus_explorer = true;
        }
        cx.notify();
    }

    /// Close the native file explorer sidebar and return focus to the editor.
    pub fn close_file_explorer(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        self.file_explorer.open = false;
        self.file_explorer.resizing = false;
        self.file_explorer.inline_edit = None;
        self.file_explorer.context_menu = None;
        self.file_explorer.delete_confirm = None;
        self.file_explorer.filter.clear();
        self.file_explorer.filter_active = false;
        self.file_explorer.status_error = None;
        self.file_explorer.stop_watcher();
        if let Some(win) = window {
            let focus = self.editor.read(cx).focus_handle.clone();
            win.focus(&focus, cx);
        } else {
            self.pending_focus_editor = true;
        }
        cx.notify();
    }

    /// Refresh the file tree asynchronously on a background thread and sync the
    /// directory filesystem watcher.
    pub fn refresh_file_explorer(&mut self, cx: &mut Context<Self>) {
        if !self.file_explorer.open {
            return;
        }
        self.file_explorer.refresh_seq = self.file_explorer.refresh_seq.wrapping_add(1);
        let seq = self.file_explorer.refresh_seq;
        let root = self.file_explorer.root.clone();
        let expanded = self.file_explorer.expanded.clone();
        let show_hidden = self.file_explorer.show_hidden(cx.global::<Settings>());

        self.reconcile_explorer_fs_watcher(cx);

        cx.spawn(async move |this, cx| {
            let scan = cx
                .background_executor()
                .spawn(async move { scan_file_tree(&root, &expanded, show_hidden) })
                .await;
            let _ = this.update(cx, |ws, cx| {
                if !ws.file_explorer.open || ws.file_explorer.refresh_seq != seq {
                    return;
                }
                ws.file_explorer.root = scan.root;
                ws.file_explorer.branch = scan.branch;
                ws.file_explorer.entries = scan.entries;
                // Keep selection valid; default to first row if empty.
                if let Some(sel) = &ws.file_explorer.selected {
                    if !ws.file_explorer.entries.iter().any(|e| &e.path == sel) {
                        ws.file_explorer.selected =
                            ws.file_explorer.entries.first().map(|e| e.path.clone());
                    }
                } else {
                    ws.file_explorer.selected =
                        ws.file_explorer.entries.first().map(|e| e.path.clone());
                }
                ws.scroll_selected_explorer_row_into_view();
                cx.notify();
            });
        })
        .detach();
    }

    /// Synchronize a debounced `notify` watcher covering `root` and every
    /// expanded subdirectory so external filesystem changes refresh live.
    fn reconcile_explorer_fs_watcher(&mut self, cx: &mut Context<Self>) {
        if !self.file_explorer.open {
            self.file_explorer.stop_watcher();
            return;
        }
        #[cfg(test)]
        if crate::editor::fs_watcher_suppressed() {
            return;
        }

        let mut desired: HashSet<PathBuf> = HashSet::new();
        desired.insert(self.file_explorer.root.clone());
        for dir in &self.file_explorer.expanded {
            if dir.is_dir() {
                desired.insert(dir.clone());
            }
        }
        if self.file_explorer.watcher.is_some() && desired == self.file_explorer.watched_dirs {
            return;
        }

        if self.file_explorer.watcher.is_none() {
            let (tx, mut rx) = futures::channel::mpsc::unbounded::<()>();
            let debouncer = new_debouncer(
                Duration::from_millis(250),
                move |res: DebounceEventResult| match res {
                    Ok(DebouncedEventBatch::Events(events)) if !events.is_empty() => {
                        let _ = tx.unbounded_send(());
                    }
                    Ok(DebouncedEventBatch::Rescan) => {
                        let _ = tx.unbounded_send(());
                    }
                    Ok(_) | Err(_) => {}
                },
            );
            let Ok(debouncer) = debouncer else {
                return;
            };
            self.file_explorer.watcher = Some(debouncer);
            self.file_explorer.watcher_task = Some(cx.spawn(async move |this, cx| {
                use futures::StreamExt;
                while rx.next().await.is_some() {
                    let ok = this
                        .update(cx, |ws, cx| {
                            if ws.file_explorer.open {
                                ws.refresh_file_explorer(cx);
                            }
                        })
                        .is_ok();
                    if !ok {
                        break;
                    }
                }
            }));
        }

        if let Some(debouncer) = self.file_explorer.watcher.as_mut() {
            let watcher = debouncer.watcher();
            for old in self.file_explorer.watched_dirs.difference(&desired) {
                let _ = watcher.unwatch(old);
            }
            for added in desired.difference(&self.file_explorer.watched_dirs) {
                let _ = watcher.watch(added, RecursiveMode::NonRecursive);
            }
        }
        self.file_explorer.watched_dirs = desired;
    }

    fn scroll_selected_explorer_row_into_view(&self) {
        let Some(sel) = &self.file_explorer.selected else {
            return;
        };
        let visible = self.file_explorer.visible_entries();
        if let Some(idx) = visible.iter().position(|e| &e.path == sel) {
            self.file_explorer.scroll_handle.scroll_to_item(idx);
        }
    }

    fn explorer_select_index(&mut self, idx: usize) {
        let visible = self.file_explorer.visible_entries();
        if let Some(entry) = visible.get(idx) {
            self.file_explorer.selected = Some(entry.path.clone());
            self.file_explorer.scroll_handle.scroll_to_item(idx);
        }
    }

    fn explorer_move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let visible = self.file_explorer.visible_entries();
        if visible.is_empty() {
            return;
        }
        let cur = self
            .file_explorer
            .selected
            .as_ref()
            .and_then(|s| visible.iter().position(|e| &e.path == s))
            .unwrap_or(0) as isize;
        let next = (cur + delta).clamp(0, visible.len() as isize - 1) as usize;
        self.explorer_select_index(next);
        cx.notify();
    }

    fn explorer_toggle_dir(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.file_explorer.selected = Some(path.clone());
        if self.file_explorer.expanded.contains(&path) {
            self.file_explorer.expanded.remove(&path);
        } else {
            self.file_explorer.expanded.insert(path);
        }
        self.refresh_file_explorer(cx);
        cx.notify();
    }

    fn explorer_open_file(
        &mut self,
        path: &Path,
        split_right: bool,
        focus_editor: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path_str = path.to_string_lossy().into_owned();
        self.editor.update(cx, |ed, cx| {
            ed.open_file_from_explorer(&path_str, split_right, cx);
        });
        // Opening a file from the explorer creates/switches to its tab group;
        // record that tab group ID so the sidebar keeps its current root and
        // expanded folders instead of re-rooting out from under the user's click.
        self.file_explorer.last_tab_group_id = self.editor.read(cx).active_tab_group_id();
        if focus_editor {
            let focus = self.editor.read(cx).focus_handle.clone();
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    fn explorer_begin_new_file(&mut self, parent: PathBuf, cx: &mut Context<Self>) {
        if parent != self.file_explorer.root {
            self.file_explorer.expanded.insert(parent.clone());
            self.refresh_file_explorer(cx);
        }
        self.file_explorer.context_menu = None;
        self.file_explorer.status_error = None;
        self.file_explorer.inline_edit = Some(ExplorerInlineEdit::new(
            InlineEditKind::NewFile { parent },
            String::new(),
        ));
        cx.notify();
    }

    fn explorer_begin_new_folder(&mut self, parent: PathBuf, cx: &mut Context<Self>) {
        if parent != self.file_explorer.root {
            self.file_explorer.expanded.insert(parent.clone());
            self.refresh_file_explorer(cx);
        }
        self.file_explorer.context_menu = None;
        self.file_explorer.status_error = None;
        self.file_explorer.inline_edit = Some(ExplorerInlineEdit::new(
            InlineEditKind::NewFolder { parent },
            String::new(),
        ));
        cx.notify();
    }

    fn explorer_begin_rename(&mut self, target: PathBuf, is_dir: bool, cx: &mut Context<Self>) {
        let initial = target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.file_explorer.context_menu = None;
        self.file_explorer.status_error = None;
        self.file_explorer.inline_edit = Some(ExplorerInlineEdit::new(
            InlineEditKind::Rename { target, is_dir },
            initial,
        ));
        cx.notify();
    }

    fn explorer_commit_inline_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.file_explorer.inline_edit.clone() else {
            return;
        };
        let name = match validate_entry_name(&edit.text) {
            Ok(n) => n.to_string(),
            Err(msg) => {
                self.file_explorer.status_error = Some(msg.to_string());
                cx.notify();
                return;
            }
        };

        let result: Result<Option<PathBuf>, String> = match edit.kind {
            InlineEditKind::NewFile { parent } => {
                let dest = parent.join(&name);
                if dest.exists() {
                    Err(format!("'{name}' already exists"))
                } else {
                    std::fs::File::create(&dest)
                        .map(|_| Some(dest))
                        .map_err(|e| format!("Failed to create file: {e}"))
                }
            }
            InlineEditKind::NewFolder { parent } => {
                let dest = parent.join(&name);
                if dest.exists() {
                    Err(format!("'{name}' already exists"))
                } else {
                    std::fs::create_dir(&dest)
                        .map(|_| {
                            self.file_explorer.expanded.insert(dest.clone());
                            self.file_explorer.selected = Some(dest);
                            None
                        })
                        .map_err(|e| format!("Failed to create folder: {e}"))
                }
            }
            InlineEditKind::Rename { target, is_dir } => {
                let Some(parent) = target.parent() else {
                    return;
                };
                let dest = parent.join(&name);
                if dest == target {
                    Ok(None)
                } else if dest.exists() {
                    Err(format!("'{name}' already exists"))
                } else {
                    std::fs::rename(&target, &dest)
                        .map(|()| {
                            if is_dir {
                                let updated: HashSet<PathBuf> = self
                                    .file_explorer
                                    .expanded
                                    .drain()
                                    .map(|p| match p.strip_prefix(&target) {
                                        Ok(rest) => dest.join(rest),
                                        Err(_) => p,
                                    })
                                    .collect();
                                self.file_explorer.expanded = updated;
                            }
                            let old_s = target.to_string_lossy().into_owned();
                            let new_s = dest.to_string_lossy().into_owned();
                            self.editor.update(cx, |ed, cx| {
                                ed.retarget_moved_path_from_explorer(&old_s, &new_s, cx);
                            });
                            self.file_explorer.selected = Some(dest);
                            None
                        })
                        .map_err(|e| format!("Rename failed: {e}"))
                }
            }
        };

        match result {
            Ok(open_file) => {
                self.file_explorer.inline_edit = None;
                self.file_explorer.status_error = None;
                if let Some(file) = open_file {
                    self.file_explorer.selected = Some(file.clone());
                    self.refresh_file_explorer(cx);
                    self.explorer_open_file(&file, false, true, window, cx);
                } else {
                    self.refresh_file_explorer(cx);
                }
            }
            Err(err) => {
                self.file_explorer.status_error = Some(err);
            }
        }
        cx.notify();
    }

    fn explorer_duplicate_file(&mut self, src: &Path, cx: &mut Context<Self>) {
        if src.is_dir() {
            return;
        }
        let dest = duplicate_target_path(src);
        match std::fs::copy(src, &dest) {
            Ok(_) => {
                self.file_explorer.selected = Some(dest);
                self.file_explorer.status_error = None;
                self.refresh_file_explorer(cx);
            }
            Err(err) => {
                self.file_explorer.status_error = Some(format!("Duplicate failed: {err}"));
            }
        }
        cx.notify();
    }

    fn explorer_request_delete(&mut self, target: PathBuf, is_dir: bool, cx: &mut Context<Self>) {
        self.file_explorer.context_menu = None;
        self.file_explorer.delete_confirm = Some(ExplorerDeleteConfirm {
            target,
            is_dir,
            selected: 0, // Cancel is safe default
        });
        cx.notify();
    }

    fn explorer_execute_delete(&mut self, cx: &mut Context<Self>) {
        let Some(confirm) = self.file_explorer.delete_confirm.take() else {
            return;
        };
        let res = if confirm.is_dir {
            std::fs::remove_dir_all(&confirm.target)
        } else {
            std::fs::remove_file(&confirm.target)
        };
        match res {
            Ok(()) => {
                self.file_explorer
                    .expanded
                    .retain(|p| !p.starts_with(&confirm.target));
                self.file_explorer.status_error = None;
                self.refresh_file_explorer(cx);
            }
            Err(err) => {
                self.file_explorer.status_error = Some(format!("Delete failed: {err}"));
            }
        }
        cx.notify();
    }

    /// Keyboard handler while the native file explorer sidebar has focus.
    pub(super) fn explorer_on_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &ev.keystroke;
        let cmd_or_ctrl = if cfg!(target_os = "macos") {
            ks.modifiers.platform
        } else {
            ks.modifiers.control
        };

        // 1. Delete confirmation sheet has top priority.
        if let Some(confirm) = self.file_explorer.delete_confirm.as_mut() {
            match ks.key.as_str() {
                "g" if ks.modifiers.control => {
                    self.file_explorer.delete_confirm = None;
                    cx.notify();
                }
                "p" | "n" if ks.modifiers.control => {
                    confirm.selected = 1 - confirm.selected;
                    cx.notify();
                }
                "escape" => {
                    self.file_explorer.delete_confirm = None;
                    cx.notify();
                }
                "c" | "n"
                    if !ks.modifiers.control && !ks.modifiers.alt && !ks.modifiers.platform =>
                {
                    self.file_explorer.delete_confirm = None;
                    cx.notify();
                }
                "d" | "y"
                    if !ks.modifiers.control && !ks.modifiers.alt && !ks.modifiers.platform =>
                {
                    self.explorer_execute_delete(cx);
                }
                "up" | "down" | "tab" | "backtab" => {
                    confirm.selected = 1 - confirm.selected;
                    cx.notify();
                }
                "enter" | "return" => {
                    if confirm.selected == 1 {
                        self.explorer_execute_delete(cx);
                    } else {
                        self.file_explorer.delete_confirm = None;
                        cx.notify();
                    }
                }
                _ => {}
            }
            cx.stop_propagation();
            return;
        }

        // 2. Inline create / rename input.
        if self.file_explorer.inline_edit.is_some() {
            if cmd_or_ctrl && ks.key.eq_ignore_ascii_case("v") {
                if let Some(clip) = cx.read_from_clipboard().and_then(|c| c.text())
                    && let Some(edit) = self.file_explorer.inline_edit.as_mut()
                {
                    edit.insert_str(&clip);
                    cx.notify();
                }
                cx.stop_propagation();
                return;
            }
            match ks.key.as_str() {
                "escape" => {
                    self.file_explorer.inline_edit = None;
                    self.file_explorer.status_error = None;
                    cx.notify();
                }
                "g" if ks.modifiers.control => {
                    self.file_explorer.inline_edit = None;
                    self.file_explorer.status_error = None;
                    cx.notify();
                }
                "enter" | "return" => {
                    self.explorer_commit_inline_edit(window, cx);
                }
                "backspace" => {
                    if let Some(edit) = self.file_explorer.inline_edit.as_mut() {
                        edit.backspace();
                        cx.notify();
                    }
                }
                "delete" => {
                    if let Some(edit) = self.file_explorer.inline_edit.as_mut() {
                        edit.delete();
                        cx.notify();
                    }
                }
                "left" => {
                    if let Some(edit) = self.file_explorer.inline_edit.as_mut() {
                        edit.cursor = edit.cursor.saturating_sub(1);
                        cx.notify();
                    }
                }
                "right" => {
                    if let Some(edit) = self.file_explorer.inline_edit.as_mut() {
                        let len = edit.text.chars().count();
                        edit.cursor = (edit.cursor + 1).min(len);
                        cx.notify();
                    }
                }
                "home" => {
                    if let Some(edit) = self.file_explorer.inline_edit.as_mut() {
                        edit.cursor = 0;
                        cx.notify();
                    }
                }
                "end" => {
                    if let Some(edit) = self.file_explorer.inline_edit.as_mut() {
                        edit.cursor = edit.text.chars().count();
                        cx.notify();
                    }
                }
                _ => {
                    if !ks.modifiers.control
                        && !ks.modifiers.platform
                        && !ks.modifiers.alt
                        && let Some(ch) = ks.key_char.as_deref()
                        && let Some(edit) = self.file_explorer.inline_edit.as_mut()
                    {
                        edit.insert_str(ch);
                        cx.notify();
                    }
                }
            }
            cx.stop_propagation();
            return;
        }

        // 3. Live `/` filter input mode.
        if self.file_explorer.filter_active {
            match ks.key.as_str() {
                "escape" => {
                    self.file_explorer.filter.clear();
                    self.file_explorer.filter_active = false;
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                "g" if ks.modifiers.control => {
                    self.file_explorer.filter.clear();
                    self.file_explorer.filter_active = false;
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                "enter" | "return" => {
                    self.file_explorer.filter_active = false;
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                "backspace" => {
                    self.file_explorer.filter.pop();
                    if let Some(first) = self.file_explorer.visible_entries().first() {
                        self.file_explorer.selected = Some(first.path.clone());
                    }
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                "down" => {
                    self.explorer_move_selection(1, cx);
                    cx.stop_propagation();
                    return;
                }
                "up" => {
                    self.explorer_move_selection(-1, cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {
                    if !ks.modifiers.control
                        && !ks.modifiers.platform
                        && !ks.modifiers.alt
                        && let Some(ch) = ks.key_char.as_deref()
                        && !ch.is_empty()
                        && ch.chars().all(|c| !c.is_control())
                    {
                        self.file_explorer.filter.push_str(ch);
                        if let Some(first) = self.file_explorer.visible_entries().first() {
                            self.file_explorer.selected = Some(first.path.clone());
                        }
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                }
            }
        }

        // 4. Global toggle chord (`Cmd+B` / `Ctrl+Shift+B`) closes explorer while focused.
        if (cfg!(target_os = "macos")
            && ks.modifiers.platform
            && !ks.modifiers.shift
            && ks.key.eq_ignore_ascii_case("b"))
            || (!cfg!(target_os = "macos")
                && ks.modifiers.control
                && ks.modifiers.shift
                && ks.key.eq_ignore_ascii_case("b"))
        {
            self.close_file_explorer(Some(window), cx);
            cx.stop_propagation();
            return;
        }

        // 5. Normal tree navigation & file actions.
        let plain = !ks.modifiers.control && !ks.modifiers.alt && !ks.modifiers.platform;
        match ks.key.as_str() {
            "escape" => {
                if self.file_explorer.context_menu.is_some() {
                    self.file_explorer.context_menu = None;
                    cx.notify();
                } else if !self.file_explorer.filter.is_empty() {
                    self.file_explorer.filter.clear();
                    cx.notify();
                } else {
                    let focus = self.editor.read(cx).focus_handle.clone();
                    window.focus(&focus, cx);
                }
                cx.stop_propagation();
            }
            "g" if ks.modifiers.control => {
                let focus = self.editor.read(cx).focus_handle.clone();
                window.focus(&focus, cx);
                cx.stop_propagation();
            }
            "down" => {
                self.explorer_move_selection(1, cx);
                cx.stop_propagation();
            }
            "up" => {
                self.explorer_move_selection(-1, cx);
                cx.stop_propagation();
            }
            "n" if ks.modifiers.control => {
                self.explorer_move_selection(1, cx);
                cx.stop_propagation();
            }
            "p" if ks.modifiers.control => {
                self.explorer_move_selection(-1, cx);
                cx.stop_propagation();
            }
            "j" if plain && !ks.modifiers.shift => {
                self.explorer_move_selection(1, cx);
                cx.stop_propagation();
            }
            "k" if plain && !ks.modifiers.shift => {
                self.explorer_move_selection(-1, cx);
                cx.stop_propagation();
            }
            "right" | "l" if plain && !ks.modifiers.shift => {
                if let Some(entry) = self
                    .file_explorer
                    .selected
                    .as_ref()
                    .and_then(|s| self.file_explorer.entries.iter().find(|e| &e.path == s))
                    .cloned()
                    && entry.is_dir
                {
                    if !entry.expanded {
                        self.explorer_toggle_dir(entry.path, cx);
                    } else {
                        self.explorer_move_selection(1, cx);
                    }
                }
                cx.stop_propagation();
            }
            "left" | "h" if plain && !ks.modifiers.shift => {
                if let Some(entry) = self
                    .file_explorer
                    .selected
                    .as_ref()
                    .and_then(|s| self.file_explorer.entries.iter().find(|e| &e.path == s))
                    .cloned()
                {
                    if entry.is_dir && entry.expanded {
                        self.explorer_toggle_dir(entry.path, cx);
                    } else if let Some(parent) = entry.path.parent()
                        && parent != self.file_explorer.root
                    {
                        self.file_explorer.selected = Some(parent.to_path_buf());
                        self.scroll_selected_explorer_row_into_view();
                        cx.notify();
                    }
                }
                cx.stop_propagation();
            }
            "enter" | "return" | "space" if plain => {
                if let Some(entry) = self
                    .file_explorer
                    .selected
                    .as_ref()
                    .and_then(|s| self.file_explorer.entries.iter().find(|e| &e.path == s))
                    .cloned()
                {
                    if entry.is_dir {
                        self.explorer_toggle_dir(entry.path, cx);
                    } else {
                        let focus_editor = ks.key != "space";
                        self.explorer_open_file(&entry.path, false, focus_editor, window, cx);
                    }
                }
                cx.stop_propagation();
            }
            "o" if plain && !ks.modifiers.shift => {
                if let Some(entry) = self
                    .file_explorer
                    .selected
                    .as_ref()
                    .and_then(|s| self.file_explorer.entries.iter().find(|e| &e.path == s))
                    .cloned()
                    && !entry.is_dir
                {
                    self.explorer_open_file(&entry.path, true, true, window, cx);
                }
                cx.stop_propagation();
            }
            "a" if plain && !ks.modifiers.shift => {
                let dir = self.file_explorer.context_dir();
                self.explorer_begin_new_file(dir, cx);
                cx.stop_propagation();
            }
            "a" if plain && ks.modifiers.shift => {
                let dir = self.file_explorer.context_dir();
                self.explorer_begin_new_folder(dir, cx);
                cx.stop_propagation();
            }
            "r" if plain && !ks.modifiers.shift => {
                if let Some(entry) = self
                    .file_explorer
                    .selected
                    .as_ref()
                    .and_then(|s| self.file_explorer.entries.iter().find(|e| &e.path == s))
                    .cloned()
                {
                    self.explorer_begin_rename(entry.path, entry.is_dir, cx);
                }
                cx.stop_propagation();
            }
            "f2" if plain => {
                if let Some(entry) = self
                    .file_explorer
                    .selected
                    .as_ref()
                    .and_then(|s| self.file_explorer.entries.iter().find(|e| &e.path == s))
                    .cloned()
                {
                    self.explorer_begin_rename(entry.path, entry.is_dir, cx);
                }
                cx.stop_propagation();
            }
            "d" | "backspace" | "delete" if plain && !ks.modifiers.shift => {
                if let Some(entry) = self
                    .file_explorer
                    .selected
                    .as_ref()
                    .and_then(|s| self.file_explorer.entries.iter().find(|e| &e.path == s))
                    .cloned()
                {
                    self.explorer_request_delete(entry.path, entry.is_dir, cx);
                }
                cx.stop_propagation();
            }
            "/" if plain => {
                self.file_explorer.filter_active = true;
                cx.notify();
                cx.stop_propagation();
            }
            "." if plain => {
                let cur = self.file_explorer.show_hidden(cx.global::<Settings>());
                self.file_explorer.show_hidden_override = Some(!cur);
                self.refresh_file_explorer(cx);
                cx.notify();
                cx.stop_propagation();
            }
            "g" if plain && !ks.modifiers.shift => {
                self.refresh_file_explorer(cx);
                cx.stop_propagation();
            }
            "q" if plain && !ks.modifiers.shift => {
                self.close_file_explorer(Some(window), cx);
                cx.stop_propagation();
            }
            _ => {}
        }
    }

    // --- Rendering -----------------------------------------------------------

    /// Render the docked, resizable native GPUI file tree explorer sidebar.
    pub(super) fn render_file_explorer(
        &self,
        colors: Colors,
        font: gpui::Font,
        window_active: bool,
        has_docked_bottom: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let settings = cx.global::<Settings>();
        let glass = settings.liquid_glass();
        let buffer_bevel = settings.buffer_bevel();
        let position = settings.file_explorer_position();
        let theme = cx.global::<Theme>();
        let foreground = theme.foreground();
        let dim = colors.dim;
        let dark = crate::glass::is_dark(colors.mode_line_bg);
        let sidebar_bg = theme.color("completion-bg", colors.mode_line_bg);
        let card_bg = crate::glass::buffer_card_bg(sidebar_bg, glass);
        let bevel_outer = theme.buffer_bevel_outer();
        let bevel_inner = theme.buffer_bevel_inner();
        let divider_color = theme.color("window-divider", bevel_outer);
        let hairline = dim.opacity(if dark { 0.22 } else { 0.18 });
        let selected_bg = theme.color("completion-selected-bg", theme.color("region", sidebar_bg));
        let selected_fg = theme.color("completion-selected-fg", foreground);
        let accent = theme.color("keyword", colors.prompt_color);
        let git_modified_col = theme.color("warning", gpui::hsla(38.0 / 360.0, 0.85, 0.62, 1.0));
        let git_added_col = theme.color("string", gpui::hsla(138.0 / 360.0, 0.55, 0.55, 1.0));
        let git_conflict_col = theme.color("error", gpui::hsla(0.0, 0.72, 0.62, 1.0));
        let row_hover_bg = if glass {
            crate::glass::interactive_row_hover_bg(dim, dark)
        } else {
            dim.opacity(0.12).into()
        };
        let active_file_bg = dim.opacity(if dark { 0.14 } else { 0.10 });
        let explorer_focused = self.file_explorer.focus_handle.is_focused(window);

        let active_file = self
            .editor
            .read(cx)
            .active_file_path()
            .map(|p| std::fs::canonicalize(&p).unwrap_or(p));
        let file_diags = self
            .editor
            .read(cx)
            .file_diagnostic_severities(&self.file_explorer.root);

        let root_name = self
            .file_explorer
            .root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.file_explorer.root.display().to_string());

        // 1. Header bar: project root + branch pill + compact icon toolbar.
        let header_icon_btn = |id: &'static str,
                               icon: &'static str,
                               tooltip_label: &'static str,
                               on_click: ExplorerAction,
                               cx: &mut Context<Workspace>| {
            div()
                .id(id)
                .size(px(22.))
                .rounded(px(5.))
                .flex()
                .items_center()
                .justify_center()
                .cursor(gpui::CursorStyle::PointingHand)
                .hover(move |s| s.bg(row_hover_bg))
                .tooltip(crate::editor::pane_icon_tooltip(tooltip_label))
                .tooltip_show_delay(crate::editor::PANE_ICON_TOOLTIP_DELAY)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _ev, window, cx| {
                        on_click(this, window, cx);
                        cx.stop_propagation();
                    }),
                )
                .child(gpui::svg().path(icon).size(px(12.5)).text_color(dim))
        };

        let root_tooltip = SharedString::from(self.file_explorer.root.display().to_string());
        let mut header_left = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .child(
                div()
                    .id("explorer-root-name")
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(12.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(foreground)
                    .tooltip(crate::editor::pane_text_tooltip(root_tooltip))
                    .tooltip_show_delay(crate::editor::PANE_ICON_TOOLTIP_DELAY)
                    .child(SharedString::from(root_name)),
            );
        if !self.file_explorer.branch.is_empty() {
            let branch_tip = SharedString::from(format!("Branch: {}", self.file_explorer.branch));
            header_left = header_left.child(
                div()
                    .id("explorer-branch-pill")
                    .flex_none()
                    .max_w(px(86.))
                    .px(px(5.))
                    .py(px(1.))
                    .rounded(px(4.))
                    .bg(dim.opacity(if dark { 0.14 } else { 0.10 }))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(10.))
                    .text_color(dim)
                    .tooltip(crate::editor::pane_text_tooltip(branch_tip))
                    .tooltip_show_delay(crate::editor::PANE_ICON_TOOLTIP_DELAY)
                    .child(SharedString::from(self.file_explorer.branch.clone())),
            );
        }

        let header_actions = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(1.))
            .child(header_icon_btn(
                "explorer-new-file",
                "icons/file.svg",
                "New File (a)",
                Box::new(|this, window, cx| {
                    window.focus(&this.file_explorer.focus_handle, cx);
                    let dir = this.file_explorer.context_dir();
                    this.explorer_begin_new_file(dir, cx);
                }),
                cx,
            ))
            .child(header_icon_btn(
                "explorer-new-folder",
                "icons/folder.svg",
                "New Folder (A)",
                Box::new(|this, window, cx| {
                    window.focus(&this.file_explorer.focus_handle, cx);
                    let dir = this.file_explorer.context_dir();
                    this.explorer_begin_new_folder(dir, cx);
                }),
                cx,
            ))
            .child(header_icon_btn(
                "explorer-collapse-all",
                "icons/minus.svg",
                "Collapse All",
                Box::new(|this, _window, cx| {
                    this.file_explorer.expanded.clear();
                    this.refresh_file_explorer(cx);
                }),
                cx,
            ))
            .child(header_icon_btn(
                "explorer-refresh",
                "icons/rotate-cw.svg",
                "Refresh (g)",
                Box::new(|this, _window, cx| {
                    this.refresh_file_explorer(cx);
                }),
                cx,
            ))
            .child(header_icon_btn(
                "explorer-close",
                "icons/x.svg",
                "Close Explorer (q)",
                Box::new(|this, window, cx| {
                    this.close_file_explorer(Some(window), cx);
                }),
                cx,
            ));

        let header = div()
            .w_full()
            .h(px(34.))
            .flex_none()
            .px(px(10.))
            .border_b_1()
            .border_color(hairline)
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(6.))
            .child(header_left)
            .child(header_actions);

        // 2. Optional filter strip (active when user presses `/`).
        let filter_bar = (self.file_explorer.filter_active
            || !self.file_explorer.filter.is_empty())
        .then(|| {
            let empty = self.file_explorer.filter.is_empty();
            div()
                .w_full()
                .h(px(28.))
                .flex_none()
                .px(px(10.))
                .border_b_1()
                .border_color(hairline)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .text_size(px(11.5))
                .child(
                    gpui::svg()
                        .path("icons/search.svg")
                        .size(px(11.5))
                        .flex_none()
                        .text_color(dim),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_color(if empty { dim.opacity(0.7) } else { foreground })
                        .child(if empty {
                            SharedString::from("Filter files…")
                        } else {
                            SharedString::from(self.file_explorer.filter.clone())
                        }),
                )
                .when(self.file_explorer.filter_active, |d| {
                    d.child(
                        div()
                            .flex_none()
                            .w(px(1.5))
                            .h(px(12.))
                            .bg(colors.cursor_color),
                    )
                })
                .child(
                    div()
                        .id("explorer-clear-filter")
                        .flex_none()
                        .cursor(gpui::CursorStyle::PointingHand)
                        .tooltip(crate::editor::pane_icon_tooltip("Clear Filter (Esc)"))
                        .tooltip_show_delay(crate::editor::PANE_ICON_TOOLTIP_DELAY)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _ev, _window, cx| {
                                this.file_explorer.filter.clear();
                                this.file_explorer.filter_active = false;
                                cx.notify();
                                cx.stop_propagation();
                            }),
                        )
                        .child(
                            gpui::svg()
                                .path("icons/x.svg")
                                .size(px(11.))
                                .text_color(dim),
                        ),
                )
        });

        // 3. Optional inline status/error strip.
        let error_bar = self.file_explorer.status_error.as_ref().map(|err| {
            div()
                .w_full()
                .flex_none()
                .px(px(10.))
                .py(px(4.))
                .border_b_1()
                .border_color(hairline)
                .bg(git_conflict_col.opacity(0.12))
                .text_size(px(11.))
                .text_color(git_conflict_col)
                .child(SharedString::from(err.clone()))
        });

        // 4. Inline create row at root level (if creating inside root).
        let inline_create_root =
            self.file_explorer
                .inline_edit
                .as_ref()
                .and_then(|edit| match &edit.kind {
                    InlineEditKind::NewFile { parent } if parent == &self.file_explorer.root => {
                        Some(self.render_inline_edit_row(edit, 0, false, colors, foreground, dim))
                    }
                    InlineEditKind::NewFolder { parent } if parent == &self.file_explorer.root => {
                        Some(self.render_inline_edit_row(edit, 0, true, colors, foreground, dim))
                    }
                    _ => None,
                });

        // 5. Scrollable tree rows.
        let visible = self.file_explorer.visible_entries();
        let mut rows_col = div()
            .id("file-explorer-list")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.file_explorer.scroll_handle)
            .py(px(4.))
            .px(px(5.))
            .flex()
            .flex_col()
            .gap(px(1.))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, ev: &gpui::MouseDownEvent, window, cx| {
                    window.focus(&this.file_explorer.focus_handle, cx);
                    this.file_explorer.context_menu = Some(ExplorerContextMenu {
                        position: ev.position,
                        target: None,
                    });
                    cx.notify();
                    cx.stop_propagation();
                }),
            );

        if let Some(root_edit_row) = inline_create_root {
            rows_col = rows_col.child(root_edit_row);
        }

        if visible.is_empty() && self.file_explorer.inline_edit.is_none() {
            rows_col = rows_col.child(
                div()
                    .px(px(10.))
                    .py(px(12.))
                    .text_size(px(11.5))
                    .text_color(dim)
                    .child(if self.file_explorer.filter.is_empty() {
                        SharedString::from("Empty directory")
                    } else {
                        SharedString::from("No matching files")
                    }),
            );
        } else {
            for (idx, entry) in visible.into_iter().enumerate() {
                let is_renaming = self.file_explorer.inline_edit.as_ref().is_some_and(|e| {
                    matches!(&e.kind, InlineEditKind::Rename { target, .. } if target == &entry.path)
                });
                if is_renaming && let Some(edit) = self.file_explorer.inline_edit.as_ref() {
                    rows_col = rows_col.child(self.render_inline_edit_row(
                        edit,
                        entry.depth,
                        entry.is_dir,
                        colors,
                        foreground,
                        dim,
                    ));
                    continue;
                }

                let is_selected = self
                    .file_explorer
                    .selected
                    .as_ref()
                    .is_some_and(|s| s == &entry.path);
                let is_active_file =
                    !entry.is_dir && active_file.as_ref().is_some_and(|af| af == &entry.path);
                let diag = file_diags.get(&entry.path).copied();

                let git_col = entry.git_status.map(|st| match st {
                    GitFileStatus::Conflicted | GitFileStatus::Deleted => git_conflict_col,
                    GitFileStatus::Modified => git_modified_col,
                    GitFileStatus::Added | GitFileStatus::Untracked => git_added_col,
                });

                let base_fg = if is_selected && explorer_focused {
                    selected_fg
                } else if entry.ignored || entry.hidden {
                    dim.opacity(0.68)
                } else if let Some(gc) = git_col {
                    if entry.is_dir { foreground } else { gc }
                } else {
                    foreground
                };

                let icon_path = if entry.is_dir {
                    if entry.expanded {
                        "icons/folder-open.svg"
                    } else {
                        "icons/folder.svg"
                    }
                } else {
                    file_icon_for_name(&entry.name)
                };
                let icon_col = if is_selected && explorer_focused {
                    selected_fg
                } else if entry.ignored || entry.hidden {
                    dim.opacity(0.6)
                } else if entry.is_dir {
                    accent
                } else {
                    dim
                };

                let row_path = entry.path.clone();
                let row_is_dir = entry.is_dir;
                let right_click_path = entry.path.clone();

                let mut indent_guides = div().flex_none().h_full().flex().flex_row().items_center();
                for _ in 0..entry.depth {
                    indent_guides = indent_guides.child(
                        div()
                            .w(px(14.))
                            .h_full()
                            .flex()
                            .justify_center()
                            .child(div().w(px(1.)).h_full().bg(hairline)),
                    );
                }

                let chevron = if entry.is_dir {
                    div()
                        .w(px(14.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            gpui::svg()
                                .path(if entry.expanded {
                                    "icons/chevron-down.svg"
                                } else {
                                    "icons/chevron-right.svg"
                                })
                                .size(px(11.))
                                .text_color(if is_selected && explorer_focused {
                                    selected_fg.opacity(0.8)
                                } else {
                                    dim
                                }),
                        )
                } else {
                    div().w(px(14.)).flex_none()
                };

                let mut row = div()
                    .id(("explorer-row", idx))
                    .w_full()
                    .h(px(EXPLORER_ROW_HEIGHT))
                    .flex_none()
                    .px(px(5.))
                    .rounded(px(6.))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(5.))
                    .cursor(gpui::CursorStyle::PointingHand)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &gpui::MouseDownEvent, window, cx| {
                            this.file_explorer.context_menu = None;
                            this.file_explorer.selected = Some(row_path.clone());
                            if row_is_dir {
                                window.focus(&this.file_explorer.focus_handle, cx);
                                this.explorer_toggle_dir(row_path.clone(), cx);
                            } else {
                                let focus_editor = ev.click_count >= 2;
                                if !focus_editor {
                                    window.focus(&this.file_explorer.focus_handle, cx);
                                }
                                this.explorer_open_file(
                                    &row_path,
                                    ev.modifiers.alt,
                                    focus_editor,
                                    window,
                                    cx,
                                );
                            }
                            cx.stop_propagation();
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, ev: &gpui::MouseDownEvent, window, cx| {
                            window.focus(&this.file_explorer.focus_handle, cx);
                            this.file_explorer.selected = Some(right_click_path.clone());
                            this.file_explorer.context_menu = Some(ExplorerContextMenu {
                                position: ev.position,
                                target: Some((right_click_path.clone(), row_is_dir)),
                            });
                            cx.notify();
                            cx.stop_propagation();
                        }),
                    )
                    .child(indent_guides)
                    .child(chevron)
                    .child(
                        gpui::svg()
                            .path(icon_path)
                            .size(px(13.5))
                            .flex_none()
                            .text_color(icon_col),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(12.5))
                            .when(is_active_file, |d| d.font_weight(gpui::FontWeight::MEDIUM))
                            .text_color(base_fg)
                            .child(SharedString::from(entry.name.clone())),
                    );

                // Trailing indicators: symlink marker + LSP diagnostic dot + git status badge/dot.
                if entry.is_symlink {
                    row = row.child(
                        div()
                            .flex_none()
                            .text_size(px(10.))
                            .text_color(dim.opacity(0.75))
                            .child("↗"),
                    );
                }
                if let Some(sev) = diag {
                    let dot_col = if sev == 1 {
                        git_conflict_col
                    } else {
                        git_modified_col
                    };
                    row = row.child(div().flex_none().size(px(6.)).rounded_full().bg(dot_col));
                }
                if let Some(st) = entry.git_status {
                    let badge_col = if is_selected && explorer_focused {
                        selected_fg
                    } else {
                        git_col.unwrap_or(dim)
                    };
                    if entry.is_dir {
                        row = row.child(
                            div()
                                .flex_none()
                                .size(px(5.5))
                                .rounded_full()
                                .bg(badge_col.opacity(0.85)),
                        );
                    } else {
                        row = row.child(
                            div()
                                .flex_none()
                                .text_size(px(10.))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(badge_col)
                                .child(SharedString::from(st.badge())),
                        );
                    }
                }

                if is_selected && explorer_focused {
                    row = row.bg(selected_bg);
                } else if is_selected || is_active_file {
                    row = row.bg(active_file_bg).hover(move |s| s.bg(row_hover_bg));
                } else {
                    row = row.hover(move |s| s.bg(row_hover_bg));
                }

                rows_col = rows_col.child(row);

                // If creating a child inside this expanded directory, render the
                // inline input immediately beneath this folder row.
                if entry.is_dir
                    && let Some(edit) = self.file_explorer.inline_edit.as_ref()
                {
                    let child_create = match &edit.kind {
                        InlineEditKind::NewFile { parent } if parent == &entry.path => Some(false),
                        InlineEditKind::NewFolder { parent } if parent == &entry.path => Some(true),
                        _ => None,
                    };
                    if let Some(creating_dir) = child_create {
                        rows_col = rows_col.child(self.render_inline_edit_row(
                            edit,
                            entry.depth + 1,
                            creating_dir,
                            colors,
                            foreground,
                            dim,
                        ));
                    }
                }
            }
        }

        let inner_body = div()
            .id("file-explorer-sidebar")
            .track_focus(&self.file_explorer.focus_handle)
            .on_key_down(cx.listener(Self::explorer_on_key_down))
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .font(font)
            .child(header)
            .children(filter_bar)
            .children(error_bar)
            .child(rows_col);

        let panel: gpui::Div = if buffer_bevel {
            let card = crate::glass::beveled_card(
                inner_body,
                card_bg,
                bevel_outer,
                bevel_inner,
                dark,
                explorer_focused && window_active,
                glass,
            );
            let pb = px(if has_docked_bottom { 3. } else { 6. });
            let outer = div()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .flex()
                .flex_col()
                .pb(pb)
                .child(card);
            match position {
                FileExplorerPosition::Left => outer.pl(px(6.)),
                FileExplorerPosition::Right => outer.pr(px(6.)),
            }
        } else {
            let mut flat = div()
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .flex_col()
                .bg(card_bg)
                .child(inner_body);
            flat = match position {
                FileExplorerPosition::Left => flat.border_r_1().border_color(divider_color),
                FileExplorerPosition::Right => flat.border_l_1().border_color(divider_color),
            };
            flat
        };

        // Drag-to-resize handle on the inner edge of the sidebar.
        let resize_handle = div()
            .id("file-explorer-resize-handle")
            .w(px(5.))
            .h_full()
            .flex_none()
            .cursor(gpui::CursorStyle::ResizeLeftRight)
            .flex()
            .justify_center()
            .hover(move |s| s.bg(accent.opacity(0.28)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &gpui::MouseDownEvent, _window, cx| {
                    if ev.click_count >= 2 {
                        this.file_explorer.width = DEFAULT_EXPLORER_WIDTH;
                        this.file_explorer.resizing = false;
                    } else {
                        this.file_explorer.resizing = true;
                        this.file_explorer.resize_origin_x = f32::from(ev.position.x);
                        this.file_explorer.resize_start_width = this.file_explorer.width;
                    }
                    cx.notify();
                    cx.stop_propagation();
                }),
            );

        let container = div()
            .w(px(self.file_explorer.width))
            .h_full()
            .flex_none()
            .flex()
            .flex_row();

        match position {
            FileExplorerPosition::Left => container.child(panel).child(resize_handle),
            FileExplorerPosition::Right => container.child(resize_handle).child(panel),
        }
        .into_any_element()
    }

    /// Update sidebar width during an active drag-resize motion.
    pub(super) fn explorer_handle_mouse_move(&mut self, position_x: f32, cx: &mut Context<Self>) {
        if !self.file_explorer.resizing {
            return;
        }
        let side = cx.global::<Settings>().file_explorer_position();
        let dx = position_x - self.file_explorer.resize_origin_x;
        let next = match side {
            FileExplorerPosition::Left => self.file_explorer.resize_start_width + dx,
            FileExplorerPosition::Right => self.file_explorer.resize_start_width - dx,
        };
        self.file_explorer.width = next.clamp(MIN_EXPLORER_WIDTH, MAX_EXPLORER_WIDTH);
        cx.notify();
    }

    pub(super) fn explorer_end_resize(&mut self) {
        self.file_explorer.resizing = false;
    }

    fn render_inline_edit_row(
        &self,
        edit: &ExplorerInlineEdit,
        depth: usize,
        is_dir: bool,
        colors: Colors,
        foreground: gpui::Hsla,
        dim: gpui::Hsla,
    ) -> AnyElement {
        let (before, after) = edit.split_at_cursor();
        let placeholder = match &edit.kind {
            InlineEditKind::NewFile { .. } => "new file name…",
            InlineEditKind::NewFolder { .. } => "new folder name…",
            InlineEditKind::Rename { .. } => "rename…",
        };
        let icon = if is_dir {
            "icons/folder.svg"
        } else {
            "icons/file.svg"
        };
        let left_pad = px(5. + depth as f32 * 14. + 19.);
        div()
            .w_full()
            .h(px(EXPLORER_ROW_HEIGHT + 2.))
            .flex_none()
            .pl(left_pad)
            .pr(px(6.))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(5.))
            .child(
                gpui::svg()
                    .path(icon)
                    .size(px(13.))
                    .flex_none()
                    .text_color(colors.prompt_color),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h(px(22.))
                    .px(px(6.))
                    .rounded(px(5.))
                    .bg(colors.background)
                    .border_1()
                    .border_color(colors.prompt_color)
                    .flex()
                    .flex_row()
                    .items_center()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_size(px(12.))
                    .text_color(foreground)
                    .when(edit.text.is_empty(), |d| {
                        d.child(
                            div()
                                .flex_none()
                                .w(px(1.5))
                                .h(px(13.))
                                .bg(colors.cursor_color),
                        )
                        .child(
                            div()
                                .text_color(dim.opacity(0.65))
                                .child(SharedString::from(placeholder)),
                        )
                    })
                    .when(!edit.text.is_empty(), |d| {
                        d.child(SharedString::from(before.to_string()))
                            .child(
                                div()
                                    .flex_none()
                                    .w(px(1.5))
                                    .h(px(13.))
                                    .bg(colors.cursor_color),
                            )
                            .child(SharedString::from(after.to_string()))
                    }),
            )
            .into_any_element()
    }

    /// Click-outside backdrop behind the explorer's right-click context menu.
    pub(super) fn render_explorer_context_menu_backdrop(
        &self,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        gpui::deferred(
            div()
                .id("explorer-context-menu-backdrop")
                .occlude()
                .absolute()
                .inset_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _ev, _window, cx| {
                        this.file_explorer.context_menu = None;
                        cx.notify();
                        cx.stop_propagation();
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, _ev, _window, cx| {
                        this.file_explorer.context_menu = None;
                        cx.notify();
                        cx.stop_propagation();
                    }),
                ),
        )
        .priority(2)
        .into_any_element()
    }

    /// Floating right-click context menu for a file tree entry (or root).
    pub(super) fn render_explorer_context_menu(
        &self,
        menu: &ExplorerContextMenu,
        viewport: Size<Pixels>,
        colors: Colors,
        font: gpui::Font,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.global::<Theme>();
        let glass = cx.global::<Settings>().liquid_glass();
        let dark = crate::glass::is_dark(colors.mode_line_bg);
        let panel_bg = theme.color("completion-bg", colors.mode_line_bg);
        let foreground = theme.foreground();
        let dim = colors.dim;
        let danger = theme.color("error", gpui::hsla(0.0, 0.72, 0.62, 1.0));
        let hairline = dim.opacity(if dark { 0.24 } else { 0.20 });
        let hover_bg = if glass {
            crate::glass::interactive_row_hover_bg(dim, dark)
        } else {
            dim.opacity(0.14).into()
        };

        let target = menu.target.clone();
        let parent_dir = match &target {
            Some((p, true)) => p.clone(),
            Some((p, false)) => p
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| self.file_explorer.root.clone()),
            None => self.file_explorer.root.clone(),
        };

        let mut list = div()
            .w(px(210.))
            .py(px(5.))
            .flex()
            .flex_col()
            .font(font)
            .text_size(px(12.))
            .on_mouse_down(MouseButton::Left, |_ev, _window, cx| {
                cx.stop_propagation();
            });

        let item_row = |id: &'static str,
                        label: &'static str,
                        destructive: bool,
                        action: ExplorerAction,
                        cx: &mut Context<Workspace>| {
            div()
                .id(id)
                .mx(px(5.))
                .px(px(9.))
                .h(px(26.))
                .rounded(px(6.))
                .flex()
                .items_center()
                .text_color(if destructive { danger } else { foreground })
                .cursor(gpui::CursorStyle::PointingHand)
                .hover(move |s| s.bg(hover_bg))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _ev, window, cx| {
                        this.file_explorer.context_menu = None;
                        action(this, window, cx);
                        cx.stop_propagation();
                    }),
                )
                .child(label)
        };

        if let Some((path, is_dir)) = target.clone() {
            if is_dir {
                let p_toggle = path.clone();
                let is_open = self.file_explorer.expanded.contains(&path);
                list = list.child(item_row(
                    "exp-ctx-toggle",
                    if is_open {
                        "Collapse Folder"
                    } else {
                        "Expand Folder"
                    },
                    false,
                    Box::new(move |this, _w, cx| this.explorer_toggle_dir(p_toggle.clone(), cx)),
                    cx,
                ));
            } else {
                let p_open = path.clone();
                let p_split = path.clone();
                list = list
                    .child(item_row(
                        "exp-ctx-open",
                        "Open",
                        false,
                        Box::new(move |this, w, cx| {
                            this.explorer_open_file(&p_open, false, true, w, cx);
                        }),
                        cx,
                    ))
                    .child(item_row(
                        "exp-ctx-split",
                        "Open in Split Right",
                        false,
                        Box::new(move |this, w, cx| {
                            this.explorer_open_file(&p_split, true, true, w, cx);
                        }),
                        cx,
                    ));
            }
            list = list.child(div().my(px(4.)).mx(px(8.)).h(px(1.)).bg(hairline));
        }

        let dir_nf = parent_dir.clone();
        let dir_nd = parent_dir;
        list = list
            .child(item_row(
                "exp-ctx-new-file",
                "New File…",
                false,
                Box::new(move |this, _w, cx| this.explorer_begin_new_file(dir_nf.clone(), cx)),
                cx,
            ))
            .child(item_row(
                "exp-ctx-new-folder",
                "New Folder…",
                false,
                Box::new(move |this, _w, cx| this.explorer_begin_new_folder(dir_nd.clone(), cx)),
                cx,
            ));

        if let Some((path, is_dir)) = target {
            list = list.child(div().my(px(4.)).mx(px(8.)).h(px(1.)).bg(hairline));
            let p_ren = path.clone();
            list = list.child(item_row(
                "exp-ctx-rename",
                "Rename…",
                false,
                Box::new(move |this, _w, cx| this.explorer_begin_rename(p_ren.clone(), is_dir, cx)),
                cx,
            ));
            if !is_dir {
                let p_dup = path.clone();
                list = list.child(item_row(
                    "exp-ctx-dup",
                    "Duplicate",
                    false,
                    Box::new(move |this, _w, cx| this.explorer_duplicate_file(&p_dup, cx)),
                    cx,
                ));
            }
            let p_copy = path.clone();
            let p_rel = path.clone();
            let root = self.file_explorer.root.clone();
            let p_reveal = path.clone();
            let p_del = path;
            let reveal_label = if cfg!(target_os = "macos") {
                "Reveal in Finder"
            } else if cfg!(target_os = "windows") {
                "Reveal in File Explorer"
            } else {
                "Open Containing Folder"
            };
            list = list
                .child(div().my(px(4.)).mx(px(8.)).h(px(1.)).bg(hairline))
                .child(item_row(
                    "exp-ctx-copy-path",
                    "Copy Path",
                    false,
                    Box::new(move |_this, _w, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(
                            p_copy.display().to_string(),
                        ));
                    }),
                    cx,
                ))
                .child(item_row(
                    "exp-ctx-copy-rel",
                    "Copy Relative Path",
                    false,
                    Box::new(move |_this, _w, cx| {
                        let rel = p_rel
                            .strip_prefix(&root)
                            .unwrap_or(&p_rel)
                            .display()
                            .to_string();
                        cx.write_to_clipboard(ClipboardItem::new_string(rel));
                    }),
                    cx,
                ))
                .child(item_row(
                    "exp-ctx-reveal",
                    reveal_label,
                    false,
                    Box::new(move |_this, _w, _cx| reveal_in_os_file_manager(&p_reveal)),
                    cx,
                ))
                .child(div().my(px(4.)).mx(px(8.)).h(px(1.)).bg(hairline))
                .child(item_row(
                    "exp-ctx-delete",
                    "Delete…",
                    true,
                    Box::new(move |this, _w, cx| {
                        this.explorer_request_delete(p_del.clone(), is_dir, cx);
                    }),
                    cx,
                ));
        }

        let card = if glass {
            crate::glass::floating_glass_panel(list, panel_bg, px(10.), dark)
        } else {
            div()
                .bg(panel_bg)
                .border_1()
                .border_color(dim.opacity(0.35))
                .rounded(px(9.))
                .shadow_lg()
                .overflow_hidden()
                .child(list)
        };

        let menu_w = 216.0_f32;
        let menu_h = 300.0_f32;
        let x = f32::from(menu.position.x)
            .min((f32::from(viewport.width) - menu_w - 8.0).max(8.0))
            .max(8.0);
        let y = f32::from(menu.position.y)
            .min((f32::from(viewport.height) - menu_h - 8.0).max(8.0))
            .max(8.0);

        gpui::deferred(
            div()
                .occlude()
                .absolute()
                .left(px(x))
                .top(px(y))
                .child(card),
        )
        .priority(3)
        .into_any_element()
    }

    /// Top confirmation sheet for deleting a file or folder from the explorer.
    pub(super) fn render_explorer_delete_confirm(
        &self,
        confirm: &ExplorerDeleteConfirm,
        top_offset: Pixels,
        colors: Colors,
        font: gpui::Font,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.global::<Theme>();
        let glass = cx.global::<Settings>().liquid_glass();
        let dark = crate::glass::is_dark(colors.mode_line_bg);
        let panel_bg = theme.color("completion-bg", colors.mode_line_bg);
        let foreground = theme.foreground();
        let dim = colors.dim;
        let selected_bg = theme.color("completion-selected-bg", theme.color("region", panel_bg));
        let selected_fg = theme.color("completion-selected-fg", foreground);
        let danger_color = theme.color("error", gpui::hsla(0.0, 0.72, 0.62, 1.0));
        let hairline = dim.opacity(if dark { 0.24 } else { 0.20 });
        let keycap_bg = dim.opacity(if dark { 0.16 } else { 0.12 });
        let row_hover_bg = if glass {
            crate::glass::interactive_row_hover_bg(dim, dark)
        } else {
            dim.opacity(0.14).into()
        };

        let name = confirm
            .target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| confirm.target.display().to_string());
        let kind_word = if confirm.is_dir { "folder" } else { "file" };
        let title = format!("Delete {kind_word} \"{name}\"?");
        let subtitle = if confirm.is_dir {
            "This folder and all files inside it will be permanently deleted."
        } else {
            "This file will be permanently deleted from disk."
        };

        let header = div()
            .w_full()
            .px(px(14.))
            .py(px(11.))
            .border_b_1()
            .border_color(hairline)
            .flex()
            .flex_row()
            .items_start()
            .gap(px(10.))
            .child(
                div()
                    .mt(px(5.))
                    .flex_none()
                    .size(px(8.))
                    .rounded_full()
                    .bg(danger_color),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(foreground)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(SharedString::from(title)),
                    )
                    .child(div().text_size(px(11.5)).text_color(dim).child(subtitle)),
            );

        let make_row = |id: &'static str,
                        label: &'static str,
                        desc: String,
                        shortcut: &'static str,
                        icon: &'static str,
                        destructive: bool,
                        selected: bool,
                        on_click: ExplorerSimpleAction,
                        cx: &mut Context<Workspace>| {
            let label_col = if selected {
                selected_fg
            } else if destructive {
                danger_color
            } else {
                foreground
            };
            let desc_col = if selected {
                selected_fg.opacity(0.78)
            } else {
                dim
            };
            let badge_bg = if selected {
                selected_fg.opacity(0.16)
            } else {
                keycap_bg
            };
            let badge_fg = if selected { selected_fg } else { dim };
            let mut row = div()
                .id(id)
                .w_full()
                .px(px(10.))
                .py(px(7.))
                .rounded(px(7.))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .cursor(gpui::CursorStyle::PointingHand)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _ev, _window, cx| {
                        on_click(this, cx);
                        cx.stop_propagation();
                    }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(9.))
                        .child(
                            gpui::svg()
                                .path(icon)
                                .size(px(14.))
                                .flex_none()
                                .text_color(label_col),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(1.))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(label_col)
                                        .child(label),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(desc_col)
                                        .child(SharedString::from(desc)),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .px(px(6.))
                        .py(px(2.))
                        .rounded(px(4.))
                        .bg(badge_bg)
                        .text_size(px(10.5))
                        .text_color(badge_fg)
                        .child(if selected { "↵" } else { shortcut }),
                );
            if selected {
                row = row.bg(selected_bg);
            } else {
                row = row.hover(move |s| s.bg(row_hover_bg));
            }
            row
        };

        let list = div()
            .w_full()
            .p(px(6.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(make_row(
                "explorer-delete-cancel",
                "Cancel",
                format!("Keep {name}"),
                "Esc",
                "icons/rotate-cw.svg",
                false,
                confirm.selected == 0,
                Box::new(|this, cx| {
                    this.file_explorer.delete_confirm = None;
                    cx.notify();
                }),
                cx,
            ))
            .child(make_row(
                "explorer-delete-confirm",
                "Delete",
                format!("Permanently delete {name}"),
                "D",
                "icons/x.svg",
                true,
                confirm.selected == 1,
                Box::new(|this, cx| {
                    this.explorer_execute_delete(cx);
                }),
                cx,
            ));

        let body = div()
            .w_full()
            .flex()
            .flex_col()
            .font(font)
            .on_mouse_down(MouseButton::Left, |_ev, _window, cx| {
                cx.stop_propagation();
            })
            .child(header)
            .child(list);

        let card = if glass {
            crate::glass::floating_glass_panel(body, panel_bg, px(12.), dark)
        } else {
            div()
                .flex()
                .flex_col()
                .bg(panel_bg)
                .border_1()
                .border_color(dim.opacity(0.35))
                .rounded(px(11.))
                .shadow_lg()
                .overflow_hidden()
                .child(body)
        };

        let scrim = gpui::black().opacity(if dark { 0.24 } else { 0.12 });
        div()
            .child(
                gpui::deferred(
                    div()
                        .id("explorer-delete-backdrop")
                        .occlude()
                        .absolute()
                        .inset_0()
                        .bg(scrim)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _ev, _window, cx| {
                                this.file_explorer.delete_confirm = None;
                                cx.notify();
                                cx.stop_propagation();
                            }),
                        ),
                )
                .priority(2),
            )
            .child(
                gpui::deferred(
                    div()
                        .absolute()
                        .top(top_offset)
                        .left_0()
                        .right_0()
                        .px(px(16.))
                        .flex()
                        .justify_center()
                        .child(card.occlude().w(px(440.)).max_w_full()),
                )
                .priority(3),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_file_tree_sorts_dirs_first_expands_and_respects_hidden() {
        let dir = std::env::temp_dir().join(format!("macros-explorer-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        std::fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(dir.join("README.md"), "# hi\n").unwrap();
        std::fs::write(dir.join(".env"), "SECRET=1\n").unwrap();

        let canonical_root = std::fs::canonicalize(&dir).unwrap();
        let mut expanded = HashSet::new();
        expanded.insert(canonical_root.join("src"));

        let with_hidden = scan_file_tree(&dir, &expanded, true);
        let names: Vec<(&str, usize, bool)> = with_hidden
            .entries
            .iter()
            .map(|e| (e.name.as_str(), e.depth, e.is_dir))
            .collect();
        assert_eq!(
            names,
            vec![
                ("docs", 0, true),
                ("src", 0, true),
                ("main.rs", 1, false),
                (".env", 0, false),
                ("README.md", 0, false),
            ]
        );

        let without_hidden = scan_file_tree(&dir, &expanded, false);
        assert!(without_hidden.entries.iter().all(|e| e.name != ".env"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ancestor_dirs_and_duplicate_path_helpers() {
        let dir =
            std::env::temp_dir().join(format!("macros-explorer-helpers-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a/b")).unwrap();
        let file = dir.join("a/b/c.rs");
        std::fs::write(&file, "").unwrap();

        let root = std::fs::canonicalize(&dir).unwrap();
        let ancestors = ancestor_dirs_between(&dir, &file);
        assert_eq!(ancestors, vec![root.join("a"), root.join("a/b")]);

        assert_eq!(duplicate_target_path(&file), dir.join("a/b/c copy.rs"));
        std::fs::write(dir.join("a/b/c copy.rs"), "").unwrap();
        assert_eq!(duplicate_target_path(&file), dir.join("a/b/c copy 2.rs"));

        assert_eq!(file_icon_for_name("main.rs"), "icons/file-code.svg");
        assert_eq!(file_icon_for_name("Cargo.toml"), "icons/braces.svg");
        assert_eq!(file_icon_for_name("README.md"), "icons/file-text.svg");
        assert_eq!(file_icon_for_name("sheet.csv"), "icons/grid.svg");
        assert_eq!(file_icon_for_name("logo.png"), "icons/image.svg");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[gpui::test]
    fn native_file_explorer_renders_navigates_creates_renames_and_deletes(
        cx: &mut gpui::TestAppContext,
    ) {
        crate::editor::test_context(cx);
        let dir = std::env::temp_dir().join(format!("macros-explorer-gpui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/hello.rs"), "fn hi() {}\n").unwrap();
        std::fs::write(dir.join("notes.txt"), "hello\n").unwrap();

        let (ws, vcx) = cx.add_window_view(|_, cx| {
            cx.bind_keys(crate::editor::key_bindings());
            let editor = cx.new(crate::editor::Editor::new);
            Workspace::new(editor, cx)
        });
        ws.update(vcx, |w, cx| {
            w.editor.update(cx, |ed, cx| ed.mark_config_loaded(cx));
            w.open_file_explorer_at(dir.clone(), None, cx);
        });
        vcx.run_until_parked();
        let _ = vcx.refresh();

        // Renders cleanly across left/right positions and glass/bevel combinations.
        for (pos, glass, bevel) in [
            ("left", true, true),
            ("right", true, false),
            ("left", false, true),
            ("right", false, false),
        ] {
            vcx.update(|_, cx| {
                cx.update_global::<Settings, _>(|s, _| {
                    s.set(
                        "file-explorer-position".into(),
                        crate::settings::OptionValue::Str(pos.into()),
                    );
                    s.set(
                        "liquid-glass".into(),
                        crate::settings::OptionValue::Bool(glass),
                    );
                    s.set(
                        "buffer-bevel".into(),
                        crate::settings::OptionValue::Bool(bevel),
                    );
                });
            });
            let _ = vcx.refresh();
        }

        // Hover a header toolbar button and advance past tooltip delay to verify tooltip rendering.
        let hover_pos = gpui::point(px(DEFAULT_EXPLORER_WIDTH - 20.), px(52.));
        vcx.update(|window, cx| {
            window.dispatch_event(
                gpui::PlatformInput::MouseMove(gpui::MouseMoveEvent {
                    position: hover_pos,
                    modifiers: gpui::Modifiers::default(),
                    pressed_button: None,
                }),
                cx,
            );
        });
        vcx.background_executor
            .advance_clock(crate::editor::PANE_ICON_TOOLTIP_DELAY + Duration::from_millis(50));
        vcx.run_until_parked();
        let _ = vcx.refresh();

        // Expand `sub/` via Right arrow, then move to `hello.rs` and open it with Enter.
        let entries = ws.read_with(vcx, |w, _| {
            w.file_explorer
                .entries
                .iter()
                .map(|e| e.name.clone())
                .collect::<Vec<_>>()
        });
        assert_eq!(entries, vec!["sub", "notes.txt"]);

        vcx.simulate_keystrokes("right");
        vcx.run_until_parked();
        let entries_after = ws.read_with(vcx, |w, _| {
            w.file_explorer
                .entries
                .iter()
                .map(|e| e.name.clone())
                .collect::<Vec<_>>()
        });
        assert_eq!(entries_after, vec!["sub", "hello.rs", "notes.txt"]);

        // Inline create new file inside `sub/`.
        vcx.simulate_keystrokes("a");
        vcx.simulate_keystrokes("added.txt");
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        assert!(dir.join("sub/added.txt").is_file());

        // Refocus explorer, select `added.txt`, and delete via confirmation sheet (`d` + `d`).
        ws.update(vcx, |w, cx| {
            w.open_and_focus_file_explorer(None, cx);
            let canonical = std::fs::canonicalize(dir.join("sub/added.txt")).unwrap();
            w.file_explorer.selected = Some(canonical);
            cx.notify();
        });
        let _ = vcx.refresh();
        vcx.simulate_keystrokes("d");
        let _ = vcx.refresh();
        assert!(ws.read_with(vcx, |w, _| w.file_explorer.delete_confirm.is_some()));
        vcx.simulate_keystrokes("d");
        vcx.run_until_parked();
        assert!(!dir.join("sub/added.txt").exists());

        // Close explorer cleanly.
        vcx.simulate_keystrokes("q");
        vcx.run_until_parked();
        assert!(ws.read_with(vcx, |w, _| !w.file_explorer.open));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[gpui::test]
    fn native_file_explorer_follows_tab_group_terminal_dir_and_tab_switches(
        cx: &mut gpui::TestAppContext,
    ) {
        crate::editor::test_context(cx);
        let root =
            std::env::temp_dir().join(format!("macros-explorer-tabdir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let repo_a = root.join("repo-a");
        let sub_a = repo_a.join("crates/sub");
        let dir_b = root.join("dir-b");
        let dir_custom = root.join("custom");
        std::fs::create_dir_all(repo_a.join(".git")).unwrap();
        std::fs::write(repo_a.join("Cargo.toml"), "[package]\nname = \"a\"\n").unwrap();
        std::fs::create_dir_all(&sub_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        std::fs::create_dir_all(&dir_custom).unwrap();
        let file_a = sub_a.join("lib.rs");
        std::fs::write(&file_a, "pub fn a() {}\n").unwrap();
        std::fs::write(dir_b.join("b.txt"), "b\n").unwrap();
        std::fs::write(dir_custom.join("c.txt"), "c\n").unwrap();

        let canon_repo_a = std::fs::canonicalize(&repo_a).unwrap();
        let canon_sub_a = std::fs::canonicalize(&sub_a).unwrap();
        let canon_dir_b = std::fs::canonicalize(&dir_b).unwrap();
        let canon_custom = std::fs::canonicalize(&dir_custom).unwrap();
        let canon_file_a = std::fs::canonicalize(&file_a).unwrap();

        let (ws, vcx) = cx.add_window_view(|_, cx| {
            let editor = cx.new(crate::editor::Editor::new);
            Workspace::new(editor, cx)
        });

        // 1. Focused terminal inside `repo-a/crates/sub`: opening the explorer
        //    opens directly to `repo-a/crates/sub` (exact terminal CWD).
        let (ws1_id, ws2_id) = ws.update(vcx, |w, cx| {
            let ws1 = w.editor.update(cx, |e, _| {
                let term1 = crate::terminal::Terminal::new_for_test(
                    101,
                    "*term-a*".into(),
                    80,
                    24,
                    Some(sub_a.clone()),
                );
                e.insert_terminal_for_test(101, term1, "*term-a*");
                e.active_tab_group_id().unwrap()
            });
            w.open_and_focus_file_explorer(None, cx);
            assert_eq!(w.file_explorer.root, canon_sub_a);
            w.close_file_explorer(None, cx);

            // Split a fileless pane next to the terminal and focus it, then add
            // Tab Group 2 with a terminal in `dir-b` and switch back to Tab Group 1.
            let ws2 = w.editor.update(cx, |e, cx| {
                e.split_empty_pane_for_test(cx);
                e.new_workspace_tab(cx);
                let term2 = crate::terminal::Terminal::new_for_test(
                    102,
                    "*term-b*".into(),
                    80,
                    24,
                    Some(dir_b.clone()),
                );
                e.insert_terminal_for_test(102, term2, "*term-b*");
                let ws2 = e.active_tab_group_id().unwrap();
                e.switch_workspace_tab(ws1, cx);
                ws2
            });
            w.open_and_focus_file_explorer(None, cx);
            (ws1, ws2)
        });
        vcx.run_until_parked();

        // Opening while focused on the fileless pane in Tab Group 1 inherits
        // the sibling terminal's exact directory (`repo-a/crates/sub`).
        let root_after_open = ws.read_with(vcx, |w, _| w.file_explorer.root.clone());
        assert_eq!(root_after_open, canon_sub_a);

        // 2. Switching to Tab Group 2 while the explorer is open automatically
        //    syncs the explorer root to `dir-b` and refreshes its entries.
        ws.update(vcx, |w, cx| {
            w.editor
                .update(cx, |e, cx| e.switch_workspace_tab(ws2_id, cx));
        });
        vcx.run_until_parked();
        ws.read_with(vcx, |w, _| {
            assert_eq!(w.file_explorer.root, canon_dir_b);
            assert!(w.file_explorer.entries.iter().any(|e| e.name == "b.txt"));
        });

        // 3. Explicit `open_file_explorer_at(custom)` stays pinned while in the
        //    same tab group, even when editor notifications fire.
        ws.update(vcx, |w, cx| {
            w.open_file_explorer_at(dir_custom.clone(), None, cx);
            w.editor.update(cx, |_, cx| cx.notify());
        });
        vcx.run_until_parked();
        assert_eq!(
            ws.read_with(vcx, |w, _| w.file_explorer.root.clone()),
            canon_custom
        );

        // 4. Switching back to Tab Group 1 re-syncs to Tab Group 1; focusing a
        //    local file inside `repo-a/crates/sub/lib.rs` and reopening resolves
        //    the enclosing project root (`repo-a`) and selects `lib.rs`.
        ws.update(vcx, |w, cx| {
            w.editor.update(cx, |e, cx| {
                e.switch_workspace_tab(ws1_id, cx);
            });
        });
        vcx.run_until_parked();
        assert_eq!(
            ws.read_with(vcx, |w, _| w.file_explorer.root.clone()),
            canon_sub_a
        );

        ws.update(vcx, |w, cx| {
            w.close_file_explorer(None, cx);
            w.editor.update(cx, |e, cx| {
                e.open_file_from_explorer(&file_a.to_string_lossy(), false, cx);
            });
        });
        vcx.run_until_parked();
        ws.update(vcx, |w, cx| {
            w.open_and_focus_file_explorer(None, cx);
        });
        vcx.run_until_parked();
        ws.read_with(vcx, |w, _| {
            assert_eq!(w.file_explorer.root, canon_repo_a);
            assert_eq!(w.file_explorer.selected, Some(canon_file_a));
        });

        let _ = std::fs::remove_dir_all(&root);
    }
}
