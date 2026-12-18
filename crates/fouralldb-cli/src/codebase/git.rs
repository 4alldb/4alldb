// SPDX-License-Identifier: AGPL-3.0-only
//! Git history with gix: tracked files, commits, tags, branches, changed files and hunks.
//! Authors are pseudonymized before they ever reach a record.

use gix::bstr::ByteSlice;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

/// One versioned blob from a commit tree.
#[derive(Debug, Clone)]
pub(crate) struct TreeFile {
    pub path: String,
    pub oid: String,
    pub data: Vec<u8>,
}

/// One line diff hunk.
#[derive(Debug, Clone)]
pub(crate) struct Hunk {
    pub path: String,
    pub old_start: usize,
    pub old_lines: usize,
    pub new_start: usize,
    pub new_lines: usize,
}

/// One commit, with the files it touched.
#[derive(Debug, Clone)]
pub(crate) struct CommitInfo {
    pub hash: String,
    pub parents: Vec<String>,
    pub author: String,
    pub time: i64,
    pub message: String,
    pub changed: Vec<String>,
    pub hunks: Vec<Hunk>,
    pub churn: Vec<(String, usize, usize)>,
}

/// Result of reading a repository at HEAD.
#[derive(Debug, Clone)]
pub(crate) struct History {
    pub head: String,
    pub files: Vec<TreeFile>,
    pub tree: BTreeMap<String, String>,
    pub commits: Vec<CommitInfo>,
    pub new_commits: Vec<CommitInfo>,
    pub tags: Vec<String>,
    pub branches: Vec<String>,
}

/// Difference between two commit trees.
#[derive(Debug, Clone, Default)]
pub(crate) struct TreeDiff {
    pub changed: Vec<String>,
    pub deleted: Vec<String>,
}

fn map_err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn tree_map(
    repo: &gix::Repository,
    id: gix::ObjectId,
) -> Result<BTreeMap<String, gix::ObjectId>, String> {
    let obj = repo.find_object(id).map_err(map_err)?;
    let tree = obj.into_commit().tree().map_err(map_err)?;
    let entries = tree.traverse().breadthfirst.files().map_err(map_err)?;
    let mut map = BTreeMap::new();
    for entry in entries {
        if entry.mode.value() == 0o040000 {
            continue;
        }
        let path = String::from_utf8_lossy(&entry.filepath).into_owned();
        map.insert(path, entry.oid);
    }
    Ok(map)
}

fn load_tree_file(
    repo: &gix::Repository,
    path: &str,
    oid: gix::ObjectId,
) -> Result<TreeFile, String> {
    let data = repo.find_object(oid).map_err(map_err)?.data.clone();
    Ok(TreeFile {
        path: path.to_owned(),
        oid: oid.to_string(),
        data,
    })
}

fn resolve(repo: &gix::Repository, rev: &str) -> Result<gix::ObjectId, String> {
    repo.rev_parse_single(rev)
        .map(|id| id.detach())
        .map_err(|e| format!("cannot resolve {rev}: {e}"))
}

/// Files that differ or were deleted between two commits.
pub(crate) fn changed_between(root: &Path, old: &str, new: &str) -> Result<TreeDiff, String> {
    let repo = gix::open(root).map_err(map_err)?;
    let old_id = resolve(&repo, old)?;
    let new_id = resolve(&repo, new)?;
    let a = tree_map(&repo, old_id)?;
    let b = tree_map(&repo, new_id)?;
    let mut changed = Vec::new();
    let mut deleted = Vec::new();
    for (path, oid) in &a {
        match b.get(path) {
            Some(o) if o == oid => {}
            Some(_) => changed.push(path.clone()),
            None => {
                changed.push(path.clone());
                deleted.push(path.clone());
            }
        }
    }
    for path in b.keys() {
        if !a.contains_key(path) {
            changed.push(path.clone());
        }
    }
    changed.sort();
    changed.dedup();
    deleted.sort();
    Ok(TreeDiff { changed, deleted })
}

