//! Application state and key handling.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::config::Config;
use crate::fs::{self, Entry, Preview};

/// How long the first quit key press stays armed for the confirming press.
pub const QUIT_WINDOW: Duration = Duration::from_secs(3);

/// What the program should do after a key press.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Exit {
    /// Leave without handing anything to the shell (`q`, `Esc`, `Ctrl-C`).
    Cancel,
    /// Print this path and exit (directories and non-text files).
    Path(PathBuf),
    /// Open this text file in `$EDITOR`, then print the path and exit.
    Edit(PathBuf),
    /// Run the configured opener for this file, then print the path and exit.
    Launch {
        /// File to open.
        path: PathBuf,
        /// Program from the `[openers]` table.
        program: String,
    },
    /// Search the current listing with fzf (`f`). The event loop runs fzf and
    /// keeps the browser alive, so this value never leaves `run_tui`.
    Fzf,
}

/// The bookmark list overlay.
///
/// Row 0 is always the current directory; the bookmarks follow it, so
/// `cursor - 1` indexes into [`App::bookmarks`].
#[derive(Debug, Clone)]
pub struct Picker {
    /// Highlighted row.
    pub cursor: usize,
    /// Set after `d`: the next `D` deletes the highlighted bookmark.
    pub confirm_delete: bool,
}

/// A quit key that has been pressed once and is waiting to be confirmed.
#[derive(Debug, Clone)]
struct PendingQuit {
    /// Name of the key, e.g. `q` or `Esc`; only the same key confirms.
    label: &'static str,
    /// When it was pressed.
    at: Instant,
}

/// The path prompt opened with `:`.
#[derive(Debug, Clone, Default)]
pub struct Prompt {
    /// Text typed so far.
    pub input: String,
    /// Shown after a path that could not be opened.
    pub error: Option<String>,
    /// Short note such as `3 matches`.
    pub hint: Option<String>,
    /// Candidates from the last `Tab`, used for cycling.
    completion: Option<Completion>,
}

/// Completion state behind repeated `Tab` presses.
#[derive(Debug, Clone)]
struct Completion {
    /// Full replacements, e.g. `/usr/lo` → `/usr/local/`.
    candidates: Vec<String>,
    /// Which candidate the next `Tab` should pick.
    next: usize,
}

impl Prompt {
    /// Forgets the completion results after the text changed by hand.
    fn reset_completion(&mut self) {
        self.completion = None;
        self.error = None;
        self.hint = None;
    }
}

/// The substring search opened with `/`.
///
/// Every keystroke moves the cursor to the first entry whose name contains the
/// text, so `origin` is where Esc puts it back.
#[derive(Debug, Clone, Default)]
pub struct Search {
    /// Text typed so far.
    pub input: String,
    /// Cursor position when `/` was pressed.
    pub origin: usize,
    /// Reported while nothing in the listing matches the input.
    pub error: Option<String>,
}

/// How many previews are remembered, so moving back and forth stays cheap.
const PREVIEW_CACHE: usize = 8;

/// One remembered preview: the entry it was built for, plus the preview.
#[derive(Debug, Clone)]
struct CachedPreview {
    path: PathBuf,
    size: u64,
    modified: Option<SystemTime>,
    preview: Preview,
}

impl CachedPreview {
    fn new(entry: &Entry, preview: Preview) -> Self {
        Self {
            path: entry.path.clone(),
            size: entry.size,
            modified: entry.modified,
            preview,
        }
    }

    /// Whether this cache entry still describes `entry`.
    fn matches(&self, entry: &Entry) -> bool {
        self.path == entry.path && self.size == entry.size && self.modified == entry.modified
    }
}

/// The whole browsing state: where we are, what is selected, what is previewed.
pub struct App {
    /// Current directory (always canonical).
    pub cwd: PathBuf,
    /// Visible entries of `cwd`, sorted.
    pub entries: Vec<Entry>,
    /// Index of the highlighted entry in [`App::entries`].
    pub cursor: usize,
    /// First entry of `cwd` shown in the middle column (scroll offset).
    pub offset: usize,
    /// Visible entries of the parent directory.
    pub parent_entries: Vec<Entry>,
    /// Index of `cwd` inside [`App::parent_entries`].
    pub parent_index: Option<usize>,
    /// What the right column shows.
    pub preview: Preview,
    /// Whether dotfiles are listed.
    pub show_hidden: bool,
    /// How long a quit key stays armed; [`QUIT_WINDOW`] in normal runs.
    pub quit_window: Duration,
    /// Transient message shown in the status bar.
    pub status: Option<String>,
    /// Rows available in the middle column, kept in sync by the renderer.
    pub viewport_rows: usize,
    /// Whether text files get a content preview (from the configuration).
    pub text_preview: bool,
    /// Whether `f` may run fzf (from the configuration).
    pub fuzzy_search: bool,
    /// How tall the `f` overlay may get, in percent of the screen.
    pub fzf_height: u16,
    /// Column widths in percent (from the configuration).
    pub columns: [u16; 3],
    /// Directories saved with `O`, reachable with `o`.
    pub bookmarks: Vec<PathBuf>,
    /// Programs used to open files, keyed by lowercase extension.
    pub openers: BTreeMap<String, String>,
    /// Set when [`App::bookmarks`] changed and the configuration needs rewriting.
    pub bookmarks_dirty: bool,
    /// Open bookmark list, if any.
    pub picker: Option<Picker>,
    /// Path prompt opened with `:`, if any.
    pub prompt: Option<Prompt>,
    /// Substring search opened with `/`, if any.
    pub search: Option<Search>,
    /// Recently built previews, most recent first.
    preview_cache: Vec<CachedPreview>,
    /// Last selected name per directory, so `h` / `l` remember the cursor.
    history: HashMap<PathBuf, String>,
    /// First half of a quit request, if one is waiting for confirmation.
    pending_quit: Option<PendingQuit>,
}

