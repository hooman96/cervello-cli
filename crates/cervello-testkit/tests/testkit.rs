use cervello_testkit::*;

#[test]
fn repo_with_commit_has_head_and_clean_tree() {
    let repo = repo_with_commit();
    let head = git(repo.path(), &["rev-parse", "HEAD"]);
    assert_eq!(head.trim().len(), 40);
    assert_eq!(git(repo.path(), &["status", "--porcelain"]), "");
}

#[test]
fn state_fingerprint_is_stable_and_detects_edits() {
    let repo = repo_with_commit();
    let a = state_fingerprint(repo.path());
    assert_eq!(a, state_fingerprint(repo.path()));
    write(repo.path(), "app.py", "def add(a, b):\n    return a - b\n");
    assert_ne!(a, state_fingerprint(repo.path()));
}

#[test]
fn repo_from_overlays_change_uncommitted() {
    let src = tempfile::tempdir().unwrap();
    write(src.path(), "pre/m.py", "x = 1\n");
    write(src.path(), "change/m.py", "x = 2\n");
    let repo = repo_from(&src.path().join("pre"), Some(&src.path().join("change")));
    assert_eq!(git(repo.path(), &["status", "--porcelain"]).trim(), "M m.py");
}
