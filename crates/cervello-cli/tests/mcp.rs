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

#[test]
fn mcp_over_stdio_lists_six_tools_and_keeps_stdout_for_protocol() {
    let (repo, home) = (repo_with_commit(), tempfile::tempdir().unwrap());
    let out = Command::cargo_bin("cervello")
        .unwrap()
        .arg("--home")
        .arg(home.path())
        .arg("--repo")
        .arg(repo.path())
        .arg("mcp")
        .write_stdin(SMOKE)
        .timeout(std::time::Duration::from_secs(30))
        .output()
        .unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    let msgs: Vec<serde_json::Value> =
        stdout.lines().map(|l| serde_json::from_str(l).expect("every stdout line is JSON-RPC")).collect();
    let list = msgs.iter().find(|m| m["id"] == 2).expect("tools/list response");
    let mut names: Vec<&str> =
        list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    names.sort();
    assert_eq!(names, ["confirm", "dismiss", "explain", "findings", "review", "verify"]);
}

#[test]
fn mcp_outside_a_repo_fails_on_stderr() {
    let (dir, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let out = Command::cargo_bin("cervello")
        .unwrap()
        .arg("--home")
        .arg(home.path())
        .arg("--repo")
        .arg(dir.path())
        .arg("mcp")
        .write_stdin(SMOKE)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
}
