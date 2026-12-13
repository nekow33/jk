//! `jk` is a small ranger-like file browser: three columns, one cursor, and a
//! single line of output telling the shell which path was chosen.

mod app;
mod config;
mod fs;
mod fzf;
mod ops;
mod ui;

use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crossterm::event::{self, Event, KeyEventKind};

use app::{App, Exit};

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Where `jk install` puts the binary when no directory is given.
const DEFAULT_INSTALL_DIR: &str = "/usr/local/bin";

/// Printed after install/uninstall: shells cache the path they resolved once.
const HASH_HINT: &str = "note: if `jk` still points at an old path in this shell, run: hash -r";

/// Markers around the wrapper block `jk --sh-clean` recognises.
const BLOCK_START: &str = "# >>> jk shell-init >>>";
const BLOCK_END: &str = "# <<< jk shell-init <<<";

/// Shell profiles scanned by `--sh-clean`; more shells can be added here.
const SHELL_PROFILES: &[&str] = &[".bashrc"];

/// How old a cwd file in the cache directory may get before it is pruned.
const CWD_CACHE_MAX_AGE: u64 = 24 * 60 * 60;

/// Marker telling the next start that the cache was swept recently.
const PRUNE_MARKER: &str = ".last-prune";

/// Marker recording that a shell profile already contains the wrapper.
const WRAPPER_MARKER: &str = ".shell-wrapper";

/// Shell wrapper printed by `jk shell-init`.
///
/// A child process cannot change its parent shell's directory, so the only way
/// plain `jk` can "enter" the selected folder is a shell function like this one.
/// It hands jk a per-run file through `JK_CWD_FILE` and cd's there afterwards.
const SHELL_INIT: &str = r#"# Add this to ~/.bashrc or ~/.zshrc so plain `jk` changes the shell's directory:
jk() {
    case "${1-}" in
        install|uninstall|config|shell-init|shell-install|shell-clean|--sh-clean|-h|--help|-V|--version)
            command jk "$@"
            return $?
            ;;
    esac
    local cache="${XDG_CACHE_HOME:-$HOME/.cache}/jk"
    command mkdir -p -- "$cache" || return 1
    local file="$cache/cwd.$$.$RANDOM$RANDOM"
    JK_CWD_FILE="$file" command jk "$@"
    local target
    if [ -s "$file" ]; then
        target=$(command cat -- "$file")
        command rm -f -- "$file"
        if [ -n "$target" ] && [ "$target" != "$PWD" ] && [ -d "$target" ]; then
            builtin cd -- "$target" || return 1
        fi
    fi
}
"#;

const HELP: &str = "\
jk - a minimal ranger-like file browser

USAGE:
    jk [OPTIONS] [PATH]
    jk install [DIR]
    jk uninstall
    jk config
    jk shell-init
    jk shell-install
    jk shell-clean

ARGS:
    <PATH>    Directory to browse (default: current directory).
              A file path never opens the browser: its absolute path is echoed
              to stdout instead, whatever the file type.

OPTIONS:
    --cwd-file PATH    Write the directory jk exits in to PATH (see shell-init)
    --sh-install       Add jk's shell wrapper to ~/.bashrc (done automatically
                       on the first run while write_cwd_file is true)
    --sh-clean         Remove jk's shell wrapper lines from ~/.bashrc
    -h, --help         Print this help
    -V, --version      Print the version

SUBCOMMANDS:
    install [DIR]   Copy this binary to DIR (default /usr/local/bin),
                    replacing any previous copy. If DIR is not on PATH you are
                    asked about it; nothing is ever written to shell files.
    uninstall       Remove the jk found in $PATH if it really is jk, and drop
                    jk's lines from ~/.bashrc.
    config          Open ~/.config/jk.toml, creating it with the defaults first.
    shell-init      Print a shell function that makes `jk` change the shell's
                    directory; add `eval \"$(jk shell-init)\"` to your shell rc.
                    Without it, use: cd \"$(jk)\"
    shell-install   Same as --sh-install.
    shell-clean     Same as --sh-clean.

KEYS:
    j / k                Move the cursor down / up
    h / l                Go to the parent / enter the highlighted directory
    g / G                Jump to the first / last entry
    PageDown / PageUp    Move by a page
    Ctrl-d / Ctrl-u      Move by half a page
    /                    Search the listing by substring while typing; the
                         cursor jumps to the first match, Enter keeps it, Esc
                         goes back and a miss is shown next to the input
    f                    Fuzzy-search this directory and everything below it
                         with fzf (needs fuzzy_search = true and fzf 0.34+); the
                         finder sits at the bottom, a picked directory is
                         entered in place, a picked file is opened, and a file no
                         editor can open just shows its directory
    .                    Toggle hidden files (this run only)
    :                    Type a path and jump there (Tab completes, Enter jumps)
    O                    Bookmark the current directory (written to the config)
    o                    Pick a bookmark and jump to it (o again: quit here)
    v                    Select entries: j/k grow the selection, v again for
                         single-row mode (j/k move, v toggles the row), V returns
                         to range mode, d delete / c copy (press the same key
                         again to confirm), any other key leaves selection mode
    p                    Paste: pd puts back what was deleted, pc copies what was
                         copied; taken names get a .1, .2, ... suffix and deleted
                         entries only survive until jk exits
    Enter                Directory: print the path and exit
                         Text file or an [openers] match: replace jk with that
                         program (jk is gone as soon as it starts)
                         Other file: print the path and exit
    q / Esc / Ctrl-C     Quit - press the same key twice within 3 seconds

