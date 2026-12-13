use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use cerno_kernel::primitives::RepoRelPath;
use gix::bstr::ByteSlice;
use gix::index::entry::{Mode as IndexMode, Stage};
use gix::objs::tree::EntryKind;
use gix::status::UntrackedFiles;
use gix::status::index_worktree::Item as WorktreeItem;
use thiserror::Error;

/// Hard size cap per file (1 MiB) to prevent memory exhaustion on generated bundles or blobs.
pub const MAX_FILE_BYTES: usize = 1024 * 1024;

pub const RESOLUTIONS_REL_PATH: &str = ".cerno/resolutions.jsonl";

#[derive(Debug, Error)]
pub enum GitError {
    #[error("failed to discover Git repository")]
    NotAGitRepository,
    #[error("failed to resolve base revision")]
    InvalidRevision,
    #[error("unmerged conflict stage detected in Git index")]
    MergeConflict,
    #[error("failed to inspect Git repository state")]
    RepositoryReadFailed,
    #[error("repository has no working tree")]
    BareRepository,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChangedFilePayload {
    Content {
        before: Option<Vec<u8>>,
        after: Vec<u8>,
        is_untracked: bool,
    },
    BinaryOrTooLarge,
    Submodule,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangedFile {
    pub path: RepoRelPath,
    pub payload: ChangedFilePayload,
}

#[derive(Clone, Debug)]
pub struct GitSnapshot {
    pub repo_root: PathBuf,
    pub changed_files: Vec<ChangedFile>,
    pub resolutions_bytes: Option<Vec<u8>>,
}

#[derive(Copy, Clone, Debug)]
struct TreeEntryInfo {
    id: gix::ObjectId,
    is_submodule: bool,
}

fn collect_tree_entries(
    repo: &gix::Repository,
    tree_id: gix::ObjectId,
) -> Result<BTreeMap<String, TreeEntryInfo>, GitError> {
    let mut out = BTreeMap::new();
    let mut stack: Vec<(String, gix::ObjectId)> = vec![(String::new(), tree_id)];

    while let Some((prefix, current_id)) = stack.pop() {
        let obj = repo
            .find_object(current_id)
            .map_err(|_| GitError::RepositoryReadFailed)?;
        let tree = obj
            .try_into_tree()
            .map_err(|_| GitError::RepositoryReadFailed)?;
        for entry_res in tree.iter() {
            let entry = entry_res.map_err(|_| GitError::RepositoryReadFailed)?;
            let name = entry.filename().to_str_lossy();
            let rel = if prefix.is_empty() {
                name.into_owned()
            } else {
                format!("{prefix}/{name}")
            };
            match entry.mode().kind() {
                EntryKind::Tree => {
                    stack.push((rel, entry.object_id()));
                }
                EntryKind::Blob | EntryKind::BlobExecutable => {
                    out.insert(
                        rel,
                        TreeEntryInfo {
                            id: entry.object_id(),
                            is_submodule: false,
                        },
                    );
                }
                EntryKind::Commit => {
                    out.insert(
                        rel,
                        TreeEntryInfo {
                            id: entry.object_id(),
                            is_submodule: true,
                        },
                    );
                }
                EntryKind::Link => {}
            }
        }
    }

    Ok(out)
}

fn read_blob_capped(
    repo: &gix::Repository,
    id: gix::ObjectId,
) -> Result<Option<Vec<u8>>, GitError> {
    let header = repo
        .find_header(id)
        .map_err(|_| GitError::RepositoryReadFailed)?;
    if usize::try_from(header.size()).unwrap_or(usize::MAX) > MAX_FILE_BYTES {
        return Ok(None);
    }
    let obj = repo
        .find_object(id)
        .map_err(|_| GitError::RepositoryReadFailed)?;
    let bytes = obj.detach().data;
    if bytes.len() > MAX_FILE_BYTES || bytes.contains(&0) {
        return Ok(None);
    }
    Ok(Some(bytes))
}

enum WorktreeRead {
    Skip,
    BinaryOrTooLarge,
    Content(Vec<u8>),
}

fn read_worktree_file_capped(path: &Path) -> Result<WorktreeRead, GitError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(WorktreeRead::Skip),
        Err(_) => return Err(GitError::RepositoryReadFailed),
    };
    if !meta.file_type().is_file() {
        return Ok(WorktreeRead::Skip);
    }
    if usize::try_from(meta.len()).unwrap_or(usize::MAX) > MAX_FILE_BYTES {
        return Ok(WorktreeRead::BinaryOrTooLarge);
    }
    let bytes = fs::read(path).map_err(|_| GitError::RepositoryReadFailed)?;
    if bytes.len() > MAX_FILE_BYTES || bytes.contains(&0) {
        return Ok(WorktreeRead::BinaryOrTooLarge);
    }
    Ok(WorktreeRead::Content(bytes))
}