fn line_hunks(old: &str, new: &str) -> Vec<(usize, usize, usize, usize)> {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    if a.len() > 400 || b.len() > 400 {
        return vec![(1, a.len(), 1, b.len())];
    }
    let (n, m) = (a.len(), b.len());
    let mut lcs = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i][j] = if a[i] == b[j] {
                lcs[i + 1][j + 1] + 1
            } else {
                lcs[i + 1][j].max(lcs[i][j + 1])
            };
        }
    }
    let mut hunks = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < n || j < m {
        if i < n && j < m && a[i] == b[j] {
            i += 1;
            j += 1;
            continue;
        }
        let (s_i, s_j) = (i, j);
        while i < n || j < m {
            if i < n && j < m && a[i] == b[j] {
                break;
            }
            if j >= m || (i < n && lcs[i + 1][j] >= lcs[i][j + 1]) {
                i += 1;
            } else {
                j += 1;
            }
        }
        hunks.push((s_i + 1, i - s_i, s_j + 1, j - s_j));
    }
    hunks
}

fn parse_hunks(
    repo: &gix::Repository,
    old_map: &BTreeMap<String, gix::ObjectId>,
    new_map: &BTreeMap<String, gix::ObjectId>,
    changed: &[String],
) -> Vec<Hunk> {
    let mut out = Vec::new();
    for path in changed {
        if let (Some(old_id), Some(new_id)) = (old_map.get(path), new_map.get(path)) {
            if old_id == new_id {
                continue;
            }
            let Ok(old_obj) = repo.find_object(*old_id) else {
                continue;
            };
            let Ok(new_obj) = repo.find_object(*new_id) else {
                continue;
            };
            if old_obj.data.len() > 200_000 || new_obj.data.len() > 200_000 {
                out.push(Hunk {
                    path: path.clone(),
                    old_start: 1,
                    old_lines: old_obj.data.iter().filter(|b| **b == b'\n').count(),
                    new_start: 1,
                    new_lines: new_obj.data.iter().filter(|b| **b == b'\n').count(),
                });
                continue;
            }
            let old_text = String::from_utf8_lossy(&old_obj.data);
            let new_text = String::from_utf8_lossy(&new_obj.data);
            for (old_start, old_lines, new_start, new_lines) in line_hunks(&old_text, &new_text) {
                out.push(Hunk {
                    path: path.clone(),
                    old_start,
                    old_lines,
                    new_start,
                    new_lines,
                });
            }
        }
    }
    out
}