CONFIG (optional, ~/.config/jk.toml, `jk config` creates it):

    editor = \"/usr/bin/nvim\"   # overrides $VISUAL / $EDITOR
    text_preview = true        # show text files in the right column
    show_hidden = true         # list dotfiles at startup
    write_cwd_file = true      # write the exit directory to a cwd file
    fuzzy_search = false       # let `f` run fzf over the current directory
    bookmarks = [\"/etc\", \"~/src\"]  # written by O

    [columns]                  # must add up to exactly 100
    left = 25
    middle = 25
    right = 50

    [fzf]                      # how much of the screen the finder may cover
    height = 40                # in percent (1-100)

    [openers]                  # extension -> program used by Enter
    pdf = \"/usr/bin/zathura\"
    png = \"/usr/bin/feh\"

On exit a selected directory or non-text file is written to stdout as a single line;
opened files hand the process over to the editor or opener instead.
";

fn main() -> ExitCode {
    install_panic_hook();
    match run() {
        Ok(code) => code,
        Err(err) => {
            eprintln!("jk: {err}");
            ExitCode::FAILURE
        }
    }
}

/// What the command line asked for.
#[derive(Debug, PartialEq, Eq)]
enum Cli {
    Browse {
        /// Directory (or file) given on the command line.
        start: PathBuf,
        /// Where the exit directory should be written, if anywhere.
        cwd_file: Option<PathBuf>,
    },
    Install {
        /// Target directory, if one was given.
        directory: Option<PathBuf>,
    },
    Uninstall,
    Config,
    ShellInit,
    ShellInstall,
    ShellClean,
    Help,
    Version,
}

fn run() -> io::Result<ExitCode> {
    match parse_args()? {
        Cli::Help => {
            print!("{HELP}");
            io::stdout().flush()?;
            Ok(ExitCode::SUCCESS)
        }
        Cli::Version => {
            println!("jk {VERSION}");
            Ok(ExitCode::SUCCESS)
        }
        Cli::Install { directory } => install(directory),
        Cli::Uninstall => uninstall(),
        Cli::Config => open_config(),
        Cli::ShellInit => {
            print!("{SHELL_INIT}");
            io::stdout().flush()?;
            Ok(ExitCode::SUCCESS)
        }
        Cli::ShellInstall => {
            shell_install().map_err(io::Error::other)?;
            Ok(ExitCode::SUCCESS)
        }
        Cli::ShellClean => {
            clean_shell_config().map_err(io::Error::other)?;
            Ok(ExitCode::SUCCESS)
        }
        Cli::Browse { start, cwd_file } => browse(start, cwd_file),
    }
}

/// Runs the browser (or the file echo mode) for the given start path.
fn browse(start: PathBuf, cwd_file: Option<PathBuf>) -> io::Result<ExitCode> {
    // A non-directory argument never opens the browser: its absolute path is
    // echoed instead (`jk README.md` prints the path of README.md).
    if start.exists() && !start.is_dir() {
        return echo_path(&start);
    }

    let config::Loaded { config, note } = config::load();
    let mut installed_now = false;
    if config.write_cwd_file {
        prune_cwd_cache();
        // First run after the feature was enabled: make sure the shell side is
        // in place, otherwise the cwd file would never be read back.
        installed_now = ensure_shell_wrapper();
    }

    let mut app = App::new(&start, &config)?;
    if let Some(note) = note {
        app.status = Some(note);
    }

    let exit = run_tui(&mut app)?;

    // The delete buffer dies with the session; this also runs before an editor
    // or opener replaces the process, so deleted entries never linger.
    app.shutdown();

    // Written before the path is printed so a wrapper sees it as soon as jk ends.
    write_cwd_file(&exit, cwd_file.as_deref(), &config);
    if installed_now && cwd_file.is_none() {
        hint_missing_wrapper(&exit);
    }

    let mut stdout = io::stdout();
    match exit {
        Exit::Cancel => {}
        // The event loop runs fzf itself and keeps browsing, so this never
        // reaches the hand-over below.
        Exit::Fzf => {}
        Exit::Path(path) => writeln!(stdout, "{}", path.display())?,
        Exit::Edit(path) => {
            // A successful hand-over replaces this process, so the path below is
            // only printed when the editor could not be started at all.
            if let Err(message) = edit(&path, config.editor.as_deref()) {
                eprintln!("jk: {message}");
                writeln!(stdout, "{}", path.display())?;
            }
        }
        Exit::Launch { path, program } => {
            if let Err(message) = launch(&program, &path) {
                eprintln!("jk: {message}");
                writeln!(stdout, "{}", path.display())?;
            }
        }
    }
    stdout.flush()?;
    Ok(ExitCode::SUCCESS)
}

/// Echoes the absolute path of a file handed over on the command line, without
/// opening the browser and without touching the file's contents.
fn echo_path(path: &Path) -> io::Result<ExitCode> {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut stdout = io::stdout();
    writeln!(stdout, "{}", resolved.display())?;
    stdout.flush()?;
    Ok(ExitCode::SUCCESS)
}

/// Parses the command line.
fn parse_args() -> io::Result<Cli> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    parse_args_from(&args)
}

fn parse_args_from(args: &[String]) -> io::Result<Cli> {
    let mut positionals: Vec<&str> = Vec::new();
    let mut cwd_file: Option<PathBuf> = None;
    let mut shell_clean = false;
    let mut shell_install = false;

    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        match arg {
            "-h" | "--help" => return Ok(Cli::Help),
            "-V" | "--version" => return Ok(Cli::Version),
            "--sh-clean" => shell_clean = true,
            "--sh-install" => shell_install = true,
            "--cwd-file" => {
                let value = args.get(index + 1).ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "`--cwd-file` needs a path (try `jk --help`)",
                    )
                })?;
                cwd_file = Some(PathBuf::from(value));
                index += 1;
            }
            other if other.starts_with("--cwd-file=") => {
                let value = &other["--cwd-file=".len()..];
                if value.is_empty() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "`--cwd-file` needs a path (try `jk --help`)",
                    ));
                }
                cwd_file = Some(PathBuf::from(value));
            }
            other if other.starts_with('-') && other.len() > 1 => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unknown option `{other}` (try `jk --help`)"),
                ));
            }
            other => positionals.push(other),
        }
        index += 1;
    }

    if shell_clean {
        if args.len() > 1 || cwd_file.is_some() || !positionals.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "`--sh-clean` cannot be combined with other arguments",
            ));
        }
        return Ok(Cli::ShellClean);
    }

    if shell_install {
        if args.len() > 1 || cwd_file.is_some() || !positionals.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "`--sh-install` cannot be combined with other arguments",
            ));
        }
        return Ok(Cli::ShellInstall);
    }

    match positionals.as_slice() {
        [] => Ok(Cli::Browse {
            start: std::env::current_dir()?,
            cwd_file,
        }),
        ["install"] => no_cwd_file(cwd_file).map(|()| Cli::Install { directory: None }),
        ["install", directory] => no_cwd_file(cwd_file).map(|()| Cli::Install {
            directory: Some(PathBuf::from(directory)),
        }),
        ["uninstall"] => no_cwd_file(cwd_file).map(|()| Cli::Uninstall),
        ["config"] => no_cwd_file(cwd_file).map(|()| Cli::Config),
        ["shell-init"] => no_cwd_file(cwd_file).map(|()| Cli::ShellInit),
        ["shell-install"] => no_cwd_file(cwd_file).map(|()| Cli::ShellInstall),
        ["shell-clean"] => no_cwd_file(cwd_file).map(|()| Cli::ShellClean),
        [subcommand, ..]
            if matches!(
                *subcommand,
                "install"
                    | "uninstall"
                    | "config"
                    | "shell-init"
                    | "shell-install"
                    | "shell-clean"
            ) =>
        {
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("`{subcommand}` takes at most one argument"),
            ))
        }
        [path] => Ok(Cli::Browse {
            start: PathBuf::from(path),
            cwd_file,
        }),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected at most one PATH (try `jk --help`)",
        )),
    }
}

