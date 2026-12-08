//! Read-only git access. Only `GitCmd` variants can be executed, and every
//! variant is a read-only invocation: writing commands are unrepresentable.

use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("not a git repository: {0}")]
    NotARepo(String),
    #[error("repository has no commits yet; commit once before reviewing")]
    NoCommits,
    #[error("git {args} failed (exit {code}): {stderr}")]
    Failed { args: String, code: i32, stderr: String },
    #[error("failed to run git: {0}")]
    Spawn(#[from] std::io::Error),
    #[error("git is not installed or not on PATH")]
    NotInstalled,
}

#[derive(Debug, Clone)]
pub enum GitCmd {
    ShowToplevel,
    RevParse(String),
    MergeBase(String, String),
    DiffNameStatus {
        base: String,
    },
    DiffPatch {
        base: String,
        paths: Vec<String>,
    },
    DiffNewFile {
        path: String,
    },
    UntrackedFiles,
    TrackedFiles {
        rev: String,
    },
    ShowFile {
        rev: String,
        path: String,
    },
    GrepWord {
        rev: String,
        word: String,
    },
    StatusPorcelain,
    /// Size in bytes of `rev:path`, read from the object store (no checkout).
    ObjectSize {
        rev: String,
        path: String,
    },
    /// A tar of the tree at `rev` (read-only; used to materialize workspaces).
    Archive {
        rev: String,
    },
}

fn strs(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

impl GitCmd {
    pub fn args(&self) -> Vec<String> {
        // Pin prefixes so user `diff.noprefix` / `diff.mnemonicPrefix` cannot change headers.
        const DIFF_SAFE: [&str; 5] =
            ["--no-ext-diff", "--no-textconv", "--no-color", "--src-prefix=a/", "--dst-prefix=b/"];
        match self {
            GitCmd::ShowToplevel => strs(&["rev-parse", "--show-toplevel"]),
            GitCmd::RevParse(rev) => strs(&["rev-parse", "--verify", "--quiet", &format!("{rev}^{{commit}}")]),
            GitCmd::MergeBase(a, b) => strs(&["merge-base", a, b]),
            GitCmd::DiffNameStatus { base } => {
                let mut v = strs(&["diff", "--no-renames", "--name-status", "-z"]);
                v.extend(strs(&DIFF_SAFE));
                v.extend(strs(&[base, "--"]));
                v
            }
            GitCmd::DiffPatch { base, paths } => {
                let mut v = strs(&["diff", "--no-renames", "-U3"]);
                v.extend(strs(&DIFF_SAFE));
                v.extend(strs(&[base, "--"]));
                v.extend(paths.iter().cloned());
                v
            }
            GitCmd::DiffNewFile { path } => {
                let mut v = strs(&["diff", "--no-index"]);
                v.extend(strs(&DIFF_SAFE));
                v.extend(strs(&["--", "/dev/null", path]));
                v
            }
            GitCmd::UntrackedFiles => strs(&["ls-files", "--others", "--exclude-standard", "-z"]),
            GitCmd::TrackedFiles { rev } => strs(&["ls-tree", "-r", "--name-only", "-z", rev]),
            GitCmd::ShowFile { rev, path } => strs(&["show", &format!("{rev}:{path}")]),
            GitCmd::GrepWord { rev, word } => strs(&["grep", "-n", "-I", "-F", "-w", "-z", "-e", word, rev, "--"]),
            GitCmd::StatusPorcelain => strs(&["status", "--porcelain=v1", "-z", "--untracked-files=all"]),
            GitCmd::ObjectSize { rev, path } => strs(&["cat-file", "-s", &format!("{rev}:{path}")]),
            GitCmd::Archive { rev } => strs(&["archive", "--format=tar", rev]),
        }
    }

    /// `diff --no-index` and `grep` exit 1 for "differences" / "no match".
    fn ok_exit(&self, code: i32) -> bool {
        match self {
            GitCmd::DiffNewFile { .. } | GitCmd::GrepWord { .. } => code == 0 || code == 1,
            _ => code == 0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Git {
    root: PathBuf,
}

impl Git {
    /// Open the repository containing `path`, resolved to its toplevel.
    pub fn open(path: &Path) -> Result<Git, GitError> {
        let out = exec(path, &GitCmd::ShowToplevel).map_err(|e| match e {
            GitError::NotInstalled => e,
            _ => GitError::NotARepo(shown_path(path)),
        })?;
        let root = String::from_utf8_lossy(&out).trim().to_string();
        Ok(Git { root: PathBuf::from(root) })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn run(&self, cmd: &GitCmd) -> Result<Vec<u8>, GitError> {
        exec(&self.root, cmd)
    }

    pub fn run_text(&self, cmd: &GitCmd) -> Result<String, GitError> {
        Ok(String::from_utf8_lossy(&self.run(cmd)?).into_owned())
    }

    pub fn head(&self) -> Result<String, GitError> {
        self.resolve("HEAD").map_err(|e| match e {
            GitError::Failed { .. } => GitError::NoCommits,
            other => other,
        })
    }

    pub fn resolve(&self, rev: &str) -> Result<String, GitError> {
        Ok(self.run_text(&GitCmd::RevParse(rev.into()))?.trim().to_string())
    }
}

/// The path as the user should see it: canonical when it exists, so `.` or a
/// relative `--repo` names the directory that was actually checked.
fn shown_path(path: &Path) -> String {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf()).display().to_string()
}

/// Spawning reports `NotFound` both for a missing `git` binary and for a
/// missing working directory; only the first means git is not installed.
fn spawn_error(dir: &Path, e: std::io::Error) -> GitError {
    if e.kind() == std::io::ErrorKind::NotFound && dir.is_dir() { GitError::NotInstalled } else { GitError::Spawn(e) }
}

fn exec(dir: &Path, cmd: &GitCmd) -> Result<Vec<u8>, GitError> {
    let args = cmd.args();
    let out = Command::new("git")
        .current_dir(dir)
        .env("GIT_OPTIONAL_LOCKS", "0")
        // Paths are literal: a file named `*` must not match `.env`.
        .env("GIT_LITERAL_PATHSPECS", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .args(["-c", "core.quotepath=false", "-c", "core.fsmonitor=false"])
        .args(&args)
        .output()
        .map_err(|e| spawn_error(dir, e))?;
    let code = out.status.code().unwrap_or(-1);
    if cmd.ok_exit(code) {
        Ok(out.stdout)
    } else {
        Err(GitError::Failed {
            args: args.join(" "),
            code,
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        })
    }
}
