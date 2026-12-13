//! Command line parsing, the help text and the version.

use std::io;
use std::path::PathBuf;

pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");

pub(crate) const HELP: &str = "\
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
    ?                    Show this key list as an overlay while browsing
                         (j/k, PageUp/PageDown, g/G scroll; ? / Esc / q closes)
    v                    Select entries: j/k grow the selection, v again for
                         single-row mode (j/k move, v toggles the row), V returns
                         to range mode, d delete / c copy (press the same key
                         again to confirm), any other key leaves selection mode
    p                    Paste: pd puts back what was deleted, pc copies what was
                         copied; taken names get a .1, .2, ... suffix and deleted
                         entries only survive until jk exits
    Enter                Directory: print the path and exit
                         Text file or an [openers] match: replace jk with that
                         program (jk is gone as soon as it starts; with
                         return_after_edit = true jk waits and comes back)
                         Other file: print the path and exit
    q / Esc / Ctrl-C     Quit - press the same key twice within 3 seconds

CONFIG (optional, ~/.config/jk.toml, `jk config` creates it):

    editor = \"/usr/bin/nvim\"   # overrides $VISUAL / $EDITOR
    text_preview = true        # show text files in the right column
    show_hidden = true         # list dotfiles at startup
    write_cwd_file = true      # write the exit directory to a cwd file
    return_after_edit = false  # keep jk alive while the editor/opener runs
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

/// What the command line asked for.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Cli {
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

/// Parses the command line.
pub(crate) fn parse_args() -> io::Result<Cli> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    parse_args_from(&args)
}

pub(crate) fn parse_args_from(args: &[String]) -> io::Result<Cli> {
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
                "install" | "uninstall" | "config" | "shell-init" | "shell-install" | "shell-clean"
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

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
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
        assert_eq!(
            parse_args_from(&args(&["uninstall"])).unwrap(),
            Cli::Uninstall
        );
        assert_eq!(parse_args_from(&args(&["config"])).unwrap(), Cli::Config);
        assert_eq!(
            parse_args_from(&args(&["shell-init"])).unwrap(),
            Cli::ShellInit
        );
        assert_eq!(
            parse_args_from(&args(&["shell-clean"])).unwrap(),
            Cli::ShellClean
        );
        assert_eq!(
            parse_args_from(&args(&["--sh-clean"])).unwrap(),
            Cli::ShellClean
        );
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
}