/// `--cwd-file` only makes sense when browsing.
fn no_cwd_file(cwd_file: Option<PathBuf>) -> io::Result<()> {
    if cwd_file.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "`--cwd-file` only applies when browsing",
        ));
    }
    Ok(())
}

/// Cache directory for cwd files: `$XDG_CACHE_HOME/jk` or `~/.cache/jk`.
fn cwd_cache_dir() -> Option<PathBuf> {
    ops::cache_dir()
}

/// A fresh `cwd-<pid>-<nanos>` file inside the cache directory.
fn new_cwd_cache_file() -> Option<PathBuf> {
    let directory = cwd_cache_dir()?;
    std::fs::create_dir_all(&directory).ok()?;
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_nanos();
    Some(directory.join(format!("cwd-{}-{stamp}", std::process::id())))
}

/// Drops cwd files nobody collected, so the cache directory cannot grow forever.
///
/// The scan is skipped when a marker shows the last one is less than a day old:
/// there is nothing to gain from walking the cache on every single start.
fn prune_cwd_cache() {
    let Some(directory) = cwd_cache_dir() else {
        return;
    };
    let marker = directory.join(PRUNE_MARKER);
    let recently_pruned = std::fs::metadata(&marker)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age.as_secs() < CWD_CACHE_MAX_AGE);
    if recently_pruned {
        return;
    }

    let Ok(entries) = std::fs::read_dir(&directory) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let is_cwd = name.starts_with("cwd-");
        // A crashed session can leave its trash behind; sweep that too.
        let is_trash = name.starts_with("trash-");
        if !is_cwd && !is_trash {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        if modified.elapsed().is_ok_and(|age| age.as_secs() >= CWD_CACHE_MAX_AGE) {
            if is_trash {
                let _ = ops::remove_tree(&entry.path());
            } else {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    // Remember the sweep, so the next start can skip it.
    let _ = std::fs::write(&marker, b"");
}

/// Writes the directory jk exits in, when the exit hands a directory over.
///
/// Nothing is written when the exit is a file or a plain quit. The target is
/// `--cwd-file`, else `JK_CWD_FILE`, else a fresh file under the cache
/// directory; the last two only while `write_cwd_file` is enabled.
fn write_cwd_file(exit: &Exit, explicit: Option<&Path>, config: &config::Config) {
    let Exit::Path(path) = exit else {
        return;
    };
    if !path.is_dir() {
        return;
    }

    let target = if let Some(given) = explicit {
        Some(given.to_path_buf())
    } else if config.write_cwd_file {
        std::env::var_os("JK_CWD_FILE")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(new_cwd_cache_file)
    } else {
        None
    };

    let Some(target) = target else {
        return;
    };
    if let Some(parent) = target.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = std::fs::create_dir_all(parent);
    }
    // Raw path bytes without a trailing newline, like yazi does.
    let _ = std::fs::write(&target, path.as_os_str().as_encoded_bytes());
}

/// The user's home directory, when it is set.
fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
}

/// What [`install_shell_block`] did.
enum BlockState {
    /// The block was appended; the profile was backed up when it existed.
    Written { backup: Option<PathBuf> },
    /// jk's lines were already there.
    AlreadyThere,
}

/// Adds jk's wrapper block to the known profile files, backing them up first.
fn shell_install() -> Result<(), String> {
    let Some(home) = home_dir() else {
        return Err("HOME is not set".to_string());
    };
    for name in SHELL_PROFILES {
        let path = home.join(name);
        match install_shell_block(&path)? {
            BlockState::Written { backup } => {
                println!("added jk's wrapper to {}", fs::display_path(&path));
                if let Some(backup) = backup {
                    println!("  backup: {}", fs::display_path(&backup));
                }
                println!("to use it in this shell right now: eval \"$(jk shell-init)\"");
                println!(
                    "or open a new shell, or run: source {}",
                    fs::display_path(&path)
                );
            }
            BlockState::AlreadyThere => {
                println!("{} already has jk's wrapper", fs::display_path(&path));
            }
        }
    }
    Ok(())
}

/// Installs the wrapper automatically, so a first run is enough to set it up.
///
/// Problems are reported but never stop the browser: a read-only home directory
/// should not make `jk` unusable. Returns true when this call installed it.
fn ensure_shell_wrapper() -> bool {
    let Some(home) = home_dir() else {
        return false;
    };
    let mut installed = false;
    for name in SHELL_PROFILES {
        let path = home.join(name);
        // A marker makes the common case free: the profile was checked on an
        // earlier start and has not changed since.
        if wrapper_marker_matches(&path) {
            continue;
        }
        let existing = std::fs::read_to_string(&path).unwrap_or_default();
        if strip_jk_lines(&existing).1 > 0 {
            remember_wrapper(&path);
            continue;
        }
        match install_shell_block(&path) {
            Ok(BlockState::Written { backup }) => {
                installed = true;
                remember_wrapper(&path);
                eprintln!(
                    "jk: installed the shell wrapper in {}{}",
                    fs::display_path(&path),
                    backup
                        .map(|backup| format!(" (backup: {})", fs::display_path(&backup)))
                        .unwrap_or_default(),
                );
                eprintln!("    enable it in this shell right now: eval \"$(jk shell-init)\"");
                eprintln!(
                    "    or open a new shell, or run: source {}",
                    fs::display_path(&path)
                );
            }
            Ok(BlockState::AlreadyThere) => remember_wrapper(&path),
            Err(message) => eprintln!("jk: could not install the shell wrapper: {message}"),
        }
    }
    installed
}