fn read_raw_blob_for_ledger(
    repo: &gix::Repository,
    id: gix::ObjectId,
) -> Result<Vec<u8>, GitError> {
    let header = repo
        .find_header(id)
        .map_err(|_| GitError::RepositoryReadFailed)?;
    if usize::try_from(header.size()).unwrap_or(usize::MAX) > MAX_FILE_BYTES {
        return Err(GitError::RepositoryReadFailed);
    }
    let obj = repo
        .find_object(id)
        .map_err(|_| GitError::RepositoryReadFailed)?;
    Ok(obj.detach().data)
}

fn load_index_entries(
    repo: &gix::Repository,
) -> Result<BTreeMap<String, (gix::ObjectId, IndexMode)>, GitError> {
    let index = repo
        .index_or_empty()
        .map_err(|_| GitError::RepositoryReadFailed)?;
    let mut map = BTreeMap::new();
    for entry in index.entries() {
        if entry.stage() != Stage::Unconflicted {
            return Err(GitError::MergeConflict);
        }
        let path_bytes = entry.path(&index);
        let rel = path_bytes.to_str_lossy().into_owned();
        map.insert(rel, (entry.id, entry.mode));
    }
    Ok(map)
}

/// Collects staged changes (`HEAD` tree vs Git index) strictly from Git index blob objects.
/// Never reads working tree source files, preventing partial-staging drift (`jev-lint` L6).
pub fn collect_staged(cwd: &Path) -> Result<GitSnapshot, GitError> {
    let repo = gix::discover(cwd).map_err(|_| GitError::NotAGitRepository)?;
    let repo_root = repo
        .workdir()
        .ok_or(GitError::BareRepository)?
        .to_path_buf();

    let before_map = match repo.head_tree_id() {
        Ok(tree_id) => collect_tree_entries(&repo, tree_id.detach())?,
        Err(_) => BTreeMap::new(),
    };

    let after_map = load_index_entries(&repo)?;

    let resolutions_bytes = if let Some((oid, mode)) = after_map.get(RESOLUTIONS_REL_PATH)
        && matches!(*mode, IndexMode::FILE | IndexMode::FILE_EXECUTABLE)
    {
        Some(read_raw_blob_for_ledger(&repo, *oid)?)
    } else {
        None
    };

    let mut changed_files = Vec::new();
    for (rel, (after_oid, after_mode)) in &after_map {
        if *after_mode == IndexMode::SYMLINK {
            continue;
        }
        let Ok(repo_rel) = RepoRelPath::try_new(rel) else {
            continue;
        };

        let before_entry = before_map.get(rel);
        if before_entry.is_some_and(|b| b.id == *after_oid) {
            continue;
        }

        if *after_mode == IndexMode::COMMIT {
            changed_files.push(ChangedFile {
                path: repo_rel,
                payload: ChangedFilePayload::Submodule,
            });
            continue;
        }

        if !matches!(*after_mode, IndexMode::FILE | IndexMode::FILE_EXECUTABLE) {
            continue;
        }

        let Some(after_bytes) = read_blob_capped(&repo, *after_oid)? else {
            changed_files.push(ChangedFile {
                path: repo_rel,
                payload: ChangedFilePayload::BinaryOrTooLarge,
            });
            continue;
        };

        let before_bytes = match before_entry {
            Some(b) if !b.is_submodule => read_blob_capped(&repo, b.id)?,
            _ => None,
        };

        changed_files.push(ChangedFile {
            path: repo_rel,
            payload: ChangedFilePayload::Content {
                before: before_bytes,
                after: after_bytes,
                is_untracked: false,
            },
        });
    }

    Ok(GitSnapshot {
        repo_root,
        changed_files,
        resolutions_bytes,
    })
}

