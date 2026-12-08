use assert_cmd::Command;
use cervello_testkit::repo_with_commit;

pub const SMOKE: &str = concat!(
    r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"smoke","version":"0"}}}"#,
    "\n",
    r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
    "\n",
    r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
    "\n",
);

/// Runs `cervello mcp` on SMOKE in a fresh repository.
fn smoke(home: &std::path::Path) -> (serde_json::Value, Vec<String>, String) {
    let repo = repo_with_commit();
    smoke_in(home, repo.path())
}

/// Runs `cervello mcp --repo dir` on SMOKE; (initialize result, sorted tool names, stderr).
fn smoke_in(home: &std::path::Path, dir: &std::path::Path) -> (serde_json::Value, Vec<String>, String) {
    let out = Command::cargo_bin("cervello")
        .unwrap()
        .arg("--home")
        .arg(home)
        .arg("--repo")
        .arg(dir)
        .arg("mcp")
        .env_remove("CERVELLO_SERVER")
        .env_remove("CERVELLO_TOKEN")
        .write_stdin(SMOKE)
        .timeout(std::time::Duration::from_secs(30))
        .output()
        .unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    let msgs: Vec<serde_json::Value> =
        stdout.lines().map(|l| serde_json::from_str(l).expect("every stdout line is JSON-RPC")).collect();
    let init = msgs.iter().find(|m| m["id"] == 1).expect("initialize response")["result"].clone();
    let list = msgs.iter().find(|m| m["id"] == 2).expect("tools/list response");
    let mut names: Vec<String> =
        list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect();
    names.sort();
    (init, names, String::from_utf8(out.stderr).unwrap())
}

#[test]
fn mcp_over_stdio_lists_six_tools_and_keeps_stdout_for_protocol() {
    let home = tempfile::tempdir().unwrap();
    let (init, names, _) = smoke(home.path());
    assert_eq!(names, ["confirm", "dismiss", "explain", "findings", "review", "verify"]);
    assert!(init["instructions"].as_str().unwrap().contains("`cervello login`"), "{init}");
}

/// A saved login adds the platform tools. Starting the server reads the
/// login but contacts nothing (the URL does not resolve) and never prints
/// the token.
#[test]
fn mcp_with_a_login_adds_the_platform_tools() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("server.toml"),
        "url = \"https://unreachable.invalid\"\ntoken = \"cv_smoke_secret\"\n",
    )
    .unwrap();
    let (init, names, stderr) = smoke(home.path());
    assert_eq!(
        names,
        ["confirm", "dismiss", "explain", "findings", "review", "session", "sessions", "ticket", "verify"]
    );
    assert!(init["instructions"].as_str().unwrap().contains("https://unreachable.invalid"), "{init}");
    assert!(!format!("{init}{stderr}").contains("cv_smoke_secret"));
}

#[test]
fn mcp_with_a_broken_login_serves_local_tools_only() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("server.toml"), "url = \"http://plain.example\"\ntoken = \"cv_x\"\n").unwrap();
    let (_, names, stderr) = smoke(home.path());
    assert_eq!(names.len(), 6, "{names:?}");
    assert!(stderr.contains("platform tools off"), "{stderr}");
}

/// Outside a git repository the server still starts: no local tools, and
/// the instructions say why and how to fix it.
#[test]
fn mcp_outside_a_repo_without_a_login_starts_with_no_tools() {
    let (dir, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (init, names, stderr) = smoke_in(home.path(), dir.path());
    assert!(names.is_empty(), "{names:?}");
    let ins = init["instructions"].as_str().unwrap();
    assert!(ins.contains("outside a git repository") && ins.contains("--repo <path>"), "{ins}");
    assert!(ins.contains("`cervello login`"), "{ins}");
    assert!(stderr.contains("local review is off"), "{stderr}");
}

#[test]
fn mcp_outside_a_repo_with_a_login_serves_the_platform_tools() {
    let (dir, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(
        home.path().join("server.toml"),
        "url = \"https://unreachable.invalid\"\ntoken = \"cv_smoke_secret\"\n",
    )
    .unwrap();
    let (init, names, stderr) = smoke_in(home.path(), dir.path());
    assert_eq!(names, ["session", "sessions", "ticket"]);
    let ins = init["instructions"].as_str().unwrap();
    assert!(ins.contains("outside a git repository") && ins.contains("https://unreachable.invalid"), "{ins}");
    assert!(!format!("{init}{stderr}").contains("cv_smoke_secret"));
}

#[test]
fn mcp_with_a_missing_repo_dir_fails_on_stderr() {
    let (dir, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let out = Command::cargo_bin("cervello")
        .unwrap()
        .arg("--home")
        .arg(home.path())
        .arg("--repo")
        .arg(dir.path().join("missing"))
        .arg("mcp")
        .write_stdin(SMOKE)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
}