/// Marker file path inside the cache directory.
fn wrapper_marker_path() -> Option<PathBuf> {
    cwd_cache_dir().map(|directory| directory.join(WRAPPER_MARKER))
}

/// Whether the marker still describes `profile` as having the wrapper.
fn wrapper_marker_matches(profile: &Path) -> bool {
    let Some(marker) = wrapper_marker_path() else {
        return false;
    };
    let (Ok(recorded), Ok(meta)) = (std::fs::read_to_string(&marker), std::fs::metadata(profile))
    else {
        return false;
    };
    let Some(modified) = meta.modified().ok() else {
        return false;
    };
    let stamp = modified
        .duration_since(UNIX_EPOCH)
        .map(|age| age.as_nanos())
        .unwrap_or_default();
    recorded.trim() == format!("{} {stamp}", meta.len())
}

/// Records that `profile` now contains the wrapper; edits invalidate it.
fn remember_wrapper(profile: &Path) {
    let Some(marker) = wrapper_marker_path() else {
        return;
    };
    let Ok(meta) = std::fs::metadata(profile) else {
        return;
    };
    let stamp = meta
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map(|age| age.as_nanos())
        .unwrap_or_default();
    if let Some(parent) = marker.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&marker, format!("{} {stamp}", meta.len()));
}

/// Reminds the user when the wrapper was installed during this very run.
///
/// The first `jk` run in an already-open shell cannot change its directory: the
/// profile only takes effect for shells started afterwards. The `eval` line
/// fixes that without restarting anything, so say it once, right away.
fn hint_missing_wrapper(exit: &Exit) {
    let Exit::Path(path) = exit else {
        return;
    };
    if !path.is_dir() {
        return;
    }
    // An empty or missing JK_CWD_FILE means no wrapper is driving this run.
    if std::env::var_os("JK_CWD_FILE").is_some_and(|value| !value.is_empty()) {
        return;
    }
    eprintln!(
        "jk: the shell wrapper is installed but not loaded in this shell yet - \
         run `eval \"$(jk shell-init)\"` (or open a new shell) to cd on exit"
    );
}

/// Appends the marked wrapper block to one profile file.
fn install_shell_block(path: &Path) -> Result<BlockState, String> {
    let existing = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("{}: {err}", fs::display_path(path))),
    };
    if strip_jk_lines(&existing).1 > 0 {
        return Ok(BlockState::AlreadyThere);
    }

    let backup = if path.is_file() {
        let backup = backup_path(path);
        std::fs::copy(path, &backup)
            .map_err(|err| format!("{}: {err}", fs::display_path(&backup)))?;
        Some(backup)
    } else {
        None
    };

    let mut text = existing;
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(BLOCK_START);
    text.push('\n');
    text.push_str("eval \"$(jk shell-init)\"\n");
    text.push_str(BLOCK_END);
    text.push('\n');

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("{}: {err}", fs::display_path(parent)))?;
    }
    std::fs::write(path, text).map_err(|err| format!("{}: {err}", fs::display_path(path)))?;
    Ok(BlockState::Written { backup })
}

/// Removes jk's shell wrapper lines from the known profile files.
fn clean_shell_config() -> Result<(), String> {
    let Some(home) = home_dir() else {
        return Err("HOME is not set".to_string());
    };

    let mut touched = false;
    for name in SHELL_PROFILES {
        let path = home.join(name);
        if !path.is_file() {
            continue;
        }
        let removed = clean_profile(&path)?;
        if removed > 0 {
            touched = true;
        }
    }
    if !touched {
        println!("nothing to clean");
    } else {
        println!(
            "note: the wrapper is installed again on the next start while `write_cwd_file = true`; \
             set it to false to keep it removed"
        );
    }
    Ok(())
}

/// Strips jk lines from one profile, backing it up first. Returns the line count.
fn clean_profile(path: &Path) -> Result<usize, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|err| format!("{}: {err}", fs::display_path(path)))?;
    let (cleaned, removed) = strip_jk_lines(&text);
    if removed == 0 {
        return Ok(0);
    }

    let backup = backup_path(path);
    std::fs::copy(path, &backup)
        .map_err(|err| format!("{}: {err}", fs::display_path(&backup)))?;
    std::fs::write(path, cleaned).map_err(|err| format!("{}: {err}", fs::display_path(path)))?;
    println!(
        "removed {removed} jk line(s) from {} (backup: {})",
        fs::display_path(path),
        fs::display_path(&backup)
    );
    Ok(removed)
}

/// Where the pre-clean copy of a profile is written.
fn backup_path(path: &Path) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0);
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "profile".to_string());
    path.with_file_name(format!("{name}.jk-bak-{stamp}"))
}

/// Drops everything `jk shell-init` may have put into a profile.
///
/// Returns the new text and how many lines were removed.
fn strip_jk_lines(text: &str) -> (String, usize) {
    let mut kept = String::with_capacity(text.len());
    let mut removed = 0;
    let mut inside_block = false;

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed == BLOCK_START {
            inside_block = true;
            removed += 1;
            continue;
        }
        if trimmed == BLOCK_END {
            inside_block = false;
            removed += 1;
            continue;
        }
        if inside_block || is_shell_init_eval(trimmed) {
            removed += 1;
            continue;
        }
        kept.push_str(line);
        kept.push('\n');
    }
    (kept, removed)
}

/// Matches `eval "$(jk shell-init)"` and its common variations.
fn is_shell_init_eval(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("eval") else {
        return false;
    };
    if !rest.starts_with(|ch: char| ch.is_whitespace()) {
        return false;
    }
    let rest = rest.trim();
    let rest = rest.trim_matches(|ch| ch == '"' || ch == '\'');
    let Some(inner) = rest.strip_prefix("$(").and_then(|text| text.strip_suffix(')')) else {
        return false;
    };
    let inner = inner.trim();
    let inner = inner.strip_prefix("command ").unwrap_or(inner).trim();
    inner == "jk shell-init"
}