/// Collects changes between `<rev>` tree and the current working tree, including non-ignored
/// untracked files so coverage matches `jigu`'s `worktreeTreeHash` scope.
pub fn collect_base(cwd: &Path, rev: &str) -> Result<GitSnapshot, GitError> {
    let repo = gix::discover(cwd).map_err(|_| GitError::NotAGitRepository)?;
    let repo_root = repo
        .workdir()
        .ok_or(GitError::BareRepository)?
        .to_path_buf();

    let rev_obj = repo
        .rev_parse_single(rev)
        .map_err(|_| GitError::InvalidRevision)?;
    let commit = rev_obj
        .object()
        .map_err(|_| GitError::InvalidRevision)?
        .peel_to_commit()
        .map_err(|_| GitError::InvalidRevision)?;
    let tree_id = commit.tree_id().map_err(|_| GitError::InvalidRevision)?;
    let before_map = collect_tree_entries(&repo, tree_id.detach())?;

    let index_map = load_index_entries(&repo)?;

    let mut worktree_dirty: BTreeSet<String> = BTreeSet::new();
    let mut untracked_files: BTreeSet<String> = BTreeSet::new();

    let status_platform = repo
        .status(gix::progress::Discard)
        .map_err(|_| GitError::RepositoryReadFailed)?
        .untracked_files(UntrackedFiles::Files);

    let iter = status_platform
        .into_index_worktree_iter(Vec::new())
        .map_err(|_| GitError::RepositoryReadFailed)?;

    for item_res in iter {
        let item = item_res.map_err(|_| GitError::RepositoryReadFailed)?;
        match item {
            WorktreeItem::Modification { rela_path, .. } => {
                worktree_dirty.insert(rela_path.to_str_lossy().into_owned());
            }
            WorktreeItem::DirectoryContents { entry, .. } => {
                if matches!(entry.status, gix::dir::entry::Status::Untracked)
                    && matches!(entry.disk_kind, Some(gix::dir::entry::Kind::File))
                {
                    untracked_files.insert(entry.rela_path.to_str_lossy().into_owned());
                }
            }
            WorktreeItem::Rewrite { dirwalk_entry, .. } => {
                if matches!(dirwalk_entry.disk_kind, Some(gix::dir::entry::Kind::File)) {
                    untracked_files.insert(dirwalk_entry.rela_path.to_str_lossy().into_owned());
                }
            }
        }
    }

    let ledger_path = repo_root.join(RESOLUTIONS_REL_PATH);
    let resolutions_bytes = match fs::symlink_metadata(&ledger_path) {
        Ok(m) if m.file_type().is_file() => {
            if usize::try_from(m.len()).unwrap_or(usize::MAX) > MAX_FILE_BYTES {
                return Err(GitError::RepositoryReadFailed);
            }
            Some(fs::read(&ledger_path).map_err(|_| GitError::RepositoryReadFailed)?)
        }
        Ok(_) => None,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return Err(GitError::RepositoryReadFailed),
    };

    let mut all_paths: BTreeSet<String> = BTreeSet::new();
    for k in index_map.keys() {
        all_paths.insert(k.clone());
    }
    for k in &untracked_files {
        all_paths.insert(k.clone());
    }

    let mut changed_files = Vec::new();
    for rel in all_paths {
        let Ok(repo_rel) = RepoRelPath::try_new(&rel) else {
            continue;
        };

        let is_untracked = untracked_files.contains(&rel);
        let index_entry = index_map.get(&rel);
        let before_entry = before_map.get(&rel);

        if let Some((_, mode)) = index_entry {
            if *mode == IndexMode::SYMLINK {
                continue;
            }
            if *mode == IndexMode::COMMIT {
                if before_entry.is_none_or(|b| !b.is_submodule) || worktree_dirty.contains(&rel) {
                    changed_files.push(ChangedFile {
                        path: repo_rel,
                        payload: ChangedFilePayload::Submodule,
                    });
                }
                continue;
            }
        }

        // Fast skip: tracked file unchanged between `<rev>`, index, and working tree.
        if !is_untracked
            && !worktree_dirty.contains(&rel)
            && let (Some((idx_oid, _)), Some(b)) = (index_entry, before_entry)
            && *idx_oid == b.id
        {
            continue;
        }

        let full_path = repo_root.join(&rel);
        let after_bytes = match read_worktree_file_capped(&full_path)? {
            WorktreeRead::Skip => continue,
            WorktreeRead::BinaryOrTooLarge => {
                changed_files.push(ChangedFile {
                    path: repo_rel,
                    payload: ChangedFilePayload::BinaryOrTooLarge,
                });
                continue;
            }
            WorktreeRead::Content(bytes) => bytes,
        };

        let before_bytes = match before_entry {
            Some(b) if !b.is_submodule => read_blob_capped(&repo, b.id)?,
            _ => None,
        };

        if before_bytes.as_deref() == Some(after_bytes.as_slice()) {
            continue;
        }

        changed_files.push(ChangedFile {
            path: repo_rel,
            payload: ChangedFilePayload::Content {
                before: before_bytes,
                after: after_bytes,
                is_untracked,
            },
        });
    }

    Ok(GitSnapshot {
        repo_root,
        changed_files,
        resolutions_bytes,
    })
}
