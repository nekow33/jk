//! File operations behind selection mode.
//!
//! Deleting does not throw anything away yet: the entries are moved into a
//! trash directory inside jk's cache, so that `pd` can put them back. The trash
//! is removed when jk exits, which is what makes a delete permanent.
//!
//! Copying only remembers where the sources are; `pc` copies them when the
//! paste actually happens, so the same selection can be pasted more than once.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// `$XDG_CACHE_HOME/jk`, or `~/.cache/jk`.
pub fn cache_dir() -> Option<PathBuf> {
    if let Some(directory) = std::env::var_os("XDG_CACHE_HOME").filter(|dir| !dir.is_empty()) {
        return Some(PathBuf::from(directory).join("jk"));
    }
    let home = std::env::var_os("HOME").filter(|home| !home.is_empty())?;
    Some(PathBuf::from(home).join(".cache").join("jk"))
}

/// Creates a fresh directory that holds what is deleted during this session.
pub fn new_trash_dir() -> io::Result<PathBuf> {
    let root = cache_dir().ok_or_else(|| io::Error::other("HOME is not set"))?;
    fs::create_dir_all(&root)?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|age| age.as_nanos())
        .unwrap_or_default();
    let directory = root.join(format!("trash-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&directory)?;
    Ok(directory)
}

/// Removes a file, or a whole directory tree, without following symlinks.
pub fn remove_tree(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

/// Copies `source` to `target`, recursively, keeping symlinks as symlinks.
///
/// Special files (FIFOs, sockets, device nodes) are skipped: reading one can
/// block forever, and they have no useful content to duplicate. A failed copy
/// takes the half-written target with it, so a retry starts from a free name
/// instead of finding a truncated tree under `name.1`.
pub fn copy_tree(source: &Path, target: &Path) -> io::Result<()> {
    let fresh = fs::symlink_metadata(target).is_err();
    copy_tree_at(source, target).inspect_err(|_| {
        if fresh {
            let _ = remove_tree(target);
        }
    })
}

/// [`copy_tree`] without the cleanup, so a recursive call cannot delete what
/// its caller already copied.
fn copy_tree_at(source: &Path, target: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(source)?;
    if meta.file_type().is_symlink() {
        let destination = fs::read_link(source)?;
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(destination, target)?;
            Ok(())
        }
        #[cfg(not(unix))]
        {
            let _ = destination;
            Err(io::Error::other("symlinks cannot be copied here"))
        }
    } else if meta.is_dir() {
        fs::create_dir_all(target)?;
        for item in fs::read_dir(source)? {
            let item = item?;
            let name = item.file_name();
            copy_tree_at(&item.path(), &target.join(name))?;
        }
        Ok(())
    } else if meta.is_file() {
        fs::copy(source, target)?;
        Ok(())
    } else {
        Ok(())
    }
}

/// Moves `paths` into `trash_root/batch-<batch>`, returning where they landed.
///
/// A rename keeps the delete instantaneous; across filesystems it falls back to
/// copying the entry and removing the original.
pub fn move_to_trash(
    paths: &[PathBuf],
    trash_root: &Path,
    batch: u32,
) -> (Vec<PathBuf>, Vec<String>) {
    let mut moved = Vec::new();
    let mut errors = Vec::new();
    let directory = trash_root.join(format!("batch-{batch}"));
    if let Err(err) = fs::create_dir_all(&directory) {
        errors.push(format!("cannot create the trash directory: {err}"));
        return (moved, errors);
    }
    for path in paths {
        let Some(name) = path.file_name().map(OsString::from) else {
            errors.push(format!("{}: no file name", crate::fs::display_path(path)));
            continue;
        };
        let target = directory.join(&name);
        match fs::rename(path, &target) {
            Ok(()) => moved.push(target),
            Err(err) if crosses_filesystems(&err) => match copy_tree(path, &target) {
                Ok(()) => match remove_tree(path) {
                    Ok(()) => moved.push(target),
                    Err(err) => errors.push(format!("{}: {err}", crate::fs::display_path(path))),
                },
                Err(err) => errors.push(format!("{}: {err}", crate::fs::display_path(path))),
            },
            Err(err) => errors.push(format!("{}: {err}", crate::fs::display_path(path))),
        }
    }
    (moved, errors)
}

/// Copies `sources` into `target_dir`, naming around collisions.
pub fn copy_into(sources: &[PathBuf], target_dir: &Path) -> (usize, Vec<String>) {
    let mut copied = 0;
    let mut errors = Vec::new();
    for source in sources {
        let Some(name) = source.file_name().map(OsString::from) else {
            errors.push(format!("{}: no file name", crate::fs::display_path(source)));
            continue;
        };
        if source.is_dir() && is_inside(target_dir, source) {
            errors.push(format!(
                "cannot copy {} into itself",
                crate::fs::display_path(source)
            ));
            continue;
        }
        let target = free_name(target_dir, &name);
        match copy_tree(source, &target) {
            Ok(()) => copied += 1,
            Err(err) => errors.push(format!("{}: {err}", crate::fs::display_path(source))),
        }
    }
    (copied, errors)
}

/// Moves trashed entries back into `target_dir`, naming around collisions.
///
/// Returns how many entries came back, the sources that did not (so the caller
/// can keep them for another try) and the error messages.
pub fn restore_into(trashed: &[PathBuf], target_dir: &Path) -> (usize, Vec<PathBuf>, Vec<String>) {
    let mut restored = 0;
    let mut failed = Vec::new();
    let mut errors = Vec::new();
    for source in trashed {
        let Some(name) = source.file_name().map(OsString::from) else {
            errors.push(format!("{}: no file name", crate::fs::display_path(source)));
            failed.push(source.clone());
            continue;
        };
        let target = free_name(target_dir, &name);
        match fs::rename(source, &target) {
            Ok(()) => restored += 1,
            Err(err) if crosses_filesystems(&err) => match copy_tree(source, &target) {
                Ok(()) => {
                    // The entry is back; a trash copy that stays behind is
                    // dropped together with the trash directory on exit.
                    restored += 1;
                    if let Err(err) = remove_tree(source) {
                        errors.push(format!("{}: {err}", crate::fs::display_path(source)));
                    }
                }
                Err(err) => {
                    errors.push(format!("{}: {err}", crate::fs::display_path(source)));
                    failed.push(source.clone());
                }
            },
            Err(err) => {
                errors.push(format!("{}: {err}", crate::fs::display_path(source)));
                failed.push(source.clone());
            }
        }
    }
    (restored, failed, errors)
}

/// A path in `dir` that is still free: `name`, else `name.1`, `name.2`, ...
pub fn free_name(dir: &Path, name: &OsString) -> PathBuf {
    let candidate = dir.join(name);
    if !taken(&candidate) {
        return candidate;
    }
    let mut counter = 1u32;
    loop {
        let mut alternate = name.clone();
        alternate.push(format!(".{counter}"));
        let candidate = dir.join(&alternate);
        if !taken(&candidate) {
            return candidate;
        }
        counter = counter.saturating_add(1);
    }
}

/// Whether the name is already occupied; broken symlinks occupy one too.
fn taken(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Whether `child` is `parent` itself or somewhere below it.
fn is_inside(child: &Path, parent: &Path) -> bool {
    let child = fs::canonicalize(child).unwrap_or_else(|_| child.to_path_buf());
    let parent = fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
    child.starts_with(&parent)
}

/// `rename` refusing to cross filesystems (EXDEV on Linux) needs a copy.
fn crosses_filesystems(error: &io::Error) -> bool {
    error.raw_os_error() == Some(18)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs as stdfs;

    fn scratch_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jk-ops-{tag}-{}", std::process::id()));
        let _ = stdfs::remove_dir_all(&dir);
        stdfs::create_dir_all(&dir).expect("create scratch dir");
        dir
    }

    #[test]
    fn a_free_name_is_the_name_itself() {
        let dir = scratch_dir("free");
        assert_eq!(
            free_name(&dir, &OsString::from("foo.txt")),
            dir.join("foo.txt")
        );
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn names_grow_a_counter_after_the_extension() {
        let dir = scratch_dir("suffix");
        stdfs::write(dir.join("foo.txt"), b"one").unwrap();
        assert_eq!(
            free_name(&dir, &OsString::from("foo.txt")),
            dir.join("foo.txt.1")
        );

        stdfs::write(dir.join("foo.txt.1"), b"two").unwrap();
        assert_eq!(
            free_name(&dir, &OsString::from("foo.txt")),
            dir.join("foo.txt.2")
        );

        stdfs::create_dir_all(dir.join("dir")).unwrap();
        assert_eq!(free_name(&dir, &OsString::from("dir")), dir.join("dir.1"));
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn a_broken_symlink_still_occupies_its_name() {
        let dir = scratch_dir("broken-name");
        std::os::unix::fs::symlink(dir.join("missing"), dir.join("gone")).unwrap();
        assert_eq!(free_name(&dir, &OsString::from("gone")), dir.join("gone.1"));
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn copy_tree_copies_files_directories_and_links() {
        let dir = scratch_dir("copy-tree");
        let source = dir.join("source");
        stdfs::create_dir_all(source.join("nested")).unwrap();
        stdfs::write(source.join("a.txt"), b"alpha").unwrap();
        stdfs::write(source.join("nested").join("b.txt"), b"beta").unwrap();
        std::os::unix::fs::symlink(source.join("a.txt"), source.join("link")).unwrap();

        let target = dir.join("target");
        copy_tree(&source, &target).unwrap();
        assert_eq!(
            stdfs::read_to_string(target.join("a.txt")).unwrap(),
            "alpha"
        );
        assert_eq!(
            stdfs::read_to_string(target.join("nested").join("b.txt")).unwrap(),
            "beta"
        );
        assert!(
            stdfs::symlink_metadata(target.join("link"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            stdfs::read_link(target.join("link")).unwrap(),
            source.join("a.txt")
        );
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn copy_tree_never_follows_the_link_it_copies() {
        let dir = scratch_dir("copy-link");
        let real = dir.join("real");
        stdfs::create_dir_all(&real).unwrap();
        stdfs::write(real.join("inside.txt"), b"inside").unwrap();
        let link = dir.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let target = dir.join("target");
        copy_tree(&link, &target).unwrap();
        assert!(
            stdfs::symlink_metadata(&target)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(
            stdfs::symlink_metadata(&real).unwrap().is_dir(),
            "target untouched"
        );
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn deleted_entries_land_in_the_trash_and_come_back() {
        let dir = scratch_dir("trash");
        let trash = dir.join("trash");
        let file = dir.join("note.txt");
        stdfs::write(&file, b"hello").unwrap();
        let folder = dir.join("folder");
        stdfs::create_dir_all(folder.join("inner")).unwrap();
        stdfs::write(folder.join("inner").join("x.txt"), b"x").unwrap();

        let (moved, errors) = move_to_trash(&[file.clone(), folder.clone()], &trash, 0);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(moved.len(), 2);
        assert!(!file.exists(), "the original is gone");
        assert!(!folder.exists());
        assert!(trash.join("batch-0").join("note.txt").exists());

        let (restored, failed, errors) = restore_into(&moved, &dir);
        assert!(errors.is_empty(), "{errors:?}");
        assert!(failed.is_empty(), "{failed:?}");
        assert_eq!(restored, 2);
        assert_eq!(stdfs::read_to_string(&file).unwrap(), "hello");
        assert!(dir.join("folder").join("inner").join("x.txt").exists());
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn restoring_next_to_the_original_uses_a_suffix() {
        let dir = scratch_dir("trash-suffix");
        let trash = dir.join("trash");
        let file = dir.join("note.txt");
        stdfs::write(&file, b"old").unwrap();

        let (moved, _errors) = move_to_trash(std::slice::from_ref(&file), &trash, 0);
        stdfs::write(&file, b"new").unwrap();
        let (restored, failed, errors) = restore_into(&moved, &dir);
        assert!(errors.is_empty(), "{errors:?}");
        assert!(failed.is_empty(), "{failed:?}");
        assert_eq!(restored, 1);
        assert_eq!(stdfs::read_to_string(dir.join("note.txt")).unwrap(), "new");
        assert_eq!(
            stdfs::read_to_string(dir.join("note.txt.1")).unwrap(),
            "old"
        );
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn copying_into_the_same_directory_adds_a_suffix() {
        let dir = scratch_dir("copy-into");
        stdfs::write(dir.join("a.txt"), b"one").unwrap();

        let (copied, errors) = copy_into(&[dir.join("a.txt")], &dir);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(copied, 1);
        assert_eq!(stdfs::read_to_string(dir.join("a.txt.1")).unwrap(), "one");

        let (copied, _) = copy_into(&[dir.join("a.txt")], &dir);
        assert_eq!(copied, 1);
        assert!(dir.join("a.txt.2").exists());
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn a_directory_cannot_be_copied_into_itself() {
        let dir = scratch_dir("copy-self");
        let outer = dir.join("outer");
        stdfs::create_dir_all(outer.join("inner")).unwrap();
        stdfs::write(outer.join("a.txt"), b"one").unwrap();

        let (copied, errors) = copy_into(std::slice::from_ref(&outer), &outer.join("inner"));
        assert_eq!(copied, 0);
        assert!(errors[0].contains("into itself"), "{errors:?}");
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn removing_a_tree_keeps_the_link_target() {
        let dir = scratch_dir("remove-link");
        let real = dir.join("real");
        stdfs::create_dir_all(&real).unwrap();
        stdfs::write(real.join("inside.txt"), b"inside").unwrap();
        let link = dir.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        remove_tree(&link).unwrap();
        assert!(stdfs::symlink_metadata(&link).is_err());
        assert!(stdfs::symlink_metadata(&real).unwrap().is_dir());
        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_restore_hands_the_entry_back() {
        let dir = scratch_dir("restore-fail");
        let trash = dir.join("trash");
        let file = dir.join("note.txt");
        stdfs::write(&file, b"hello").unwrap();

        let (moved, errors) = move_to_trash(std::slice::from_ref(&file), &trash, 0);
        assert!(errors.is_empty(), "{errors:?}");

        // The directory it belongs in is gone, so putting it back cannot work.
        let missing = dir.join("missing");
        let (restored, failed, errors) = restore_into(&moved, &missing);
        assert_eq!(restored, 0);
        assert_eq!(failed, moved, "the entry is still waiting in the trash");
        assert!(!errors.is_empty());
        assert_eq!(stdfs::read_to_string(&moved[0]).unwrap(), "hello");

        let _ = stdfs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_copy_leaves_an_existing_target_alone() {
        let dir = scratch_dir("copy-fail");
        let file = dir.join("a.txt");
        stdfs::write(&file, b"alpha").unwrap();
        let target = dir.join("target");
        stdfs::create_dir_all(&target).unwrap();
        stdfs::write(target.join("kept.txt"), b"kept").unwrap();

        // Copying a file onto a directory fails; the directory must survive.
        assert!(copy_tree(&file, &target).is_err());
        assert_eq!(
            stdfs::read_to_string(target.join("kept.txt")).unwrap(),
            "kept"
        );
        let _ = stdfs::remove_dir_all(&dir);
    }
}
