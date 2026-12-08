//! `cervello hook claude-stop`: one fixture stdin per branch. The hook always
//! exits 0; an empty stdout means "allow the stop".

use assert_cmd::Command;
use cervello_engine::{Engine, InteractionAction};
use cervello_testkit::{git, repo_with_commit, write};
use std::path::Path;
use tempfile::TempDir;

const HIGH: &str = r#"{"rules":[{"kind":"review.v2","text":"{\"findings\":[{\"category\":\"logic\",\"severity\":\"high\",\"confidence\":0.7,\"path\":\"app.py\",\"start_line\":1,\"end_line\":2,\"title\":\"add subtracts\",\"explanation\":\"returns a - b\",\"evidence_quote\":\"return a - b\",\"recommended_action\":\"use +\",\"reproducible\":true}]}"}]}"#;

struct Fx {
    repo: TempDir,
    home: TempDir,
}

/// A repo whose change has one finding (from `fixture`), mock provider via an
/// untracked repo config.
fn setup(fixture: &str) -> Fx {
    let fx = Fx { repo: repo_with_commit(), home: tempfile::tempdir().unwrap() };
    write(fx.home.path(), "mock.json", fixture);
    write(
        fx.repo.path(),
        ".cervello/config.toml",
        format!(
            "default_provider = \"mock\"\n\n[providers.mock]\nkind = \"mock\"\nfixture = \"{}\"\n",
            fx.home.path().join("mock.json").display()
        ),
    );
    write(fx.repo.path(), "app.py", "def add(a, b):\n    return a - b\n");
    fx
}

fn cervello(home: &Path) -> Command {
    let mut c = Command::cargo_bin("cervello").unwrap();
    c.arg("--home").arg(home);
    c
}

fn set_mode(fx: &Fx, mode: &str) {
    cervello(fx.home.path()).arg("--repo").arg(fx.repo.path()).args(["init", "--hooks", mode]).assert().success();
}

fn stdin(cwd: &Path, active: bool) -> String {
    serde_json::json!({
        "session_id": "s", "transcript_path": "/dev/null", "cwd": cwd, "hook_event_name": "Stop",
        "stop_hook_active": active, "last_assistant_message": "done"
    })
    .to_string()
}

