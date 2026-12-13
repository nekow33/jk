//! Handing the terminal over to an editor or an opener.

use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

/// Why a hand-over to another program did not happen.
enum HandOverFailure {
    /// The binary is not on `PATH`; the next candidate may still work.
    Missing,
    /// Something else went wrong; report it instead of trying more candidates.
    Broken(String),
}

/// How the browser hands its terminal to another program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HandOver {
    /// `exec`: the program replaces jk, and jk is gone once it starts.
    Replace,
    /// Run the program as a child and take the terminal back afterwards
    /// (`return_after_edit = true`).
    Wait,
}

/// Runs `program` on jk's terminal.
///
/// In [`HandOver::Replace`] mode the jk process is replaced with `exec`, which is
/// what makes "jk exits as soon as the editor starts" correct: the pid stays the
/// same, the editor is the foreground process, and no jk process is left behind.
/// In [`HandOver::Wait`] mode the program runs as a child and this returns once
/// it exits; its standard streams are pointed at the terminal, so editors still
/// work when jk's stdout is a pipe (`cd "$(jk)"`).
///
/// Either way the program starts in the directory that holds `path`, so relative
/// paths mean what the browser was showing.
fn hand_over(
    program: &str,
    args: &[&str],
    path: &Path,
    mode: HandOver,
) -> Result<(), HandOverFailure> {
    #[cfg(unix)]
    if mode == HandOver::Replace {
        use std::os::unix::process::CommandExt;
        let mut command = Command::new(program);
        command.args(args).arg(path);
        in_file_directory(&mut command, path);
        let error = command.exec();
        return Err(failure(program, error));
    }

    let mut command = Command::new(program);
    command.args(args).arg(path);
    in_file_directory(&mut command, path);
    attach_terminal(&mut command);
    match command.status() {
        Ok(_) => Ok(()),
        Err(error) => Err(failure(program, error)),
    }
}

/// Runs the program in the directory that holds `path`.
///
/// jk never changes its own working directory (`App::cwd` is just state), so
/// without this the editor would start wherever the shell was when jk was
/// launched: `:e other-file`, `:cd`, `pwd` and anything an opener does with
/// relative paths would all resolve against the wrong place. `PWD` is set as
/// well, because programs that trust the variable (and the shells editors
/// spawn) would otherwise keep the stale value.
fn in_file_directory(command: &mut Command, path: &Path) {
    let Some(directory) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) else {
        return;
    };
    command.current_dir(directory).env("PWD", directory);
}

/// Turns a spawn error into the right kind of hand-over failure.
fn failure(program: &str, error: io::Error) -> HandOverFailure {
    if error.kind() == io::ErrorKind::NotFound {
        HandOverFailure::Missing
    } else {
        HandOverFailure::Broken(format!("cannot run {program}: {error}"))
    }
}

/// Points a child's standard streams at the controlling terminal.
///
/// The browser draws on `/dev/tty` and keeps stdout for the hand-over path, so an
/// editor started as a child must not inherit stdout: it could be a pipe.
fn attach_terminal(command: &mut Command) {
    let open = || {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty")
            .map(Stdio::from)
            .unwrap_or_else(|_| Stdio::inherit())
    };
    command.stdin(open()).stdout(open()).stderr(open());
}

/// Hands the terminal over to the editor.
///
/// A configured `editor` is used as a single program path and takes precedence
/// over the environment; otherwise `$VISUAL`, `$EDITOR` and common terminal
/// editors are tried in turn. In [`HandOver::Replace`] mode this only returns
/// when no editor could be started; in [`HandOver::Wait`] mode it returns once
/// the editor exits.
pub(crate) fn edit(path: &Path, configured: Option<&str>, mode: HandOver) -> Result<(), String> {
    if let Some(program) = configured {
        return match hand_over(program, &[], path, mode) {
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
        match hand_over(program, &args, path, mode) {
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
pub(crate) fn launch(program: &str, path: &Path, mode: HandOver) -> Result<(), String> {
    match hand_over(program, &[], path, mode) {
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
    use std::path::PathBuf;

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
        let err = edit(
            Path::new("/etc/hostname"),
            Some("/nonexistent/editor-xyz"),
            HandOver::Replace,
        )
        .unwrap_err();
        assert!(err.contains("configured editor not found"), "{err}");
    }

    #[test]
    fn waiting_for_the_editor_returns_instead_of_replacing_jk() {
        // /bin/true exits at once, so the call comes back instead of exec-ing.
        assert!(
            edit(
                Path::new("/etc/hostname"),
                Some("/bin/true"),
                HandOver::Wait
            )
            .is_ok()
        );

        let err = edit(
            Path::new("/etc/hostname"),
            Some("/nonexistent/editor-xyz"),
            HandOver::Wait,
        )
        .unwrap_err();
        assert!(err.contains("configured editor not found"), "{err}");
    }

    #[test]
    fn waiting_for_an_opener_returns_too() {
        assert!(launch("/bin/true", Path::new("/etc/hostname"), HandOver::Wait).is_ok());
    }

    #[test]
    fn a_missing_opener_is_reported() {
        let err = launch(
            "/nonexistent/opener-xyz",
            Path::new("/etc/hostname"),
            HandOver::Replace,
        )
        .unwrap_err();
        assert!(err.contains("opener not found"), "{err}");
    }

    fn scratch_path(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jk-program-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_editor_starts_in_the_directory_that_holds_the_file() {
        use std::os::unix::fs::PermissionsExt;

        let dir = scratch_path("cwd");
        let nested = dir.join("sub");
        std::fs::create_dir_all(&nested).unwrap();
        let file = nested.join("note.txt");
        std::fs::write(&file, b"x").unwrap();

        let marker = dir.join("editor-pwd");
        let editor = dir.join("editor.sh");
        std::fs::write(
            &editor,
            format!("#!/bin/sh\npwd -P > {}\nexit 0\n", marker.display()),
        )
        .unwrap();
        std::fs::set_permissions(&editor, std::fs::Permissions::from_mode(0o755)).unwrap();

        edit(&file, Some(editor.to_str().unwrap()), HandOver::Wait).unwrap();
        let seen = std::fs::read_to_string(&marker).unwrap();
        assert_eq!(
            std::fs::canonicalize(seen.trim()).unwrap(),
            std::fs::canonicalize(&nested).unwrap(),
            "the editor ran in {}",
            seen.trim()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