/// Copies the running binary into `directory`, replacing any previous copy.
///
/// `$PATH` and the shell profile are never modified: when the directory is not
/// on `PATH` the user is asked and then told which line to add themselves.
fn install(directory: Option<PathBuf>) -> io::Result<ExitCode> {
    let requested = directory.unwrap_or_else(|| PathBuf::from(DEFAULT_INSTALL_DIR));
    // Keep the path the user asked for. `/usr/sbin` is a symlink to `/usr/bin`
    // on merged-/usr systems, and canonicalizing it would make jk report a
    // directory the user never mentioned.
    let directory = std::path::absolute(&requested).unwrap_or(requested);
    std::fs::create_dir_all(&directory).map_err(|err| explain(&directory, err))?;
    let target = directory.join("jk");
    let source = std::env::current_exe()?;

    // Copy next to the target first, so a failure cannot leave a half-written binary.
    let temporary = directory.join(".jk-install.tmp");
    if let Err(err) = std::fs::copy(&source, &temporary) {
        let _ = std::fs::remove_file(&temporary);
        return Err(explain(&directory, err));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o755))
            .map_err(|err| explain(&directory, err))?;
    }
    let replacing = target.exists();
    if let Err(err) = std::fs::rename(&temporary, &target) {
        let _ = std::fs::remove_file(&temporary);
        return Err(explain(&directory, err));
    }
    println!(
        "{} {}",
        if replacing { "updated" } else { "installed" },
        target.display()
    );

    if !path_has(&directory) {
        println!("{} is not in $PATH.", directory.display());
        if io::stdin().is_terminal() && ask_yes_no("Add it to PATH for this session?") {
            println!("jk cannot change the shell it was started from; use the line below.");
        }
        println!("To run `jk` from anywhere, add this line to your shell profile:");
        println!("    export PATH=\"{}:$PATH\"", directory.display());
    }
    // The binary alone can never change the shell's directory, so say how to get
    // that working while the user is already in an install mindset.
    println!("note: to let `jk` change your shell's directory, run this once in your own shell:");
    println!("    eval \"$(jk shell-init)\"");
    println!("{HASH_HINT}");
    Ok(ExitCode::SUCCESS)
}

/// Removes the `jk` found in `$PATH`, then drops jk's shell wrapper lines.
fn uninstall() -> io::Result<ExitCode> {
    let Some(found) = find_in_path("jk") else {
        println!("jk is not installed: nothing named `jk` in $PATH");
        clean_shell_config().map_err(io::Error::other)?;
        return Ok(ExitCode::SUCCESS);
    };
    if !reports_as_jk(&found) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{} does not look like jk (`--version` did not print `jk ...`), leaving it alone",
                found.display()
            ),
        ));
    }
    match std::fs::remove_file(&found) {
        Ok(()) => {
            println!("removed {}", found.display());
            println!("{HASH_HINT}");
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            println!("{} is not installed", found.display());
        }
        Err(err) => return Err(explain(&found, err)),
    }

    // The shell wrapper is useless once the binary is gone; cleaning it is a
    // courtesy, so a failure here does not fail the uninstall.
    if let Err(message) = clean_shell_config() {
        eprintln!("jk: shell config not cleaned: {message}");
    }
    Ok(ExitCode::SUCCESS)
}

/// Opens the configuration file, creating it with the defaults when missing.
fn open_config() -> io::Result<ExitCode> {
    let Some(path) = config::path() else {
        return Err(io::Error::new(io::ErrorKind::NotFound, "HOME is not set"));
    };
    if !path.exists() {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, config::TEMPLATE)?;
        println!("created {} with the defaults", fs::display_path(&path));
    }

    let editor = config::load().config.editor;
    if let Err(message) = edit(&path, editor.as_deref()) {
        return Err(io::Error::other(message));
    }

    // Tell the user right away if the file they just wrote cannot be used.
    if let Some(note) = config::load().note {
        eprintln!("jk: {note}");
    }
    Ok(ExitCode::SUCCESS)
}

/// First `name` found in `$PATH`, executable or not.
fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|directory| directory.join(name))
        .find(|candidate| candidate.is_file())
}

/// Whether running `<candidate> --version` reports a jk build.
fn reports_as_jk(candidate: &Path) -> bool {
    Command::new(candidate)
        .arg("--version")
        .output()
        .map(|output| {
            output.status.success() && String::from_utf8_lossy(&output.stdout).starts_with("jk ")
        })
        .unwrap_or(false)
}

/// Whether `directory` is listed in the current `PATH`.
///
/// Both sides are reduced to their canonical form first, so `/usr/sbin` counts
/// as `/usr/bin` on a merged-/usr system and vice versa.
fn path_has(directory: &Path) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    let wanted = directory_key(directory);
    std::env::split_paths(&path).any(|entry| directory_key(&entry) == wanted)
}

/// Canonical form used to compare directories, tolerating missing ones.
fn directory_key(directory: &Path) -> PathBuf {
    std::fs::canonicalize(directory).unwrap_or_else(|_| directory.to_path_buf())
}

