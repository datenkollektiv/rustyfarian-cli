//! Path resolution like Python's `Path.resolve()` (`posixpath.realpath(strict=False)`).
//!
//! `std::fs::canonicalize` fails on a path that does not exist; `resolve` does not. It follows
//! symlinks for the part that exists and appends the rest lexically, so error messages show the
//! same absolute paths as the Python client.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::io;
use std::path::{Component, Path, PathBuf};

/// Symlinks followed before the rest is taken lexically, so a loop terminates.
///
/// A global count like CPython 3.13+; 3.12 tracks loops instead, so only paths with more than
/// 40 hops or a symlink loop can print differently.
const MAX_SYMLINK_HOPS: u32 = 40;

/// Make `path` absolute (relative paths start at the current directory) and follow symlinks.
///
/// The only error is "cannot determine the current directory".
pub fn resolve(path: &Path) -> io::Result<PathBuf> {
    let cwd = if path.is_absolute() {
        PathBuf::new()
    } else {
        std::env::current_dir()?
    };
    Ok(resolve_in(&cwd, path))
}

fn resolve_in(cwd: &Path, path: &Path) -> PathBuf {
    let full = cwd.join(path);
    let mut pending: VecDeque<OsString> = VecDeque::new();
    let mut result = PathBuf::from("/");
    for c in full.components() {
        match c {
            Component::RootDir => result = PathBuf::from("/"),
            Component::Normal(n) => pending.push_back(n.to_owned()),
            Component::ParentDir => pending.push_back("..".into()),
            Component::CurDir | Component::Prefix(_) => {}
        }
    }
    let mut hops = 0;
    while let Some(name) = pending.pop_front() {
        if name == ".." {
            result.pop();
            continue;
        }
        let next = result.join(&name);
        // Non-strict like CPython: any lstat or readlink error means "not a symlink", not a failure.
        let target = if hops < MAX_SYMLINK_HOPS {
            std::fs::symlink_metadata(&next)
                .ok()
                .filter(|m| m.file_type().is_symlink())
                .and_then(|_| std::fs::read_link(&next).ok())
        } else {
            None
        };
        match target {
            Some(target) => {
                hops += 1;
                if target.is_absolute() {
                    result = PathBuf::from("/");
                }
                let mut front: Vec<OsString> = Vec::new();
                for c in target.components() {
                    match c {
                        Component::Normal(n) => front.push(n.to_owned()),
                        Component::ParentDir => front.push("..".into()),
                        _ => {}
                    }
                }
                for n in front.into_iter().rev() {
                    pending.push_front(n);
                }
            }
            None => result = next,
        }
    }
    result
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn canon(p: &Path) -> PathBuf {
        std::fs::canonicalize(p).unwrap()
    }

    #[test]
    fn follows_a_symlinked_directory() {
        let t = tempfile::tempdir().unwrap();
        let root = canon(t.path());
        std::fs::create_dir(root.join("real")).unwrap();
        symlink(root.join("real"), root.join("link")).unwrap();
        assert_eq!(resolve(&root.join("link/x")).unwrap(), root.join("real/x"));
    }

    #[test]
    fn dot_dot_after_a_symlink_is_physical() {
        let t = tempfile::tempdir().unwrap();
        let root = canon(t.path());
        std::fs::create_dir_all(root.join("a/real")).unwrap();
        symlink(root.join("a/real"), root.join("link")).unwrap();
        assert_eq!(resolve(&root.join("link/../x")).unwrap(), root.join("a/x"));
    }

    #[test]
    fn nonexistent_tail_is_appended_lexically() {
        let t = tempfile::tempdir().unwrap();
        let root = canon(t.path());
        assert_eq!(
            resolve(&root.join("no/such/../dir")).unwrap(),
            root.join("no/dir")
        );
    }

    #[test]
    fn relative_path_joins_onto_the_given_directory() {
        let t = tempfile::tempdir().unwrap();
        let root = canon(t.path());
        std::fs::create_dir(root.join("d")).unwrap();
        assert_eq!(resolve_in(&root, Path::new("d/./x")), root.join("d/x"));
        assert_eq!(resolve_in(&root, Path::new(".")), root);
        assert_eq!(resolve_in(&root.join("d"), Path::new("..")), root);
    }

    #[test]
    fn trailing_slash_is_dropped() {
        let t = tempfile::tempdir().unwrap();
        let root = canon(t.path());
        let with_slash = format!("{}/", root.display());
        assert_eq!(resolve(Path::new(&with_slash)).unwrap(), root);
    }

    #[test]
    fn dot_dot_at_the_root_stays_at_the_root() {
        assert_eq!(resolve(Path::new("/..")).unwrap(), Path::new("/"));
        assert_eq!(resolve(Path::new("/../..")).unwrap(), Path::new("/"));
    }

    #[test]
    fn a_symlink_loop_terminates() {
        let t = tempfile::tempdir().unwrap();
        let root = canon(t.path());
        symlink(root.join("b"), root.join("a")).unwrap();
        symlink(root.join("a"), root.join("b")).unwrap();
        let got = resolve(&root.join("a/x")).unwrap();
        assert!(got.ends_with("x"), "{}", got.display());
    }

    #[test]
    fn relative_symlink_target_starts_at_the_link_parent() {
        let t = tempfile::tempdir().unwrap();
        let root = canon(t.path());
        std::fs::create_dir_all(root.join("a/real")).unwrap();
        std::fs::create_dir(root.join("b")).unwrap();
        symlink("../a/real", root.join("b/link")).unwrap();
        assert_eq!(
            resolve(&root.join("b/link/x")).unwrap(),
            root.join("a/real/x")
        );
    }

    #[test]
    fn dangling_symlink_target_is_appended_lexically() {
        let t = tempfile::tempdir().unwrap();
        let root = canon(t.path());
        symlink(root.join("gone/deeper"), root.join("abs")).unwrap();
        symlink("gone/../other", root.join("rel")).unwrap();
        assert_eq!(
            resolve(&root.join("abs/x")).unwrap(),
            root.join("gone/deeper/x")
        );
        assert_eq!(resolve(&root.join("rel/x")).unwrap(), root.join("other/x"));
    }

    #[test]
    fn tempdir_path_resolves_to_its_canonical_form() {
        let t = tempfile::tempdir().unwrap();
        assert_eq!(resolve(t.path()).unwrap(), canon(t.path()));
    }
}