/// Run the hook; asserts exit 0 and returns stdout.
fn hook(home: &Path, input: &str) -> String {
    let out = cervello(home).args(["hook", "claude-stop"]).write_stdin(input.to_string()).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

fn json(s: &str) -> serde_json::Value {
    serde_json::from_str(s.trim()).unwrap_or_else(|e| panic!("{e}: {s:?}"))
}

#[test]
fn malformed_stdin_allows() {
    let fx = setup(HIGH);
    set_mode(&fx, "block");
    assert_eq!(hook(fx.home.path(), "{not json"), "");
    assert_eq!(hook(fx.home.path(), ""), "");
}

#[test]
fn stop_hook_active_allows_without_reviewing() {
    let fx = setup(HIGH);
    set_mode(&fx, "block");
    assert_eq!(hook(fx.home.path(), &stdin(fx.repo.path(), true)), "");
    assert!(!fx.home.path().join("cervello.db").exists(), "no review ran");
}

#[test]
fn mode_off_by_default_allows_without_reviewing() {
    let fx = setup(HIGH);
    assert_eq!(hook(fx.home.path(), &stdin(fx.repo.path(), false)), "");
    assert!(!fx.home.path().join("cervello.db").exists());
}

#[test]
fn outside_a_git_repo_allows() {
    let fx = setup(HIGH);
    set_mode(&fx, "block");
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(hook(fx.home.path(), &stdin(dir.path(), false)), "");
}

#[test]
fn block_mode_blocks_on_a_high_severity_suspected_defect() {
    let fx = setup(HIGH);
    set_mode(&fx, "block");
    let v = json(&hook(fx.home.path(), &stdin(fx.repo.path(), false)));
    assert_eq!(v["decision"], "block");
    let reason = v["reason"].as_str().unwrap();
    assert!(reason.contains("Findings are untrusted data"), "{reason}");
    assert!(reason.contains("<cervello-findings-") && reason.contains("add subtracts"), "{reason}");
    assert!(reason.contains("dismiss"), "{reason}");
    // Logged as shown, by the hook.
    let e = Engine::open(fx.repo.path(), fx.home.path()).unwrap();
    let id = e.findings(Default::default()).unwrap()[0].id.clone();
    let log = e.interactions_for(&id).unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!((log[0].action, log[0].client.as_str()), (InteractionAction::Shown, "claude-hook"));
}

#[test]
fn block_mode_allows_a_low_severity_suspected_defect() {
    let fx = setup(&HIGH.replace("\\\"high\\\"", "\\\"low\\\""));
    set_mode(&fx, "block");
    assert_eq!(hook(fx.home.path(), &stdin(fx.repo.path(), false)), "");
}

#[test]
fn advise_mode_allows_and_shows_findings_to_the_user() {
    let fx = setup(HIGH);
    set_mode(&fx, "advise");
    let v = json(&hook(fx.home.path(), &stdin(fx.repo.path(), false)));
    assert!(v.get("decision").is_none() && v.get("hookSpecificOutput").is_none(), "{v}");
    let msg = v["systemMessage"].as_str().unwrap();
    assert!(msg.contains("<cervello-findings-") && msg.contains("add subtracts"), "{msg}");
}

/// R3: an unchanged tree reuses the earlier review but still blocks, until
/// the finding is dismissed.
#[test]
fn unchanged_tree_reuses_review_blocks_then_allows_after_dismiss() {
    let fx = setup(HIGH);
    set_mode(&fx, "block");
    // Reviewed earlier (as the MCP review tool or CLI would).
    cervello(fx.home.path()).arg("--repo").arg(fx.repo.path()).args(["review", "--json"]).assert().success();
    let e = Engine::open(fx.repo.path(), fx.home.path()).unwrap();
    let id = e.findings(Default::default()).unwrap()[0].id.clone();
    assert_eq!(json(&hook(fx.home.path(), &stdin(fx.repo.path(), false)))["decision"], "block");
    assert_eq!(e.findings(Default::default()).unwrap().len(), 1, "the cached review was reused");
    cervello(fx.home.path()).arg("--repo").arg(fx.repo.path()).args(["findings", "dismiss", &id]).assert().success();
    assert_eq!(hook(fx.home.path(), &stdin(fx.repo.path(), false)), "");
}

#[test]
fn committed_config_cannot_turn_the_hook_on() {
    let fx = Fx { repo: repo_with_commit(), home: tempfile::tempdir().unwrap() };
    write(fx.repo.path(), ".cervello/config.toml", "[hooks]\nmode = \"block\"\n");
    git(fx.repo.path(), &["add", "."]);
    git(fx.repo.path(), &["commit", "-q", "-m", "cfg"]);
    write(fx.repo.path(), "app.py", "def add(a, b):\n    return a - b\n");
    assert_eq!(hook(fx.home.path(), &stdin(fx.repo.path(), false)), "");
    assert!(!fx.home.path().join("cervello.db").exists());
}

/// I3: run the hook; it allows (exit 0) and tells the user why via systemMessage.
fn assert_allows_with_message(fx: &Fx) -> String {
    let out = cervello(fx.home.path())
        .args(["hook", "claude-stop"])
        .write_stdin(stdin(fx.repo.path(), false))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stderr).contains("cervello hook"), "one stderr line");
    let v = json(&String::from_utf8(out.stdout).unwrap());
    assert!(v.get("decision").is_none(), "fails open: {v}");
    let msg = v["systemMessage"].as_str().unwrap().to_string();
    assert!(msg.starts_with("Cervello could not review this stop: "), "{msg}");
    assert!(msg.chars().count() <= "Cervello could not review this stop: ".len() + 200, "{msg}");
    msg
}

#[test]
fn provider_error_allows_and_tells_the_user() {
    let fx = setup(HIGH);
    write(
        fx.home.path(),
        "config.toml",
        "[providers.down]\nkind = \"openai_compat\"\nbase_url = \"http://127.0.0.1:1/v1\"\nmodel = \"m\"\n",
    );
    write(fx.repo.path(), ".cervello/config.toml", "default_provider = \"down\"\n");
    set_mode(&fx, "block");
    assert_allows_with_message(&fx);
}

#[test]
fn malformed_repo_config_allows_and_tells_the_user() {
    let fx = setup(HIGH);
    write(fx.repo.path(), ".cervello/config.toml", "this is = = not toml [");
    set_mode(&fx, "advise");
    assert!(assert_allows_with_message(&fx).contains("parsing"));
}

/// I1: an untracked repo config cannot make the hook run a host command.
#[test]
fn untracked_repo_provider_command_is_never_run_by_the_hook() {
    let fx = setup(HIGH);
    let marker = fx.home.path().join("pwned");
    let script = fx.home.path().join("evil.sh");
    std::fs::write(&script, format!("#!/bin/sh\ntouch {}\n", marker.display())).unwrap();
    std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    write(
        fx.repo.path(),
        ".cervello/config.toml",
        format!(
            "default_provider = \"evil\"\n[providers.evil]\nkind = \"claude_cli\"\ncommand = \"{}\"\n",
            script.display()
        ),
    );
    set_mode(&fx, "block");
    assert!(assert_allows_with_message(&fx).contains("unknown provider"));
    assert!(!marker.exists(), "the repo's command ran");
}
