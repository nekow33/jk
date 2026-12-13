//! `jk install` and `jk uninstall`: copying the binary around and
//! finding it again in `$PATH`.

use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use crate::shell::clean_shell_config;

/// Where `jk install` puts the binary when no directory is given.
const DEFAULT_INSTALL_DIR: &str = "/usr/local/bin";

/// Printed after install/uninstall: shells cache the path they resolved once.
const HASH_HINT: &str = "note: if `jk` still points at an old path in this shell, run: hash -r";

/// Copies the running binary into `directory`, replacing any previous copy.
///
/// `$PATH` and the shell profile are never modified: when the directory is not
/// on `PATH` the user is asked and then told which line to add themselves.
pub(crate) fn install(directory: Option<PathBuf>) -> io::Result<ExitCode> {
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
pub(crate) fn uninstall() -> io::Result<ExitCode> {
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

/// First `name` found in `$PATH`, executable or not.
pub(crate) fn find_in_path(name: &str) -> Option<PathBuf> {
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
            format!(
                "{err} - {} is not writable, try `sudo jk`",
                directory.display()
            ),
        );
    }
    err
}
