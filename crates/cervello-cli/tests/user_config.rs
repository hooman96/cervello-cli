use assert_cmd::Command;
use cervello_testkit::repo_with_commit;

fn cervello(repo: &std::path::Path, home: &std::path::Path) -> Command {
    let mut c = Command::cargo_bin("cervello").unwrap();
    c.arg("--home").arg(home).arg("--repo").arg(repo);
    c
}

/// `init --hooks` writes only the user config (consent and `--hooks off`
/// need a terminal; see consent_cli.rs).
#[test]
fn init_hooks_writes_only_the_user_config() {
    let (repo, home) = (repo_with_commit(), tempfile::tempdir().unwrap());
    let run = |args: &[&str]| cervello(repo.path(), home.path()).args(args).assert();
    run(&["init", "--hooks", "advise"]).success();
    run(&["init", "--hooks", "block"]).success();
    assert!(!repo.path().join(".cervello").exists(), "the repo is not touched");
    let text = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
    let cfg: toml::Value = toml::from_str(&text).unwrap();
    assert_eq!(cfg["hooks"]["mode"].as_str(), Some("block"));
    run(&["init", "--hooks", "loud"]).code(2);
}
