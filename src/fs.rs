//! Filesystem model: directory listing, entry classification and previews.
//!
//! Everything in this module is UI-agnostic and directly unit-testable.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// How the UI should treat a single entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A directory (symlinks pointing to directories count as directories).
    Dir,
    /// A file that can be shown as text and opened in an editor.
    Text,
    /// Anything else: binaries, sockets, devices, broken links.
    Binary,
}

/// One item of a directory listing.
#[derive(Debug, Clone)]
pub struct Entry {
    /// File name without any directory component.
    pub name: String,
    /// Full path, as produced by joining the listed directory with the name.
    pub path: PathBuf,
    /// How the entry should be treated.
    pub kind: Kind,
    /// Whether the entry itself is a symlink.
    pub symlink: bool,
    /// Whether the symlink target is missing (always false for non-symlinks).
    pub broken: bool,
    /// Whether the file is executable by someone.
    pub executable: bool,
    /// Size in bytes (0 for directories).
    pub size: u64,
    /// Last modification time, when the platform provides it.
    pub modified: Option<SystemTime>,
}

impl Entry {
    /// True for directories, including symlinks to directories.
    pub fn is_dir(&self) -> bool {
        self.kind == Kind::Dir
    }

    /// Short human readable type label used in the status bar.
    pub fn kind_label(&self) -> &'static str {
        match self.kind {
            Kind::Dir => "dir",
            Kind::Text => "text",
            Kind::Binary => "bin",
        }
    }
}

/// Extensions that are always previewed as text without sniffing the content.
const TEXT_EXTENSIONS: &[&str] = &[
    "txt", "md", "markdown", "mdx", "rst", "org", "adoc", "asciidoc", "tex", "log", "csv", "tsv",
    "json", "jsonc", "json5", "toml", "yaml", "yml", "ini", "cfg", "conf", "config", "properties",
    "xml", "html", "htm", "css", "scss", "sass", "less", "svg", "js", "jsx", "mjs", "cjs", "ts",
    "tsx", "vue", "svelte", "astro", "c", "h", "cc", "cpp", "cxx", "hpp", "hh", "hxx", "rs", "go",
    "py", "pyi", "rb", "php", "java", "kt", "kts", "swift", "m", "mm", "cs", "fs", "fsx", "vb",
    "lua", "pl", "pm", "tcl", "r", "jl", "dart", "scala", "clj", "cljs", "cljc", "edn", "ex", "exs",
    "erl", "hrl", "hs", "lhs", "ml", "mli", "elm", "nim", "zig", "v", "sv", "svh", "vhd", "vhdl",
    "sh", "bash", "zsh", "fish", "ksh", "csh", "ps1", "psm1", "bat", "cmd", "vim", "el", "awk",
    "sed", "sql", "graphql", "gql", "proto", "thrift", "tf", "tfvars", "hcl", "nix", "containerfile",
    "make", "mk", "cmake", "ninja", "gradle", "sbt", "bzl", "am", "ac", "in", "diff", "patch",
    "lock", "sum", "desktop", "service", "socket", "timer", "rules", "list", "sources", "asc",
    "pem", "crt", "pub", "key",
];

/// File names (lowercase) that are always treated as text.
const TEXT_NAMES: &[&str] = &[
    "makefile",
    "gnumakefile",
    "dockerfile",
    "readme",
    "license",
    "licence",
    "copying",
    "changelog",
    "changes",
    "authors",
    "contributors",
    "notice",
    "todo",
    "install",
    "news",
    "version",
    "cargo.lock",
    "go.mod",
    "go.sum",
    "gemfile",
    "rakefile",
    "procfile",
    "justfile",
    "flake.lock",
    ".gitignore",
    ".gitattributes",
    ".gitmodules",
    ".editorconfig",
    ".bashrc",
    ".bash_profile",
    ".zshrc",
    ".profile",
    ".vimrc",
    ".inputrc",
    ".tmux.conf",
];

/// How many bytes are inspected when guessing whether a file is text.
const SNIFF_BYTES: usize = 8192;
/// Upper bound on bytes read for a text preview.
const MAX_PREVIEW_BYTES: usize = 256 * 1024;
/// Upper bound on entries listed in a directory preview.
pub const MAX_PREVIEW_ENTRIES: usize = 200;
/// Upper bound on lines shown in a text preview.
pub const MAX_PREVIEW_LINES: usize = 500;

