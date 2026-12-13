//! The shell wrapper: printing it, installing it into a profile and
//! taking it out again, plus the cache sweep it relies on.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::app::Exit;
use crate::fs;
use crate::ops;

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
pub(crate) const SHELL_INIT: &str = r#"# Add this to ~/.bashrc or ~/.zshrc so plain `jk` changes the shell's directory:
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

/// Drops cwd files nobody collected, so the cache directory cannot grow forever.
///
/// The scan is skipped when a marker shows the last one is less than a day old:
/// there is nothing to gain from walking the cache on every single start.
pub(crate) fn prune_cwd_cache() {
    let Some(directory) = ops::cache_dir() else {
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
        if modified
            .elapsed()
            .is_ok_and(|age| age.as_secs() >= CWD_CACHE_MAX_AGE)
        {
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
pub(crate) fn shell_install() -> Result<(), String> {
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
pub(crate) fn ensure_shell_wrapper() -> bool {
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
    ops::cache_dir().map(|directory| directory.join(WRAPPER_MARKER))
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
pub(crate) fn hint_missing_wrapper(exit: &Exit) {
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
pub(crate) fn clean_shell_config() -> Result<(), String> {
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
    std::fs::copy(path, &backup).map_err(|err| format!("{}: {err}", fs::display_path(&backup)))?;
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
    let Some(inner) = rest
        .strip_prefix("$(")
        .and_then(|text| text.strip_suffix(')'))
    else {
        return false;
    };
    let inner = inner.trim();
    let inner = inner.strip_prefix("command ").unwrap_or(inner).trim();
    inner == "jk shell-init"
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn scratch_path(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jk-main-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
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
}
