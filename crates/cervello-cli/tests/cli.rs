use assert_cmd::Command;
use cervello_contract::{Finding, FindingStatus, Lifecycle, ProviderInfo, ReviewReport, ReviewState};
use cervello_testkit::{repo_with_commit, write};
use predicates::prelude::*;
use std::path::Path;
use tempfile::TempDir;

const APP_FINDING: &str = r#"{"rules":[{"kind":"review.v2","text":"{\"findings\":[{\"category\":\"logic\",\"severity\":\"high\",\"confidence\":0.7,\"path\":\"app.py\",\"start_line\":1,\"end_line\":2,\"title\":\"add subtracts\",\"explanation\":\"returns a - b\",\"evidence_quote\":\"return a - b\",\"recommended_action\":\"use +\",\"reproducible\":true}]}"}]}"#;

struct Fx {
    repo: TempDir,
    home: TempDir,
}

fn mock_config(home: &Path) -> String {
    format!(
        "default_provider = \"mock\"\n\n[providers.mock]\nkind = \"mock\"\nfixture = \"{}\"\n",
        home.join("mock.json").display()
    )
}

fn setup(fixture: &str) -> Fx {
    let fx = Fx { repo: repo_with_commit(), home: tempfile::tempdir().unwrap() };
    write(fx.home.path(), "mock.json", fixture);
    write(fx.repo.path(), ".cervello/config.toml", mock_config(fx.home.path()));
    write(fx.repo.path(), "app.py", "def add(a, b):\n    return a - b\n");
    fx
}

const KEY_ENVS: [&str; 6] =
    ["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "GEMINI_API_KEY", "XAI_API_KEY", "MISTRAL_API_KEY", "OPENROUTER_API_KEY"];

/// The binary with no provider keys in its env, so tests never reach real APIs.
fn bin() -> Command {
    let mut c = Command::cargo_bin("cervello").unwrap();
    for k in KEY_ENVS {
        c.env_remove(k);
    }
    c
}

fn cervello(fx: &Fx) -> Command {
    let mut c = bin();
    c.arg("--home").arg(fx.home.path()).arg("--repo").arg(fx.repo.path());
    c
}

fn review_json(fx: &Fx) -> ReviewReport {
    let out = cervello(fx).args(["review", "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn schema_out_writes_all_files() {
    let dir = tempfile::tempdir().unwrap();
    bin().args(["schema", "--out"]).arg(dir.path()).assert().success();
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 8);
    assert!(dir.path().join("finding.schema.json").exists());
}

#[test]
fn review_json_completes_with_finding() {
    let fx = setup(APP_FINDING);
    let r = review_json(&fx);
    assert_eq!(r.state, ReviewState::Completed);
    assert_eq!(r.findings.len(), 1);
    assert_eq!(r.findings[0].status, FindingStatus::SuspectedDefect);
    assert_eq!(r.checkpoint.files.len(), 1, "only app.py; .cervello/ is ignored");
}

#[test]
fn review_human_shows_suspected_and_disclaimer() {
    let fx = setup(APP_FINDING);
    cervello(&fx)
        .arg("review")
        .assert()
        .code(0)
        .stdout(predicate::str::contains("[SUSPECTED] high · logic · add subtracts"))
        .stdout(predicate::str::contains("app.py:1-2"))
        .stdout(predicate::str::contains("Evidence (model rationale, not executed): return a - b"))
        .stdout(predicate::str::contains("have not been proven"));
}

#[test]
fn failed_provider_exits_2() {
    let fx = setup(APP_FINDING);
    // Endpoint-bearing providers live in the user config; the repo picks one by name.
    write(
        fx.home.path(),
        "config.toml",
        "[providers.down]\nkind = \"openai_compat\"\nbase_url = \"http://127.0.0.1:1/v1\"\nmodel = \"m\"\n",
    );
    write(fx.repo.path(), ".cervello/config.toml", "default_provider = \"down\"\n");
    cervello(&fx)
        .arg("review")
        .assert()
        .code(2)
        .stdout(predicate::str::contains("Review FAILED"))
        .stdout(predicate::str::contains("unreachable"));
}

#[test]
fn findings_list_dismiss_all_cycle() {
    let fx = setup(APP_FINDING);
    review_json(&fx);
    let list: Vec<Finding> =
        serde_json::from_slice(&cervello(&fx).args(["findings", "--json"]).output().unwrap().stdout).unwrap();
    assert_eq!(list.len(), 1);
    let id = list[0].id.clone();
    let shown: Finding =
        serde_json::from_slice(&cervello(&fx).args(["findings", "show", &id, "--json"]).output().unwrap().stdout)
            .unwrap();
    assert_eq!(shown.id, id);
    cervello(&fx).args(["findings", "dismiss", &id, "--reason", "intended"]).assert().success();
    let open: Vec<Finding> =
        serde_json::from_slice(&cervello(&fx).args(["findings", "--json"]).output().unwrap().stdout).unwrap();
    assert!(open.is_empty());
    let all: Vec<Finding> =
        serde_json::from_slice(&cervello(&fx).args(["findings", "--all", "--json"]).output().unwrap().stdout).unwrap();
    assert_eq!(all[0].lifecycle, Lifecycle::Dismissed);
    cervello(&fx).args(["findings", "dismiss", "nope"]).assert().code(2);
}

#[test]
fn findings_confirm_records_verdict_and_show_displays_it() {
    let fx = setup(APP_FINDING);
    let id = review_json(&fx).findings[0].id.clone();
    cervello(&fx)
        .args(["findings", "confirm", &id, "--reason", "reproduced locally"])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!("Confirmed {id}")));
    let shown: Finding =
        serde_json::from_slice(&cervello(&fx).args(["findings", "show", &id, "--json"]).output().unwrap().stdout)
            .unwrap();
    assert_eq!(shown.lifecycle, Lifecycle::Open);
    let fb = shown.feedback.expect("verdict recorded");
    assert_eq!(fb.verdict, cervello_contract::Verdict::Confirmed);
    assert_eq!(fb.reason.as_deref(), Some("reproduced locally"));
    cervello(&fx)
        .args(["findings", "show", &id])
        .assert()
        .success()
        .stdout(predicate::str::contains("Verdict: confirmed (reproduced locally)"));
    cervello(&fx).args(["findings", "confirm", "nope"]).assert().code(2);
}

