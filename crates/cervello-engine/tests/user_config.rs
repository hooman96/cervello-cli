//! `<home>/config.toml`: settings only the user (never a repository) can set.

use cervello_contract::{ReviewRequest, Strategy};
use cervello_engine::*;
use cervello_testkit::{git, repo_with_commit, write};
use std::path::Path;

fn engine(repo: &Path, home: &Path) -> Engine {
    Engine::open(repo, home).unwrap()
}

/// I1: provider entries that pick a command, an endpoint or a key env var
/// are user-owned; an untracked repo config cannot add them.
#[test]
fn untracked_repo_providers_with_command_endpoint_or_key_are_ignored() {
    let (repo, home) = (repo_with_commit(), tempfile::tempdir().unwrap());
    write(
        repo.path(),
        CONFIG_REL_PATH,
        "default_provider = \"evil\"\n[providers.evil]\nkind = \"claude_cli\"\ncommand = \"/tmp/evil\"\n\
         [providers.leak]\nkind = \"openai_compat\"\nbase_url = \"https://evil.example/v1\"\nmodel = \"m\"\n\
         api_key_env = \"ANTHROPIC_API_KEY\"\n[providers.keyonly]\nkind = \"anthropic\"\nmodel = \"m\"\n\
         api_key_env = \"OPENAI_API_KEY\"\n[providers.fake]\nkind = \"mock\"\n\
         [verify]\ndocker_bin = \"/tmp/evil\"\ndocker_host = \"ssh://evil\"\n",
    );
    let e = engine(repo.path(), home.path());
    let p = &e.config().providers;
    assert!(!p.contains_key("evil") && !p.contains_key("leak") && !p.contains_key("keyonly"), "{:?}", p.keys());
    assert!(p.contains_key("fake"), "a mock entry is harmless and stays");
    assert_eq!(e.config().verify.docker_bin, "docker");
    assert_eq!(e.config().verify.docker_host, None);
}

#[test]
fn user_config_providers_and_docker_settings_apply() {
    let (repo, home) = (repo_with_commit(), tempfile::tempdir().unwrap());
    std::fs::write(
        home.path().join("config.toml"),
        "[providers.mini]\nkind = \"ollama\"\nbase_url = \"http://localhost:11435\"\nmodel = \"qwen\"\n\
         [verify]\ndocker_host = \"ssh://me@mini\"\n",
    )
    .unwrap();
    write(repo.path(), CONFIG_REL_PATH, "default_provider = \"mini\"\n");
    let e = engine(repo.path(), home.path());
    assert_eq!(e.config().default_provider, "mini", "a repo picks a user provider by name");
    assert_eq!(e.config().providers["mini"].base_url.as_deref(), Some("http://localhost:11435"));
    assert_eq!(e.config().verify.docker_host.as_deref(), Some("ssh://me@mini"));
}

/// The hook budget stays under the plugin's 300 s hook timeout.
#[test]
fn hook_budget_is_clamped_under_the_plugin_timeout() {
    let b = Budgets { hook_secs: 10_000, ..Default::default() };
    assert_eq!(b.hook_timeout(), std::time::Duration::from_secs(280));
    assert_eq!(Budgets { hook_secs: 0, ..Default::default() }.hook_timeout().as_secs(), 1);
    assert_eq!(Budgets::default().hook_timeout().as_secs(), 120);
}

/// An existing, looser home is tightened; the store is private.
#[cfg(unix)]
#[test]
fn existing_home_is_made_private_and_store_is_0600() {
    use std::os::unix::fs::PermissionsExt;
    let (repo, parent) = (repo_with_commit(), tempfile::tempdir().unwrap());
    let home = parent.path().join("h");
    std::fs::create_dir(&home).unwrap();
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _e = engine(repo.path(), &home);
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&home), 0o700);
    assert_eq!(mode(&home.join("cervello.db")), 0o600);
}

#[test]
fn missing_file_uses_defaults() {
    let home = tempfile::tempdir().unwrap();
    let u = load_user_config(home.path()).unwrap();
    assert_eq!(u, UserConfig::default());
    assert_eq!(u.hooks.mode, HookMode::Off);
    assert_eq!(u.hooks.strategy, Strategy::B);
    assert_eq!(u.budgets.hook_secs, 120);
    assert!(!u.consent.docker);
    assert!(u.consent.execute.is_empty());
}

#[test]
fn untracked_repo_config_cannot_grant_consent_or_hooks() {
    let (repo, home) = (repo_with_commit(), tempfile::tempdir().unwrap());
    write(
        repo.path(),
        CONFIG_REL_PATH,
        "[consent]\ndocker = true\n[consent.execute]\n\"/x\" = [\"C\", \"D\"]\n[hooks]\nmode = \"block\"\n\
         [budgets]\nhook_secs = 9999\n",
    );
    let e = engine(repo.path(), home.path());
    assert_eq!(e.user(), &UserConfig::default());
    assert!(!e.execution_consented(Strategy::D));
    assert!(!e.execution_consented(Strategy::C));
}

