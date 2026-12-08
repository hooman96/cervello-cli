use cervello_git::{Git, GitCmd, GitError};
use cervello_testkit::{repo_with_commit, state_fingerprint, write};

const ALLOWED: &[&str] =
    &["rev-parse", "merge-base", "diff", "ls-files", "ls-tree", "show", "grep", "status", "cat-file", "archive"];

fn every_variant() -> Vec<GitCmd> {
    vec![
        GitCmd::ShowToplevel,
        GitCmd::RevParse("HEAD".into()),
        GitCmd::MergeBase("HEAD".into(), "HEAD".into()),
        GitCmd::DiffNameStatus { base: "HEAD".into() },
        GitCmd::DiffPatch { base: "HEAD".into(), paths: vec!["app.py".into()] },
        GitCmd::DiffNewFile { path: "new.py".into() },
        GitCmd::UntrackedFiles,
        GitCmd::TrackedFiles { rev: "HEAD".into() },
        GitCmd::ShowFile { rev: "HEAD".into(), path: "app.py".into() },
        GitCmd::GrepWord { rev: "HEAD".into(), word: "add".into() },
        GitCmd::StatusPorcelain,
        GitCmd::ObjectSize { rev: "HEAD".into(), path: "app.py".into() },
        GitCmd::Archive { rev: "HEAD".into() },
    ]
}

#[test]
fn every_cmd_uses_allowlisted_subcommand() {
    for cmd in every_variant() {
        let args = cmd.args();
        assert!(ALLOWED.contains(&args[0].as_str()), "{cmd:?} → {args:?}");
    }
}

#[test]
fn diffs_disable_external_drivers() {
    for cmd in every_variant() {
        let args = cmd.args();
        if args[0] == "diff" {
            assert!(args.contains(&"--no-ext-diff".to_string()), "{args:?}");
            assert!(args.contains(&"--no-textconv".to_string()), "{args:?}");
        }
    }
}

#[test]
fn open_outside_repo_is_not_a_repo() {
    let dir = tempfile::tempdir().unwrap();
    assert!(matches!(Git::open(dir.path()), Err(GitError::NotARepo(_))));
}

#[test]
fn not_a_repo_error_shows_the_canonical_path() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("a");
    std::fs::create_dir(&sub).unwrap();
    let messy = dir.path().join("a/../a/.");
    let err = Git::open(&messy).expect_err("not a repo").to_string();
    let canonical = sub.canonicalize().unwrap();
    assert_eq!(err, format!("not a git repository: {}", canonical.display()));
}

#[test]
fn head_in_empty_repo_is_no_commits() {
    let dir = tempfile::tempdir().unwrap();
    cervello_testkit::git(dir.path(), &["init", "-q"]);
    let git = Git::open(dir.path()).unwrap();
    assert!(matches!(git.head(), Err(GitError::NoCommits)));
}

#[test]
fn open_subdir_resolves_toplevel() {
    let repo = repo_with_commit();
    write(repo.path(), "pkg/mod.py", "x = 1\n");
    let git = Git::open(&repo.path().join("pkg")).unwrap();
    assert_eq!(git.root().canonicalize().unwrap(), repo.path().canonicalize().unwrap());
}

#[test]
fn diff_new_file_accepts_exit_1() {
    let repo = repo_with_commit();
    write(repo.path(), "new.py", "print('hi')\n");
    let git = Git::open(repo.path()).unwrap();
    let diff = git.run_text(&GitCmd::DiffNewFile { path: "new.py".into() }).unwrap();
    assert!(diff.contains("+print('hi')"), "{diff}");
}

#[test]
fn grep_word_no_match_is_ok_empty() {
    let repo = repo_with_commit();
    let git = Git::open(repo.path()).unwrap();
    let out = git.run(&GitCmd::GrepWord { rev: git.head().unwrap(), word: "nothing_here".into() }).unwrap();
    assert!(out.is_empty());
}

#[test]
fn commands_leave_repo_state_untouched() {
    let repo = repo_with_commit();
    write(repo.path(), "app.py", "def add(a, b):\n    return a - b\n");
    write(repo.path(), "new.py", "print('hi')\n");
    let before = state_fingerprint(repo.path());
    let git = Git::open(repo.path()).unwrap();
    for cmd in every_variant() {
        let _ = git.run(&cmd);
    }
    assert_eq!(before, state_fingerprint(repo.path()));
}

#[test]
fn fsmonitor_hook_is_never_run() {
    let repo = repo_with_commit();
    let marker = repo.path().join("FSMONITOR_RAN");
    let script = repo.path().join(".git/fsm.sh");
    std::fs::write(&script, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
    std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    cervello_testkit::git(repo.path(), &["config", "core.fsmonitor", script.to_str().unwrap()]);
    write(repo.path(), "app.py", "x = 1\n");
    // A normal user `git status` (with index writes) activates the hook.
    std::process::Command::new("git").current_dir(repo.path()).args(["status"]).output().unwrap();
    assert!(marker.exists(), "precondition: git itself runs the fsmonitor hook");
    std::fs::remove_file(&marker).unwrap();
    let git = Git::open(repo.path()).unwrap();
    for cmd in every_variant() {
        let _ = git.run(&cmd);
    }
    assert!(!marker.exists(), "core.fsmonitor program was executed");
}

#[test]
fn archive_emits_a_tar_of_the_commit_without_touching_the_tree() {
    let repo = repo_with_commit();
    write(repo.path(), "app.py", "def add(a, b):\n    return a - b\n");
    let before = state_fingerprint(repo.path());
    let git = Git::open(repo.path()).unwrap();
    let tar = git.run(&GitCmd::Archive { rev: "HEAD".into() }).unwrap();
    assert_eq!(tar.len() % 512, 0, "tar is a whole number of blocks");
    let text = String::from_utf8_lossy(&tar);
    assert!(text.contains("app.py") && text.contains("return a + b"), "committed content, not the working tree");
    assert_eq!(before, state_fingerprint(repo.path()));
}
