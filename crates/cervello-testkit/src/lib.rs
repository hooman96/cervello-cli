//! Test helpers shared by cervello crates: temp git repos and a fingerprint of
//! repo state used to prove reviews never modify the user's tree.

use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

/// Run git in `dir`, panicking on failure; returns stdout.
pub fn git(dir: &Path, args: &[&str]) -> String {
    let out =
        Command::new("git").current_dir(dir).env("GIT_OPTIONAL_LOCKS", "0").args(args).output().expect("spawn git");
    assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Write `content` to `dir/rel`, creating parent directories.
pub fn write(dir: &Path, rel: &str, content: impl AsRef<[u8]>) {
    let path = dir.join(rel);
    fs::create_dir_all(path.parent().expect("rel has a parent")).unwrap();
    fs::write(path, content).unwrap();
}

fn init(dir: &Path) {
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "user.email", "test@example.com"]);
    git(dir, &["config", "user.name", "test"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
}

/// A repo on `main` with one commit containing `app.py`.
pub fn repo_with_commit() -> TempDir {
    let td = tempfile::tempdir().unwrap();
    init(td.path());
    write(td.path(), "app.py", "def add(a, b):\n    return a + b\n");
    git(td.path(), &["add", "."]);
    git(td.path(), &["commit", "-q", "-m", "init"]);
    td
}

/// Copy `pre` into a fresh repo and commit it, then overlay `change` (uncommitted).
pub fn repo_from(pre: &Path, change: Option<&Path>) -> TempDir {
    let td = tempfile::tempdir().unwrap();
    init(td.path());
    copy_tree(pre, td.path());
    git(td.path(), &["add", "."]);
    git(td.path(), &["commit", "-q", "-m", "pre"]);
    if let Some(change) = change {
        copy_tree(change, td.path());
    }
    td
}

pub fn copy_tree(src: &Path, dest: &Path) {
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let to = dest.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            fs::create_dir_all(&to).unwrap();
            copy_tree(&entry.path(), &to);
        } else {
            // Rewrite rather than fs::copy: on macOS fs::copy preserves mtime,
            // so a same-size overlay can look unchanged to git's stat check.
            fs::write(to, fs::read(entry.path()).unwrap()).unwrap();
        }
    }
}

/// sha256 over the index bytes, HEAD and porcelain status (no optional locks).
pub fn state_fingerprint(dir: &Path) -> String {
    let index = fs::read(dir.join(".git/index")).unwrap_or_default();
    let mut h = Sha256::new();
    h.update(&index);
    h.update(git(dir, &["rev-parse", "HEAD"]));
    h.update(git(dir, &["status", "--porcelain=v1", "-z", "--untracked-files=all"]));
    hex::encode(h.finalize())
}