/// Lists `dir`, applying the hidden-file filter and the display order.
///
/// Unreadable entries are skipped instead of failing the whole listing, so a
/// single permission problem cannot make a directory unbrowsable.
pub fn read_dir(dir: &Path, show_hidden: bool) -> io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for item in fs::read_dir(dir)? {
        let Ok(item) = item else { continue };
        let name = item.file_name().to_string_lossy().into_owned();
        if !show_hidden && name.starts_with('.') {
            continue;
        }
        entries.push(entry_for(name, item.path()));
    }
    sort_entries(&mut entries);
    Ok(entries)
}

/// Builds an [`Entry`] from a path, following symlinks to classify the target.
fn entry_for(name: String, path: PathBuf) -> Entry {
    let link_meta = fs::symlink_metadata(&path).ok();
    let symlink = link_meta
        .as_ref()
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false);

    match fs::metadata(&path) {
        Ok(meta) if meta.is_dir() => Entry {
            name,
            path,
            kind: Kind::Dir,
            symlink,
            broken: false,
            executable: false,
            size: 0,
            modified: meta.modified().ok(),
        },
        // Only regular files are sniffed for text: opening a FIFO, a socket or a
        // device node can block forever (`/run/dmeventd-client` is a pipe, and
        // reading it used to freeze the UI as soon as it was listed).
        Ok(meta) if meta.is_file() => Entry {
            name: name.clone(),
            path: path.clone(),
            kind: classify(&path),
            symlink,
            broken: false,
            executable: is_executable(&meta),
            size: meta.len(),
            modified: meta.modified().ok(),
        },
        Ok(meta) => Entry {
            name,
            path,
            kind: Kind::Binary,
            symlink,
            broken: false,
            executable: false,
            size: meta.len(),
            modified: meta.modified().ok(),
        },
        // Missing or unreadable target: a broken symlink, or a file we may not stat.
        Err(_) => Entry {
            name,
            path,
            kind: Kind::Binary,
            symlink,
            broken: symlink,
            executable: false,
            size: link_meta.as_ref().map(|meta| meta.len()).unwrap_or(0),
            modified: link_meta.as_ref().and_then(|meta| meta.modified().ok()),
        },
    }
}

#[cfg(unix)]
fn is_executable(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &fs::Metadata) -> bool {
    false
}