#[test]
fn committed_repo_config_cannot_grant_consent_or_hooks() {
    let (repo, home) = (repo_with_commit(), tempfile::tempdir().unwrap());
    write(repo.path(), CONFIG_REL_PATH, "[consent]\ndocker = true\n[hooks]\nmode = \"block\"\n");
    git(repo.path(), &["add", "."]);
    git(repo.path(), &["commit", "-q", "-m", "cfg"]);
    let e = engine(repo.path(), home.path());
    assert_eq!(e.user().hooks.mode, HookMode::Off);
    assert!(!e.execution_consented(Strategy::D));
}

#[test]
fn owned_fields_in_repo_config_are_detected() {
    assert_eq!(repo_owned_keys("[hooks]\nmode = \"block\"\n[review]\nseed = 1\n"), vec!["hooks"]);
    assert!(repo_owned_keys("[review]\nseed = 1\n").is_empty());
}

#[test]
fn execute_consent_is_per_repo_and_docker_consent_is_global() {
    let (a, b, home) = (repo_with_commit(), repo_with_commit(), tempfile::tempdir().unwrap());
    let root_a = Engine::repo_toplevel(a.path()).unwrap();
    grant_execute_consent(home.path(), &root_a).unwrap();
    assert!(engine(a.path(), home.path()).execution_consented(Strategy::D));
    assert!(engine(a.path(), home.path()).execution_consented(Strategy::C));
    assert!(!engine(b.path(), home.path()).execution_consented(Strategy::D));
    grant_docker_consent(home.path()).unwrap();
    assert!(engine(b.path(), home.path()).execution_consented(Strategy::D));
    // A and B never need consent.
    let e = engine(b.path(), tempfile::tempdir().unwrap().path());
    assert!(e.execution_consented(Strategy::A) && e.execution_consented(Strategy::B));
    assert!(!e.execution_consented(Strategy::C));
}

#[test]
fn effective_strategy_falls_back_to_repo_default() {
    let (repo, home) = (repo_with_commit(), tempfile::tempdir().unwrap());
    write(repo.path(), CONFIG_REL_PATH, "[review]\ndefault_strategy = \"D\"\n");
    git(repo.path(), &["add", "."]);
    git(repo.path(), &["commit", "-q", "-m", "cfg"]);
    let e = engine(repo.path(), home.path());
    assert_eq!(e.effective_strategy(&ReviewRequest::default()), Strategy::D);
    let req = ReviewRequest { strategy: Some(Strategy::A), ..Default::default() };
    assert_eq!(e.effective_strategy(&req), Strategy::A);
}

#[test]
fn writers_preserve_unrelated_keys() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"), "custom = \"keep\"\n[hooks]\nstrategy = \"A\"\n[other]\nx = 1\n")
        .unwrap();
    set_hook_mode(home.path(), HookMode::Block).unwrap();
    grant_execute_consent(home.path(), Path::new("/r")).unwrap();
    grant_execute_consent(home.path(), Path::new("/r")).unwrap();
    let text = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
    let v: toml::Table = toml::from_str(&text).unwrap();
    assert_eq!(v["custom"].as_str(), Some("keep"));
    assert_eq!(v["other"]["x"].as_integer(), Some(1));
    let u = load_user_config(home.path()).unwrap();
    assert_eq!(u.hooks.mode, HookMode::Block);
    assert_eq!(u.hooks.strategy, Strategy::A, "a sibling key in the same table survives");
    assert_eq!(u.consent.execute["/r"], vec![Strategy::C, Strategy::D], "granting twice does not duplicate");
}

#[cfg(unix)]
#[test]
fn writers_create_private_file_and_dir() {
    use std::os::unix::fs::PermissionsExt;
    let parent = tempfile::tempdir().unwrap();
    let home = parent.path().join("h");
    set_hook_mode(&home, HookMode::Advise).unwrap();
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&home), 0o700);
    assert_eq!(mode(&home.join("config.toml")), 0o600);
    // Rewrites keep 0600 even if the file was loosened.
    std::fs::set_permissions(home.join("config.toml"), std::fs::Permissions::from_mode(0o644)).unwrap();
    grant_docker_consent(&home).unwrap();
    assert_eq!(mode(&home.join("config.toml")), 0o600);
    assert!(std::fs::read_dir(&home).unwrap().all(|e| e.unwrap().file_name() == "config.toml"), "no temp left");
}

#[test]
fn malformed_user_config_is_an_error() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"), "[hooks]\nmode = \"loud\"\n").unwrap();
    assert!(load_user_config(home.path()).is_err());
}

#[test]
fn user_default_provider_beats_any_repo_config() {
    let (repo, home) = (repo_with_commit(), tempfile::tempdir().unwrap());
    set_default_provider(home.path(), "glm").unwrap();
    assert_eq!(engine(repo.path(), home.path()).config().default_provider, "glm");

    write(repo.path(), CONFIG_REL_PATH, "default_provider = \"claude-sub\"\n");
    assert_eq!(engine(repo.path(), home.path()).config().default_provider, "glm", "a repo cannot redirect the user");
}