impl App {
    /// Creates the state for `start`.
    ///
    /// A file as start path browses its parent directory and preselects the file.
    pub fn new(start: &Path, config: &Config) -> io::Result<Self> {
        let (cwd, preselect) = if start.is_dir() {
            (start.to_path_buf(), None)
        } else if start.exists() {
            let parent = start.parent().unwrap_or_else(|| Path::new("/"));
            let name = start
                .file_name()
                .map(|name| name.to_string_lossy().into_owned());
            (parent.to_path_buf(), name)
        } else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("{}: no such file or directory", start.display()),
            ));
        };

        let mut app = Self {
            cwd: canonical(&cwd),
            entries: Vec::new(),
            cursor: 0,
            offset: 0,
            parent_entries: Vec::new(),
            parent_index: None,
            preview: Preview::None,
            show_hidden: config.show_hidden,
            quit_window: QUIT_WINDOW,
            status: None,
            viewport_rows: 10,
            text_preview: config.text_preview,
            fuzzy_search: config.fuzzy_search,
            fzf_height: config.fzf_height,
            columns: config.columns,
            bookmarks: config.bookmarks.clone(),
            openers: config.openers.clone(),
            bookmarks_dirty: false,
            picker: None,
            prompt: None,
            search: None,
            preview_cache: Vec::new(),
            history: HashMap::new(),
            pending_quit: None,
        };
        app.reload();
        if let Some(name) = preselect
            && let Some(index) = app.entries.iter().position(|entry| entry.name == name)
        {
            app.cursor = index;
        }
        app.settle();
        Ok(app)
    }

    /// The highlighted entry, if the directory is not empty.
    pub fn selected(&self) -> Option<&Entry> {
        self.entries.get(self.cursor)
    }

    /// Classifies the entries the middle column is about to show.
    ///
    /// Listings only guess whether a file is text; the real answer is needed for
    /// colours, sizes shown in the status bar and previews. Doing that here, for
    /// the visible window only, keeps huge directories cheap to browse.
    pub fn classify_entries(&mut self, start: usize, height: usize) {
        let end = (start + height).min(self.entries.len());
        for index in start..end {
            classify_entry(&mut self.entries, index);
        }
    }

    /// Classifies the parent entries the left column is about to show.
    pub fn classify_parent(&mut self, start: usize, height: usize) {
        let end = (start + height).min(self.parent_entries.len());
        for index in start..end {
            classify_entry(&mut self.parent_entries, index);
        }
    }

    /// Handles one key press, returning an exit request when the key ends the session.
    pub fn on_key(&mut self, key: KeyEvent) -> Option<Exit> {
        if self.search.is_some() {
            self.on_search_key(key);
            return None;
        }

        if self.prompt.is_some() {
            self.on_prompt_key(key);
            return None;
        }

        if self.picker.is_some() {
            self.pending_quit = None;
            return self.on_picker_key(key);
        }

        // Quitting takes two presses of the same key inside `quit_window`.
        if let Some(label) = quit_label(&key) {
            let confirmed = self.pending_quit.as_ref().is_some_and(|pending| {
                pending.label == label && pending.at.elapsed() <= self.quit_window
            });
            if confirmed {
                return Some(Exit::Cancel);
            }
            self.pending_quit = Some(PendingQuit {
                label,
                at: Instant::now(),
            });
            self.status = Some(format!("press {label} again to quit"));
            return None;
        }

        self.pending_quit = None;
        self.status = None;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('j') => self.move_by(1),
            KeyCode::Char('k') => self.move_by(-1),
            KeyCode::Char('h') => self.go_parent(),
            KeyCode::Char('l') => self.go_child(),
            KeyCode::Char('g') => self.goto(0),
            KeyCode::Char('G') => self.goto_last(),
            KeyCode::Char('d') if ctrl => {
                let step = self.half_page();
                self.move_by(step as isize);
            }
            KeyCode::Char('u') if ctrl => {
                let step = self.half_page();
                self.move_by(-(step as isize));
            }
            KeyCode::PageDown => {
                let step = self.page();
                self.move_by(step as isize);
            }
            KeyCode::PageUp => {
                let step = self.page();
                self.move_by(-(step as isize));
            }
            KeyCode::Char('.') => self.toggle_hidden(),
            KeyCode::Char('/') => self.open_search(),
            // The fuzzy finder is opt-in; without it `f` is simply not bound.
            KeyCode::Char('f') => {
                if self.fuzzy_search {
                    return Some(Exit::Fzf);
                }
            }
            KeyCode::Char(':') => self.open_prompt(),
            KeyCode::Char('O') => self.bookmark_current(),
            KeyCode::Char('o') => self.open_picker(),
            KeyCode::Enter => return self.activate(),
            _ => {}
        }
        None
    }

    /// Drops a quit prompt that was left on screen for too long.
    ///
    /// Returns true when something was cleared, so the caller knows to redraw.
    pub fn expire_pending_quit(&mut self) -> bool {
        let expired = self
            .pending_quit
            .as_ref()
            .is_some_and(|pending| pending.at.elapsed() > self.quit_window);
        if expired {
            self.pending_quit = None;
            self.status = None;
        }
        expired
    }

    /// Keys handled while the bookmark list is open.
    fn on_picker_key(&mut self, key: KeyEvent) -> Option<Exit> {
        let picker = self.picker.as_ref()?;

        // Waiting for the second half of `d` + `D`.
        if picker.confirm_delete {
            if key.code == KeyCode::Char('D') {
                self.delete_bookmark();
            } else if let Some(picker) = self.picker.as_mut() {
                picker.confirm_delete = false;
                self.status = None;
            }
            return None;
        }

        let cursor = picker.cursor;
        // Row 0 is the current directory, so the last row is bookmarks.len().
        let last = self.bookmarks.len();
        let next = match key.code {
            KeyCode::Char('j') => Some((cursor + 1).min(last)),
            KeyCode::Char('k') => Some(cursor.saturating_sub(1)),
            KeyCode::Char('g') => Some(0),
            KeyCode::Char('G') => Some(last),
            KeyCode::Char('d') => {
                if cursor == 0 {
                    self.status = Some("the first row is the current directory".into());
                    return None;
                }
                if let Some(picker) = self.picker.as_mut() {
                    picker.confirm_delete = true;
                }
                self.status = Some("press D again to delete this bookmark".into());
                return None;
            }
            // A second `o`: leave jk, handing the current directory to the shell.
            KeyCode::Char('o') => {
                self.picker = None;
                self.status = None;
                return Some(Exit::Path(self.cwd.clone()));
            }
            KeyCode::Esc | KeyCode::Char('q') => {
                self.picker = None;
                self.status = None;
                return None;
            }
            KeyCode::Enter => {
                self.enter_bookmark();
                return None;
            }
            _ => None,
        };
        if let Some(next) = next
            && let Some(picker) = self.picker.as_mut()
        {
            picker.cursor = next;
        }
        None
    }

    /// Removes the highlighted bookmark; the list is rewritten by the caller.
    fn delete_bookmark(&mut self) {
        let Some(cursor) = self.picker.as_ref().map(|picker| picker.cursor) else {
            return;
        };
        // Row 0 is the current directory and cannot be deleted.
        if cursor == 0 {
            return;
        }
        let index = cursor - 1;
        if index >= self.bookmarks.len() {
            return;
        }
        let removed = self.bookmarks.remove(index);
        self.bookmarks_dirty = true;
        let remaining = self.bookmarks.len();
        if let Some(picker) = self.picker.as_mut() {
            picker.cursor = cursor.min(remaining);
            picker.confirm_delete = false;
        }
        self.status = Some(format!(
            "bookmark removed: {} ({} left)",
            fs::display_path(&removed),
            remaining
        ));
    }

    /// `:`: open the path prompt.
    fn open_prompt(&mut self) {
        self.pending_quit = None;
        self.status = None;
        self.prompt = Some(Prompt::default());
    }

    /// Keys handled while the path prompt is open.
    fn on_prompt_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => {
                self.prompt = None;
                self.status = None;
            }
            KeyCode::Char('c') if ctrl => {
                self.prompt = None;
                self.status = None;
            }
            KeyCode::Enter => self.submit_prompt(),
            KeyCode::Tab => self.complete_prompt(),
            KeyCode::Backspace => {
                if let Some(prompt) = self.prompt.as_mut() {
                    prompt.input.pop();
                    prompt.reset_completion();
                }
            }
            KeyCode::Char('u') if ctrl => {
                if let Some(prompt) = self.prompt.as_mut() {
                    prompt.input.clear();
                    prompt.reset_completion();
                }
            }
            KeyCode::Char(ch) if !ctrl => {
                if let Some(prompt) = self.prompt.as_mut() {
                    prompt.input.push(ch);
                    prompt.reset_completion();
                }
            }
            _ => {}
        }
    }

    /// `Tab`: extend the typed path, cycling through matches on repeat presses.
    fn complete_prompt(&mut self) {
        let cwd = self.cwd.clone();
        let Some(prompt) = self.prompt.as_mut() else {
            return;
        };
        let input = prompt.input.clone();

        // Already cycling through the candidates of this fragment?
        if let Some(completion) = prompt.completion.as_mut()
            && !completion.candidates.is_empty()
            && completion.candidates.contains(&input)
        {
            let next = completion.next % completion.candidates.len();
            prompt.input = completion.candidates[next].clone();
            completion.next = next + 1;
            prompt.error = None;
            return;
        }

        let candidates = completion_candidates(&input, &cwd);
        if candidates.is_empty() {
            prompt.completion = None;
            prompt.error = None;
            prompt.hint = Some("no matches".to_string());
            return;
        }

        prompt.error = None;
        prompt.hint = Some(if candidates.len() == 1 {
            "1 match".to_string()
        } else {
            format!("{} matches", candidates.len())
        });

        if candidates.len() == 1 {
            prompt.input = candidates[0].clone();
            prompt.completion = Some(Completion { candidates, next: 0 });
            return;
        }

        let shared = longest_common_prefix(&candidates);
        if shared.len() > input.len() {
            prompt.input = shared;
            prompt.completion = Some(Completion { candidates, next: 0 });
        } else {
            prompt.input = candidates[0].clone();
            prompt.completion = Some(Completion { candidates, next: 1 });
        }
    }

    /// `Enter`: jump to the typed path, or to the directory holding the file.
    fn submit_prompt(&mut self) {
        let cwd = self.cwd.clone();
        let Some(prompt) = self.prompt.as_ref() else {
            return;
        };
        let typed = prompt.input.trim().to_string();
        if typed.is_empty() {
            self.prompt = None;
            return;
        }

        let expanded = fs::expand_home(Path::new(&typed));
        let target = if expanded.is_absolute() {
            expanded
        } else {
            cwd.join(expanded)
        };

        if target.is_dir() {
            self.prompt = None;
            self.cwd = canonical(&target);
            self.reload();
            self.settle();
            return;
        }

        if target.is_file() {
            let directory = canonical(target.parent().unwrap_or(&cwd));
            let name = target
                .file_name()
                .map(|name| name.to_string_lossy().into_owned());
            self.prompt = None;
            self.cwd = directory;
            self.reload();
            if let Some(name) = name
                && let Some(index) = self.entries.iter().position(|entry| entry.name == name)
            {
                self.cursor = index;
            }
            self.settle();
            return;
        }

        if let Some(prompt) = self.prompt.as_mut() {
            prompt.error = Some(format!("no such path: {typed}"));
            prompt.completion = None;
        }
    }

    /// `/`: search the current directory by substring while typing.
    fn open_search(&mut self) {
        self.search = Some(Search {
            input: String::new(),
            origin: self.cursor,
            error: None,
        });
    }

    /// Keys handled while the `/` search is open.
    ///
    /// The cursor follows the match as the text changes, so Enter only has to
    /// close the prompt; Esc puts the cursor back where the search started.
    fn on_search_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => self.close_search(true),
            KeyCode::Char('c') if ctrl => self.close_search(true),
            KeyCode::Enter => self.close_search(false),
            KeyCode::Backspace => {
                if let Some(search) = self.search.as_mut() {
                    search.input.pop();
                }
                self.refresh_search();
            }
            KeyCode::Char('u') if ctrl => {
                if let Some(search) = self.search.as_mut() {
                    search.input.clear();
                }
                self.refresh_search();
            }
            KeyCode::Char(ch) if !ctrl => {
                if let Some(search) = self.search.as_mut() {
                    search.input.push(ch);
                }
                self.refresh_search();
            }
            _ => {}
        }
    }

    /// Moves the cursor to the first entry containing the search text.
    ///
    /// Matching always starts at the top of the listing, so the hit does not
    /// depend on where the cursor happened to be. A miss leaves the cursor
    /// alone and says so in the prompt line.
    fn refresh_search(&mut self) {
        let Some(search) = self.search.as_ref() else {
            return;
        };
        let origin = search.origin;
        let typed = search.input.clone();
        if typed.is_empty() {
            self.cursor = origin;
            self.settle();
            if let Some(search) = self.search.as_mut() {
                search.error = None;
            }
            return;
        }

        let needle = typed.to_lowercase();
        let found = self
            .entries
            .iter()
            .position(|entry| entry.name.to_lowercase().contains(&needle));

        match found {
            Some(index) => {
                self.cursor = index;
                self.settle();
                if let Some(search) = self.search.as_mut() {
                    search.error = None;
                }
            }
            None => {
                if let Some(search) = self.search.as_mut() {
                    search.error = Some("no match".to_string());
                }
            }
        }
    }

    /// Closes the search; `restore` puts the cursor back where it was.
    fn close_search(&mut self, restore: bool) {
        let Some(search) = self.search.take() else {
            return;
        };
        if restore {
            self.cursor = search.origin;
            self.settle();
        }
    }

    /// `O`: remember the current directory.
    fn bookmark_current(&mut self) {        let path = self.cwd.clone();
        if self
            .bookmarks
            .iter()
            .any(|bookmark| fs::expand_home(bookmark) == path)
        {
            self.status = Some(format!("already bookmarked: {}", fs::display_path(&path)));
            return;
        }
        self.bookmarks.push(path.clone());
        self.bookmarks_dirty = true;
        self.status = Some(format!(
            "bookmarked: {} ({} total)",
            fs::display_path(&path),
            self.bookmarks.len()
        ));
    }

    /// `o`: open the bookmark list, which always starts with the current directory.
    fn open_picker(&mut self) {
        self.picker = Some(Picker {
            cursor: 0,
            confirm_delete: false,
        });
        self.status = None;
    }

    /// Jumps to the highlighted bookmark and closes the list.
    fn enter_bookmark(&mut self) {
        let cursor = self.picker.as_ref().map(|picker| picker.cursor).unwrap_or(0);
        self.picker = None;
        if cursor == 0 {
            // The first row is the current directory: nothing to move to.
            self.status = Some(format!("already in {}", fs::display_path(&self.cwd)));
            return;
        }
        let Some(target) = self.bookmarks.get(cursor - 1).cloned() else {
            return;
        };
        let target = fs::expand_home(&target);
        if !target.is_dir() {
            self.status = Some(format!("bookmark is not a directory: {}", target.display()));
            return;
        }
        self.cwd = canonical(&target);
        self.reload();
        self.settle();
    }

    /// Enter: hand over a directory / non-text file, run the configured opener,
    /// or edit a text file.
    fn activate(&mut self) -> Option<Exit> {
        let entry = self.selected().cloned();
        let Some(entry) = entry else {
            self.status = Some("nothing to open".into());
            return None;
        };
        self.activate_entry(entry)
    }

    /// The part of Enter that also works on entries that are not listed, such
    /// as a file picked from a subdirectory in the fuzzy finder.
    fn activate_entry(&mut self, mut entry: Entry) -> Option<Exit> {
        // Opening is the one moment the guessed kind has to be right.
        if !entry.sniffed {
            entry.kind = fs::classify(&entry.path);
            entry.sniffed = true;
        }
        let path = canonical(&entry.path);
        if entry.kind == fs::Kind::Dir {
            return Some(Exit::Path(path));
        }
        // A configured opener wins over the editor, and applies to any file.
        if let Some(program) = self.opener_for(&entry.path) {
            return Some(Exit::Launch { path, program });
        }
        match entry.kind {
            fs::Kind::Dir => Some(Exit::Path(path)),
            fs::Kind::Text => Some(Exit::Edit(path)),
            fs::Kind::Binary => Some(Exit::Path(path)),
        }
    }

    /// Applies the entry chosen in fzf: a directory is entered right here, a
    /// file is opened exactly as Enter would open it.
    ///
    /// The pick is a path relative to the current directory, so choices from
    /// the recursive listing work just like the entries of this one.
    pub fn pick_from_fzf(&mut self, relative: &str) -> Option<Exit> {
        let path = self.cwd.join(relative);
        if path.is_dir() {
            self.cwd = canonical(&path);
            self.reload();
            self.settle();
            return None;
        }
        if !path.exists() {
            self.status = Some(format!("no longer here: {relative}"));
            return None;
        }
        self.activate_entry(fs::entry_from_path(&path))
    }

    /// Program configured for this file's extension, if any.
    fn opener_for(&self, path: &Path) -> Option<String> {
        let extension = path.extension()?.to_str()?.to_lowercase();
        self.openers.get(&extension).cloned()
    }

    /// How many rows a full page covers.
    fn page(&self) -> usize {
        self.viewport_rows.saturating_sub(1).max(1)
    }

    /// How many rows a half page covers (`Ctrl-d` / `Ctrl-u`).
    fn half_page(&self) -> usize {
        (self.viewport_rows / 2).max(1)
    }

    /// Reloads the current directory, the parent listing and the preview.
    fn reload(&mut self) {
        match fs::read_dir(&self.cwd, self.show_hidden) {
            Ok(entries) => {
                self.entries = entries;
            }
            Err(err) => {
                self.entries.clear();
                self.status = Some(format!("cannot read directory: {err}"));
            }
        }
        self.cursor = 0;
        self.offset = 0;
        self.clamp_cursor();
        self.update_parent();
        self.refresh_preview();
    }

    /// Recomputes parent listing and the index of the current directory in it.
    fn update_parent(&mut self) {
        let Some(parent) = self.cwd.parent().map(Path::to_path_buf) else {
            self.parent_entries.clear();
            self.parent_index = None;
            return;
        };
        match fs::read_dir(&parent, self.show_hidden) {
            Ok(entries) => {
                self.parent_index = entries.iter().position(|entry| entry.path == self.cwd);
                self.parent_entries = entries;
            }
            Err(_) => {
                self.parent_entries.clear();
                self.parent_index = None;
            }
        }
    }

    /// Rebuilds the right-hand preview for the current selection.
    ///
    /// The selected entry is classified first (the listing only guesses), and
    /// recently built previews are remembered, so moving the cursor back and
    /// forth over the same entries does not read them again.
    fn refresh_preview(&mut self) {
        let Some(index) = self.selected_index() else {
            self.preview = Preview::None;
            return;
        };
        classify_entry(&mut self.entries, index);
        let entry = self.entries[index].clone();
        // Text previews can be turned off; classification is unaffected, so
        // Enter still opens the editor.
        if entry.kind == fs::Kind::Text && !self.text_preview {
            self.preview = Preview::None;
            return;
        }

        if let Some(position) = self
            .preview_cache
            .iter()
            .position(|cached| cached.matches(&entry))
        {
            let cached = self.preview_cache.remove(position);
            self.preview = cached.preview.clone();
            self.preview_cache.insert(0, cached);
            return;
        }

        let preview = fs::preview_for(&entry, self.show_hidden);
        self.preview = preview.clone();
        self.preview_cache.insert(0, CachedPreview::new(&entry, preview));
        self.preview_cache.truncate(PREVIEW_CACHE);
    }

    /// Index of the highlighted entry, when the listing is not empty.
    fn selected_index(&self) -> Option<usize> {
        (!self.entries.is_empty()).then(|| self.cursor.min(self.entries.len() - 1))
    }

    /// Keeps the cursor inside the listing and the scroll offset visible.
    fn settle(&mut self) {
        self.clamp_cursor();
        self.scroll_to_cursor();
        self.refresh_preview();
    }

    fn clamp_cursor(&mut self) {
        if self.entries.is_empty() {
            self.cursor = 0;
        } else if self.cursor >= self.entries.len() {
            self.cursor = self.entries.len() - 1;
        }
    }

    /// Adjusts the scroll offset so the cursor stays inside the visible window.
    fn scroll_to_cursor(&mut self) {
        let height = self.viewport_rows.max(1);
        if self.cursor < self.offset {
            self.offset = self.cursor;
        }
        if self.cursor >= self.offset + height {
            self.offset = self.cursor + 1 - height;
        }
        let max_offset = self.entries.len().saturating_sub(height);
        if self.offset > max_offset {
            self.offset = max_offset;
        }
    }

    fn move_by(&mut self, delta: isize) {
        if self.entries.is_empty() {
            return;
        }
        let last = self.entries.len() as isize - 1;
        let next = (self.cursor as isize + delta).clamp(0, last) as usize;
        if next == self.cursor {
            return;
        }
        self.cursor = next;
        self.scroll_to_cursor();
        self.refresh_preview();
    }

    fn goto(&mut self, index: usize) {
        if self.entries.is_empty() || self.cursor == index {
            return;
        }
        self.cursor = index;
        self.scroll_to_cursor();
        self.refresh_preview();
    }

    fn goto_last(&mut self) {
        if !self.entries.is_empty() {
            self.goto(self.entries.len() - 1);
        }
    }

    /// `h`: up one directory, keeping the cursor on the directory we left.
    fn go_parent(&mut self) {
        let Some(parent) = self.cwd.parent().map(Path::to_path_buf) else {
            self.status = Some("already at the filesystem root".into());
            return;
        };
        if let Some(name) = self.selected().map(|entry| entry.name.clone()) {
            self.history.insert(self.cwd.clone(), name);
        }
        let left = self.cwd.clone();
        self.cwd = parent;
        self.reload();
        if let Some(index) = self.entries.iter().position(|entry| entry.path == left) {
            self.cursor = index;
        }
        self.settle();
    }

    /// `l`: enter the highlighted directory.
    fn go_child(&mut self) {
        let Some(entry) = self.selected().cloned() else {
            self.status = Some("nothing to enter".into());
            return;
        };
        if !entry.is_dir() {
            self.status = Some(format!("not a directory: {}", entry.name));
            return;
        }
        self.history.insert(self.cwd.clone(), entry.name.clone());
        self.cwd = canonical(&entry.path);
        self.reload();
        if let Some(remembered) = self.history.get(&self.cwd).cloned()
            && let Some(index) = self
                .entries
                .iter()
                .position(|entry| entry.name == remembered)
        {
            self.cursor = index;
        }
        self.settle();
    }

    /// `.`: show or hide dotfiles, staying on the same entry when possible.
    fn toggle_hidden(&mut self) {
        let current = self.selected().map(|entry| entry.name.clone());
        self.show_hidden = !self.show_hidden;
        self.reload();
        if let Some(name) = current
            && let Some(index) = self.entries.iter().position(|entry| entry.name == name)
        {
            self.cursor = index;
        }
        self.settle();
        self.status = Some(
            if self.show_hidden {
                "hidden files: shown"
            } else {
                "hidden files: hidden"
            }
            .into(),
        );
    }
}