/// Asks a yes/no question on the terminal; anything but `y`/`yes` means no.
fn ask_yes_no(question: &str) -> bool {
    print!("{question} [y/N] ");
    let _ = io::stdout().flush();
    let mut answer = String::new();
    if io::stdin().read_line(&mut answer).is_err() {
        return false;
    }
    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// Turns a permission error into something actionable.
fn explain(directory: &Path, err: io::Error) -> io::Error {
    if err.kind() == io::ErrorKind::PermissionDenied {
        return io::Error::new(
            err.kind(),
            format!("{err} - {} is not writable, try `sudo jk`", directory.display()),
        );
    }
    err
}

/// Runs the interface until the user leaves it, restoring the terminal first.
///
/// The browser draws on the controlling terminal (`/dev/tty`), never on stdout:
/// stdout is reserved for the hand-over path, so `cd "$(jk)"` captures the path
/// and nothing else.
fn run_tui(app: &mut App) -> io::Result<Exit> {
    let screen = open_screen();
    crossterm::terminal::enable_raw_mode()?;
    let mut backend = ratatui::backend::CrosstermBackend::new(screen);
    crossterm::execute!(backend, crossterm::terminal::EnterAlternateScreen)?;
    let mut terminal = ratatui::Terminal::new(backend)?;
    let result = event_loop(&mut terminal, app);
    restore_terminal(&mut terminal);
    result
}

/// Writer for the interface: the terminal itself, or stdout as a last resort.
fn open_screen() -> Box<dyn Write> {
    match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
    {
        Ok(tty) => Box::new(tty),
        Err(_) => Box::new(io::stdout()),
    }
}

pub(crate) type Screen = ratatui::Terminal<ratatui::backend::CrosstermBackend<Box<dyn Write>>>;

/// Leaves raw mode and the alternate screen, and brings the cursor back:
/// drawing a frame hides it, and leaving the alternate screen does not undo that.
fn restore_terminal(terminal: &mut Screen) {
    let _ = crossterm::terminal::disable_raw_mode();
    let _ = crossterm::execute!(
        terminal.backend_mut(),
        crossterm::terminal::LeaveAlternateScreen,
        crossterm::cursor::Show
    );
}

/// Restores the terminal if the program panics, so a crash cannot leave the
/// shell in raw mode on a hidden screen.
fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = crossterm::terminal::disable_raw_mode();
        if let Ok(mut tty) = std::fs::OpenOptions::new().write(true).open("/dev/tty") {
            let _ = crossterm::execute!(
                tty,
                crossterm::terminal::LeaveAlternateScreen,
                crossterm::cursor::Show
            );
        }
        previous(info);
    }));
}

/// How long the loop waits for a key before checking the quit prompt.
const POLL_INTERVAL: Duration = Duration::from_millis(200);

/// Draws the browser; also picks up a terminal that changed size.
fn draw(terminal: &mut Screen, app: &mut App) -> io::Result<()> {
    terminal.draw(|frame| {
        let area = frame.area();
        ui::draw(frame.buffer_mut(), area, app);
    })?;
    Ok(())
}

fn event_loop(terminal: &mut Screen, app: &mut App) -> io::Result<Exit> {
    draw(terminal, app)?;
    loop {
        // Polling instead of blocking lets the "press q again" prompt expire on
        // its own even when no further key arrives.  Nothing is redrawn unless
        // something actually happened: an idle browser costs no CPU at all.
        if event::poll(POLL_INTERVAL)? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    match app.on_key(key) {
                        // fzf is drawn into the frame: the browser stays alive.
                        Some(Exit::Fzf) => {
                            if let Some(exit) = fuzzy_pick(terminal, app)? {
                                return Ok(exit);
                            }
                        }
                        Some(exit) => return Ok(exit),
                        None => {}
                    }
                    persist_bookmarks(app);
                    draw(terminal, app)?;
                }
                // Only a resize needs a repaint without a key press.
                Event::Resize(_, _) => draw(terminal, app)?,
                _ => {}
            }
        } else {
            let quit_expired = app.expire_pending_quit();
            let confirm_expired = app.expire_selection_confirm();
            if quit_expired || confirm_expired {
                draw(terminal, app)?;
            }
        }
    }
}

/// How many rows the finder may occupy: `percent` of the screen, but always a
/// usable window (its prompt, its info line and at least one row).
fn fzf_max_rows(screen_rows: u16, percent: u16) -> u16 {
    let rows = screen_rows.max(1);
    let share = ((u32::from(rows) * u32::from(percent)) / 100).clamp(1, u32::from(rows)) as u16;
    share.max(fzf::MIN_ROWS.min(rows))
}

/// Runs the embedded fuzzy finder over the current tree and applies the pick.
///
/// The finder is drawn into the browser's own frame by `fzf::run`, so the
/// columns above it stay visible and a shrinking window gives rows back to the
/// browser. Candidates are streamed in while the tree is walked. A chosen
/// directory is entered in place, a chosen file is opened like Enter would.
fn fuzzy_pick(terminal: &mut Screen, app: &mut App) -> io::Result<Option<Exit>> {
    if find_in_path("fzf").is_none() {
        app.status = Some("fzf not found: install fzf, or set fuzzy_search = false".to_string());
        return Ok(None);
    }

    let (_, screen_rows) = crossterm::terminal::size()?;
    let rows = fzf_max_rows(screen_rows, app.fzf_height);
    let cwd = app.cwd.clone();
    match fzf::run(terminal, app, &cwd, app.show_hidden, rows) {
        Ok(outcome) => {
            if outcome.candidates == 0 {
                app.status = Some("nothing here to search".to_string());
                return Ok(None);
            }
            let Some(selection) = outcome.selection else {
                return Ok(None);
            };
            let picked = selection.strip_suffix('/').unwrap_or(&selection).to_string();
            Ok(app.pick_from_fzf(&picked))
        }
        Err(err) => {
            app.status = Some(format!("fzf: {err}"));
            Ok(None)
        }
    }
}

/// Writes the bookmark list back to `~/.config/jk.toml` when it changed.
fn persist_bookmarks(app: &mut App) {
    if !app.bookmarks_dirty {
        return;
    }
    app.bookmarks_dirty = false;
    if let Err(message) = config::save_bookmarks(&app.bookmarks) {
        app.status = Some(format!("bookmarks not saved: {message}"));
    }
}

/// Why a hand-over to another program did not happen.
enum HandOverFailure {
    /// The binary is not on `PATH`; the next candidate may still work.
    Missing,
    /// Something else went wrong; report it instead of trying more candidates.
    Broken(String),
}

/// Replaces the jk process with `program`, keeping the terminal it inherited.
///
/// `exec` is what makes "jk exits as soon as the editor starts" correct: the
/// pid stays the same, so the shell's job control keeps working, the editor is
/// the foreground process, and no jk process is left waiting in the background.
/// Only returns when the program could not be started.
fn hand_over(program: &str, args: &[&str], path: &Path) -> Result<(), HandOverFailure> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let error = Command::new(program).args(args).arg(path).exec();
        Err(if error.kind() == io::ErrorKind::NotFound {
            HandOverFailure::Missing
        } else {
            HandOverFailure::Broken(format!("cannot run {program}: {error}"))
        })
    }
    #[cfg(not(unix))]
    {
        match Command::new(program).args(args).arg(path).status() {
            Ok(_) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Err(HandOverFailure::Missing),
            Err(error) => Err(HandOverFailure::Broken(format!("cannot run {program}: {error}"))),
        }
    }
}

