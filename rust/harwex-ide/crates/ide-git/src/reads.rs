//! Reads through the git CLI that libgit2 answers slowly on a big repository. libgit2 rejects
//! the commit-graph file, so a history walk unpacks every commit; it reads the whole index to
//! answer for one path; and its tree diff is several times slower than `git diff-tree`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::cli::{arg_chunks, literal_pathspec, Run};
use crate::log::{ChangedFile, CommitInfo};
use crate::status::bytes_path;
use crate::{ChangeKind, Error, Oid, Repo, Result};

/// A history walk with a path or a rare text may read every commit.
const LOG_TIMEOUT: Duration = Duration::from_secs(600);

/// Above this many paths the libgit2 index is cheaper: git matches every index entry against
/// every pathspec.
const MAX_INDEX_SPECS: usize = 100;

/// Fields of one `git log` record, NUL-separated.
const LOG_FIELDS: usize = 8;

/// One index entry of `git ls-files -s`.
pub(crate) struct IndexEntry {
    pub path: PathBuf,
    pub oid: Oid,
    /// 0, or 1-3 (base, ours, theirs) for a conflicted file.
    pub stage: u8,
}

/// One commit of `log_records`. `message` is empty unless it was asked for.
pub(crate) struct LogRecord {
    pub info: CommitInfo,
    pub message: String,
}

/// What `log_records` walks.
pub(crate) struct LogQuery<'a> {
    /// Revisions and ref globs (`--branches`).
    pub revs: &'a [String],
    pub paths: &'a [PathBuf],
    pub no_merges: bool,
    pub with_message: bool,
}

