//! User configuration, read from `~/.config/jk.toml`.
//!
//! Every field is optional: a missing file, a partial file and even a broken
//! file all keep `jk` usable. Problems are reported as a note in the status bar
//! instead of aborting the program.
//!
//! ```toml
//! editor = "/usr/bin/nvim"   # 编辑器，缺省用 $VISUAL / $EDITOR
//! text_preview = true        # 右列是否预览文本文件
//! show_hidden = true         # 是否列出点文件（`.` 键只在运行期切换）
//! return_after_edit = false  # 编辑器/opener 退出后回到 jk（默认替换 jk）
//! fuzzy_search = false       # `f` 是否用 fzf 模糊搜索当前目录
//! bookmarks = ["/etc", "/root/Documents"]   # 由 O 键写入
//!
//! [columns]                  # 三列宽度，必须加起来正好 100
//! left = 25
//! middle = 25
//! right = 50
//!
//! [fzf]                      # `f` 的浮层最大高度（屏高百分比）
//! height = 40
//!
//! [openers]                  # 后缀名 → 回车时用来打开它的程序
//! pdf = "/usr/bin/zathura"
//! ```

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// Default column widths in percent (left, middle, right).
pub const DEFAULT_COLUMNS: [u16; 3] = [25, 25, 50];

/// Default maximum height of the `f` overlay, in percent of the screen.
pub const DEFAULT_FZF_HEIGHT: u16 = 40;

/// Content written by `jk config` when no configuration file exists yet.
pub const TEMPLATE: &str = r#"# jk configuration, read from ~/.config/jk.toml

# Editor used by Enter on a text file and by `jk config`.
# Leave this commented out to use $VISUAL, $EDITOR, then nvim/vim/vi/nano.
# editor = "/usr/bin/nvim"

# Preview text file contents in the right column.
text_preview = true

# List dotfiles on startup. `.` toggles this at runtime and never writes the file.
show_hidden = true

# Write the directory you leave in into a cwd file, so a shell wrapper can cd
# there (see `jk shell-init`). Turning this off disables the hand-off entirely;
# only an explicit `--cwd-file=PATH` on the command line still writes.
write_cwd_file = true

# Keep jk alive while the editor (or an `[openers]` program) runs: it becomes a
# child process, and when it exits jk comes back with the same directory and
# cursor, reloading what changed on disk. Off by default, where the editor
# replaces jk (exec) and jk is gone once it starts.
return_after_edit = false

# Let `f` search the current directory with fzf (needs fzf on PATH).
# `/` searches on its own, without fzf and whatever this is set to.
fuzzy_search = false

# Directories saved with `O` and reachable with `o`.
bookmarks = []

# Column widths in percent. They must add up to exactly 100, otherwise the
# defaults below are used and a warning is shown in the status bar.
[columns]
left = 25
middle = 25
right = 50

# How tall the `f` overlay may get, in percent of the screen (1-100). It is a
# maximum: with few entries the window is smaller, and it shrinks while the
# filter narrows the list.
[fzf]
height = 40

# Programs launched by Enter, keyed by file extension.
# [openers]
# pdf = "/usr/bin/zathura"
# png = "/usr/bin/feh"
"#;

/// Effective configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// Editor binary to use instead of `$VISUAL` / `$EDITOR`.
    pub editor: Option<String>,
    /// Whether text files are previewed in the right column.
    pub text_preview: bool,
    /// Whether dotfiles are listed when the program starts.
    pub show_hidden: bool,
    /// Whether the directory under the cursor is written to a cwd file on exit.
    pub write_cwd_file: bool,
    /// Whether the editor and openers run as children instead of replacing jk.
    pub return_after_edit: bool,
    /// Whether `f` may run fzf over the current directory.
    pub fuzzy_search: bool,
    /// Maximum height of the `f` overlay, in percent of the screen.
    pub fzf_height: u16,
    /// Column widths in percent; guaranteed to sum to 100.
    pub columns: [u16; 3],
    /// Directories remembered with `O` and reachable with `o`.
    pub bookmarks: Vec<PathBuf>,
    /// Programs used to open files, keyed by lowercase extension.
    pub openers: BTreeMap<String, String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            editor: None,
            text_preview: true,
            show_hidden: true,
            write_cwd_file: true,
            return_after_edit: false,
            fuzzy_search: false,
            fzf_height: DEFAULT_FZF_HEIGHT,
            columns: DEFAULT_COLUMNS,
            bookmarks: Vec::new(),
            openers: BTreeMap::new(),
        }
    }
}

