//! A home written by cervello v0.1.1 (the last public release) keeps working.
//! `fixtures/v0.1.1-home` is what v0.1.1 left after `init --provider
//! anthropic`, `init --hooks advise` and one `review --provider mock`: its
//! user config, and its store as SQL (repository path replaced by @REPO@;
//! `PRAGMA user_version=4` added by hand, since `.dump` omits it).

use assert_cmd::Command;
use predicates::prelude::*;
use std::path::Path;

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/v0.1.1-home");

fn v011_home(repo: &Path) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    std::fs::copy(Path::new(FIXTURE).join("config.toml"), home.path().join("config.toml")).unwrap();
    let sql = std::fs::read_to_string(Path::new(FIXTURE).join("cervello.sql")).unwrap();
    let sql = sql.replace("@REPO@", repo.to_str().unwrap());
    rusqlite::Connection::open(home.path().join("cervello.db")).unwrap().execute_batch(&sql).unwrap();
    home
}

fn cervello(home: &Path, repo: &Path) -> Command {
    let mut c = Command::cargo_bin("cervello").unwrap();
    c.arg("--home").arg(home).arg("--repo").arg(repo).env_remove("CERVELLO_SERVER").env_remove("CERVELLO_TOKEN");
    c
}

#[test]
fn a_v011_home_keeps_working() {
    let repo = cervello_testkit::repo_with_commit();
    cervello_testkit::write(repo.path(), "app.py", "def add(a, b):\n    return a - b\n");
    let home = v011_home(repo.path());

    // The v0.1.1 user config is read: default provider and hook mode.
    cervello(home.path(), repo.path())
        .args(["models", "--json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("anthropic"));
    // The v0.1.1 store opens, takes new reviews and lists findings.
    cervello(home.path(), repo.path()).args(["review", "--provider", "mock", "--json"]).assert().success();
    cervello(home.path(), repo.path()).args(["findings", "--all", "--json"]).assert().success();
    // Config writes keep the v0.1.1 settings.
    cervello(home.path(), repo.path()).args(["init", "--provider", "mock"]).assert().success();
    let text = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
    assert!(text.contains("default_provider = \"mock\"") && text.contains("mode = \"advise\""), "{text}");
    // No login in a v0.1.1 home: the server commands say how to log in.
    cervello(home.path(), repo.path())
        .args(["session", "ses_1"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("cervello login"));
}