/// Sorts directories first, then case-insensitively by name.
pub fn sort_entries(entries: &mut [Entry]) {
    entries.sort_by(|a, b| {
        b.is_dir()
            .cmp(&a.is_dir())
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
}

/// Decides whether a file is shown as text: extension/name whitelist first,
/// content sniffing as a fallback.
///
/// Anything that is not a regular file is reported as binary without being
/// opened, because opening a FIFO or a device node can block indefinitely.
pub fn classify(path: &Path) -> Kind {
    match fs::metadata(path) {
        Ok(meta) if meta.is_file() => {}
        _ => return Kind::Binary,
    }
    if has_text_extension(path) || sniff_text(path) {
        Kind::Text
    } else {
        Kind::Binary
    }
}

/// True when the file name or extension is on the text whitelist.
pub fn has_text_extension(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let lower = name.to_lowercase();
    if TEXT_NAMES.contains(&lower.as_str()) {
        return true;
    }
    match path.extension().and_then(|ext| ext.to_str()) {
        Some(ext) => TEXT_EXTENSIONS.contains(&ext.to_lowercase().as_str()),
        None => false,
    }
}

/// Sniffs the first [`SNIFF_BYTES`] bytes: NUL-free, mostly valid UTF-8 means text.
pub fn sniff_text(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut buf = vec![0u8; SNIFF_BYTES];
    let Ok(read) = file.read(&mut buf) else {
        return false;
    };
    let bytes = &buf[..read];
    if bytes.is_empty() {
        // An empty file is perfectly previewable.
        return true;
    }
    if bytes.contains(&0) {
        return false;
    }
    match std::str::from_utf8(bytes) {
        Ok(_) => true,
        Err(err) => err.valid_up_to() + 4 >= bytes.len(),
    }
}

/// What the right-hand column shows.
#[derive(Debug, Clone, Default)]
pub enum Preview {
    /// Nothing to show.
    #[default]
    None,
    /// Contents of the directory under the cursor.
    Dir {
        /// Entries, capped at [`MAX_PREVIEW_ENTRIES`].
        entries: Vec<Entry>,
        /// Total number of entries in that directory.
        total: usize,
    },
    /// Beginning of the text file under the cursor.
    Text {
        /// Sanitized lines.
        lines: Vec<String>,
        /// Whether the file had more content than shown.
        truncated: bool,
    },
}

/// Builds the preview for an entry.
pub fn preview_for(entry: &Entry, show_hidden: bool) -> Preview {
    match entry.kind {
        Kind::Dir => match read_dir(&entry.path, show_hidden) {
            Ok(entries) => {
                let total = entries.len();
                let mut entries = entries;
                entries.truncate(MAX_PREVIEW_ENTRIES);
                Preview::Dir { entries, total }
            }
            Err(_) => Preview::None,
        },
        Kind::Text => match read_text_lines(&entry.path) {
            Ok((lines, truncated)) => Preview::Text { lines, truncated },
            Err(_) => Preview::None,
        },
        Kind::Binary => Preview::None,
    }
}

/// Reads the head of a text file, expanding tabs and replacing control chars.
///
/// The boolean is true when the file has more content than returned.
pub fn read_text_lines(path: &Path) -> io::Result<(Vec<String>, bool)> {
    let file = File::open(path)?;
    let mut raw = Vec::new();
    file.take(MAX_PREVIEW_BYTES as u64).read_to_end(&mut raw)?;

    let mut truncated = raw.len() >= MAX_PREVIEW_BYTES;
    let text = String::from_utf8_lossy(&raw);
    let mut lines = Vec::new();
    for line in text.lines() {
        if lines.len() >= MAX_PREVIEW_LINES {
            truncated = true;
            break;
        }
        lines.push(sanitize_line(line));
    }
    Ok((lines, truncated))
}

/// Expands tabs with 4-column stops and blanks out control characters.
pub fn sanitize_line(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut column = 0usize;
    for ch in line.chars() {
        match ch {
            '\t' => {
                let pad = 4 - (column % 4);
                for _ in 0..pad {
                    out.push(' ');
                    column += 1;
                }
            }
            ch if ch.is_control() => {
                out.push(' ');
                column += 1;
            }
            ch => {
                out.push(ch);
                column += unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
            }
        }
    }
    out
}

/// Formats a byte count compactly, e.g. `512B`, `1.5K`, `42M`.
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "K", "M", "G", "T"];
    if bytes < 1024 {
        return format!("{bytes}B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if value >= 10.0 || unit == 0 {
        format!("{value:.0}{}", UNITS[unit])
    } else {
        format!("{value:.1}{}", UNITS[unit])
    }
}

/// Renders an age as `now`, `5m`, `3h`, `12d`, `8mo` or `2y`.
pub fn age_label(modified: Option<SystemTime>) -> String {
    let Some(modified) = modified else {
        return String::new();
    };
    match SystemTime::now().duration_since(modified) {
        Ok(elapsed) => age_for_secs(elapsed.as_secs()),
        Err(_) => "now".into(),
    }
}

/// Pure helper behind [`age_label`].
pub fn age_for_secs(secs: u64) -> String {
    const MINUTE: u64 = 60;
    const HOUR: u64 = 60 * MINUTE;
    const DAY: u64 = 24 * HOUR;
    const MONTH: u64 = 30 * DAY;
    const YEAR: u64 = 365 * DAY;
    if secs < MINUTE {
        "now".into()
    } else if secs < HOUR {
        format!("{}m", secs / MINUTE)
    } else if secs < DAY {
        format!("{}h", secs / HOUR)
    } else if secs < MONTH {
        format!("{}d", secs / DAY)
    } else if secs < YEAR {
        format!("{}mo", secs / MONTH)
    } else {
        format!("{}y", secs / YEAR)
    }
}

/// Expands a leading `~` to `$HOME`, leaving other paths untouched.
pub fn expand_home(path: &Path) -> PathBuf {
    if let Ok(rest) = path.strip_prefix("~")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    path.to_path_buf()
}

/// Shortens `$HOME` to `~` for titles and status lines.
pub fn display_path(path: &Path) -> String {
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
        && let Ok(rest) = path.strip_prefix(&home)
    {
        if rest.as_os_str().is_empty() {
            return "~".to_string();
        }
        return format!("~/{}", rest.display());
    }
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs as stdfs;

    fn scratch_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jk-test-{tag}-{}", std::process::id()));
        let _ = stdfs::remove_dir_all(&dir);
        stdfs::create_dir_all(&dir).expect("create scratch dir");
        dir
    }

    fn entry(name: &str, kind: Kind) -> Entry {
        Entry {
            name: name.to_string(),
            path: PathBuf::from(name),
            kind,
            symlink: false,
            broken: false,
            executable: false,
            size: 0,
            modified: None,
        }
    }

    #[test]
    fn directories_sort_before_files_case_insensitively() {
        let mut entries = vec![
            entry("b.txt", Kind::Text),
            entry("Zebra", Kind::Dir),
            entry("apple", Kind::Dir),
            entry("A.txt", Kind::Text),
        ];
        sort_entries(&mut entries);
        let names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["apple", "Zebra", "A.txt", "b.txt"]);
    }

    #[test]
    fn human_size_is_compact() {
        assert_eq!(human_size(0), "0B");
        assert_eq!(human_size(1023), "1023B");
        assert_eq!(human_size(1024), "1.0K");
        assert_eq!(human_size(1024 * 10), "10K");
        assert_eq!(human_size(1024 * 1024 * 3 / 2), "1.5M");
    }

    #[test]
    fn ages_are_relative() {
        assert_eq!(age_for_secs(3), "now");
        assert_eq!(age_for_secs(5 * 60), "5m");
        assert_eq!(age_for_secs(3 * 3600), "3h");
        assert_eq!(age_for_secs(12 * 86_400), "12d");
        assert_eq!(age_for_secs(90 * 86_400), "3mo");
        assert_eq!(age_for_secs(800 * 86_400), "2y");
    }

    #[test]
    fn known_extensions_are_text_without_sniffing() {
        assert!(has_text_extension(Path::new("src/main.rs")));
        assert!(has_text_extension(Path::new("README")));
        assert!(has_text_extension(Path::new("Makefile")));
        assert!(has_text_extension(Path::new("Cargo.toml")));
        assert!(!has_text_extension(Path::new("photo.png")));
    }

    #[test]
    fn sniff_distinguishes_text_from_binary() {
        let dir = scratch_dir("sniff");
        let text = dir.join("plain");
        stdfs::write(&text, b"hello\nworld\n").unwrap();
        let binary = dir.join("blob");
        stdfs::write(&binary, [0u8, 1, 2, 3, 255]).unwrap();

        assert!(sniff_text(&text));
        assert!(!sniff_text(&binary));
        assert_eq!(classify(&text), Kind::Text);
        assert_eq!(classify(&binary), Kind::Binary);
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn sanitize_expands_tabs_and_hides_control_chars() {
        assert_eq!(sanitize_line("a\tb"), "a   b");
        assert_eq!(sanitize_line("\tx"), "    x");
        assert_eq!(sanitize_line("a\u{1}b"), "a b");
    }

    #[test]
    fn read_dir_filters_hidden_and_sorts() {
        let dir = scratch_dir("listing");
        stdfs::create_dir_all(dir.join("src")).unwrap();
        stdfs::write(dir.join("b.txt"), b"b").unwrap();
        stdfs::write(dir.join(".hidden"), b"h").unwrap();

        let visible = read_dir(&dir, false).unwrap();
        let names: Vec<_> = visible.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["src", "b.txt"]);
        assert!(visible[0].is_dir());

        let all = read_dir(&dir, true).unwrap();
        assert_eq!(all.len(), 3);
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn special_files_are_never_opened() {
        // A FIFO blocks forever on open, which used to freeze the whole UI as
        // soon as one appeared in a listing (e.g. /run/dmeventd-client).
        let dir = scratch_dir("fifo");
        let fifo = dir.join("pipe.fifo");
        let created = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        if !created {
            let _ = stdfs::remove_dir_all(&dir);
            return;
        }

        let entries = read_dir(&dir, false).unwrap();
        let entry = entries
            .iter()
            .find(|entry| entry.name == "pipe.fifo")
            .expect("the fifo should be listed");
        assert_eq!(entry.kind, Kind::Binary);
        assert_eq!(classify(&fifo), Kind::Binary);
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn expand_home_resolves_a_leading_tilde() {
        let home = std::env::var_os("HOME").expect("HOME should be set");
        assert_eq!(
            expand_home(Path::new("~/x")),
            PathBuf::from(&home).join("x")
        );
        assert_eq!(expand_home(Path::new("/abs")), PathBuf::from("/abs"));
        assert_eq!(expand_home(Path::new("rel")), PathBuf::from("rel"));
    }

    #[test]
    fn text_preview_truncates_at_the_line_limit() {
        let dir = scratch_dir("preview");
        let file = dir.join("long.txt");
        let content: String = (0..MAX_PREVIEW_LINES + 10)
            .map(|i| format!("line {i}\n"))
            .collect();
        stdfs::write(&file, content).unwrap();

        let (lines, truncated) = read_text_lines(&file).unwrap();
        assert_eq!(lines.len(), MAX_PREVIEW_LINES);
        assert!(truncated);
        assert_eq!(lines[0], "line 0");
        let _ = stdfs::remove_dir_all(&dir);
    }
}
