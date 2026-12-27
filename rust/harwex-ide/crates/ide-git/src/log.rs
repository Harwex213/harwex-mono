use std::collections::HashMap;
use std::path::{Path, PathBuf};

use git2::{Delta, DiffFindOptions};

use crate::reads::{LogQuery, LogRecord};
use crate::{ChangeKind, Error, Oid, Repo, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RefKind {
    /// Detached HEAD; an attached HEAD marks its branch with `is_current` instead.
    Head,
    LocalBranch,
    RemoteBranch,
    Tag,
}

/// A label drawn next to the subject in the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefLabel {
    /// Short name: `main`, `origin/main`, `v1.0`.
    pub name: String,
    pub kind: RefKind,
    pub is_current: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitInfo {
    pub oid: Oid,
    pub parents: Vec<Oid>,
    pub summary: String,
    pub author_name: String,
    pub author_email: String,
    /// Seconds since the Unix epoch.
    pub author_time: i64,
    /// Offset of the author's time zone from UTC, in minutes.
    pub author_offset_minutes: i32,
    pub committer_time: i64,
    pub refs: Vec<RefLabel>,
}

/// All fields are optional; the default shows every branch, like IDEA's "Branch: All".
/// Each list matches when any of its entries matches; different fields must all match.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogFilter {
    /// Branches, tags or any revisions to walk. `"HEAD"` is the checked-out revision.
    /// Empty walks HEAD plus all local and remote branches.
    pub branches: Vec<String>,
    /// Text of the message. A hash prefix also matches (always case-insensitive).
    pub text: Option<String>,
    /// `text` is a regular expression (Rust `regex` syntax) instead of a substring.
    pub text_regex: bool,
    /// Without it the text match ignores case.
    pub text_case_sensitive: bool,
    /// Case-insensitive substrings of the author name or email.
    pub authors: Vec<String>,
    /// Only commits that change one of these files or directories.
    pub paths: Vec<PathBuf>,
    /// Hide commits with more than one parent.
    pub no_merges: bool,
    /// Author time bounds, seconds since the epoch, inclusive.
    pub since: Option<i64>,
    pub until: Option<i64>,
}

/// Commits the first `git log` run reads when a filter is matched here, not by git.
const SCAN_BATCH: usize = 2000;

/// The compiled text part of a `LogFilter`.
enum TextMatcher {
    Regex(regex::Regex),
    /// The needle, lowercased unless the match is case-sensitive.
    Substring { needle: String, case_sensitive: bool },
}

impl TextMatcher {
    fn new(filter: &LogFilter) -> Result<Option<(TextMatcher, String)>> {
        let Some(text) = filter.text.as_deref().filter(|t| !t.is_empty()) else { return Ok(None) };
        let hash = text.to_lowercase();
        let m = if filter.text_regex {
            let re = regex::RegexBuilder::new(text)
                .case_insensitive(!filter.text_case_sensitive)
                .build()
                .map_err(|e| Error::Other(format!("invalid regular expression: {e}")))?;
            TextMatcher::Regex(re)
        } else if filter.text_case_sensitive {
            TextMatcher::Substring { needle: text.to_string(), case_sensitive: true }
        } else {
            TextMatcher::Substring { needle: hash.clone(), case_sensitive: false }
        };
        Ok(Some((m, hash)))
    }