/// The empty tree's id, the base of a root commit. git knows this object without storing it.
pub(crate) fn empty_tree_id() -> Result<Oid> {
    Ok(Oid::hash_object(git2::ObjectType::Tree, &[])?)
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn oid(b: &[u8]) -> Result<Oid> {
    Ok(Oid::from_str(&text(b))?)
}

/// `1700000000 +0330` (`--date=raw`) to seconds and minutes east of UTC.
fn raw_date(s: &str) -> (i64, i32) {
    let (secs, zone) = s.split_once(' ').unwrap_or((s, "+0000"));
    let digits: i32 = zone.trim_start_matches(['+', '-']).parse().unwrap_or(0);
    let minutes = digits / 100 * 60 + digits % 100;
    (secs.parse().unwrap_or(0), if zone.starts_with('-') { -minutes } else { minutes })
}

fn parse_log(out: &[u8]) -> Result<Vec<LogRecord>> {
    let fields: Vec<&[u8]> = out.split(|&b| b == 0).collect();
    // The last record ends with a NUL too, so one empty field stays at the end.
    fields
        .chunks_exact(LOG_FIELDS)
        .map(|f| {
            let (author_time, author_offset_minutes) = raw_date(&text(f[4]));
            Ok(LogRecord {
                info: CommitInfo {
                    oid: oid(f[0])?,
                    parents: f[1].split(|&b| b == b' ').filter(|p| !p.is_empty()).map(oid).collect::<Result<_>>()?,
                    author_name: text(f[2]),
                    author_email: text(f[3]),
                    author_time,
                    author_offset_minutes,
                    committer_time: text(f[5]).parse().unwrap_or(0),
                    summary: text(f[6]),
                    refs: Vec::new(),
                },
                message: text(f[7]),
            })
        })
        .collect()
}

/// Parses `--name-status -z`: a status, then one path, or two for a rename.
fn parse_name_status(out: &[u8]) -> Result<Vec<ChangedFile>> {
    let mut fields = out.split(|&b| b == 0).filter(|f| !f.is_empty());
    let mut files = Vec::new();
    while let Some(status) = fields.next() {
        let mut path = || fields.next().map(bytes_path).ok_or_else(|| Error::Other(format!("unexpected `git diff-tree` output after {}", text(status))));
        let first = path()?;
        let (path, old_path, kind) = match status[0] {
            b'R' => (path()?, Some(first), ChangeKind::Renamed),
            b'C' => (path()?, None, ChangeKind::Added),
            b'A' => (first, None, ChangeKind::Added),
            b'D' => (first, None, ChangeKind::Deleted),
            b'T' => (first, None, ChangeKind::TypeChange),
            b'U' => (first, None, ChangeKind::Conflicted),
            _ => (first, None, ChangeKind::Modified),
        };
        files.push(ChangedFile { path, old_path, kind });
    }
    Ok(files)
}

impl Repo {
    fn read(&self, args: &[&str], timeout: Option<Duration>) -> Result<Vec<u8>> {
        let (outcome, stdout) = self.git_run(args, Run { timeout, ..Run::default() })?;
        outcome.into_result()?;
        Ok(stdout)
    }

    /// Files that differ between two commits or trees, renames detected, in git's path order.
    /// `old` is `None` for the changes of a root commit.
    pub(crate) fn tree_changes(&self, old: Option<Oid>, new: Oid) -> Result<Vec<ChangedFile>> {
        let old = old.map_or_else(empty_tree_id, Ok)?.to_string();
        let out = self.read(&["diff-tree", "-r", "-M", "--name-status", "-z", "--no-ext-diff", &old, &new.to_string(), "--"], None)?;
        parse_name_status(&out)
    }

    /// The old path of `rel` if it was renamed between the two commits or trees.
    pub(crate) fn rename_source(&self, old: Oid, new: Oid, rel: &Path) -> Result<Option<PathBuf>> {
        Ok(self.tree_changes(Some(old), new)?.into_iter().find(|f| f.path == rel).and_then(|f| f.old_path))
    }

    /// Staged renames, new path and old path. Uses the index's cache tree.
    pub(crate) fn staged_renames(&self) -> Result<Vec<(PathBuf, PathBuf)>> {
        let out = self.read(&["diff-index", "--cached", "-M", "--diff-filter=R", "--name-status", "-z", "--no-ext-diff", "--ignore-submodules=all", "HEAD", "--"], None)?;
        Ok(parse_name_status(&out)?.into_iter().filter_map(|f| Some((f.path, f.old_path?))).collect())
    }

    /// The index entries of one file, one per stage.
    pub(crate) fn index_entries(&self, rel: &Path) -> Result<Vec<IndexEntry>> {
        let mut entries = self.ls_files(&["-s"], &[literal_pathspec(rel)])?;
        // The pathspec of a folder matches the files below it.
        entries.retain(|e| e.path == rel);
        Ok(entries)
    }

    /// Every conflicted entry of the index.
    pub(crate) fn unmerged_entries(&self) -> Result<Vec<IndexEntry>> {
        self.ls_files(&["-u"], &[])
    }

    fn ls_files(&self, flags: &[&str], specs: &[String]) -> Result<Vec<IndexEntry>> {
        let mut args = vec!["ls-files", "-z"];
        args.extend(flags);
        args.push("--");
        args.extend(specs.iter().map(String::as_str));
        let out = self.read(&args, None)?;
        out.split(|&b| b == 0)
            .filter(|r| !r.is_empty())
            .map(|r| {
                let bad = || Error::Other(format!("unexpected `git ls-files` line: {}", text(r)));
                let tab = r.iter().position(|&b| b == b'\t').ok_or_else(bad)?;
                // `<mode> <oid> <stage>`
                let mut head = r[..tab].split(|&b| b == b' ').skip(1);
                let id = oid(head.next().ok_or_else(bad)?)?;
                let stage = head.next().and_then(|s| text(s).parse().ok()).ok_or_else(bad)?;
                Ok(IndexEntry { path: bytes_path(&r[tab + 1..]), oid: id, stage })
            })
            .collect()
    }

    /// Those of `paths` (relative files) that have a stage 0 entry in the index.
    pub(crate) fn in_index(&self, repo: &git2::Repository, paths: &[PathBuf]) -> Result<HashSet<PathBuf>> {
        if paths.len() > MAX_INDEX_SPECS {
            let index = repo.index()?;
            return Ok(paths.iter().filter(|p| index.get_path(p, 0).is_some()).cloned().collect());
        }
        let wanted: HashSet<&PathBuf> = paths.iter().collect();
        let specs: Vec<String> = paths.iter().map(|p| literal_pathspec(p)).collect();
        let mut found = HashSet::new();
        for chunk in arg_chunks(&specs, MAX_INDEX_SPECS, String::len) {
            found.extend(self.ls_files(&["-s"], chunk)?.into_iter().filter(|e| e.stage == 0 && wanted.contains(&e.path)).map(|e| e.path));
        }
        Ok(found)
    }

    /// Commits newest first, parents after their children. With `paths`, git's default history
    /// simplification applies, like in `git log -- <path>`: a merge that took the path from one
    /// parent is not listed, and only that parent is followed. A full walk of the side
    /// branches (`--full-history`) takes 0.7 s on mono instead of 0.1 s.
    pub(crate) fn log_records(&self, q: &LogQuery<'_>, skip: usize, limit: usize) -> Result<Vec<LogRecord>> {
        let format = format!("--format=%H%x00%P%x00%an%x00%ae%x00%ad%x00%ct%x00%s%x00{}", if q.with_message { "%B" } else { "" });
        let (skip, limit) = (format!("--skip={skip}"), format!("--max-count={limit}"));
        let mut args = vec!["log", "-z", "--date-order", "--date=raw", "--encoding=UTF-8", "--no-show-signature", "--no-color", "--no-patch", &format, &skip, &limit];
        if q.no_merges {
            args.push("--no-merges");
        }
        args.extend(q.revs.iter().map(String::as_str));
        args.push("--");
        let specs: Vec<String> = q.paths.iter().map(|p| literal_pathspec(p)).collect();
        args.extend(specs.iter().map(String::as_str));
        parse_log(&self.read(&args, Some(LOG_TIMEOUT))?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_dates() {
        assert_eq!(raw_date("1700000000 +0330"), (1_700_000_000, 210));
        assert_eq!(raw_date("5 -0100"), (5, -60));
    }

    #[test]
    fn name_status_with_a_rename() {
        let files = parse_name_status(b"M\0a b.txt\0R087\0old\0new\0D\0gone\0").unwrap();
        let got: Vec<_> = files.iter().map(|f| (f.kind, f.path.to_str().unwrap(), f.old_path.as_deref().and_then(Path::to_str))).collect();
        assert_eq!(got, [(ChangeKind::Modified, "a b.txt", None), (ChangeKind::Renamed, "new", Some("old")), (ChangeKind::Deleted, "gone", None)]);
    }
}