/// The loaded configuration plus an optional explanation of what was ignored.
#[derive(Debug, Clone, Default)]
pub struct Loaded {
    /// Configuration to run with.
    pub config: Config,
    /// Human readable problem report, shown once in the status bar.
    pub note: Option<String>,
}

/// Location of the configuration file: `$HOME/.config/jk.toml`.
pub fn path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").filter(|home| !home.is_empty())?;
    Some(PathBuf::from(home).join(".config").join("jk.toml"))
}

/// Reads the configuration, falling back to the defaults on any problem.
pub fn load() -> Loaded {
    match path() {
        Some(path) => load_from(&path),
        None => Loaded::default(),
    }
}

/// Reads one specific file; a missing file simply means "defaults".
pub fn load_from(path: &Path) -> Loaded {
    match std::fs::read_to_string(path) {
        Ok(text) => parse(&text),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Loaded::default(),
        Err(err) => Loaded {
            config: Config::default(),
            note: Some(format!("{}: {err}", shorten(path))),
        },
    }
}

/// Parses configuration text, never failing.
pub fn parse(text: &str) -> Loaded {
    let raw: RawConfig = match toml::from_str(text) {
        Ok(raw) => raw,
        Err(err) => {
            return Loaded {
                config: Config::default(),
                note: Some(format!("{}: {}", short_path(), summary(&err.to_string()))),
            };
        }
    };

    let mut note = None;
    let columns = match validate_columns(
        raw.columns.left as u32,
        raw.columns.middle as u32,
        raw.columns.right as u32,
    ) {
        Ok(columns) => columns,
        Err(message) => {
            note = Some(format!("{}: {message}", short_path()));
            DEFAULT_COLUMNS
        }
    };

    let fzf_height = match validate_fzf_height(raw.fzf.height) {
        Ok(height) => height,
        Err(message) => {
            let message = format!("{}: {message}", short_path());
            note = Some(match note {
                Some(existing) => format!("{existing} · {message}"),
                None => message,
            });
            DEFAULT_FZF_HEIGHT
        }
    };

    let editor = raw.editor.and_then(|editor| {
        let editor = editor.trim().to_string();
        (!editor.is_empty()).then_some(editor)
    });

    let bookmarks = raw
        .bookmarks
        .into_iter()
        .map(|bookmark| bookmark.trim().to_string())
        .filter(|bookmark| !bookmark.is_empty())
        .map(PathBuf::from)
        .collect();

    // Extension keys are normalized so `.PDF`, `PDF` and `pdf` all work.
    let mut openers = BTreeMap::new();
    for (extension, program) in raw.openers {
        let extension = extension.trim().trim_start_matches('.').to_lowercase();
        let program = program.trim().to_string();
        if !extension.is_empty() && !program.is_empty() {
            openers.insert(extension, program);
        }
    }

    Loaded {
        config: Config {
            editor,
            text_preview: raw.text_preview,
            show_hidden: raw.show_hidden,
            write_cwd_file: raw.write_cwd_file,
            return_after_edit: raw.return_after_edit,
            fuzzy_search: raw.fuzzy_search,
            fzf_height,
            columns,
            bookmarks,
            openers,
        },
        note,
    }
}

/// Column widths have to add up to exactly 100; anything else falls back to the
/// defaults with a note, so a typo never produces a surprising layout.
fn validate_columns(left: u32, middle: u32, right: u32) -> Result<[u16; 3], String> {
    let total = left + middle + right;
    if total != 100 {
        return Err(format!(
            "columns must add up to 100 but add up to {total}, using {}/{}/{}",
            DEFAULT_COLUMNS[0], DEFAULT_COLUMNS[1], DEFAULT_COLUMNS[2]
        ));
    }
    Ok([left as u16, middle as u16, right as u16])
}