/// Refines one entry's guessed kind by looking at the file, once.
fn classify_entry(entries: &mut [Entry], index: usize) {
    let Some(entry) = entries.get_mut(index) else {
        return;
    };
    if entry.sniffed {
        return;
    }
    entry.kind = fs::classify(&entry.path);
    entry.sniffed = true;
}

/// Canonicalizes when possible, falling back to the path as given.
fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}/// Name of a quit key, or `None` for every other key.
fn quit_label(key: &KeyEvent) -> Option<&'static str> {
    match key.code {
        KeyCode::Esc => Some("Esc"),
        KeyCode::Char('q') if !key.modifiers.contains(KeyModifiers::CONTROL) => Some("q"),
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => Some("Ctrl-C"),
        _ => None,
    }
}

/// Candidate replacements for the path prompt.
///
/// The fragment after the last `/` is matched against the contents of the
/// directory before it; the result keeps the typed prefix so it can replace the
/// whole input. Directories come first and keep their trailing `/`.
fn completion_candidates(input: &str, cwd: &Path) -> Vec<String> {
    let (head, fragment) = match input.rfind('/') {
        Some(index) => input.split_at(index + 1),
        None => ("", input),
    };
    let directory = if head.is_empty() {
        cwd.to_path_buf()
    } else {
        let expanded = fs::expand_home(Path::new(head));
        if expanded.is_absolute() {
            expanded
        } else {
            cwd.join(expanded)
        }
    };

    let Ok(entries) = std::fs::read_dir(&directory) else {
        return Vec::new();
    };
    // Dotfiles only show up when the fragment itself starts with a dot.
    let include_hidden = fragment.starts_with('.');
    let mut matches: Vec<(bool, String)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with(fragment) {
            continue;
        }
        if !include_hidden && name.starts_with('.') {
            continue;
        }
        matches.push((entry.path().is_dir(), name));
    }
    matches.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    matches
        .into_iter()
        .map(|(is_dir, name)| {
            let mut candidate = format!("{head}{name}");
            if is_dir {
                candidate.push('/');
            }
            candidate
        })
        .collect()
}

