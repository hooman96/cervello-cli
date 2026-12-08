use cervello_contract::{ExclusionReason, FileStatus};
use cervello_git::{BlobStore, CheckpointError, CheckpointOptions, CheckpointView, Git, create_checkpoint};
use cervello_testkit::{git, repo_with_commit, state_fingerprint, write};
use tempfile::TempDir;

struct Fx {
    repo: TempDir,
    _home: TempDir,
    blobs: BlobStore,
}

fn fx() -> Fx {
    let home = tempfile::tempdir().unwrap();
    let blobs = BlobStore::new(home.path().join("blobs")).unwrap();
    Fx { repo: repo_with_commit(), _home: home, blobs }
}

fn opts() -> CheckpointOptions {
    CheckpointOptions { base: None, max_file_bytes: 1024, exclude: vec![] }
}

fn snap(f: &Fx, o: &CheckpointOptions) -> cervello_contract::Checkpoint {
    create_checkpoint(&Git::open(f.repo.path()).unwrap(), &f.blobs, o).unwrap()
}

#[test]
fn clean_tree_has_no_files() {
    let f = fx();
    let cp = snap(&f, &opts());
    assert!(cp.files.is_empty());
    assert!(cp.diff.is_empty());
    assert_eq!(cp.base_commit, cp.head_commit);
}

#[test]
fn captures_modified_staged_untracked() {
    let f = fx();
    let p = f.repo.path();
    write(p, "app.py", "def add(a, b):\n    return a - b\n");
    write(p, "staged.py", "S = 1\n");
    git(p, &["add", "staged.py"]);
    write(p, "new.py", "N = 2\n");
    let cp = snap(&f, &opts());
    let got: Vec<(&str, FileStatus)> = cp.files.iter().map(|f| (f.path.as_str(), f.status)).collect();
    assert_eq!(
        got,
        vec![("app.py", FileStatus::Modified), ("new.py", FileStatus::Added), ("staged.py", FileStatus::Added)]
    );
    assert!(cp.diff.contains("-    return a + b"));
    assert!(cp.diff.contains("+N = 2"));
    assert!(cp.diff.contains("+S = 1"));
}

#[test]
fn deleted_file_has_no_hash() {
    let f = fx();
    std::fs::remove_file(f.repo.path().join("app.py")).unwrap();
    let cp = snap(&f, &opts());
    assert_eq!(cp.files.len(), 1);
    assert_eq!(cp.files[0].status, FileStatus::Deleted);
    assert!(cp.files[0].content_sha256.is_none());
}

#[test]
fn deleted_oversized_file_is_excluded_not_diffed() {
    let f = fx();
    let p = f.repo.path();
    write(p, "big.txt", "BIGLINE\n".repeat(300));
    git(p, &["add", "big.txt"]);
    git(p, &["commit", "-q", "-m", "big"]);
    std::fs::remove_file(p.join("big.txt")).unwrap();
    std::fs::remove_file(p.join("app.py")).unwrap();
    let cp = snap(&f, &opts());
    let excluded: Vec<(&str, ExclusionReason)> = cp.excluded.iter().map(|e| (e.path.as_str(), e.reason)).collect();
    assert_eq!(excluded, vec![("big.txt", ExclusionReason::TooLarge)]);
    let files: Vec<&str> = cp.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(files, vec!["app.py"], "a small deleted file is still reviewed");
    assert!(!cp.diff.contains("BIGLINE"));
    assert!(cp.diff.contains("-def add"));
}

#[test]
fn secret_excluded_and_absent_from_diff() {
    let f = fx();
    write(f.repo.path(), ".env", "API_KEY=sk-super-secret\n");
    write(f.repo.path(), "keys/server.pem", "-----BEGIN-----\n");
    let cp = snap(&f, &opts());
    assert!(cp.files.is_empty());
    assert_eq!(cp.excluded.len(), 2);
    assert!(cp.excluded.iter().all(|e| e.reason == ExclusionReason::Secret));
    assert!(!cp.diff.contains("sk-super-secret"));
}

#[test]
fn oversized_binary_symlink_excluded() {
    let f = fx();
    let p = f.repo.path();
    write(p, "big.txt", "x".repeat(2048));
    write(p, "img.bin", [0u8, 1, 2, 3]);
    std::os::unix::fs::symlink("/etc/hosts", p.join("link.txt")).unwrap();
    let cp = snap(&f, &opts());
    let reasons: Vec<(&str, ExclusionReason)> = cp.excluded.iter().map(|e| (e.path.as_str(), e.reason)).collect();
    assert_eq!(
        reasons,
        vec![
            ("big.txt", ExclusionReason::TooLarge),
            ("img.bin", ExclusionReason::Binary),
            ("link.txt", ExclusionReason::Symlink)
        ]
    );
    assert!(cp.files.is_empty());
}

#[test]
fn same_state_same_id_edit_changes_id() {
    let f = fx();
    write(f.repo.path(), "app.py", "def add(a, b):\n    return a - b\n");
    let a = snap(&f, &opts());
    let b = snap(&f, &opts());
    assert_eq!(a.id, b.id);
    write(f.repo.path(), "app.py", "def add(a, b):\n    return a * b\n");
    assert_ne!(a.id, snap(&f, &opts()).id);
}

