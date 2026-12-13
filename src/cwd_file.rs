//! Handing the directory jk exits in back to the shell through a file.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::app::Exit;
use crate::config;
use crate::ops;

/// A fresh `cwd-<pid>-<nanos>` file inside the cache directory.
fn new_cwd_cache_file() -> Option<PathBuf> {
    let directory = ops::cache_dir()?;
    std::fs::create_dir_all(&directory).ok()?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some(directory.join(format!("cwd-{}-{stamp}", std::process::id())))
}

/// Writes the directory jk exits in, when the exit hands a directory over.
///
/// Nothing is written when the exit is a file or a plain quit. The target is
/// `--cwd-file`, else `JK_CWD_FILE`, else a fresh file under the cache
/// directory; the last two only while `write_cwd_file` is enabled.
pub(crate) fn write_cwd_file(exit: &Exit, explicit: Option<&Path>, config: &config::Config) {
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
}