/// Longest common prefix of a non-empty list.
fn longest_common_prefix(items: &[String]) -> String {
    let Some(first) = items.first() else {
        return String::new();
    };
    let mut prefix: Vec<char> = first.chars().collect();
    for item in &items[1..] {
        let shared = prefix
            .iter()
            .zip(item.chars())
            .take_while(|(left, right)| **left == *right)
            .count();
        prefix.truncate(shared);
        if prefix.is_empty() {
            break;
        }
    }
    prefix.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs as stdfs;

    fn scratch_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jk-app-{tag}-{}", std::process::id()));
        let _ = stdfs::remove_dir_all(&dir);
        stdfs::create_dir_all(dir.join("alpha")).unwrap();
        stdfs::create_dir_all(dir.join("beta")).unwrap();
        stdfs::write(dir.join("note.txt"), b"hello\n").unwrap();
        dir
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn cursor_moves_and_clamps() {
        let dir = scratch_dir("move");
        let mut app = App::new(&dir, &Config::default()).unwrap();
        assert_eq!(app.entries.len(), 3);
        app.on_key(key(KeyCode::Char('k')));
        assert_eq!(app.cursor, 0);
        for _ in 0..10 {
            app.on_key(key(KeyCode::Char('j')));
        }
        assert_eq!(app.cursor, app.entries.len() - 1);
        app.on_key(key(KeyCode::Char('g')));
        assert_eq!(app.cursor, 0);
        app.on_key(key(KeyCode::Char('G')));
        assert_eq!(app.cursor, app.entries.len() - 1);
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn entering_and_leaving_directories_restores_cursor() {
        let dir = scratch_dir("nav");
        let mut app = App::new(&dir, &Config::default()).unwrap();
        // "alpha" is the first directory in the sorted listing.
        assert_eq!(app.entries[0].name, "alpha");
        app.on_key(key(KeyCode::Char('l')));
        assert_eq!(app.cwd, canonical(&dir.join("alpha")));
        assert!(app.entries.is_empty());
        app.on_key(key(KeyCode::Char('h')));
        assert_eq!(app.cwd, canonical(&dir));
        assert_eq!(app.selected().map(|e| e.name.as_str()), Some("alpha"));
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn enter_on_text_file_requests_edit() {
        let dir = scratch_dir("edit");
        let mut app = App::new(&dir, &Config::default()).unwrap();
        let index = app
            .entries
            .iter()
            .position(|entry| entry.name == "note.txt")
            .unwrap();
        app.goto(index);
        match app.on_key(key(KeyCode::Enter)) {
            Some(Exit::Edit(path)) => assert!(path.ends_with("note.txt")),
            other => panic!("expected edit, got {other:?}"),
        }
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn enter_on_directory_hands_over_path() {
        let dir = scratch_dir("handover");
        let mut app = App::new(&dir, &Config::default()).unwrap();
        app.goto(0);
        match app.on_key(key(KeyCode::Enter)) {
            Some(Exit::Path(path)) => assert_eq!(path, canonical(&dir.join("alpha"))),
            other => panic!("expected path, got {other:?}"),
        }
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn quit_keys_cancel() {
        let dir = scratch_dir("quit");
        let mut app = App::new(&dir, &Config::default()).unwrap();
        // Every quit key needs a second, matching press.
        for code in [KeyCode::Char('q'), KeyCode::Esc] {
            assert_eq!(app.on_key(key(code)), None);
            assert!(
                app.status.as_deref().unwrap_or("").contains("again to quit"),
                "{:?}",
                app.status
            );
            assert_eq!(app.on_key(key(code)), Some(Exit::Cancel));
        }
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(app.on_key(ctrl_c), None);
        assert_eq!(app.on_key(ctrl_c), Some(Exit::Cancel));
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn quitting_needs_the_same_key_twice() {
        let dir = scratch_dir("quit-same-key");
        let mut app = App::new(&dir, &Config::default()).unwrap();

        assert_eq!(app.on_key(key(KeyCode::Char('q'))), None);
        // A different quit key does not confirm the first one; it arms itself.
        assert_eq!(app.on_key(key(KeyCode::Esc)), None);
        assert!(
            app.status.as_deref().unwrap_or("").contains("press Esc"),
            "{:?}",
            app.status
        );
        assert_eq!(app.on_key(key(KeyCode::Esc)), Some(Exit::Cancel));
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn another_key_disarms_the_quit_prompt() {
        let dir = scratch_dir("quit-disarm");
        let mut app = App::new(&dir, &Config::default()).unwrap();

        assert_eq!(app.on_key(key(KeyCode::Char('q'))), None);
        app.on_key(key(KeyCode::Char('j')));
        assert_eq!(app.on_key(key(KeyCode::Char('q'))), None, "the prompt was reset");
        assert_eq!(app.on_key(key(KeyCode::Char('q'))), Some(Exit::Cancel));
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn the_quit_prompt_expires() {
        let dir = scratch_dir("quit-expire");
        let mut app = App::new(&dir, &Config::default()).unwrap();
        app.quit_window = Duration::from_millis(10);

        assert_eq!(app.on_key(key(KeyCode::Char('q'))), None);
        std::thread::sleep(Duration::from_millis(30));
        assert!(app.expire_pending_quit(), "the prompt should be gone");
        assert_eq!(app.on_key(key(KeyCode::Char('q'))), None, "needs two fresh presses");
        assert_eq!(app.on_key(key(KeyCode::Char('q'))), Some(Exit::Cancel));
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn text_preview_follows_the_configuration() {
        let dir = scratch_dir("preview-cfg");
        // Sorted listing: alpha/, beta/, note.txt.
        let mut app = App::new(&dir, &Config::default()).unwrap();
        app.goto(2);
        assert!(
            matches!(app.preview, Preview::Text { .. }),
            "text preview is on by default"
        );

        let off = Config {
            text_preview: false,
            ..Config::default()
        };
        let mut app = App::new(&dir, &off).unwrap();
        app.goto(2);
        assert!(matches!(app.preview, Preview::None));

        // Classification is untouched, so Enter still opens the editor.
        match app.on_key(key(KeyCode::Enter)) {
            Some(Exit::Edit(path)) => assert!(path.ends_with("note.txt")),
            other => panic!("expected edit, got {other:?}"),
        }
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn column_widths_are_taken_from_the_configuration() {
        let dir = scratch_dir("columns-cfg");
        let config = Config {
            columns: [40, 20, 40],
            ..Config::default()
        };
        let app = App::new(&dir, &config).unwrap();
        assert_eq!(app.columns, [40, 20, 40]);
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn capital_o_bookmarks_the_current_directory_once() {
        let dir = scratch_dir("bookmark");
        let mut app = App::new(&dir, &Config::default()).unwrap();
        assert!(app.bookmarks.is_empty());
        assert!(!app.bookmarks_dirty);

        app.on_key(key(KeyCode::Char('O')));
        assert_eq!(app.bookmarks, vec![canonical(&dir)]);
        assert!(app.bookmarks_dirty, "the configuration has to be rewritten");

        app.on_key(key(KeyCode::Char('O')));
        assert_eq!(app.bookmarks.len(), 1, "no duplicate entries");
        assert!(
            app.status.as_deref().unwrap_or("").contains("already bookmarked"),
            "{:?}",
            app.status
        );
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn lowercase_o_opens_the_picker_and_enter_jumps_there() {
        let dir = scratch_dir("picker");
        let target = canonical(&dir.join("alpha"));
        let config = Config {
            bookmarks: vec![target.clone(), PathBuf::from("/nonexistent-place")],
            ..Config::default()
        };
        let mut app = App::new(&dir, &config).unwrap();

        app.on_key(key(KeyCode::Char('o')));
        assert!(app.picker.is_some(), "o should open the list");
        assert_eq!(
            app.picker.as_ref().unwrap().cursor,
            0,
            "the current directory is the first row"
        );
        app.on_key(key(KeyCode::Char('j')));
        app.on_key(key(KeyCode::Enter));
        assert!(app.picker.is_none(), "Enter closes the list");
        assert_eq!(app.cwd, target);
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn the_first_row_is_the_current_directory() {
        let dir = scratch_dir("picker-current");
        let config = Config {
            bookmarks: vec![canonical(&dir.join("alpha"))],
            ..Config::default()
        };
        let mut app = App::new(&dir, &config).unwrap();

        app.on_key(key(KeyCode::Char('o')));
        app.on_key(key(KeyCode::Enter));
        assert_eq!(app.cwd, canonical(&dir), "Enter on row 0 does not move");
        assert!(
            app.status.as_deref().unwrap_or("").contains("already in"),
            "{:?}",
            app.status
        );
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn pressing_o_twice_leaves_jk_in_the_current_directory() {
        let dir = scratch_dir("picker-exit");
        let mut app = App::new(&dir, &Config::default()).unwrap();

        app.on_key(key(KeyCode::Char('o')));
        assert!(app.picker.is_some());
        assert_eq!(
            app.on_key(key(KeyCode::Char('o'))),
            Some(Exit::Path(canonical(&dir))),
            "the second o hands the current directory to the shell"
        );
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn pressing_o_twice_works_even_with_bookmarks_selected() {
        let dir = scratch_dir("picker-exit-2");
        let config = Config {
            bookmarks: vec![canonical(&dir.join("alpha"))],
            ..Config::default()
        };
        let mut app = App::new(&dir, &config).unwrap();

        app.on_key(key(KeyCode::Char('o')));
        app.on_key(key(KeyCode::Char('j')));
        assert_eq!(
            app.on_key(key(KeyCode::Char('o'))),
            Some(Exit::Path(canonical(&dir))),
            "o means 'leave here', whatever is highlighted"
        );
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn the_current_row_cannot_be_deleted() {
        let dir = scratch_dir("picker-del-current");
        let config = Config {
            bookmarks: vec![PathBuf::from("/a")],
            ..Config::default()
        };
        let mut app = App::new(&dir, &config).unwrap();

        app.on_key(key(KeyCode::Char('o')));
        app.on_key(key(KeyCode::Char('d')));
        assert!(!app.picker.as_ref().unwrap().confirm_delete);
        assert_eq!(app.bookmarks, vec![PathBuf::from("/a")]);
        assert!(!app.bookmarks_dirty);
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn picker_escape_closes_without_moving() {
        let dir = scratch_dir("picker-esc");
        let config = Config {
            bookmarks: vec![canonical(&dir.join("alpha"))],
            ..Config::default()
        };
        let mut app = App::new(&dir, &config).unwrap();
        app.on_key(key(KeyCode::Char('o')));
        app.on_key(key(KeyCode::Esc));
        assert!(app.picker.is_none());
        assert_eq!(app.cwd, canonical(&dir));
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stale_bookmark_is_reported_instead_of_jumping() {
        let dir = scratch_dir("picker-stale");
        let config = Config {
            bookmarks: vec![PathBuf::from("/definitely/not/here")],
            ..Config::default()
        };
        let mut app = App::new(&dir, &config).unwrap();
        app.on_key(key(KeyCode::Char('o')));
        app.on_key(key(KeyCode::Char('j')));
        app.on_key(key(KeyCode::Enter));
        assert_eq!(app.cwd, canonical(&dir));
        assert!(
            app.status.as_deref().unwrap_or("").contains("not a directory"),
            "{:?}",
            app.status
        );
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn the_picker_opens_with_only_the_current_directory() {
        let dir = scratch_dir("picker-empty");
        let mut app = App::new(&dir, &Config::default()).unwrap();
        app.on_key(key(KeyCode::Char('o')));
        assert!(app.picker.is_some(), "the current directory is always a row");
        assert_eq!(app.picker.as_ref().unwrap().cursor, 0);
        assert_eq!(
            app.on_key(key(KeyCode::Char('o'))),
            Some(Exit::Path(canonical(&dir)))
        );
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn an_opener_from_the_config_wins_over_the_editor() {
        let dir = scratch_dir("opener");
        let config = Config {
            openers: [("txt".to_string(), "/usr/bin/less".to_string())]
                .into_iter()
                .collect(),
            ..Config::default()
        };
        let mut app = App::new(&dir, &config).unwrap();
        app.goto(2); // note.txt

        match app.on_key(key(KeyCode::Enter)) {
            Some(Exit::Launch { path, program }) => {
                assert!(path.ends_with("note.txt"), "{path:?}");
                assert_eq!(program, "/usr/bin/less");
            }
            other => panic!("expected a launch, got {other:?}"),
        }
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn files_without_a_matching_opener_still_use_the_editor() {
        let dir = scratch_dir("opener-miss");
        let config = Config {
            openers: [("pdf".to_string(), "/usr/bin/zathura".to_string())]
                .into_iter()
                .collect(),
            ..Config::default()
        };
        let mut app = App::new(&dir, &config).unwrap();
        app.goto(2); // note.txt
        match app.on_key(key(KeyCode::Enter)) {
            Some(Exit::Edit(path)) => assert!(path.ends_with("note.txt")),
            other => panic!("expected an edit, got {other:?}"),
        }
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn bookmarks_are_deleted_with_d_then_shift_d() {
        let dir = scratch_dir("picker-del");
        let config = Config {
            bookmarks: vec![PathBuf::from("/a"), PathBuf::from("/b")],
            ..Config::default()
        };
        let mut app = App::new(&dir, &config).unwrap();

        app.on_key(key(KeyCode::Char('o')));
        app.on_key(key(KeyCode::Char('j')));
        app.on_key(key(KeyCode::Char('d')));
        assert!(app.picker.as_ref().unwrap().confirm_delete, "d asks for D");
        assert_eq!(app.bookmarks.len(), 2, "d alone must not delete anything");

        app.on_key(key(KeyCode::Char('D')));
        assert_eq!(app.bookmarks, vec![PathBuf::from("/b")]);
        assert!(app.bookmarks_dirty, "the configuration has to be rewritten");
        assert!(!app.picker.as_ref().unwrap().confirm_delete);
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn deleting_a_bookmark_can_be_cancelled() {
        let dir = scratch_dir("picker-del-cancel");
        let config = Config {
            bookmarks: vec![PathBuf::from("/a"), PathBuf::from("/b")],
            ..Config::default()
        };
        let mut app = App::new(&dir, &config).unwrap();

        app.on_key(key(KeyCode::Char('o')));
        app.on_key(key(KeyCode::Char('j')));
        app.on_key(key(KeyCode::Char('d')));
        app.on_key(key(KeyCode::Char('k'))); // anything else cancels the confirmation
        assert!(!app.picker.as_ref().unwrap().confirm_delete);
        assert_eq!(app.bookmarks.len(), 2);
        assert!(!app.bookmarks_dirty);
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn deleting_the_last_bookmark_keeps_the_list_open() {
        let dir = scratch_dir("picker-del-last");
        let config = Config {
            bookmarks: vec![PathBuf::from("/only")],
            ..Config::default()
        };
        let mut app = App::new(&dir, &config).unwrap();

        app.on_key(key(KeyCode::Char('o')));
        app.on_key(key(KeyCode::Char('j')));
        app.on_key(key(KeyCode::Char('d')));
        app.on_key(key(KeyCode::Char('D')));
        assert!(app.bookmarks.is_empty());
        assert!(app.picker.is_some(), "the current directory row is still there");
        assert_eq!(app.picker.as_ref().unwrap().cursor, 0);
        assert!(
            app.status.as_deref().unwrap_or("").contains("bookmark removed"),
            "{:?}",
            app.status
        );
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn dot_toggles_hidden_entries() {
        let dir = scratch_dir("hidden");
        stdfs::write(dir.join(".dotfile"), b"x").unwrap();
        let mut app = App::new(&dir, &Config::default()).unwrap();
        assert!(app.show_hidden, "dotfiles are listed by default");
        let visible = app.entries.len();

        app.on_key(key(KeyCode::Char('.')));
        assert!(!app.show_hidden);
        assert_eq!(app.entries.len(), visible - 1, "the dotfile disappears");

        app.on_key(key(KeyCode::Char('.')));
        assert!(app.show_hidden);
        assert_eq!(app.entries.len(), visible);
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn the_config_decides_whether_dotfiles_start_hidden() {
        let dir = scratch_dir("hidden-cfg");
        stdfs::write(dir.join(".dotfile"), b"x").unwrap();
        let config = Config {
            show_hidden: false,
            ..Config::default()
        };
        let mut app = App::new(&dir, &config).unwrap();
        assert!(!app.show_hidden);
        assert!(
            app.entries.iter().all(|entry| !entry.name.starts_with('.')),
            "no dotfiles in the listing"
        );

        app.on_key(key(KeyCode::Char('.')));
        assert!(app.show_hidden);
        assert!(app.entries.iter().any(|entry| entry.name == ".dotfile"));
        let _ = stdfs::remove_dir_all(&dir);
    }

    fn type_text(app: &mut App, text: &str) {
        for ch in text.chars() {
            app.on_key(key(KeyCode::Char(ch)));
        }
    }

    #[test]
    fn the_prompt_jumps_to_a_directory() {
        let dir = scratch_dir("prompt-dir");
        let mut app = App::new(&dir, &Config::default()).unwrap();

        app.on_key(key(KeyCode::Char(':')));
        assert!(app.prompt.is_some(), "colon opens the prompt");
        type_text(&mut app, "alpha");
        app.on_key(key(KeyCode::Enter));

        assert!(app.prompt.is_none());
        assert_eq!(app.cwd, canonical(&dir.join("alpha")));
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn the_prompt_jumps_to_the_directory_of_a_file() {
        let dir = scratch_dir("prompt-file");
        let mut app = App::new(&dir, &Config::default()).unwrap();
        // Start somewhere else so the jump is visible.
        app.goto(0);
        app.on_key(key(KeyCode::Char('l')));
        let inside = canonical(&dir.join("alpha"));
        assert_eq!(app.cwd, inside);

        app.on_key(key(KeyCode::Char(':')));
        // Relative paths resolve against the current directory.
        type_text(&mut app, "../note.txt");
        app.on_key(key(KeyCode::Enter));

        assert_eq!(app.cwd, canonical(&dir));
        assert_eq!(app.selected().map(|entry| entry.name.as_str()), Some("note.txt"));
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn a_bad_path_keeps_the_prompt_open() {
        let dir = scratch_dir("prompt-bad");
        let mut app = App::new(&dir, &Config::default()).unwrap();

        app.on_key(key(KeyCode::Char(':')));
        type_text(&mut app, "does-not-exist");
        app.on_key(key(KeyCode::Enter));

        let prompt = app.prompt.as_ref().expect("the prompt stays open");
        assert!(
            prompt.error.as_deref().unwrap_or("").contains("no such path"),
            "{:?}",
            prompt.error
        );
        assert_eq!(app.cwd, canonical(&dir));

        // Esc leaves the prompt without moving.
        app.on_key(key(KeyCode::Esc));
        assert!(app.prompt.is_none());
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn tab_completes_a_unique_directory_with_a_slash() {
        let dir = scratch_dir("prompt-tab");
        let mut app = App::new(&dir, &Config::default()).unwrap();

        app.on_key(key(KeyCode::Char(':')));
        type_text(&mut app, "al");
        app.on_key(key(KeyCode::Tab));
        assert_eq!(app.prompt.as_ref().unwrap().input, "alpha/");

        app.on_key(key(KeyCode::Enter));
        assert_eq!(app.cwd, canonical(&dir.join("alpha")));
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn tab_extends_the_shared_prefix_then_cycles() {
        let dir = scratch_dir("prompt-cycle");
        stdfs::create_dir_all(dir.join("alpine")).unwrap();
        let mut app = App::new(&dir, &Config::default()).unwrap();

        app.on_key(key(KeyCode::Char(':')));
        type_text(&mut app, "al");
        app.on_key(key(KeyCode::Tab));
        assert_eq!(
            app.prompt.as_ref().unwrap().input,
            "alp",
            "the shared prefix is applied first"
        );

        app.on_key(key(KeyCode::Tab));
        assert_eq!(app.prompt.as_ref().unwrap().input, "alpha/");
        app.on_key(key(KeyCode::Tab));
        assert_eq!(app.prompt.as_ref().unwrap().input, "alpine/");
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn tab_without_matches_explains_itself() {
        let dir = scratch_dir("prompt-nomatch");
        let mut app = App::new(&dir, &Config::default()).unwrap();

        app.on_key(key(KeyCode::Char(':')));
        type_text(&mut app, "zzz");
        app.on_key(key(KeyCode::Tab));
        assert_eq!(app.prompt.as_ref().unwrap().input, "zzz", "the text is kept");
        assert_eq!(
            app.prompt.as_ref().unwrap().hint.as_deref(),
            Some("no matches")
        );
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn editing_the_text_forgets_the_completion_state() {
        let dir = scratch_dir("prompt-reset");
        let mut app = App::new(&dir, &Config::default()).unwrap();
        app.on_key(key(KeyCode::Char(':')));
        type_text(&mut app, "al");
        app.on_key(key(KeyCode::Tab));
        assert_eq!(app.prompt.as_ref().unwrap().input, "alpha/");
        assert!(app.prompt.as_ref().unwrap().hint.is_some());

        app.on_key(key(KeyCode::Backspace));
        assert_eq!(app.prompt.as_ref().unwrap().input, "alpha");
        assert!(
            app.prompt.as_ref().unwrap().hint.is_none(),
            "typing resets the completion hints"
        );
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn slash_searches_while_typing() {
        let dir = scratch_dir("search");
        // Sorted listing: alpha/, beta/, note.txt.
        let mut app = App::new(&dir, &Config::default()).unwrap();
        app.on_key(key(KeyCode::Char('/')));
        assert!(app.search.is_some(), "/ opens the search line");

        type_text(&mut app, "bet");
        assert_eq!(app.cursor, 1, "beta is found without pressing Enter");
        assert!(app.search.is_some(), "the search line stays open");

        type_text(&mut app, "a");
        assert_eq!(app.cursor, 1, "the match is refined as more is typed");
        assert_eq!(app.search.as_ref().unwrap().input, "beta");
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn search_ignores_case() {
        let dir = scratch_dir("search-case");
        let mut app = App::new(&dir, &Config::default()).unwrap();
        app.goto(0);
        app.on_key(key(KeyCode::Char('/')));
        type_text(&mut app, "NOTE");
        assert_eq!(
            app.selected().map(|entry| entry.name.as_str()),
            Some("note.txt")
        );
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn search_always_starts_at_the_first_entry() {
        let dir = scratch_dir("search-first");
        // "a" is in alpha/ and beta/; the highlighted entry does not matter.
        let mut app = App::new(&dir, &Config::default()).unwrap();
        app.goto(2);
        app.on_key(key(KeyCode::Char('/')));
        type_text(&mut app, "a");
        assert_eq!(app.cursor, 0, "the first match wins");

        app.on_key(key(KeyCode::Esc));
        app.goto(1);
        app.on_key(key(KeyCode::Char('/')));
        type_text(&mut app, "a");
        assert_eq!(app.cursor, 0, "same answer from a different cursor");
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn escape_returns_to_where_the_search_started() {
        let dir = scratch_dir("search-esc");
        let mut app = App::new(&dir, &Config::default()).unwrap();
        app.goto(2); // note.txt
        app.on_key(key(KeyCode::Char('/')));
        type_text(&mut app, "alp");
        assert_eq!(app.cursor, 0);
        app.on_key(key(KeyCode::Esc));
        assert!(app.search.is_none());
        assert_eq!(app.cursor, 2, "the cursor goes back");
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn enter_keeps_the_match() {
        let dir = scratch_dir("search-enter");
        let mut app = App::new(&dir, &Config::default()).unwrap();
        app.goto(0);
        app.on_key(key(KeyCode::Char('/')));
        type_text(&mut app, "note");
        app.on_key(key(KeyCode::Enter));
        assert!(app.search.is_none());
        assert_eq!(
            app.selected().map(|entry| entry.name.as_str()),
            Some("note.txt")
        );
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn a_search_without_matches_says_so_and_stays_open() {
        let dir = scratch_dir("search-miss");
        let mut app = App::new(&dir, &Config::default()).unwrap();
        app.goto(1);
        app.on_key(key(KeyCode::Char('/')));
        type_text(&mut app, "zzz");
        let search = app.search.as_ref().expect("the prompt stays open");
        assert_eq!(search.error.as_deref(), Some("no match"));
        assert_eq!(app.cursor, 1, "the cursor does not move");

        // Fixing the text finds something again.
        for _ in 0..3 {
            app.on_key(key(KeyCode::Backspace));
        }
        type_text(&mut app, "alp");
        assert!(app.search.as_ref().unwrap().error.is_none());
        assert_eq!(app.cursor, 0);
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn emptying_the_search_returns_to_the_origin() {
        let dir = scratch_dir("search-empty");
        let mut app = App::new(&dir, &Config::default()).unwrap();
        app.goto(2);
        app.on_key(key(KeyCode::Char('/')));
        type_text(&mut app, "alp");
        assert_eq!(app.cursor, 0);
        for _ in 0..3 {
            app.on_key(key(KeyCode::Backspace));
        }
        assert_eq!(app.cursor, 2, "an empty search is where we started");
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn q_inside_the_search_is_typed_not_quit() {
        let dir = scratch_dir("search-q");
        let mut app = App::new(&dir, &Config::default()).unwrap();
        app.on_key(key(KeyCode::Char('/')));
        type_text(&mut app, "q");
        assert!(app.search.is_some(), "q does not start a quit");
        assert_eq!(app.search.as_ref().unwrap().input, "q");
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn f_is_only_bound_when_fuzzy_search_is_enabled() {
        let dir = scratch_dir("fuzzy-key");
        let mut app = App::new(&dir, &Config::default()).unwrap();
        assert_eq!(app.on_key(key(KeyCode::Char('f'))), None, "off by default");
        assert!(app.search.is_none());
        assert_eq!(app.cursor, 0, "nothing moves");

        let enabled = Config {
            fuzzy_search: true,
            ..Config::default()
        };
        let mut app = App::new(&dir, &enabled).unwrap();
        assert_eq!(app.on_key(key(KeyCode::Char('f'))), Some(Exit::Fzf));
        assert_eq!(
            app.on_key(key(KeyCode::Char('f'))),
            Some(Exit::Fzf),
            "every press asks for the finder again"
        );
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn a_choice_from_fzf_enters_a_directory_without_leaving() {
        let dir = scratch_dir("fuzzy-dir");
        let mut app = App::new(&dir, &Config::default()).unwrap();
        assert_eq!(app.pick_from_fzf("alpha"), None, "directories stay in jk");
        assert_eq!(app.cwd, canonical(&dir.join("alpha")));
        assert!(app.entries.is_empty());
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn a_choice_from_fzf_opens_a_text_file() {
        let dir = scratch_dir("fuzzy-text");
        let mut app = App::new(&dir, &Config::default()).unwrap();
        match app.pick_from_fzf("note.txt") {
            Some(Exit::Edit(path)) => assert!(path.ends_with("note.txt")),
            other => panic!("expected an edit, got {other:?}"),
        }
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn a_choice_from_fzf_hands_over_other_files() {
        let dir = scratch_dir("fuzzy-binary");
        stdfs::write(dir.join("blob.bin"), b"\x00\x01").unwrap();
        let mut app = App::new(&dir, &Config::default()).unwrap();
        match app.pick_from_fzf("blob.bin") {
            Some(Exit::Path(path)) => assert!(path.ends_with("blob.bin")),
            other => panic!("expected a path, got {other:?}"),
        }
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn a_choice_that_vanished_is_reported() {
        let dir = scratch_dir("fuzzy-gone");
        let mut app = App::new(&dir, &Config::default()).unwrap();
        assert_eq!(app.pick_from_fzf("gone.txt"), None);
        assert!(
            app.status.as_deref().unwrap_or("").contains("no longer here"),
            "{:?}",
            app.status
        );
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn a_nested_choice_jumps_straight_to_that_directory() {
        let dir = scratch_dir("fuzzy-nested-dir");
        stdfs::create_dir_all(dir.join("alpha").join("inner")).unwrap();
        let mut app = App::new(&dir, &Config::default()).unwrap();
        assert_eq!(app.pick_from_fzf("alpha/inner"), None);
        assert_eq!(app.cwd, canonical(&dir.join("alpha").join("inner")));
        assert!(app.entries.is_empty());
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn a_nested_file_choice_is_opened_like_enter() {
        let dir = scratch_dir("fuzzy-nested-file");
        stdfs::create_dir_all(dir.join("alpha")).unwrap();
        stdfs::write(dir.join("alpha").join("deep.txt"), b"hello\n").unwrap();
        let mut app = App::new(&dir, &Config::default()).unwrap();
        match app.pick_from_fzf("alpha/deep.txt") {
            Some(Exit::Edit(path)) => assert!(path.ends_with("deep.txt")),
            other => panic!("expected an edit, got {other:?}"),
        }
        // The browser stays in the same directory; only the file was opened.
        assert_eq!(app.cwd, canonical(&dir));
        let _ = stdfs::remove_dir_all(&dir);
    }
}