#[test]
fn base_ref_uses_merge_base() {
    let f = fx();
    let p = f.repo.path();
    let main_head = git(p, &["rev-parse", "HEAD"]).trim().to_string();
    git(p, &["checkout", "-q", "-b", "feature"]);
    write(p, "feature.py", "F = 1\n");
    git(p, &["add", "."]);
    git(p, &["commit", "-q", "-m", "feature"]);
    write(p, "wip.py", "W = 1\n");
    let cp = snap(&f, &CheckpointOptions { base: Some("main".into()), max_file_bytes: 1024, exclude: vec![] });
    assert_eq!(cp.base_commit, main_head);
    let paths: Vec<&str> = cp.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, vec!["feature.py", "wip.py"]);
}

#[test]
fn unknown_base_ref_errors() {
    let f = fx();
    let err = create_checkpoint(
        &Git::open(f.repo.path()).unwrap(),
        &f.blobs,
        &CheckpointOptions { base: Some("nope".into()), max_file_bytes: 1024, exclude: vec![] },
    )
    .unwrap_err();
    assert!(matches!(err, CheckpointError::UnknownRef(r) if r == "nope"));
}

#[test]
fn unicode_and_space_paths_captured() {
    let f = fx();
    write(f.repo.path(), "my dir/ünï.py", "U = 1\n");
    let cp = snap(&f, &opts());
    assert_eq!(cp.files[0].path, "my dir/ünï.py");
    assert!(cp.diff.contains("+U = 1"));
}

#[test]
fn latin1_file_is_text_and_read_lossily() {
    let f = fx();
    write(f.repo.path(), "legacy.py", b"NAME = 'caf\xe9'\n");
    let cp = snap(&f, &opts());
    assert_eq!(cp.files.len(), 1, "latin-1 must not be classed as binary");
    let git = Git::open(f.repo.path()).unwrap();
    let view = CheckpointView::new(&git, &f.blobs, &cp);
    assert!(view.read("legacy.py").unwrap().starts_with("NAME = 'caf"));
}

#[test]
fn view_reads_snapshot_not_live_file() {
    let f = fx();
    write(f.repo.path(), "app.py", "SNAPSHOT = 1\n");
    let cp = snap(&f, &opts());
    write(f.repo.path(), "app.py", "LATER = 2\n");
    let git = Git::open(f.repo.path()).unwrap();
    let view = CheckpointView::new(&git, &f.blobs, &cp);
    assert_eq!(view.read("app.py").unwrap(), "SNAPSHOT = 1\n");
}

#[test]
fn view_never_reads_secrets() {
    let f = fx();
    let p = f.repo.path();
    write(p, ".env.production", "TOKEN=abc\n");
    git(p, &["add", "-f", "."]);
    git(p, &["commit", "-q", "-m", "oops"]);
    let cp = snap(&f, &opts());
    let git = Git::open(p).unwrap();
    let view = CheckpointView::new(&git, &f.blobs, &cp);
    assert!(view.read(".env.production").is_none());
    assert!(!view.list().contains(&".env.production".to_string()));
    assert!(view.grep_word("TOKEN").is_empty());
}

#[test]
fn view_list_reflects_adds_and_deletes() {
    let f = fx();
    write(f.repo.path(), "new.py", "N = 1\n");
    std::fs::remove_file(f.repo.path().join("app.py")).unwrap();
    let cp = snap(&f, &opts());
    let git = Git::open(f.repo.path()).unwrap();
    let view = CheckpointView::new(&git, &f.blobs, &cp);
    assert_eq!(view.list(), vec!["new.py".to_string()]);
    assert!(view.read("app.py").is_none());
}

#[test]
fn grep_word_finds_call_sites_in_unchanged_and_changed_files() {
    let f = fx();
    let p = f.repo.path();
    write(p, "caller.py", "from app import add\nprint(add(1, 2))\n");
    git(p, &["add", "."]);
    git(p, &["commit", "-q", "-m", "caller"]);
    write(p, "app.py", "def add(a, b):\n    return a - b\n");
    write(p, "other.py", "x = add(3, 4)\n");
    let cp = snap(&f, &opts());
    let git = Git::open(p).unwrap();
    let view = CheckpointView::new(&git, &f.blobs, &cp);
    let mut hits = view.grep_word("add");
    hits.sort();
    assert_eq!(
        hits,
        vec![
            ("app.py".to_string(), 1),
            ("caller.py".to_string(), 1),
            ("caller.py".to_string(), 2),
            ("other.py".to_string(), 1)
        ]
    );
}

#[test]
fn working_tree_untouched() {
    let f = fx();
    let p = f.repo.path();
    write(p, "app.py", "def add(a, b):\n    return a - b\n");
    write(p, "new.py", "N = 1\n");
    write(p, ".env", "K=1\n");
    let before = state_fingerprint(p);
    let cp = snap(&f, &opts());
    let git = Git::open(p).unwrap();
    let view = CheckpointView::new(&git, &f.blobs, &cp);
    let _ = (view.list(), view.read("app.py"), view.grep_word("add"));
    assert_eq!(before, state_fingerprint(p));
}