/// The `f` overlay height is a percentage of the screen, so 0 and anything over
/// 100 are nonsense; both fall back to the default with a note.
fn validate_fzf_height(height: u16) -> Result<u16, String> {
    if !(1..=100).contains(&height) {
        return Err(format!(
            "fzf height must be between 1 and 100 but is {height}, using {DEFAULT_FZF_HEIGHT}"
        ));
    }
    Ok(height)
}

/// Stores the bookmark list in the configuration file.
///
/// The rest of the file is preserved as-is (comments and formatting are not),
/// and a file that cannot be parsed is left untouched rather than clobbered.
pub fn save_bookmarks(bookmarks: &[PathBuf]) -> Result<(), String> {
    match path() {
        Some(path) => save_bookmarks_to(&path, bookmarks),
        None => Err("HOME is not set, cannot save bookmarks".to_string()),
    }
}

/// [`save_bookmarks`] with an explicit file path, for tests.
pub fn save_bookmarks_to(path: &Path, bookmarks: &[PathBuf]) -> Result<(), String> {
    let mut value: toml::Value = match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).map_err(|err| {
            format!(
                "{}: {} (not overwriting the file)",
                shorten(path),
                summary(&err.to_string())
            )
        })?,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            toml::Value::Table(toml::Table::new())
        }
        Err(err) => return Err(format!("{}: {err}", shorten(path))),
    };

    let Some(table) = value.as_table_mut() else {
        return Err(format!("{}: the file is not a table", shorten(path)));
    };
    table.insert(
        "bookmarks".to_string(),
        toml::Value::Array(
            bookmarks
                .iter()
                .map(|bookmark| toml::Value::String(bookmark.display().to_string()))
                .collect(),
        ),
    );

    let text = toml::to_string_pretty(&value)
        .map_err(|err| format!("cannot serialize bookmarks: {err}"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| format!("{}: {err}", shorten(parent)))?;
    }
    let temporary = path.with_extension("tmp");
    std::fs::write(&temporary, text).map_err(|err| format!("{}: {err}", shorten(&temporary)))?;
    std::fs::rename(&temporary, path).map_err(|err| format!("{}: {err}", shorten(path)))?;
    Ok(())
}

/// Squeezes a multi-line TOML diagnostic into something a status bar can show.
///
/// The rendered source excerpt and the `^^^` pointer lines are dropped; what is
/// left is the location and the actual complaint.
fn summary(message: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for line in message.lines() {
        let line = line.trim();
        if line.is_empty() || line.contains('|') {
            continue;
        }
        parts.push(line);
    }
    parts.join(" · ")
}

/// `$HOME/...` becomes `~/...` for messages.
fn shorten(path: &Path) -> String {
    crate::fs::display_path(path)
}