/// Hands the terminal over to the editor, replacing the jk process.
///
/// A configured `editor` is used as a single program path and takes precedence
/// over the environment; otherwise `$VISUAL`, `$EDITOR` and common terminal
/// editors are tried in turn. Returns only when no editor could be started.
fn edit(path: &Path, configured: Option<&str>) -> Result<(), String> {
    if let Some(program) = configured {
        return match hand_over(program, &[], path) {
            Ok(()) => Ok(()),
            Err(HandOverFailure::Missing) => Err(format!(
                "configured editor not found: {program} (see ~/.config/jk.toml)"
            )),
            Err(HandOverFailure::Broken(message)) => Err(message),
        };
    }

    let mut tried = Vec::new();
    for candidate in editor_candidates() {
        let mut words = candidate.split_whitespace();
        let Some(program) = words.next() else {
            continue;
        };
        let args: Vec<&str> = words.collect();
        tried.push(candidate.clone());
        match hand_over(program, &args, path) {
            Ok(()) => return Ok(()),
            Err(HandOverFailure::Missing) => continue,
            Err(HandOverFailure::Broken(message)) => return Err(message),
        }
    }
    Err(format!(
        "no usable editor found (tried {}); set $VISUAL, $EDITOR or `editor` in ~/.config/jk.toml",
        tried.join(", ")
    ))
}

/// Hands the terminal over to the opener configured for a file extension.
fn launch(program: &str, path: &Path) -> Result<(), String> {
    match hand_over(program, &[], path) {
        Ok(()) => Ok(()),
        Err(HandOverFailure::Missing) => Err(format!(
            "opener not found: {program} (see `[openers]` in ~/.config/jk.toml)"
        )),
        Err(HandOverFailure::Broken(message)) => Err(message),
    }
}