#[test]
fn blob_store_rejects_non_hex_ids() {
    let home = tempfile::tempdir().unwrap();
    let blobs = BlobStore::new(home.path()).unwrap();
    let sha = blobs.put(b"hello").unwrap();
    assert_eq!(blobs.get(&sha).unwrap(), b"hello");
    assert!(blobs.get("../../etc/passwd").is_err());
}

#[test]
fn cervello_own_directory_is_ignored() {
    let f = fx();
    write(f.repo.path(), ".cervello/config.toml", "default_provider = \"mock\"\n");
    let cp = snap(&f, &opts());
    assert!(cp.files.is_empty() && cp.excluded.is_empty(), "{:?} {:?}", cp.files, cp.excluded);
    let git = Git::open(f.repo.path()).unwrap();
    assert!(CheckpointView::new(&git, &f.blobs, &cp).read(".cervello/config.toml").is_none());
}

#[test]
fn all_env_prefixed_files_are_secret() {
    let f = fx();
    write(f.repo.path(), ".envrc", "export AWS_SECRET=leak1\n");
    write(f.repo.path(), ".env_prod", "TOKEN=leak2\n");
    let cp = snap(&f, &opts());
    assert!(cp.files.is_empty(), "{:?}", cp.files);
    assert!(!cp.diff.contains("leak1") && !cp.diff.contains("leak2"));
}

#[test]
fn secret_directories_are_excluded() {
    let f = fx();
    for p in ["secrets/prod.yaml", ".aws/config", ".ssh/config", ".kube/config", "infra/prod.tfvars", "keystore.jks"] {
        write(f.repo.path(), p, "password: leak3\n");
    }
    let cp = snap(&f, &opts());
    assert!(cp.files.is_empty(), "{:?}", cp.files);
    assert_eq!(cp.excluded.len(), 6);
    assert!(!cp.diff.contains("leak3"));
}

#[test]
fn glob_named_file_does_not_pull_secret_diff() {
    let f = fx();
    let p = f.repo.path();
    write(p, "*", "star\n");
    write(p, ".env", "S=ORIGINAL\n");
    git(p, &["add", "-f", "."]);
    git(p, &["commit", "-q", "-m", "star"]);
    write(p, "*", "star2\n");
    write(p, ".env", "S=AGAIN\n");
    let cp = snap(&f, &opts());
    assert!(cp.diff.contains("+star2"));
    assert!(!cp.diff.contains("AGAIN"), "{}", cp.diff);
}

#[test]
fn user_diff_prefix_config_does_not_break_paths() {
    let f = fx();
    git(f.repo.path(), &["config", "diff.mnemonicPrefix", "true"]);
    git(f.repo.path(), &["config", "diff.noprefix", "true"]);
    write(f.repo.path(), "app.py", "def add(a, b):\n    return a - b\n");
    write(f.repo.path(), "new.py", "N = 1\n");
    let cp = snap(&f, &opts());
    assert!(cp.diff.contains("+++ b/app.py"), "{}", cp.diff);
    assert!(cp.diff.contains("+++ b/new.py"), "{}", cp.diff);
}

#[test]
fn lockfiles_and_vendored_paths_are_ignored_by_default() {
    let f = fx();
    let p = f.repo.path();
    for path in ["Cargo.lock", "package-lock.json", "web/yarn.lock", "node_modules/x/index.js", "static/app.min.js"] {
        write(p, path, "noise_value = 1\n");
    }
    write(p, "app.py", "def add(a, b):\n    return a - b\n");
    let cp = snap(&f, &opts());
    let kept: Vec<&str> = cp.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(kept, vec!["app.py"]);
    assert_eq!(cp.excluded.len(), 5);
    assert!(cp.excluded.iter().all(|e| e.reason == ExclusionReason::Ignored), "{:?}", cp.excluded);
    assert!(!cp.diff.contains("noise_value"));
}

#[test]
fn user_exclude_patterns_follow_gitignore_style() {
    let f = fx();
    let p = f.repo.path();
    for path in ["docs/guide.md", "tests/__snapshots__/x.snap", "generated/api.ts", "src/keep.ts", "src/docs.ts"] {
        write(p, path, "v = 1\n");
    }
    let o = CheckpointOptions { exclude: vec!["docs/**".into(), "*.snap".into(), "generated/".into()], ..opts() };
    let cp = snap(&f, &o);
    let kept: Vec<&str> = cp.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(kept, vec!["src/docs.ts", "src/keep.ts"]);
}

#[test]
fn invalid_exclude_pattern_is_an_error() {
    let f = fx();
    let o = CheckpointOptions { exclude: vec!["a[".into()], ..opts() };
    let err = create_checkpoint(&Git::open(f.repo.path()).unwrap(), &f.blobs, &o).unwrap_err();
    assert!(err.to_string().contains("a["), "{err}");
}
