//! Personal subscription route: drive the user's own logged-in `claude` /
//! `codex` CLI. Tests use fake scripts; no subscription is ever touched.
use cervello_providers::*;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn req() -> CompletionRequest {
    CompletionRequest {
        kind: "review.v1".into(),
        messages: vec![Message::system("SYSTEM RULES"), Message::user("<repository>code</repository>")],
        json: true,
        max_tokens: 16000,
        temperature: None,
        seed: Some(7),
    }
}

/// A fake CLI that records argv, stdin and cwd into `dir`, then runs `body`.
fn fake(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    let rec = dir.display();
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{rec}/args'\ncat > '{rec}/stdin'\npwd > '{rec}/cwd'\nls -A > '{rec}/cwd_listing'\n{body}\n"
    );
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    path
}

fn read(dir: &Path, f: &str) -> String {
    std::fs::read_to_string(dir.join(f)).unwrap_or_default()
}

const CLAUDE_OK: &str = r#"echo '{"type":"result","subtype":"success","is_error":false,"result":"{\"findings\":[]}","usage":{"input_tokens":1200,"output_tokens":80},"modelUsage":{"claude-sonnet-5-5":{"inputTokens":1200}},"total_cost_usd":0.01}'"#;

fn claude(cmd: &Path, model: &str) -> CliAgentProvider {
    CliAgentProvider::new("claude-sub", CliFlavor::Claude, cmd.to_str().unwrap(), model, Duration::from_secs(10))
}

#[tokio::test]
async fn claude_cli_runs_headless_without_tools_in_an_empty_dir() {
    let dir = tempfile::tempdir().unwrap();
    let cmd = fake(dir.path(), "claude", CLAUDE_OK);
    let c = claude(&cmd, "sonnet").complete(&req()).await.unwrap();
    assert_eq!(c.text, "{\"findings\":[]}");
    assert_eq!((c.prompt_tokens, c.completion_tokens), (1200, 80));
    assert_eq!(c.model_id, "claude-sonnet-5-5");

    let args: Vec<String> = read(dir.path(), "args").lines().map(str::to_string).collect();
    let has = |flag: &str| args.iter().any(|a| a == flag);
    for flag in ["-p", "--strict-mcp-config", "--no-session-persistence"] {
        assert!(has(flag), "missing {flag}: {args:?}");
    }
    let after = |flag: &str| args.iter().position(|a| a == flag).map(|i| args[i + 1].clone());
    assert_eq!(after("--output-format").as_deref(), Some("json"));
    assert_eq!(after("--tools").as_deref(), Some(""), "all tools disabled");
    assert_eq!(after("--system-prompt").as_deref(), Some("SYSTEM RULES"));
    assert_eq!(after("--model").as_deref(), Some("sonnet"));
    assert!(!has("--bare"), "--bare would bypass the subscription login");
    assert_eq!(read(dir.path(), "stdin"), "<repository>code</repository>");
    assert_eq!(read(dir.path(), "cwd_listing"), "", "runs in an empty directory, not the reviewed repo");
}

#[tokio::test]
async fn claude_cli_omits_model_when_unset() {
    let dir = tempfile::tempdir().unwrap();
    let cmd = fake(dir.path(), "claude", CLAUDE_OK);
    claude(&cmd, "").complete(&req()).await.unwrap();
    assert!(!read(dir.path(), "args").lines().any(|a| a == "--model"));
}

#[tokio::test]
async fn claude_cli_error_result_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let cmd = fake(
        dir.path(),
        "claude",
        r#"echo '{"type":"result","subtype":"error","is_error":true,"result":"Invalid API key · Please run /login"}'"#,
    );
    let err = claude(&cmd, "").complete(&req()).await.unwrap_err().to_string();
    assert!(err.contains("Please run /login"), "{err}");
}

#[tokio::test]
async fn cli_nonzero_exit_includes_stderr_and_login_hint() {
    let dir = tempfile::tempdir().unwrap();
    let cmd = fake(dir.path(), "claude", "echo 'not logged in' >&2; exit 1");
    let err = claude(&cmd, "").complete(&req()).await.unwrap_err().to_string();
    assert!(err.contains("not logged in") && err.contains("claude"), "{err}");
}

#[tokio::test]
async fn missing_cli_binary_is_unreachable_with_install_hint() {
    let p = CliAgentProvider::new("claude-sub", CliFlavor::Claude, "/nonexistent/claude", "", Duration::from_secs(5));
    let err = p.complete(&req()).await.unwrap_err();
    assert!(matches!(err, ProviderError::Unreachable(ref m) if m.contains("install")), "{err}");
}

#[tokio::test]
async fn cli_timeout_kills_the_process() {
    let dir = tempfile::tempdir().unwrap();
    let cmd = fake(dir.path(), "claude", "sleep 30");
    let p =
        CliAgentProvider::new("claude-sub", CliFlavor::Claude, cmd.to_str().unwrap(), "", Duration::from_millis(300));
    assert!(matches!(p.complete(&req()).await.unwrap_err(), ProviderError::Timeout));
}

