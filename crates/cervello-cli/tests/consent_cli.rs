//! I2: consent and turning the hook off need a human at a terminal.
//! I4: a repo's default C/D does not run without user consent.

use assert_cmd::Command;
use cervello_contract::{ReviewReport, Strategy};
use cervello_testkit::{repo_with_commit, write};
use std::path::Path;

fn cervello(repo: &Path, home: &Path) -> Command {
    let mut c = Command::cargo_bin("cervello").unwrap();
    c.arg("--home").arg(home).arg("--repo").arg(repo);
    c
}

#[test]
fn consent_and_hooks_off_refuse_without_a_terminal() {
    let (repo, home) = (repo_with_commit(), tempfile::tempdir().unwrap());
    for args in [&["init", "--consent", "execute"][..], &["init", "--hooks", "off"]] {
        let out =
            cervello(repo.path(), home.path()).args(args).write_stdin(format!("{}\nyes\n", "x")).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("ask the user to run") && err.contains("own terminal"), "{err}");
    }
    assert!(!home.path().join("config.toml").exists(), "nothing was granted");
    // There is one consent command; the global form is not a CLI option.
    cervello(repo.path(), home.path()).args(["init", "--consent", "docker"]).assert().code(2);
    // Turning the hook on needs no confirmation.
    cervello(repo.path(), home.path()).args(["init", "--hooks", "block"]).assert().success();
}

const MOCK: &str = r#"{"rules":[{"kind":"review.v2","text":"{\"findings\":[]}"}]}"#;

fn repo_defaulting_to(strategy: &str, home: &Path) -> tempfile::TempDir {
    let repo = repo_with_commit();
    write(home, "mock.json", MOCK);
    write(
        repo.path(),
        ".cervello/config.toml",
        format!(
            "default_provider = \"mock\"\n[review]\ndefault_strategy = \"{strategy}\"\n[providers.mock]\nkind = \"mock\"\n\
             fixture = \"{}\"\n",
            home.join("mock.json").display()
        ),
    );
    write(repo.path(), "app.py", "def add(a, b):\n    return a - b\n");
    repo
}

#[test]
fn repo_default_c_or_d_falls_back_to_b_without_consent() {
    for s in ["C", "D"] {
        let home = tempfile::tempdir().unwrap();
        let repo = repo_defaulting_to(s, home.path());
        let out = cervello(repo.path(), home.path()).args(["review", "--json"]).output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
        let r: ReviewReport = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(r.strategy, Strategy::B, "{s}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("using strategy B"), "warns");
    }
}

#[test]
fn explicit_strategy_typed_by_the_user_is_honored() {
    let home = tempfile::tempdir().unwrap();
    let repo = repo_defaulting_to("D", home.path());
    let out = cervello(repo.path(), home.path()).args(["review", "--json", "--strategy", "c"]).output().unwrap();
    let r: ReviewReport = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r.strategy, Strategy::C);
}
