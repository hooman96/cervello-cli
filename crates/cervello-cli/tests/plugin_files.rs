//! The Claude Code plugin under verify/integrations/claude-code and the
//! repo-level marketplace entry: every JSON file parses and has the keys
//! Claude Code needs, and the commands they run exist in this binary.

use assert_cmd::Command;
use serde_json::Value;
use std::path::PathBuf;

fn verify_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

fn plugin() -> PathBuf {
    verify_dir().join("integrations/claude-code")
}

fn read_json(p: PathBuf) -> Value {
    let text = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

#[test]
fn plugin_manifest_has_required_fields() {
    let m = read_json(plugin().join(".claude-plugin/plugin.json"));
    assert_eq!(m["name"], "cervello");
    assert_eq!(m["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(m["license"], "Apache-2.0");
    assert!(m["description"].as_str().is_some_and(|d| !d.is_empty()));
    assert!(m["repository"].as_str().is_some());
}

#[test]
fn mcp_json_runs_cervello_mcp() {
    let m = read_json(plugin().join(".mcp.json"));
    let s = &m["mcpServers"]["cervello"];
    assert_eq!(s["command"], "cervello");
    assert_eq!(s["args"], serde_json::json!(["mcp"]));
}

#[test]
fn hooks_json_runs_the_stop_hook() {
    let h = read_json(plugin().join("hooks/hooks.json"));
    let stop = &h["hooks"]["Stop"][0]["hooks"][0];
    assert_eq!(stop["type"], "command");
    assert_eq!(stop["command"], "cervello hook claude-stop");
    assert_eq!(stop["timeout"], 300);
}

#[test]
fn hook_and_mcp_subcommands_exist() {
    Command::cargo_bin("cervello").unwrap().args(["hook", "claude-stop", "--help"]).assert().success();
    Command::cargo_bin("cervello").unwrap().args(["mcp", "--help"]).assert().success();
}

#[test]
fn command_and_skill_markdown_exist_with_frontmatter() {
    for (rel, keys) in
        [("commands/verify.md", &["description"][..]), ("skills/cervello-review/SKILL.md", &["name", "description"])]
    {
        let text = std::fs::read_to_string(plugin().join(rel)).unwrap();
        let front = text.strip_prefix("---\n").and_then(|t| t.split_once("\n---\n")).map(|(f, _)| f).expect(rel);
        for k in keys {
            assert!(front.lines().any(|l| l.starts_with(&format!("{k}:"))), "{rel} lacks {k}");
        }
        assert!(text.contains("untrusted"), "{rel} must say findings are untrusted");
    }
}

#[test]
fn marketplace_lists_the_plugin() {
    let m = read_json(verify_dir().join(".claude-plugin/marketplace.json"));
    assert_eq!(m["name"], "cervello");
    assert!(m["owner"]["name"].as_str().is_some());
    let p = &m["plugins"][0];
    assert_eq!(p["name"], "cervello");
    assert_eq!(p["source"], "./integrations/claude-code");
}

#[test]
fn readme_covers_install_modes_and_security() {
    let text = std::fs::read_to_string(plugin().join("README.md")).unwrap();
    for needle in ["claude plugin marketplace add", "--hooks advise", "--hooks block", "untrusted", "--consent execute"]
    {
        assert!(text.contains(needle), "README lacks {needle}");
    }
}