const CODEX_BODY: &str = r#"prev=""; for a in "$@"; do if [ "$prev" = "-o" ]; then printf '%s' '{"findings":[]}' > "$a"; fi; prev="$a"; done
echo '{"type":"thread.started","thread_id":"t1"}'
echo '{"type":"turn.completed","usage":{"input_tokens":900,"cached_input_tokens":0,"output_tokens":40}}'"#;

#[tokio::test]
async fn codex_cli_runs_exec_read_only_and_reads_last_message() {
    let dir = tempfile::tempdir().unwrap();
    let cmd = fake(dir.path(), "codex", CODEX_BODY);
    let p =
        CliAgentProvider::new("codex-sub", CliFlavor::Codex, cmd.to_str().unwrap(), "gpt-x", Duration::from_secs(10));
    let c = p.complete(&req()).await.unwrap();
    assert_eq!(c.text, "{\"findings\":[]}");
    assert_eq!((c.prompt_tokens, c.completion_tokens), (900, 40));
    assert_eq!(c.model_id, "gpt-x");

    let args: Vec<String> = read(dir.path(), "args").lines().map(str::to_string).collect();
    assert_eq!(args[0], "exec");
    let after = |flag: &str| args.iter().position(|a| a == flag).map(|i| args[i + 1].clone());
    assert_eq!(after("-s").as_deref(), Some("read-only"));
    assert_eq!(after("-m").as_deref(), Some("gpt-x"));
    for flag in ["--json", "--skip-git-repo-check", "--ephemeral", "--ignore-user-config", "--ignore-rules"] {
        assert!(args.iter().any(|a| a == flag), "missing {flag}: {args:?}");
    }
    assert_eq!(args.last().map(String::as_str), Some("-"), "prompt comes from stdin");
    let stdin = read(dir.path(), "stdin");
    assert!(stdin.starts_with("SYSTEM RULES") && stdin.contains("<repository>code</repository>"), "{stdin}");
    assert_eq!(read(dir.path(), "cwd_listing"), "");
}

#[tokio::test]
async fn codex_without_last_message_is_bad_response() {
    let dir = tempfile::tempdir().unwrap();
    let cmd = fake(dir.path(), "codex", "echo '{}'");
    let p = CliAgentProvider::new("codex-sub", CliFlavor::Codex, cmd.to_str().unwrap(), "", Duration::from_secs(10));
    assert!(matches!(p.complete(&req()).await.unwrap_err(), ProviderError::BadResponse(_)));
}

#[tokio::test]
async fn repair_turns_are_rendered_into_stdin() {
    let dir = tempfile::tempdir().unwrap();
    let cmd = fake(dir.path(), "claude", CLAUDE_OK);
    let mut r = req();
    r.messages.push(Message::assistant("not json"));
    r.messages.push(Message::user("Reply with ONLY the JSON object."));
    claude(&cmd, "").complete(&r).await.unwrap();
    let stdin = read(dir.path(), "stdin");
    assert!(
        stdin.contains("<repository>code</repository>")
            && stdin.contains("not json")
            && stdin.contains("ONLY the JSON")
    );
}

#[tokio::test]
async fn list_models_checks_the_binary_runs() {
    let dir = tempfile::tempdir().unwrap();
    let cmd = fake(dir.path(), "claude", "echo '2.1.301 (Claude Code)'");
    let ids = claude(&cmd, "").list_models().await.unwrap();
    assert_eq!(ids, vec!["(CLI default model)".to_string()]);
    let missing = CliAgentProvider::new("x", CliFlavor::Claude, "/nonexistent/claude", "", Duration::from_secs(5));
    assert!(missing.list_models().await.is_err());
}

#[test]
fn subscription_presets_exist_and_need_no_key() {
    let presets = subscription_presets();
    let names: Vec<&str> = presets.iter().map(|(n, _)| *n).collect();
    assert_eq!(names, vec!["claude-sub", "codex-sub"]);
    for (_, c) in &presets {
        assert!(c.api_key_env.is_none() && c.base_url.is_none());
    }
    assert_eq!(presets[0].1.kind, ProviderKind::ClaudeCli);
    assert_eq!(presets[1].1.kind, ProviderKind::CodexCli);
    assert!(build_provider("claude-sub", &presets[0].1, Path::new(".")).is_ok());
}

#[tokio::test]
async fn claude_cli_counts_cached_input_tokens() {
    let dir = tempfile::tempdir().unwrap();
    let cmd = fake(
        dir.path(),
        "claude",
        r#"echo '{"type":"result","is_error":false,"result":"ok","usage":{"input_tokens":3,"cache_read_input_tokens":9000,"cache_creation_input_tokens":1000,"output_tokens":50}}'"#,
    );
    let c = claude(&cmd, "").complete(&req()).await.unwrap();
    assert_eq!(c.prompt_tokens, 10003, "cached input still reached the model");
}
