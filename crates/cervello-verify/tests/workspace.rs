use cervello_git::{BlobStore, CheckpointOptions, Git, create_checkpoint};
use cervello_testkit::{git, repo_with_commit, state_fingerprint, write};
use cervello_verify::{MAX_WORKSPACE_BYTES, Workspace, materialize, tar_listing};
use std::fs;

#[test]
fn workspace_is_the_checkpoint_without_secrets_and_the_tree_is_untouched() {
    let repo = repo_with_commit();
    let r = repo.path();
    // Committed at HEAD: ordinary files, a tracked secret, a secrets dir, a file to delete, a symlink.
    write(r, "lib/util.py", "X = 1\n");
    write(r, "old.py", "gone = True\n");
    write(r, ".env", "SECRET=committed-hunter2\n");
    write(r, "config/secrets/token.txt", "tok-committed\n");
    std::os::unix::fs::symlink("/etc/hosts", r.join("hosts-link")).unwrap();
    git(r, &["add", "."]);
    git(r, &["commit", "-q", "-m", "more"]);
    // Working-tree change: modified, added, deleted, plus an untracked secret and tool config.
    write(r, "app.py", "def add(a, b):\n    return a - b\n");
    write(r, "lib/new.py", "Y = 2\n");
    fs::remove_file(r.join("old.py")).unwrap();
    write(r, ".env.local", "SECRET=untracked-hunter2\n");
    write(r, ".cervello/config.toml", "default_provider = \"mock\"\n");

    let home = tempfile::tempdir().unwrap();
    let g = Git::open(r).unwrap();
    let blobs = BlobStore::new(home.path().join("blobs")).unwrap();
    let opts = CheckpointOptions { base: None, max_file_bytes: 1 << 20, exclude: vec![] };
    let cp = create_checkpoint(&g, &blobs, &opts).unwrap();
    let before = state_fingerprint(r);

    let ws = materialize(&g, &blobs, &cp).unwrap();
    assert_eq!(ws.read("app.py").as_deref(), Some("def add(a, b):\n    return a - b\n"));
    assert_eq!(ws.read("lib/util.py").as_deref(), Some("X = 1\n"));
    assert_eq!(ws.read("lib/new.py").as_deref(), Some("Y = 2\n"));
    assert!(ws.read("old.py").is_none(), "deleted files are deleted");
    for hidden in [".env", ".env.local", "config/secrets/token.txt", ".cervello/config.toml", "hosts-link"] {
        assert!(ws.read(hidden).is_none(), "{hidden} must not be in the workspace");
    }

    // The tar shipped to a container: regular files only, no secrets, no links, no escapes.
    let tar = ws.to_tar();
    let entries = tar_listing(&tar).unwrap();
    assert_eq!(entries.len(), ws.len());
    for (path, regular, data) in &entries {
        assert!(regular, "{path} is a regular file");
        assert!(!path.starts_with('/') && !path.split('/').any(|c| c == ".." || c == "."), "{path}");
        let text = String::from_utf8_lossy(data);
        assert!(!text.contains("hunter2") && !text.contains("tok-committed"), "no secret content in {path}");
    }
    let paths: Vec<&str> = entries.iter().map(|(p, _, _)| p.as_str()).collect();
    assert!(paths.contains(&"app.py") && paths.contains(&"lib/new.py"), "{paths:?}");
    assert!(!paths.contains(&"hosts-link"));

    assert_eq!(before, state_fingerprint(r), "materializing must not modify the repository");
    let _ = fs::metadata(r);
}

#[test]
fn rejects_paths_that_escape_the_workspace() {
    let mut ws = Workspace::empty();
    for bad in ["../evil.py", "/abs.py", "a/../../b.py", "", "a\\b.py", "nul\0.py", "./x.py"] {
        assert!(ws.write(bad, "x").is_err(), "{bad:?}");
    }
    assert!(ws.write("ok/fine.py", "x").is_ok());
    assert_eq!(ws.paths().collect::<Vec<_>>(), vec!["ok/fine.py"]);
}

#[test]
fn with_file_leaves_the_pristine_workspace_untouched() {
    let mut ws = Workspace::empty();
    ws.write("app.py", "orig").unwrap();
    let run = ws.with_file("test_x.py", "t").unwrap();
    let run2 = ws.with_file("app.py", "replaced").unwrap();
    assert_eq!(ws.paths().collect::<Vec<_>>(), vec!["app.py"]);
    assert_eq!(ws.read("app.py").as_deref(), Some("orig"));
    assert_eq!(run.paths().collect::<Vec<_>>(), vec!["app.py", "test_x.py"]);
    assert_eq!(run2.read("app.py").as_deref(), Some("replaced"));
}

#[test]
fn oversized_workspaces_are_refused() {
    let mut ws = Workspace::empty();
    let big = vec![b'x'; MAX_WORKSPACE_BYTES / 2 + 1];
    ws.write("a.bin", &big).unwrap();
    assert!(ws.write("b.bin", &big).is_err());
    ws.write("a.bin", "small").unwrap();
    ws.write("b.bin", &big).unwrap();
}

#[test]
fn the_tar_round_trips_through_the_system_tar() {
    let mut ws = Workspace::empty();
    let long = format!("{}/deep_module.py", ["segment"; 20].join("/"));
    ws.write("app.py", "A = 1\n").unwrap();
    ws.write(&long, "B = 2\n").unwrap();
    ws.write("pkg/ünïcode.py", "C = 3\n").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let tar_path = dir.path().join("ws.tar");
    fs::write(&tar_path, ws.to_tar()).unwrap();
    let out_dir = dir.path().join("out");
    fs::create_dir(&out_dir).unwrap();
    let st =
        std::process::Command::new("tar").args(["-x", "-f"]).arg(&tar_path).arg("-C").arg(&out_dir).status().unwrap();
    assert!(st.success());
    assert_eq!(fs::read_to_string(out_dir.join("app.py")).unwrap(), "A = 1\n");
    assert_eq!(fs::read_to_string(out_dir.join(&long)).unwrap(), "B = 2\n");
    assert_eq!(fs::read_to_string(out_dir.join("pkg/ünïcode.py")).unwrap(), "C = 3\n");
    let listed = tar_listing(&ws.to_tar()).unwrap();
    assert!(listed.iter().any(|(p, _, _)| p == &long));
}