/// Editors from the environment, then common terminal editors.
fn editor_candidates() -> Vec<String> {
    let mut candidates = Vec::new();
    for var in ["VISUAL", "EDITOR"] {
        if let Ok(value) = std::env::var(var) {
            let value = value.trim();
            if !value.is_empty() {
                candidates.push(value.to_string());
            }
        }
    }
    for fallback in ["nvim", "vim", "vi", "nano", "editor"] {
        if !candidates.iter().any(|known| known == fallback) {
            candidates.push(fallback.to_string());
        }
    }
    candidates
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    fn scratch_path(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jk-main-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn subcommands_and_paths_are_parsed() {
        assert_eq!(
            parse_args_from(&args(&["install"])).unwrap(),
            Cli::Install { directory: None }
        );
        assert_eq!(
            parse_args_from(&args(&["install", "/opt/jk"])).unwrap(),
            Cli::Install {
                directory: Some(PathBuf::from("/opt/jk"))
            }
        );
        assert_eq!(parse_args_from(&args(&["uninstall"])).unwrap(), Cli::Uninstall);
        assert_eq!(parse_args_from(&args(&["config"])).unwrap(), Cli::Config);
        assert_eq!(
            parse_args_from(&args(&["shell-init"])).unwrap(),
            Cli::ShellInit
        );
        assert_eq!(
            parse_args_from(&args(&["shell-clean"])).unwrap(),
            Cli::ShellClean
        );
        assert_eq!(parse_args_from(&args(&["--sh-clean"])).unwrap(), Cli::ShellClean);
        assert_eq!(
            parse_args_from(&args(&["/tmp"])).unwrap(),
            Cli::Browse {
                start: PathBuf::from("/tmp"),
                cwd_file: None
            }
        );
        assert_eq!(parse_args_from(&args(&["--help"])).unwrap(), Cli::Help);
        assert_eq!(parse_args_from(&args(&["-V"])).unwrap(), Cli::Version);
    }

    #[test]
    fn cwd_file_is_parsed_in_both_spellings() {
        let expected = Cli::Browse {
            start: PathBuf::from("/tmp"),
            cwd_file: Some(PathBuf::from("/tmp/cwd")),
        };
        assert_eq!(
            parse_args_from(&args(&["--cwd-file=/tmp/cwd", "/tmp"])).unwrap(),
            expected
        );
        assert_eq!(
            parse_args_from(&args(&["--cwd-file", "/tmp/cwd", "/tmp"])).unwrap(),
            expected
        );
        assert!(parse_args_from(&args(&["--cwd-file"])).is_err());
        assert!(parse_args_from(&args(&["--cwd-file="])).is_err());
        assert!(parse_args_from(&args(&["install", "--cwd-file=/tmp/cwd"])).is_err());
    }

    #[test]
    fn sh_clean_must_stand_alone() {
        assert!(parse_args_from(&args(&["--sh-clean", "/tmp"])).is_err());
        assert!(parse_args_from(&args(&["--sh-clean", "--cwd-file=/tmp/x"])).is_err());
    }

    #[test]
    fn sh_install_is_parsed_and_must_stand_alone() {
        assert_eq!(
            parse_args_from(&args(&["--sh-install"])).unwrap(),
            Cli::ShellInstall
        );
        assert_eq!(
            parse_args_from(&args(&["shell-install"])).unwrap(),
            Cli::ShellInstall
        );
        assert!(parse_args_from(&args(&["--sh-install", "/tmp"])).is_err());
    }

    #[test]
    fn installing_the_block_is_idempotent_and_backed_up() {
        let dir = scratch_path("sh-install");
        let profile = dir.join(".bashrc");
        // No trailing newline: installing must not glue the block onto it.
        std::fs::write(&profile, "export A=1").unwrap();

        match install_shell_block(&profile).unwrap() {
            BlockState::Written { backup } => {
                let backup = backup.expect("an existing profile is backed up");
                assert_eq!(std::fs::read_to_string(&backup).unwrap(), "export A=1");
            }
            BlockState::AlreadyThere => panic!("expected a fresh install"),
        }
        let text = std::fs::read_to_string(&profile).unwrap();
        assert!(text.starts_with("export A=1\n"), "{text}");
        assert!(text.contains(BLOCK_START), "{text}");
        assert!(text.contains("eval \"$(jk shell-init)\""), "{text}");
        assert!(text.contains(BLOCK_END), "{text}");

        // A second install changes nothing.
        assert!(matches!(
            install_shell_block(&profile).unwrap(),
            BlockState::AlreadyThere
        ));
        assert_eq!(std::fs::read_to_string(&profile).unwrap(), text);

        // And cleaning undoes it.
        let removed = clean_profile(&profile).unwrap();
        assert_eq!(removed, 3, "start marker, eval line and end marker");
        assert_eq!(std::fs::read_to_string(&profile).unwrap(), "export A=1\n");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn installing_creates_a_missing_profile() {
        let dir = scratch_path("sh-create");
        let profile = dir.join(".bashrc");
        assert!(matches!(
            install_shell_block(&profile).unwrap(),
            BlockState::Written { backup: None }
        ));
        assert!(
            std::fs::read_to_string(&profile)
                .unwrap()
                .contains(BLOCK_START)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_old_hidden_flags_are_gone() {
        assert!(parse_args_from(&args(&["-a"])).is_err());
        assert!(parse_args_from(&args(&["-A"])).is_err());
    }

    #[test]
    fn too_many_arguments_are_rejected() {
        assert!(parse_args_from(&args(&["/tmp", "/etc"])).is_err());
        assert!(parse_args_from(&args(&["config", "extra"])).is_err());
        assert!(parse_args_from(&args(&["uninstall", "extra"])).is_err());
    }

    #[test]
    fn shell_init_evals_are_recognised() {
        for line in [
            r#"eval "$(jk shell-init)""#,
            "eval '$(jk shell-init)'",
            r#"  eval "$(command jk shell-init)"  "#,
        ] {
            assert!(is_shell_init_eval(line.trim()), "{line}");
        }
        for line in [
            r#"eval "$(jk install)""#,
            r#"eval "$(jkx shell-init)""#,
            "echo hi",
            r#"# eval "$(jk shell-init)""#,
        ] {
            assert!(!is_shell_init_eval(line.trim()), "{line}");
        }
    }

    #[test]
    fn jk_lines_are_stripped_from_a_profile() {
        let text = concat!(
            "export A=1\n",
            "# >>> jk shell-init >>>\n",
            "jk() { :; }\n",
            "# <<< jk shell-init <<<\n",
            "eval \"$(jk shell-init)\"\n",
            "export B=2\n",
        );
        let (cleaned, removed) = strip_jk_lines(text);
        assert_eq!(removed, 4, "the block plus the bare eval line");
        assert_eq!(cleaned, "export A=1\nexport B=2\n");
    }

    #[test]
    fn a_clean_profile_is_left_alone() {
        let (cleaned, removed) = strip_jk_lines("export A=1\n");
        assert_eq!(removed, 0);
        assert_eq!(cleaned, "export A=1\n");
    }

    #[test]
    fn cleaning_a_profile_creates_a_backup() {
        let dir = scratch_path("clean");
        let profile = dir.join(".bashrc");
        std::fs::write(&profile, "export A=1\neval \"$(jk shell-init)\"\n").unwrap();

        let removed = clean_profile(&profile).unwrap();
        assert_eq!(removed, 1);
        assert_eq!(std::fs::read_to_string(&profile).unwrap(), "export A=1\n");

        let backups: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().contains("jk-bak-"))
            .collect();
        assert_eq!(backups.len(), 1, "exactly one backup");
        let backup = std::fs::read_to_string(backups[0].path()).unwrap();
        assert!(backup.contains("jk shell-init"), "{backup}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cwd_files_are_only_written_for_directories() {
        let dir = scratch_path("cwd-file");
        let target = dir.join("cwd.txt");
        let config = config::Config::default();

        // A quit writes nothing.
        write_cwd_file(&Exit::Cancel, Some(&target), &config);
        assert!(!target.exists());

        // A file hand-over writes nothing either.
        let file = dir.join("note.txt");
        std::fs::write(&file, b"x").unwrap();
        write_cwd_file(&Exit::Path(file.clone()), Some(&target), &config);
        assert!(!target.exists());

        // A directory hand-over writes the raw path, without a newline.
        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        write_cwd_file(&Exit::Path(sub.clone()), Some(&target), &config);
        assert_eq!(
            std::fs::read(&target).unwrap(),
            sub.as_os_str().as_encoded_bytes()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_config_switch_is_the_master_switch() {
        let dir = scratch_path("cwd-switch");
        let target = dir.join("cwd.txt");
        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();

        let disabled = config::Config {
            write_cwd_file: false,
            ..config::Config::default()
        };
        // Without an explicit path nothing is written...
        write_cwd_file(&Exit::Path(sub.clone()), None, &disabled);
        // ...but an explicit `--cwd-file` still wins.
        write_cwd_file(&Exit::Path(sub.clone()), Some(&target), &disabled);
        assert!(target.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn candidates_prefer_environment_then_fallbacks() {
        let candidates = editor_candidates();
        assert!(candidates.iter().any(|c| c == "vim" || c == "nvim"));
        // No duplicates, so the same editor is not tried twice.
        let mut sorted = candidates.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), candidates.len());
    }

    #[test]
    fn missing_configured_editor_is_reported_without_a_fallback() {
        let err = edit(Path::new("/etc/hostname"), Some("/nonexistent/editor-xyz")).unwrap_err();
        assert!(err.contains("configured editor not found"), "{err}");
    }

    #[test]
    fn a_missing_opener_is_reported() {
        let err = launch("/nonexistent/opener-xyz", Path::new("/etc/hostname")).unwrap_err();
        assert!(err.contains("opener not found"), "{err}");
    }

    #[test]
    fn the_finder_may_take_forty_percent_of_the_screen() {
        assert_eq!(fzf_max_rows(30, 40), 12);
        assert_eq!(fzf_max_rows(25, 40), 10);
        assert_eq!(fzf_max_rows(24, 40), 9);
        assert_eq!(fzf_max_rows(30, 60), 18);
        assert_eq!(fzf_max_rows(30, 100), 30);
        // Always a usable window, never taller than the screen.
        assert_eq!(fzf_max_rows(10, 40), 4);
        assert_eq!(fzf_max_rows(4, 40), 3);
        assert_eq!(fzf_max_rows(2, 40), 2);
        assert_eq!(fzf_max_rows(30, 1), 3, "a 1% window is still three rows");
    }
}