    fn matches(&self, message: &str) -> bool {
        match self {
            TextMatcher::Regex(re) => re.is_match(message),
            TextMatcher::Substring { needle, case_sensitive: true } => message.contains(needle.as_str()),
            TextMatcher::Substring { needle, case_sensitive: false } => contains_ci(message, needle),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedFile {
    pub path: PathBuf,
    pub old_path: Option<PathBuf>,
    pub kind: ChangeKind,
}

#[derive(Debug, Clone)]
pub struct CommitDetails {
    pub info: CommitInfo,
    /// Full message, including the summary line.
    pub message: String,
    pub committer_name: String,
    pub committer_email: String,
    /// Changes against the first parent; a root commit lists every file as added.
    pub files: Vec<ChangedFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlameLine {
    /// 0-based line in the blamed text.
    pub line: usize,
    /// Zero for lines that are not committed yet.
    pub oid: Oid,
    pub author: String,
    pub author_email: String,
    pub author_time: i64,
    pub summary: String,
    /// 0-based line in the commit that introduced it.
    pub original_line: usize,
}

pub(crate) type RefMap = HashMap<Oid, Vec<RefLabel>>;

pub(crate) fn ref_map(repo: &git2::Repository) -> Result<RefMap> {
    let mut map: RefMap = HashMap::new();
    let head = repo.head().ok();
    let head_name = head.as_ref().and_then(|h| h.name().map(str::to_string));
    if repo.head_detached().unwrap_or(false) {
        if let Some(oid) = head.as_ref().and_then(|h| h.target()) {
            map.entry(oid).or_default().push(RefLabel { name: "HEAD".into(), kind: RefKind::Head, is_current: true });
        }
    }
    for r in repo.references()? {
        let r = r?;
        let Some(full) = r.name() else { continue };
        let kind = if full.starts_with("refs/heads/") {
            RefKind::LocalBranch
        } else if full.starts_with("refs/remotes/") {
            // origin/HEAD duplicates the default branch label.
            if full.ends_with("/HEAD") {
                continue;
            }
            RefKind::RemoteBranch
        } else if full.starts_with("refs/tags/") {
            RefKind::Tag
        } else {
            continue;
        };
        let Ok(commit) = r.peel_to_commit() else { continue };
        map.entry(commit.id()).or_default().push(RefLabel {
            name: r.shorthand().unwrap_or(full).to_string(),
            kind,
            is_current: head_name.as_deref() == Some(full),
        });
    }
    for labels in map.values_mut() {
        labels.sort_by_key(|l| (!l.is_current, l.kind as u8, l.name.clone()));
    }
    Ok(map)
}

pub(crate) fn commit_info(commit: &git2::Commit, refs: Option<&RefMap>) -> CommitInfo {
    let author = commit.author();
    CommitInfo {
        oid: commit.id(),
        parents: commit.parent_ids().collect(),
        summary: String::from_utf8_lossy(commit.summary_bytes().unwrap_or_default()).into_owned(),
        author_name: String::from_utf8_lossy(author.name_bytes()).into_owned(),
        author_email: String::from_utf8_lossy(author.email_bytes()).into_owned(),
        author_time: author.when().seconds(),
        author_offset_minutes: author.when().offset_minutes(),
        committer_time: commit.committer().when().seconds(),
        refs: refs.and_then(|m| m.get(&commit.id())).cloned().unwrap_or_default(),
    }
}

/// Whether the merge `commit` itself changes `rel`: it differs there from every parent.
fn merge_changes(commit: &git2::Commit, rel: &Path) -> bool {
    let entry = |c: &git2::Commit| c.tree().ok().and_then(|t| entry_id(&t, rel));
    let id = entry(commit);
    commit.parents().all(|p| entry(&p) != id)
}

pub(crate) fn entry_id(tree: &git2::Tree, rel: &Path) -> Option<Oid> {
    if rel.as_os_str().is_empty() {
        return Some(tree.id());
    }
    tree.get_path(rel).ok().map(|e| e.id())
}

/// Files of a diff with renames detected, in git's path order.
pub(crate) fn changed_files(diff: &mut git2::Diff) -> Result<Vec<ChangedFile>> {
    let mut find = DiffFindOptions::new();
    find.renames(true);
    diff.find_similar(Some(&mut find))?;
    Ok(diff
        .deltas()
        .filter_map(|d| {
            let kind = delta_kind(d.status());
            let path = d.new_file().path().or_else(|| d.old_file().path())?.to_path_buf();
            let old_path =
                (kind == ChangeKind::Renamed).then(|| d.old_file().path().map(Path::to_path_buf)).flatten();
            Some(ChangedFile { path, old_path, kind })
        })
        .collect())
}

fn delta_kind(d: Delta) -> ChangeKind {
    match d {
        Delta::Added | Delta::Copied | Delta::Untracked => ChangeKind::Added,
        Delta::Deleted => ChangeKind::Deleted,
        Delta::Renamed => ChangeKind::Renamed,
        Delta::Typechange => ChangeKind::TypeChange,
        Delta::Conflicted => ChangeKind::Conflicted,
        _ => ChangeKind::Modified,
    }
}

fn contains_ci(haystack: &str, needle_lower: &str) -> bool {
    haystack.to_lowercase().contains(needle_lower)
}

impl Repo {
    /// One page of the log, newest first in topological order. `skip` counts matching
    /// commits, so the app can page with `skip = rows_loaded`.
    pub fn log(&self, filter: &LogFilter, skip: usize, limit: usize) -> Result<Vec<CommitInfo>> {
        let repo = self.open()?;
        let refs = ref_map(&repo)?;
        let mut revs: Vec<String> = Vec::new();
        if filter.branches.is_empty() {
            // An unborn branch has nothing to walk; that is an empty log, not an error.
            revs.extend(repo.head().ok().and_then(|h| h.target()).map(|oid| oid.to_string()));
            revs.extend(["--branches".to_string(), "--remotes".to_string()]);
        } else {
            for rev in &filter.branches {
                revs.push(repo.revparse_single(rev)?.peel_to_commit()?.id().to_string());
            }
        }
        let text = TextMatcher::new(filter)?;
        let authors: Vec<String> =
            filter.authors.iter().map(|a| a.trim().to_lowercase()).filter(|a| !a.is_empty()).collect();
        let mut paths: Vec<PathBuf> = filter.paths.iter().map(|p| self.rel(p)).collect();
        if paths.iter().any(|p| p.as_os_str().is_empty()) {
            // The whole repository.
            paths.clear();
        }
        let query = LogQuery { revs: &revs, paths: &paths, no_merges: filter.no_merges, with_message: text.is_some() };
        let label = |mut info: CommitInfo| {
            info.refs = refs.get(&info.oid).cloned().unwrap_or_default();
            info
        };
        let scan = paths.len() > 1 || text.is_some() || !authors.is_empty() || filter.since.is_some() || filter.until.is_some();
        if !scan {
            return Ok(self.log_records(&query, skip, limit)?.into_iter().map(|r| label(r.info)).collect());
        }

        let keep = |r: &LogRecord| -> bool {
            let info = &r.info;
            if let Some((m, hash)) = &text {
                // Without the trailing newline, so `$` anchors at the end of the text.
                if !m.matches(r.message.trim_end()) && !info.oid.to_string().starts_with(hash.as_str()) {
                    return false;
                }
            }
            if !authors.is_empty() && !authors.iter().any(|a| contains_ci(&info.author_name, a) || contains_ci(&info.author_email, a)) {
                return false;
            }
            if filter.since.is_some_and(|s| info.author_time < s) || filter.until.is_some_and(|u| info.author_time > u) {
                return false;
            }
            // With several paths git lists a merge that took one path from each parent.
            info.parents.len() < 2 || paths.len() < 2 || repo.find_commit(info.oid).is_ok_and(|c| paths.iter().any(|p| merge_changes(&c, p)))
        };
        // git reads the commits in growing batches until enough of them match.
        let mut out = Vec::new();
        let (mut read, mut matched) = (0, 0);
        let mut batch = (skip + limit).max(SCAN_BATCH);
        while out.len() < limit {
            let records = self.log_records(&query, read, batch)?;
            let end = records.len() < batch;
            read += records.len();
            for r in records {
                if out.len() >= limit {
                    break;
                }
                if keep(&r) {
                    matched += 1;
                    if matched > skip {
                        out.push(label(r.info));
                    }
                }
            }
            if end {
                break;
            }
            batch *= 4;
        }
        Ok(out)
    }

    pub fn commit_details(&self, oid: &Oid) -> Result<CommitDetails> {
        let repo = self.open()?;
        let refs = ref_map(&repo)?;
        let commit = repo.find_commit(*oid)?;
        let files = self.tree_changes(commit.parent_ids().next(), commit.id())?;
        let committer = commit.committer();
        Ok(CommitDetails {
            info: commit_info(&commit, Some(&refs)),
            message: String::from_utf8_lossy(commit.message_bytes()).into_owned(),
            committer_name: String::from_utf8_lossy(committer.name_bytes()).into_owned(),
            committer_email: String::from_utf8_lossy(committer.email_bytes()).into_owned(),
            files,
        })
    }

    /// Commits from HEAD that changed `path`, newest first. Follows renames.
    pub fn file_history(&self, path: &Path, limit: usize) -> Result<Vec<CommitInfo>> {
        Ok(self.file_history_with_paths(path, limit)?.into_iter().map(|(c, _)| c).collect())
    }

    /// Like `file_history`, plus the file's path in each commit, which differs before a
    /// rename. Pass that path to `diff_commit_file`.
    pub fn file_history_with_paths(&self, path: &Path, limit: usize) -> Result<Vec<(CommitInfo, PathBuf)>> {
        let repo = self.open()?;
        let refs = ref_map(&repo)?;
        let Some(head) = repo.head().ok().and_then(|h| h.target()) else {
            return Ok(Vec::new());
        };
        let mut tip = head;
        let mut current = self.rel(path);
        let mut out: Vec<(CommitInfo, PathBuf)> = Vec::new();
        let mut skip = 0;
        // One `git log` per name of the file. `git log --follow` cannot use the commit-graph's
        // path filters: 9.6 s on mono against 0.1 s for a plain path.
        while out.len() < limit {
            let want = limit - out.len();
            let revs = [tip.to_string()];
            let records = self.log_records(&LogQuery { revs: &revs, paths: std::slice::from_ref(&current), no_merges: false, with_message: false }, skip, want)?;
            let end = records.len() < want;
            skip += records.len();
            let mut renamed = None;
            for r in records {
                let mut info = r.info;
                let commit = repo.find_commit(info.oid)?;
                info.refs = refs.get(&info.oid).cloned().unwrap_or_default();
                out.push((info, current.clone()));
                // The file appeared here; if it was renamed, keep following the old name.
                if commit.parent_count() == 1 {
                    let parent = commit.parent(0)?;
                    if entry_id(&parent.tree()?, &current).is_none() && entry_id(&commit.tree()?, &current).is_some() {
                        if let Some(src) = self.rename_source(parent.id(), commit.id(), &current)? {
                            renamed = Some((parent.id(), src));
                            break;
                        }
                    }
                }
            }
            match renamed {
                Some((parent, src)) => (tip, current, skip) = (parent, src, 0),
                None if end => break,
                None => {}
            }
        }
        Ok(out)
    }

    /// Blame of the file on disk. Uses `git blame` because it is much faster than libgit2's
    /// blame on long histories and honours `blame.ignoreRevsFile`.
    pub fn blame(&self, path: &Path) -> Result<Vec<BlameLine>> {
        let rel = crate::git_path(&self.rel(path));
        let out = self.git_ok(&["blame", "--porcelain", "--", &rel])?;
        parse_blame(&out.stdout)
    }

    /// Blame of an unsaved editor buffer, so the annotations line up with what is shown.
    pub fn blame_text(&self, path: &Path, text: &str) -> Result<Vec<BlameLine>> {
        let rel = crate::git_path(&self.rel(path));
        let out = self
            .git_with_stdin(&["blame", "--porcelain", "--contents", "-", "--", &rel], Some(text))?
            .into_result()?;
        parse_blame(&out.stdout)
    }
}

#[derive(Default, Clone)]
struct BlameCommit {
    author: String,
    email: String,
    time: i64,
    summary: String,
}

fn parse_blame(porcelain: &str) -> Result<Vec<BlameLine>> {
    let mut commits: HashMap<String, BlameCommit> = HashMap::new();
    let mut lines = Vec::new();
    let mut current: Option<(String, usize, usize)> = None;
    for line in porcelain.lines() {
        if line.starts_with('\t') {
            let Some((hash, orig, fin)) = current.take() else { continue };
            let info = commits.get(&hash).cloned().unwrap_or_default();
            let oid = Oid::from_str(&hash).map_err(Error::from)?;
            lines.push(BlameLine {
                line: fin.saturating_sub(1),
                oid,
                author: info.author,
                author_email: info.email,
                author_time: info.time,
                summary: info.summary,
                original_line: orig.saturating_sub(1),
            });
            continue;
        }
        let mut parts = line.splitn(2, ' ');
        let key = parts.next().unwrap_or_default();
        let value = parts.next().unwrap_or_default();
        if key.len() == 40 && key.bytes().all(|b| b.is_ascii_hexdigit()) {
            let mut nums = value.split(' ').filter_map(|n| n.parse::<usize>().ok());
            let orig = nums.next().unwrap_or(0);
            let fin = nums.next().unwrap_or(0);
            commits.entry(key.to_string()).or_default();
            current = Some((key.to_string(), orig, fin));
            continue;
        }
        let Some((hash, _, _)) = &current else { continue };
        let entry = commits.entry(hash.clone()).or_default();
        match key {
            "author" => entry.author = value.to_string(),
            "author-mail" => entry.email = value.trim_matches(|c| c == '<' || c == '>').to_string(),
            "author-time" => entry.time = value.parse().unwrap_or(0),
            "summary" => entry.summary = value.to_string(),
            _ => {}
        }
    }
    Ok(lines)
}
