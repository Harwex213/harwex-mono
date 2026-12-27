//! git's own file watcher (`core.fsmonitor`) on a big repository. With it and the untracked
//! cache a full status of 685k files takes 1.3 s instead of 17-20 s, but only while the index
//! holds the watcher's last token. A status that may not write the index
//! (`GIT_OPTIONAL_LOCKS=0`) never stores a new token, so after a restart of the watcher every
//! status would walk the whole tree again.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use crate::cli::Run;
use crate::{Repo, Result};

const COPY_PREFIX: &str = "HARWEX_STATUS_INDEX";

/// Size, mtime and inode of a file; any rewrite changes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileId(u64, SystemTime, u64);

impl FileId {
    fn of(path: &Path) -> std::io::Result<FileId> {
        let m = fs::metadata(path)?;
        #[cfg(unix)]
        let ino = std::os::unix::fs::MetadataExt::ino(&m);
        #[cfg(not(unix))]
        let ino = 0;
        Ok(FileId(m.len(), m.modified()?, ino))
    }
}

/// A copy of the index that a status may rewrite. git holds the lock of the index it writes
/// for the whole untracked walk (15 s and more the first time), and a `git add` in a terminal
/// would fail meanwhile. With a copy, the real index is locked only for the final rename.
pub(crate) struct IndexCopy {
    index: PathBuf,
    path: PathBuf,
    original: FileId,
    copied: FileId,
}

impl IndexCopy {
    pub(crate) fn new(git_dir: &Path) -> std::io::Result<IndexCopy> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        remove_stale(git_dir);
        let index = git_dir.join("index");
        let original = FileId::of(&index)?;
        let path = git_dir.join(format!("{COPY_PREFIX}.{}.{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let mut copy = IndexCopy { index, path, original, copied: original };
        // A copy-on-write clone on APFS: no data is copied.
        fs::copy(&copy.index, &copy.path)?;
        // git re-reads a file whose mtime is not older than the index's. A newer mtime on the
        // copy would hide an edit made right after the index was written.
        fs::OpenOptions::new().write(true).open(&copy.path)?.set_modified(original.1)?;
        copy.copied = FileId::of(&copy.path)?;
        Ok(copy)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Makes the copy the real index if git wrote it and nobody changed the real one
    /// meanwhile. Returns whether it did; a missed update only costs time.
    pub(crate) fn install(self) -> bool {
        if FileId::of(&self.path).map_or(true, |id| id == self.copied) {
            return false;
        }
        let lock = self.index.with_extension("lock");
        // The lock file git itself uses: while it exists no git writes the index.
        if fs::OpenOptions::new().write(true).create_new(true).open(&lock).is_err() {
            return false;
        }
        let unchanged = FileId::of(&self.index).is_ok_and(|id| id == self.original);
        let done = unchanged && fs::rename(&self.path, &self.index).is_ok();
        let _ = fs::remove_file(&lock);
        done
    }
}

impl Drop for IndexCopy {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        // Left behind when a cancel had to kill git.
        let mut lock = self.path.clone().into_os_string();
        lock.push(".lock");
        let _ = fs::remove_file(lock);
    }
}

/// Removes the copies of processes that died before they could.
fn remove_stale(git_dir: &Path) {
    #[cfg(unix)]
    for e in fs::read_dir(git_dir).into_iter().flatten().flatten() {
        let name = e.file_name();
        let Some(rest) = name.to_str().and_then(|n| n.strip_prefix(COPY_PREFIX)?.strip_prefix('.')) else { continue };
        let Some(pid) = rest.split('.').next().and_then(|p| p.parse::<i32>().ok()).filter(|p| *p > 0) else { continue };
        // SAFETY: signal 0 only asks whether the process exists.
        let gone = unsafe { libc::kill(pid, 0) } != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
        if gone {
            let _ = fs::remove_file(e.path());
        }
    }
    #[cfg(not(unix))]
    let _ = git_dir;
}

/// `core.fsmonitor` is on: `true`, or the path of a hook.
pub(crate) fn is_on(repo: &git2::Repository) -> bool {
    let Ok(config) = repo.config() else { return false };
    match config.get_bool("core.fsmonitor") {
        Ok(on) => on,
        Err(_) => config.get_string("core.fsmonitor").is_ok_and(|hook| !hook.is_empty()),
    }
}

impl Repo {
    /// The number of index entries, from the index header (12 bytes). 0 without an index.
    pub fn index_len(&self) -> Result<usize> {
        let mut head = [0u8; 12];
        let read = fs::File::open(self.open()?.path().join("index")).and_then(|mut f| f.read_exact(&mut head));
        Ok(if read.is_ok() && head.starts_with(b"DIRC") { u32::from_be_bytes([head[8], head[9], head[10], head[11]]) as usize } else { 0 })
    }