/// Reads HEAD files, tags, branches and commits. `base` limits `new_commits` and is resolved as a rev.
pub(crate) fn read_history(
    root: &Path,
    base: Option<&str>,
    full: bool,
    pseudonym: &dyn Fn(&str) -> String,
) -> Result<History, String> {
    let repo = gix::open(root).map_err(|e| format!("not a git repository: {e}"))?;
    let base_id = match (full, base) {
        (false, Some(rev)) if !rev.is_empty() => Some(resolve(&repo, rev)?),
        _ => None,
    };
    let head_id = repo.head_id().map_err(map_err)?.detach();
    let head = head_id.to_string();
    let head_map = tree_map(&repo, head_id)?;
    let mut tree = BTreeMap::new();
    let mut files = Vec::new();
    for (path, oid) in &head_map {
        tree.insert(
            path.clone(),
            blake3::hash(&repo.find_object(*oid).map_err(map_err)?.data)
                .to_hex()
                .to_string(),
        );
        files.push(load_tree_file(&repo, path, *oid)?);
    }
    // Maps cached by commit id so parent comparisons are cheap.
    let mut cache: HashMap<gix::ObjectId, BTreeMap<String, gix::ObjectId>> = HashMap::new();
    cache.insert(head_id, head_map);

    let mut all = Vec::new();
    let walk = repo.rev_walk([head_id]).all().map_err(map_err)?;
    for info in walk {
        let info = info.map_err(map_err)?;
        let commit = info.object().map_err(map_err)?;
        let hash = info.id.to_string();
        let parents: Vec<gix::ObjectId> = info.parent_ids().map(|p| p.detach()).collect();
        let parents_hex: Vec<String> = parents.iter().map(ToString::to_string).collect();
        let author_sig = commit.author().map_err(map_err)?;
        let raw_author = format!(
            "{} <{}>",
            String::from_utf8_lossy(author_sig.name.as_ref()),
            String::from_utf8_lossy(author_sig.email.as_ref())
        );
        let author = pseudonym(raw_author.trim());
        let time = commit.time().map(|t| t.seconds).unwrap_or(0);
        let message = commit
            .message_raw()
            .map(|m| String::from_utf8_lossy(m.as_ref()).to_string())
            .unwrap_or_default();
        let changed: Vec<String>;
        let mut hunks = Vec::new();
        let mut churn = Vec::new();
        if let std::collections::hash_map::Entry::Vacant(e) = cache.entry(info.id) {
            e.insert(tree_map(&repo, info.id)?);
        }
        let cur = cache.get(&info.id).cloned().unwrap_or_default();
        if let Some(parent_id) = parents.first().copied() {
            if let std::collections::hash_map::Entry::Vacant(e) = cache.entry(parent_id) {
                e.insert(tree_map(&repo, parent_id)?);
            }
            let parent_map = cache.get(&parent_id).cloned().unwrap_or_default();
            let mut list = Vec::new();
            for (path, oid) in &parent_map {
                match cur.get(path) {
                    Some(o) if o == oid => {}
                    _ => list.push(path.clone()),
                }
            }
            for path in cur.keys() {
                if !parent_map.contains_key(path) {
                    list.push(path.clone());
                }
            }
            list.sort();
            list.dedup();
            hunks = parse_hunks(&repo, &parent_map, &cur, &list);
            for h in &hunks {
                churn.push((h.path.clone(), h.new_lines, h.old_lines));
            }
            changed = list;
        } else {
            changed = cur.keys().cloned().collect();
            for path in &changed {
                let lines = cur
                    .get(path)
                    .and_then(|oid| repo.find_object(*oid).ok())
                    .map(|o| o.data.iter().filter(|b| **b == b'\n').count() + 1)
                    .unwrap_or(0);
                churn.push((path.clone(), lines, 0));
            }
        }
        all.push(CommitInfo {
            hash,
            parents: parents_hex,
            author,
            time,
            message,
            changed,
            hunks: hunks.clone(),
            churn,
        });
    }
    let new_commits: Vec<CommitInfo> = if let Some(base_id) = base_id {
        let base_hex = base_id.to_string();
        let mut hidden = repo
            .rev_walk([head_id])
            .with_hidden([base_id])
            .all()
            .map_err(map_err)?;
        let mut new_hashes = Vec::new();
        for info in hidden.by_ref() {
            new_hashes.push(info.map_err(map_err)?.id.to_string());
        }
        let _ = base_hex;
        all.iter()
            .filter(|c| new_hashes.contains(&c.hash))
            .cloned()
            .collect()
    } else {
        all.clone()
    };
    let mut tags = Vec::new();
    if let Ok(platform) = repo.references().map_err(map_err)
        && let Ok(iter) = platform.tags().map_err(map_err)
    {
        for r in iter.flatten() {
            let name = r.name().as_bstr().to_str_lossy().into_owned();
            tags.push(name.trim_start_matches("refs/tags/").to_owned());
        }
    }
    let mut branches = Vec::new();
    if let Ok(platform) = repo.references().map_err(map_err)
        && let Ok(iter) = platform.local_branches().map_err(map_err)
    {
        for r in iter.flatten() {
            let name = r.name().as_bstr().to_str_lossy().into_owned();
            branches.push(name.trim_start_matches("refs/heads/").to_owned());
        }
    }
    tags.sort();
    branches.sort();
    Ok(History {
        head,
        files,
        tree,
        commits: all,
        new_commits,
        tags,
        branches,
    })
}
