use crate::{BlobStore, Git, GitCmd, GitError};
use cervello_contract::{
    CHECKPOINT_V1, ChangedFile, Checkpoint, ExcludedFile, ExclusionReason, FileStatus, now_rfc3339, sha256_hex,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

const BINARY_SNIFF_BYTES: usize = 8000;

#[derive(Debug, Clone)]
pub struct CheckpointOptions {
    /// Compare against `merge-base(base, HEAD)` instead of HEAD.
    pub base: Option<String>,
    pub max_file_bytes: u64,
    /// Extra gitignore-style patterns to leave out of the review.
    pub exclude: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum CheckpointError {
    #[error(transparent)]
    Git(#[from] GitError),
    #[error("unknown base ref: {0}")]
    UnknownRef(String),
    #[error("invalid review.exclude pattern {0}")]
    BadPattern(String),
    #[error("blob store: {0}")]
    Io(#[from] std::io::Error),
}

/// Paths whose contents must never be snapshotted, diffed or sent to a model.
pub fn is_secret_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    let secret_dir = |d: &str| matches!(d, "secrets" | ".ssh" | ".aws" | ".gnupg" | ".docker" | ".kube");
    lower.split('/').rev().skip(1).any(secret_dir)
        || name.starts_with(".env")
        || [".pem", ".key", ".p12", ".pfx", ".jks", ".tfvars"].iter().any(|ext| name.ends_with(ext))
        || ["id_rsa", "id_ed25519", "id_ecdsa", "credentials"].iter().any(|p| name.starts_with(p))
        || matches!(
            name,
            ".npmrc" | ".pypirc" | ".netrc" | ".git-credentials" | ".htpasswd" | "secrets.yaml" | "secrets.yml"
        )
        || name.ends_with(".tfstate")
        || name.ends_with(".tfstate.backup")
        || name.starts_with("kubeconfig")
        || (name.contains("service-account") || name.contains("service_account")) && name.ends_with(".json")
}

const IGNORED_FILES: &[&str] = &[
    "cargo.lock",
    "package-lock.json",
    "npm-shrinkwrap.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "bun.lockb",
    "poetry.lock",
    "pipfile.lock",
    "uv.lock",
    "composer.lock",
    "gemfile.lock",
    "go.sum",
    "flake.lock",
];
const IGNORED_DIRS: &[&str] = &["node_modules", "vendor", ".venv", "venv", "__pycache__", ".next", ".turbo"];
const IGNORED_SUFFIXES: &[&str] = &[".min.js", ".min.css", ".map"];

/// Lockfiles, vendored dependencies and minified output: large, machine
/// written, and noise to a reviewer. Left out of every review.
pub fn is_default_ignored(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    IGNORED_FILES.contains(&name)
        || IGNORED_SUFFIXES.iter().any(|s| name.ends_with(s))
        || lower.split('/').rev().skip(1).any(|d| IGNORED_DIRS.contains(&d))
}

/// gitignore-style matching: a pattern without `/` matches the file name
/// anywhere; with `/` it matches the repo-relative path; `dir/` means `dir/**`.
struct Excluder {
    by_name: globset::GlobSet,
    by_path: globset::GlobSet,
}

impl Excluder {
    fn new(patterns: &[String]) -> Result<Self, CheckpointError> {
        let mut by_name = globset::GlobSetBuilder::new();
        let mut by_path = globset::GlobSetBuilder::new();
        for raw in patterns {
            let pat = raw.trim().trim_start_matches('/');
            if pat.is_empty() {
                continue;
            }
            let pat = if pat.ends_with('/') { format!("{pat}**") } else { pat.to_string() };
            let glob = globset::GlobBuilder::new(&pat)
                .literal_separator(true)
                .build()
                .map_err(|e| CheckpointError::BadPattern(format!("{raw:?}: {e}")))?;
            if pat.contains('/') {
                by_path.add(glob);
            } else {
                by_name.add(glob);
            }
        }
        let built = |b: globset::GlobSetBuilder| b.build().map_err(|e| CheckpointError::BadPattern(e.to_string()));
        Ok(Self { by_name: built(by_name)?, by_path: built(by_path)? })
    }

    fn matches(&self, path: &str) -> bool {
        let name = path.rsplit('/').next().unwrap_or(path);
        self.by_path.is_match(path) || self.by_name.is_match(name)
    }
}

/// Cervello's own config directory is never part of a review.
pub fn is_tool_path(path: &str) -> bool {
    path == ".cervello" || path.starts_with(".cervello/")
}

/// Deterministic id: identical base + content ⇒ identical checkpoint.
pub fn checkpoint_id(base_commit: &str, files: &[ChangedFile]) -> String {
    let mut sorted: Vec<&ChangedFile> = files.iter().collect();
    sorted.sort_by(|a, b| a.path.cmp(&b.path));
    let mut text = format!("{base_commit}\n");
    for f in sorted {
        let status = match f.status {
            FileStatus::Added => "A",
            FileStatus::Modified => "M",
            FileStatus::Deleted => "D",
        };
        text.push_str(&format!("{}\0{status}\0{}\n", f.path, f.content_sha256.as_deref().unwrap_or("-")));
    }
    sha256_hex(text.as_bytes())
}

pub(crate) fn split_z(out: &[u8]) -> Vec<String> {
    out.split(|&b| b == 0).filter(|s| !s.is_empty()).map(|s| String::from_utf8_lossy(s).into_owned()).collect()
}

fn parse_name_status(out: &[u8]) -> BTreeMap<String, FileStatus> {
    let parts = split_z(out);
    let mut map = BTreeMap::new();
    for pair in parts.chunks(2) {
        if let [status, path] = pair {
            let s = match status.chars().next() {
                Some('A') => FileStatus::Added,
                Some('D') => FileStatus::Deleted,
                _ => FileStatus::Modified,
            };
            map.insert(path.clone(), s);
        }
    }
    map
}

/// Snapshot the working tree's changes without modifying the repository.
pub fn create_checkpoint(
    git: &Git,
    blobs: &BlobStore,
    opts: &CheckpointOptions,
) -> Result<Checkpoint, CheckpointError> {
    let head = git.head()?;
    let base_commit = match &opts.base {
        None => head.clone(),
        Some(r) => {
            let base = git.resolve(r).map_err(|_| CheckpointError::UnknownRef(r.clone()))?;
            git.run_text(&GitCmd::MergeBase(base, head.clone()))?.trim().to_string()
        }
    };

    let excluder = Excluder::new(&opts.exclude)?;
    let mut entries = parse_name_status(&git.run(&GitCmd::DiffNameStatus { base: base_commit.clone() })?);
    let untracked: BTreeSet<String> = split_z(&git.run(&GitCmd::UntrackedFiles)?).into_iter().collect();
    for path in &untracked {
        entries.entry(path.clone()).or_insert(FileStatus::Added);
    }

    let mut files = Vec::new();
    let mut excluded = Vec::new();
    let mut diff_tracked = Vec::new();
    let mut diff_new = Vec::new();
    for (path, status) in entries {
        if is_tool_path(&path) {
            continue;
        }
        if is_secret_path(&path) {
            excluded.push(ExcludedFile { path, reason: ExclusionReason::Secret });
            continue;
        }
        if is_default_ignored(&path) || excluder.matches(&path) {
            excluded.push(ExcludedFile { path, reason: ExclusionReason::Ignored });
            continue;
        }
        if status == FileStatus::Deleted {
            // The whole old content would land in the diff, so the size limit
            // applies to deletions too; the size comes from the object store.
            let size = git
                .run_text(&GitCmd::ObjectSize { rev: base_commit.clone(), path: path.clone() })
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok());
            match size {
                Some(n) if n <= opts.max_file_bytes => {}
                Some(_) => {
                    excluded.push(ExcludedFile { path, reason: ExclusionReason::TooLarge });
                    continue;
                }
                None => {
                    excluded.push(ExcludedFile { path, reason: ExclusionReason::Unreadable });
                    continue;
                }
            }
            files.push(ChangedFile { path: path.clone(), status, content_sha256: None, size_bytes: 0 });
            diff_tracked.push(path);
            continue;
        }
        let full = git.root().join(&path);
        let reason = match fs::symlink_metadata(&full) {
            Ok(m) if m.file_type().is_symlink() => Some(ExclusionReason::Symlink),
            Ok(m) if !m.is_file() => Some(ExclusionReason::Unreadable),
            Ok(m) if m.len() > opts.max_file_bytes => Some(ExclusionReason::TooLarge),
            Ok(_) => None,
            Err(_) => Some(ExclusionReason::Unreadable),
        };
        if let Some(reason) = reason {
            excluded.push(ExcludedFile { path, reason });
            continue;
        }
        let Ok(bytes) = fs::read(&full) else {
            excluded.push(ExcludedFile { path, reason: ExclusionReason::Unreadable });
            continue;
        };
        if bytes.iter().take(BINARY_SNIFF_BYTES).any(|&b| b == 0) {
            excluded.push(ExcludedFile { path, reason: ExclusionReason::Binary });
            continue;
        }
        let sha = blobs.put(&bytes)?;
        files.push(ChangedFile {
            path: path.clone(),
            status,
            content_sha256: Some(sha),
            size_bytes: bytes.len() as u64,
        });
        if untracked.contains(&path) { diff_new.push(path) } else { diff_tracked.push(path) }
    }

    let mut diff = String::new();
    if !diff_tracked.is_empty() {
        diff.push_str(&git.run_text(&GitCmd::DiffPatch { base: base_commit.clone(), paths: diff_tracked })?);
    }
    for path in diff_new {
        diff.push_str(&git.run_text(&GitCmd::DiffNewFile { path })?);
    }

    Ok(Checkpoint {
        schema_version: CHECKPOINT_V1.into(),
        id: checkpoint_id(&base_commit, &files),
        repo_root: git.root().display().to_string(),
        head_commit: head,
        base_commit,
        base_ref: opts.base.clone(),
        files,
        excluded,
        diff,
        created_at: now_rfc3339(),
    })
}
