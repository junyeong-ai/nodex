//! The directory nodex writes its own files to, `output.dir`.

pub mod json;
pub mod markdown;

use std::io::ErrorKind;
use std::path::Path;

use crate::error::{Error, Result};
use crate::path_guard;

/// Ignores itself too, so the directory adds nothing to `git status`.
const GITIGNORE: &str = "\
# nodex derives these files from the documents. To commit one, `git add -f` it
# and this file: a clone that has the directory is given no other.
*
";

/// Write a file of the output directory, making the directory where it is missing.
pub fn write(root: &Path, target: &Path, content: &str) -> Result<()> {
    create_dir(root, target.parent().expect("a file of the directory"))?;
    path_guard::write_atomic_in_root(root, target, content)
}

/// Make the output directory where it is missing, ignored by git: a `check`
/// that leaves files to commit would have them committed. One that stands is
/// left as it is, since the project may track files of it.
pub(crate) fn create_dir(root: &Path, dir: &Path) -> Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    let gitignore = dir.join(".gitignore");
    path_guard::reject_outside_root(root, &gitignore)?;
    let failed = |source| Error::Io {
        path: dir.to_path_buf(),
        source,
    };
    std::fs::create_dir_all(dir.parent().expect("a directory of the project")).map_err(failed)?;
    match std::fs::create_dir(dir) {
        Ok(()) => path_guard::write_atomic_in_root(root, &gitignore, GITIGNORE),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(failed(e)),
    }
}
