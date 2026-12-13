//! `jk` is a small ranger-like file browser: three columns, one cursor, and a
//! single line of output telling the shell which path was chosen.

mod app;
mod cli;
mod config;
mod cwd_file;
mod fs;
mod fzf;
mod help;
mod install;
mod ops;
mod program;
mod shell;
mod tui;
mod ui;

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use app::{App, Exit};
use cli::{Cli, HELP, VERSION, parse_args};
use cwd_file::write_cwd_file;
use install::{install, uninstall};
use program::{HandOver, edit, launch};
use shell::{
    SHELL_INIT, clean_shell_config, ensure_shell_wrapper, hint_missing_wrapper, prune_cwd_cache,
    shell_install,
};
use tui::{install_panic_hook, run_tui};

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
            if let Err(message) = edit(&path, config.editor.as_deref(), HandOver::Replace) {
                eprintln!("jk: {message}");
                writeln!(stdout, "{}", path.display())?;
            }
        }
        Exit::Launch { path, program } => {
            if let Err(message) = launch(&program, &path, HandOver::Replace) {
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
    if let Err(message) = edit(&path, editor.as_deref(), HandOver::Replace) {
        return Err(io::Error::other(message));
    }

    // Tell the user right away if the file they just wrote cannot be used.
    if let Some(note) = config::load().note {
        eprintln!("jk: {note}");
    }
    Ok(ExitCode::SUCCESS)
}