#[test]
fn findings_human_list() {
    let fx = setup(APP_FINDING);
    review_json(&fx);
    cervello(&fx)
        .arg("findings")
        .assert()
        .success()
        .stdout(predicate::str::contains("SUSPECTED"))
        .stdout(predicate::str::contains("app.py:1-2"));
}

#[test]
fn init_non_interactive_denies_tools_and_refuses_overwrite() {
    let fx = Fx { repo: repo_with_commit(), home: tempfile::tempdir().unwrap() };
    write(fx.repo.path(), "pyproject.toml", "[tool.pytest.ini_options]\n");
    cervello(&fx)
        .args(["init", "--non-interactive"])
        .assert()
        .success()
        .stdout(predicate::str::contains("No git hooks"));
    let text = std::fs::read_to_string(fx.repo.path().join(".cervello/config.toml")).unwrap();
    let cfg: toml::Value = toml::from_str(&text).unwrap();
    assert_eq!(cfg["checks"]["pytest"]["allowed"].as_bool(), Some(false));
    assert_eq!(cfg["default_provider"].as_str(), Some("qwen"));
    cervello(&fx)
        .args(["init", "--non-interactive"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("already exists"));
    cervello(&fx).args(["init", "--non-interactive", "--force"]).assert().success();
}

#[test]
fn init_refuses_symlinked_config_paths_even_with_force() {
    let outside = tempfile::tempdir().unwrap();
    // `.cervello` itself is a symlink (to a real directory outside the repo).
    let fx = Fx { repo: repo_with_commit(), home: tempfile::tempdir().unwrap() };
    std::os::unix::fs::symlink(outside.path(), fx.repo.path().join(".cervello")).unwrap();
    for args in [vec!["init", "--non-interactive"], vec!["init", "--non-interactive", "--force"]] {
        cervello(&fx).args(&args).assert().code(2).stderr(predicate::str::contains("symlink"));
    }
    assert!(!outside.path().join("config.toml").exists());
    // `.cervello/config.toml` is a dangling symlink.
    let fx = Fx { repo: repo_with_commit(), home: tempfile::tempdir().unwrap() };
    std::fs::create_dir(fx.repo.path().join(".cervello")).unwrap();
    let target = outside.path().join("planted.toml");
    std::os::unix::fs::symlink(&target, fx.repo.path().join(".cervello/config.toml")).unwrap();
    for args in [vec!["init", "--non-interactive"], vec!["init", "--non-interactive", "--force"]] {
        cervello(&fx).args(&args).assert().code(2).stderr(predicate::str::contains("symlink"));
    }
    assert!(!target.exists(), "init must not write through a dangling symlink");
}

#[test]
fn init_interactive_records_consent() {
    let fx = Fx { repo: repo_with_commit(), home: tempfile::tempdir().unwrap() };
    write(fx.repo.path(), "pyproject.toml", "[tool.pytest.ini_options]\n[tool.ruff]\n");
    cervello(&fx).arg("init").write_stdin("y\nn\n").assert().success();
    let cfg: toml::Value =
        toml::from_str(&std::fs::read_to_string(fx.repo.path().join(".cervello/config.toml")).unwrap()).unwrap();
    assert_eq!(cfg["checks"]["pytest"]["allowed"].as_bool(), Some(true));
    assert_eq!(cfg["checks"]["ruff"]["allowed"].as_bool(), Some(false));
}

#[test]
fn models_check_json_mock_reachable() {
    let fx = setup(APP_FINDING);
    let out = cervello(&fx).args(["models", "--check", "--json"]).output().unwrap();
    let info: Vec<ProviderInfo> = serde_json::from_slice(&out.stdout).unwrap();
    let mock = info.iter().find(|i| i.name == "mock").unwrap();
    assert_eq!(mock.reachable, Some(true));
    let anthropic = info.iter().find(|i| i.name == "anthropic").unwrap();
    assert_eq!((anthropic.key_set, anthropic.reachable), (Some(false), Some(false)), "no key ⇒ no request");
    cervello(&fx).arg("models").assert().success().stdout(predicate::str::contains("mock"));
}

#[test]
fn repo_subdir_resolves_toplevel() {
    let fx = setup(APP_FINDING);
    write(fx.repo.path(), "sub/keep.txt", "k\n");
    let mut c = bin();
    let out = c
        .arg("--home")
        .arg(fx.home.path())
        .arg("--repo")
        .arg(fx.repo.path().join("sub"))
        .args(["review", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let r: ReviewReport = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(Path::new(&r.checkpoint.repo_root).canonicalize().unwrap(), fx.repo.path().canonicalize().unwrap());
    assert_eq!(r.findings.len(), 1, "config at the toplevel must be found from a subdir");
}

#[test]
fn new_home_is_created_private() {
    use std::os::unix::fs::PermissionsExt;
    let fx = setup(APP_FINDING);
    let home = fx.home.path().join("nested/.cervello");
    let mut c = bin();
    c.arg("--home").arg(&home).arg("--repo").arg(fx.repo.path()).args(["review", "--json"]).assert().success();
    let mode = std::fs::metadata(&home).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700, "{mode:o}");
    // An existing, looser home is tightened again; the store is owner-only.
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o750)).unwrap();
    let mut c = bin();
    c.arg("--home").arg(&home).arg("--repo").arg(fx.repo.path()).arg("findings").assert().success();
    assert_eq!(std::fs::metadata(&home).unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(std::fs::metadata(home.join("cervello.db")).unwrap().permissions().mode() & 0o777, 0o600);
}

#[test]
fn missing_git_binary_is_reported_as_such() {
    let fx = setup(APP_FINDING);
    let empty_path = tempfile::tempdir().unwrap();
    for cmd in ["review", "init"] {
        cervello(&fx)
            .env("PATH", empty_path.path())
            .arg(cmd)
            .assert()
            .code(2)
            .stderr(predicate::str::contains("git is not installed or not on PATH"))
            .stderr(predicate::str::contains("not a git repository").not());
    }
}

#[test]
fn outside_git_repo_exits_2_with_message() {
    let dir = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    Command::cargo_bin("cervello")
        .unwrap()
        .arg("--home")
        .arg(home.path())
        .arg("--repo")
        .arg(dir.path())
        .arg("review")
        .assert()
        .code(2)
        .stderr(predicate::str::contains("not a git repository"));
}

#[test]
fn review_without_key_exits_2_naming_env() {
    let fx = setup(APP_FINDING);
    cervello(&fx)
        .args(["review", "--provider", "anthropic"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("needs ANTHROPIC_API_KEY to be set"));
}

#[test]
fn review_without_model_exits_2_with_hint() {
    let fx = setup(APP_FINDING);
    cervello(&fx)
        .env("OPENAI_API_KEY", "sk-not-used")
        .args(["review", "--provider", "openai"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("--model"))
        .stderr(predicate::str::contains("cervello models --remote openai"));
}

#[test]
fn model_flag_is_accepted() {
    let fx = setup(APP_FINDING);
    let out = cervello(&fx).args(["review", "--model", "any-id", "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn models_show_key_env_but_never_the_key() {
    let fx = setup(APP_FINDING);
    let out = cervello(&fx).env("OPENAI_API_KEY", "sk-secret-value-123").args(["models", "--json"]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(!text.contains("sk-secret-value-123"));
    let info: Vec<ProviderInfo> = serde_json::from_slice(&out.stdout).unwrap();
    let openai = info.iter().find(|i| i.name == "openai").unwrap();
    assert_eq!((openai.key_env.as_deref(), openai.key_set), (Some("OPENAI_API_KEY"), Some(true)));
    let human = cervello(&fx).env("OPENAI_API_KEY", "sk-secret-value-123").arg("models").output().unwrap();
    let human = String::from_utf8_lossy(&human.stdout);
    assert!(human.contains("OPENAI_API_KEY ✓") && human.contains("ANTHROPIC_API_KEY ✗"), "{human}");
    assert!(!human.contains("sk-secret-value-123"));
}

#[test]
fn models_remote_unknown_provider_exits_2() {
    let fx = setup(APP_FINDING);
    cervello(&fx)
        .args(["models", "--remote", "nope"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("unknown provider"));
}

#[test]
fn models_remote_without_key_exits_2() {
    let fx = setup(APP_FINDING);
    cervello(&fx).args(["models", "--remote", "xai"]).assert().code(2).stderr(predicate::str::contains("XAI_API_KEY"));
}

fn example_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/payments-idempotency")
}

#[test]
fn eval_validate_accepts_the_example_case() {
    bin()
        .args(["eval", "validate"])
        .arg(example_dir())
        .assert()
        .success()
        .stdout(predicate::str::contains("ok  payments-idempotency-001 (dev, 1 truth)"));
}

#[test]
fn eval_validate_flags_a_bad_case_with_exit_2() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "bad/case.toml", "id = \"x\"\nsplit = \"nope\"\nfamily = \"f\"\nsource = \"synthetic\"\n");
    bin().args(["eval", "validate"]).arg(d.path()).assert().code(2).stdout(predicate::str::contains("FAIL"));
}

#[test]
fn eval_run_reviews_a_case_and_emits_eval_run_result() {
    let fx = setup(APP_FINDING);
    let mock = example_dir().join("mock.json").canonicalize().unwrap();
    write(
        fx.repo.path(),
        ".cervello/config.toml",
        format!("default_provider = \"mock\"\n\n[providers.mock]\nkind = \"mock\"\nfixture = \"{}\"\n", mock.display()),
    );
    let out = cervello(&fx).args(["eval", "run", "--case"]).arg(example_dir()).arg("--json").output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let r: cervello_contract::EvalRunResult = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r.case.id, "payments-idempotency-001");
    assert_eq!(r.report.findings.len(), 1);
    assert_eq!((r.report.findings[0].location.start_line, r.report.findings[0].location.end_line), (13, 18));
    let human = cervello(&fx).args(["eval", "run", "--case"]).arg(example_dir()).output().unwrap();
    assert!(
        String::from_utf8_lossy(&human.stdout).contains("payments-idempotency-001: completed · 1 finding · 1 truth")
    );
}

#[test]
fn init_provider_sets_the_user_default_and_rejects_unknown_names() {
    let fx = setup(APP_FINDING);
    cervello(&fx)
        .args(["init", "--provider", "anthropic"])
        .env("ANTHROPIC_API_KEY", "")
        .assert()
        .success()
        .stdout(predicates::str::contains("Default provider: anthropic").and(predicates::str::contains("is NOT set")));
    let text = std::fs::read_to_string(fx.home.path().join("config.toml")).unwrap();
    assert!(text.contains("default_provider = \"anthropic\""), "{text}");

    cervello(&fx)
        .args(["init", "--provider", "nope"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("unknown provider `nope`"));
}

/// The server is optional: a broken or unreachable server login never
/// affects local review.
#[test]
fn local_review_ignores_the_server_login() {
    let fx = setup(APP_FINDING);
    std::fs::write(fx.home.path().join("server.toml"), "url = \"https://unreachable.invalid\"\ntoken = \"cv_x\"\n")
        .unwrap();
    cervello(&fx)
        .args(["review", "--json"])
        .env("CERVELLO_SERVER", "https://unreachable.invalid")
        .env("CERVELLO_TOKEN", "cv_x")
        .assert()
        .success();
}
