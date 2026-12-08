use crate::checkpoint::{is_secret_path, is_tool_path, split_z};
use crate::{BlobStore, Git, GitCmd};
use cervello_contract::{Checkpoint, FileStatus};
use regex::Regex;
use std::collections::BTreeSet;

/// Read-only view of the repository as captured by a checkpoint: changed files
/// come from the blob store, everything else from the checkpoint's HEAD commit.
/// Secret and excluded paths are invisible.
pub struct CheckpointView<'a> {
    git: &'a Git,
    blobs: &'a BlobStore,
    cp: &'a Checkpoint,
}

impl<'a> CheckpointView<'a> {
    pub fn new(git: &'a Git, blobs: &'a BlobStore, cp: &'a Checkpoint) -> Self {
        Self { git, blobs, cp }
    }

    fn hidden(&self, path: &str) -> bool {
        is_secret_path(path) || is_tool_path(path) || self.cp.excluded.iter().any(|e| e.path == path)
    }

    pub fn read(&self, path: &str) -> Option<String> {
        if self.hidden(path) {
            return None;
        }
        if let Some(f) = self.cp.files.iter().find(|f| f.path == path) {
            let sha = f.content_sha256.as_ref()?;
            return self.blobs.get(sha).ok().map(|b| String::from_utf8_lossy(&b).into_owned());
        }
        self.git
            .run(&GitCmd::ShowFile { rev: self.cp.head_commit.clone(), path: path.into() })
            .ok()
            .map(|b| String::from_utf8_lossy(&b).into_owned())
    }

    pub fn list(&self) -> Vec<String> {
        let mut set: BTreeSet<String> = self
            .git
            .run(&GitCmd::TrackedFiles { rev: self.cp.head_commit.clone() })
            .map(|out| split_z(&out).into_iter().collect())
            .unwrap_or_default();
        for f in &self.cp.files {
            match f.status {
                FileStatus::Deleted => set.remove(&f.path),
                _ => set.insert(f.path.clone()),
            };
        }
        set.into_iter().filter(|p| !self.hidden(p)).collect()
    }

    /// Whole-word fixed-string search: `(path, 1-based line)` across the view.
    pub fn grep_word(&self, word: &str) -> Vec<(String, u32)> {
        let changed: BTreeSet<&str> = self.cp.files.iter().map(|f| f.path.as_str()).collect();
        let mut hits = Vec::new();
        let head = &self.cp.head_commit;
        if let Ok(out) = self.git.run(&GitCmd::GrepWord { rev: head.clone(), word: word.into() }) {
            // Records look like `<rev>:<path>\0<line>\0<text>\n`.
            let prefix = format!("{head}:");
            for rec in String::from_utf8_lossy(&out).lines() {
                let Some(rest) = rec.strip_prefix(&prefix) else { continue };
                let mut parts = rest.splitn(3, '\0');
                let (Some(path), Some(line)) = (parts.next(), parts.next()) else { continue };
                if changed.contains(path) || self.hidden(path) {
                    continue;
                }
                if let Ok(n) = line.parse() {
                    hits.push((path.to_string(), n));
                }
            }
        }
        let re = Regex::new(&format!(r"\b{}\b", regex::escape(word))).expect("escaped word is a valid regex");
        for f in &self.cp.files {
            let Some(text) = self.read(&f.path) else { continue };
            for (i, l) in text.lines().enumerate() {
                if re.is_match(l) {
                    hits.push((f.path.clone(), i as u32 + 1));
                }
            }
        }
        hits
    }
}