fn short_path() -> String {
    match path() {
        Some(path) => shorten(&path),
        None => "~/.config/jk.toml".to_string(),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct RawConfig {
    editor: Option<String>,
    text_preview: bool,
    show_hidden: bool,
    write_cwd_file: bool,
    return_after_edit: bool,
    fuzzy_search: bool,
    columns: RawColumns,
    fzf: RawFzf,
    bookmarks: Vec<String>,
    openers: BTreeMap<String, String>,
}

impl Default for RawConfig {
    fn default() -> Self {
        Self {
            editor: None,
            text_preview: true,
            show_hidden: true,
            write_cwd_file: true,
            return_after_edit: false,
            fuzzy_search: false,
            columns: RawColumns::default(),
            fzf: RawFzf::default(),
            bookmarks: Vec::new(),
            openers: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct RawFzf {
    height: u16,
}

impl Default for RawFzf {
    fn default() -> Self {
        Self {
            height: DEFAULT_FZF_HEIGHT,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct RawColumns {
    left: u16,
    middle: u16,
    right: u16,
}

impl Default for RawColumns {
    fn default() -> Self {
        Self {
            left: DEFAULT_COLUMNS[0],
            middle: DEFAULT_COLUMNS[1],
            right: DEFAULT_COLUMNS[2],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jk-cfg-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        dir
    }

    #[test]
    fn empty_config_is_the_default() {
        let loaded = parse("");
        assert_eq!(loaded.config, Config::default());
        assert!(loaded.note.is_none());
        assert!(loaded.config.text_preview);
        assert_eq!(loaded.config.columns, [25, 25, 50]);
        assert!(loaded.config.bookmarks.is_empty());
    }

    #[test]
    fn editor_is_read_verbatim() {
        let loaded = parse("editor = \"/opt/my editor/bin/nvim\"");
        assert_eq!(
            loaded.config.editor.as_deref(),
            Some("/opt/my editor/bin/nvim")
        );
        assert_eq!(loaded.config.columns, DEFAULT_COLUMNS);
    }

    #[test]
    fn blank_editor_falls_back_to_the_environment() {
        let loaded = parse("editor = \"   \"");
        assert_eq!(loaded.config.editor, None);
    }

    #[test]
    fn text_preview_can_be_disabled() {
        let loaded = parse("text_preview = false");
        assert!(!loaded.config.text_preview);
        assert!(loaded.note.is_none());
    }

    #[test]
    fn column_widths_are_accepted_when_they_add_up_to_100() {
        let loaded = parse("[columns]\nleft = 70\nmiddle = 15\nright = 15");
        assert_eq!(loaded.config.columns, [70, 15, 15]);
        assert!(loaded.note.is_none());

        let loaded = parse("[columns]\nleft = 0\nmiddle = 50\nright = 50");
        assert_eq!(loaded.config.columns, [0, 50, 50]);
        assert!(loaded.note.is_none());
    }

    #[test]
    fn too_small_a_sum_falls_back_to_defaults_with_a_note() {
        let loaded = parse("[columns]\nleft = 10\nmiddle = 10\nright = 10");
        assert_eq!(loaded.config.columns, DEFAULT_COLUMNS);
        let note = loaded.note.expect("expected a note");
        assert!(note.contains("add up to 100"), "{note}");
        assert!(note.contains("30"), "{note}");
    }

    #[test]
    fn too_large_a_sum_falls_back_to_defaults_with_a_note() {
        let loaded = parse("[columns]\nleft = 50\nmiddle = 50\nright = 50");
        assert_eq!(loaded.config.columns, DEFAULT_COLUMNS);
        let note = loaded.note.expect("expected a note");
        assert!(note.contains("150"), "{note}");
    }

    #[test]
    fn partial_columns_do_not_add_up_and_are_rejected() {
        let loaded = parse("[columns]\nleft = 50");
        assert_eq!(loaded.config.columns, DEFAULT_COLUMNS);
        assert!(loaded.note.is_some());
    }

    #[test]
    fn unknown_keys_are_reported() {
        let loaded = parse("text_preveiw = false");
        assert_eq!(loaded.config, Config::default());
        let note = loaded.note.expect("expected a note");
        assert!(note.contains("unknown field"), "{note}");
    }

    #[test]
    fn invalid_toml_falls_back_to_defaults() {
        let loaded = parse("editor = [");
        assert_eq!(loaded.config, Config::default());
        assert!(loaded.note.is_some());
    }

    #[test]
    fn wrong_types_fall_back_to_defaults() {
        let loaded = parse("text_preview = \"yes\"");
        assert_eq!(loaded.config, Config::default());
        assert!(loaded.note.is_some());
    }

    #[test]
    fn dotfiles_are_shown_unless_disabled() {
        assert!(parse("").config.show_hidden, "on by default");
        assert!(!parse("show_hidden = false").config.show_hidden);
    }

    #[test]
    fn the_cwd_file_is_written_unless_disabled() {
        assert!(parse("").config.write_cwd_file, "on by default");
        assert!(!parse("write_cwd_file = false").config.write_cwd_file);
    }

    #[test]
    fn returning_after_editing_is_off_unless_enabled() {
        assert!(!parse("").config.return_after_edit, "off by default");
        assert!(!parse("return_after_edit = false").config.return_after_edit);
        assert!(parse("return_after_edit = true").config.return_after_edit);
    }

    #[test]
    fn fuzzy_search_is_off_unless_enabled() {
        assert!(!parse("").config.fuzzy_search, "off by default");
        assert!(!parse("fuzzy_search = false").config.fuzzy_search);
        assert!(parse("fuzzy_search = true").config.fuzzy_search);
    }

    #[test]
    fn the_fzf_height_is_a_percentage_with_a_default() {
        assert_eq!(parse("").config.fzf_height, DEFAULT_FZF_HEIGHT);
        let loaded = parse("[fzf]\nheight = 60");
        assert_eq!(loaded.config.fzf_height, 60);
        assert!(loaded.note.is_none());
        assert_eq!(parse("[fzf]\nheight = 100").config.fzf_height, 100);
    }

    #[test]
    fn an_impossible_fzf_height_falls_back_with_a_note() {
        for text in ["[fzf]\nheight = 0", "[fzf]\nheight = 250"] {
            let loaded = parse(text);
            assert_eq!(loaded.config.fzf_height, DEFAULT_FZF_HEIGHT, "{text}");
            let note = loaded.note.expect("expected a note");
            assert!(note.contains("fzf height"), "{note}");
        }
    }

    #[test]
    fn unknown_fzf_keys_are_reported() {
        let loaded = parse("[fzf]\nhigth = 40");
        assert_eq!(loaded.config.fzf_height, DEFAULT_FZF_HEIGHT);
        assert!(loaded.note.is_some());
    }

    #[test]
    fn the_template_parses_as_the_default_configuration() {
        let loaded = parse(TEMPLATE);
        assert!(loaded.note.is_none(), "{:?}", loaded.note);
        assert_eq!(loaded.config, Config::default());
    }

    #[test]
    fn bookmarks_are_read() {
        let loaded = parse("bookmarks = [\"/etc\", \"~/Documents\", \"  \"]");
        assert_eq!(
            loaded.config.bookmarks,
            vec![PathBuf::from("/etc"), PathBuf::from("~/Documents")]
        );
        assert!(loaded.note.is_none());
    }

    #[test]
    fn bookmarks_are_written_next_to_the_existing_settings() {
        let dir = scratch_dir("save");
        let file = dir.join("jk.toml");
        std::fs::write(&file, "editor = \"/usr/bin/nvim\"\ntext_preview = false\n").unwrap();

        save_bookmarks_to(&file, &[PathBuf::from("/etc"), PathBuf::from("/root")]).unwrap();
        let reloaded = load_from(&file);
        assert_eq!(reloaded.config.editor.as_deref(), Some("/usr/bin/nvim"));
        assert!(!reloaded.config.text_preview);
        assert_eq!(
            reloaded.config.bookmarks,
            vec![PathBuf::from("/etc"), PathBuf::from("/root")]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_config_is_created_for_the_first_bookmark() {
        let dir = scratch_dir("create");
        let file = dir.join("nested").join("jk.toml");
        save_bookmarks_to(&file, &[PathBuf::from("/tmp")]).unwrap();
        assert_eq!(
            load_from(&file).config.bookmarks,
            vec![PathBuf::from("/tmp")]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_broken_config_is_not_overwritten() {
        let dir = scratch_dir("broken");
        let file = dir.join("jk.toml");
        let original = "editor = [\n";
        std::fs::write(&file, original).unwrap();

        let error = save_bookmarks_to(&file, &[PathBuf::from("/etc")]).unwrap_err();
        assert!(error.contains("not overwriting"), "{error}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn openers_are_keyed_by_normalized_extension() {
        let loaded = parse(
            "[openers]\npdf = \"/usr/bin/zathura\"\n\".PNG\" = \" /usr/bin/feh \"\nempty = \"  \"\n",
        );
        assert_eq!(
            loaded.config.openers.get("pdf").map(String::as_str),
            Some("/usr/bin/zathura")
        );
        assert_eq!(
            loaded.config.openers.get("png").map(String::as_str),
            Some("/usr/bin/feh"),
            "leading dot, uppercase and padding are normalized"
        );
        assert!(!loaded.config.openers.contains_key("empty"));
        assert!(loaded.note.is_none());
    }

    #[test]
    fn a_missing_file_means_defaults() {
        let loaded = load_from(Path::new("/nonexistent/jk.toml"));
        assert_eq!(loaded.config, Config::default());
        assert!(loaded.note.is_none());
    }

    #[test]
    fn config_path_lives_under_the_home_directory() {
        // The test environment always has HOME set.
        let path = path().expect("HOME should be set");
        assert!(path.ends_with(".config/jk.toml"), "{path:?}");
    }
}