    /// Whether to offer `enable_file_watch`: the index holds at least `min_files` files,
    /// nobody set `core.fsmonitor` (a `false` is the user's decision too), and this git has
    /// the built-in watcher for this file system.
    pub fn can_enable_file_watch(&self, min_files: usize) -> Result<bool> {
        if self.index_len()? < min_files.max(1) || self.open()?.config()?.get_entry("core.fsmonitor").is_ok() {
            return Ok(false);
        }
        // 0: a watcher runs, 1: none runs. Anything else: no such command, or no support.
        Ok(matches!(self.git(&["fsmonitor--daemon", "status"])?.code, Some(0 | 1)))
    }

    /// Turns on git's file watcher and the untracked cache in the repository's config. The next
    /// full status fills the cache.
    pub fn enable_file_watch(&self) -> Result<()> {
        // git uses the untracked cache for a status that lists every file only when the config
        // asks for every file too.
        for (key, value) in [("core.untrackedCache", "true"), ("status.showUntrackedFiles", "all"), ("core.fsmonitor", "true")] {
            self.git_ok(&["config", key, value])?;
        }
        Ok(())
    }

    /// Writes the commit-graph with changed-path filters, which the history of one file needs
    /// to be fast. 48 s on mono. Later writes by git keep the filters.
    pub fn index_history(&self) -> Result<()> {
        self.git_run(&["commit-graph", "write", "--reachable", "--changed-paths"], Run::default())?.0.into_result()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, IndexCopy) {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("index"), "old").unwrap();
        let copy = IndexCopy::new(dir.path()).unwrap();
        assert_eq!(copy.copied.1, copy.original.1, "the copy keeps the mtime");
        (dir, copy)
    }

    fn files(dir: &Path) -> Vec<String> {
        fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect()
    }

    #[test]
    fn install_replaces_the_index_once_git_wrote_the_copy() {
        let (dir, copy) = setup();
        fs::write(copy.path(), "newer").unwrap();
        assert!(copy.install());
        assert_eq!(fs::read_to_string(dir.path().join("index")).unwrap(), "newer");
        assert_eq!(files(dir.path()), ["index"]);
    }

    #[test]
    fn install_leaves_a_changed_or_locked_index_alone() {
        let (dir, copy) = setup();
        assert!(!copy.install(), "git did not write the copy");

        let copy = IndexCopy::new(dir.path()).unwrap();
        fs::write(copy.path(), "newer").unwrap();
        fs::write(dir.path().join("index"), "by another git").unwrap();
        assert!(!copy.install());
        assert_eq!(files(dir.path()), ["index"]);

        let copy = IndexCopy::new(dir.path()).unwrap();
        fs::write(copy.path(), "newer").unwrap();
        fs::write(dir.path().join("index.lock"), "").unwrap();
        assert!(!copy.install());
        assert!(dir.path().join("index.lock").exists(), "the lock belongs to another git");
        assert_eq!(fs::read_to_string(dir.path().join("index")).unwrap(), "by another git");
    }
}
