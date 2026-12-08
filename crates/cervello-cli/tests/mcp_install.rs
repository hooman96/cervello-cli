//! `cervello mcp install` against temporary HOME and project directories.
//! PATH holds only a fake `claude` plus system dirs, so the real agents'
//! configs and CLIs are never touched.

use assert_cmd::Command;
use predicates::prelude::*;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

struct Fx {
    home: tempfile::TempDir,
    project: tempfile::TempDir,
    fakebin: tempfile::TempDir,
}

fn fx() -> Fx {
    let fx = Fx {
        home: tempfile::tempdir().unwrap(),
        project: tempfile::tempdir().unwrap(),
        fakebin: tempfile::tempdir().unwrap(),
    };
    // A stand-in `claude` that records its arguments.
    let log = fx.fakebin.path().join("claude.log");
    let script = format!("#!/bin/sh\necho \"$@\" >> '{}'\n", log.display());
    let claude = fx.fakebin.path().join("claude");
    std::fs::write(&claude, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    fx
}

fn bin() -> String {
    let p = PathBuf::from(env!("CARGO_BIN_EXE_cervello"));
    p.canonicalize().unwrap().to_str().unwrap().to_string()
}

fn install(fx: &Fx, args: &[&str]) -> Command {
    let mut c = Command::cargo_bin("cervello").unwrap();
    c.args(["--repo"])
        .arg(fx.project.path())
        .args(["mcp", "install"])
        .args(args)
        .env("HOME", fx.home.path())
        .env("PATH", format!("{}:/usr/bin:/bin", fx.fakebin.path().display()))
        .env_remove("CODEX_HOME")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("APPDATA")
        .env_remove("CERVELLO_HOME");
    c
}

fn read_json(p: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

#[test]
fn cursor_user_scope_merges_backs_up_and_is_idempotent() {
    let fx = fx();
    let file = fx.home.path().join(".cursor/mcp.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, r#"{"mcpServers": {"other": {"command": "x"}}, "keep": 1}"#).unwrap();
    install(&fx, &["--client", "cursor"]).assert().success().stdout(predicate::str::contains("Restart Cursor"));
    let v = read_json(&file);
    assert_eq!(v["mcpServers"]["cervello"], json!({"command": bin(), "args": ["mcp"]}));
    assert_eq!(v["mcpServers"]["other"], json!({"command": "x"}));
    assert_eq!(v["keep"], 1);
    let bak = fx.home.path().join(".cursor/mcp.json.bak");
    assert!(std::fs::read_to_string(&bak).unwrap().contains("\"other\""));

    let before = std::fs::read_to_string(&file).unwrap();
    install(&fx, &["--client", "cursor"]).assert().success().stdout(predicate::str::contains("nothing to change"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), before);
}

#[test]
fn a_different_cervello_entry_needs_force() {
    let fx = fx();
    let file = fx.project.path().join(".cursor/mcp.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let old = r#"{"mcpServers": {"cervello": {"command": "/old/cervello", "args": ["mcp"]}}}"#;
    std::fs::write(&file, old).unwrap();
    install(&fx, &["--client", "cursor", "--scope", "project"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--force"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), old);
    install(&fx, &["--client", "cursor", "--scope", "project", "--force"]).assert().success();
    assert_eq!(read_json(&file)["mcpServers"]["cervello"]["command"], bin());
    assert_eq!(std::fs::read_to_string(fx.project.path().join(".cursor/mcp.json.bak")).unwrap(), old);
}

#[test]
fn claude_code_project_scope_writes_mcp_json() {
    let fx = fx();
    install(&fx, &["--client", "claude-code", "--scope", "project"]).assert().success();
    let v = read_json(&fx.project.path().join(".mcp.json"));
    assert_eq!(v["mcpServers"]["cervello"], json!({"type": "stdio", "command": bin(), "args": ["mcp"]}));
}

#[test]
fn claude_code_user_scope_runs_claude_mcp_add() {
    let fx = fx();
    install(&fx, &["--client", "claude-code", "--print"])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!("claude mcp add --scope user cervello -- {} mcp", bin())));
    assert!(!fx.fakebin.path().join("claude.log").exists(), "--print runs nothing");

    install(&fx, &["--client", "claude-code"]).assert().success();
    let log = std::fs::read_to_string(fx.fakebin.path().join("claude.log")).unwrap();
    assert_eq!(log.trim(), format!("mcp add --scope user cervello -- {} mcp", bin()));
    assert!(std::fs::read_dir(fx.home.path()).unwrap().next().is_none(), "no file written in HOME");
}

#[test]
fn codex_user_scope_appends_a_table_and_keeps_the_rest() {
    let fx = fx();
    let file = fx.home.path().join(".codex/config.toml");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let before = "# mine\nmodel = \"o5\"\n\n[mcp_servers.other]\ncommand = \"x\"\n";
    std::fs::write(&file, before).unwrap();
    install(&fx, &["--client", "codex"]).assert().success();
    let after = std::fs::read_to_string(&file).unwrap();
    assert!(after.starts_with(before), "{after}");
    let v: toml::Value = toml::from_str(&after).unwrap();
    assert_eq!(v["mcp_servers"]["cervello"]["command"].as_str(), Some(bin().as_str()));
    assert_eq!(v["mcp_servers"]["cervello"]["args"][0].as_str(), Some("mcp"));
    assert_eq!(std::fs::read_to_string(fx.home.path().join(".codex/config.toml.bak")).unwrap(), before);
}

#[test]
fn codex_home_is_honored() {
    let fx = fx();
    let codex_home = fx.home.path().join("elsewhere");
    install(&fx, &["--client", "codex"]).env("CODEX_HOME", &codex_home).assert().success();
    assert!(codex_home.join("config.toml").is_file());
    assert!(!fx.home.path().join(".codex").exists());
}

#[test]
fn vscode_uses_the_servers_key() {
    let fx = fx();
    install(&fx, &["--client", "vscode", "--scope", "project"]).assert().success();
    let v = read_json(&fx.project.path().join(".vscode/mcp.json"));
    assert_eq!(v["servers"]["cervello"], json!({"type": "stdio", "command": bin(), "args": ["mcp"]}));

    install(&fx, &["--client", "vscode"]).assert().success();
    let user = if cfg!(target_os = "macos") {
        fx.home.path().join("Library/Application Support/Code/User/mcp.json")
    } else {
        fx.home.path().join(".config/Code/User/mcp.json")
    };
    assert_eq!(read_json(&user)["servers"]["cervello"]["command"], bin());
}

#[test]
fn print_writes_nothing() {
    let fx = fx();
    for client in ["cursor", "codex", "vscode"] {
        for scope in ["user", "project"] {
            install(&fx, &["--client", client, "--scope", scope, "--print"])
                .assert()
                .success()
                .stdout(predicate::str::contains(bin()));
        }
    }
    assert!(std::fs::read_dir(fx.home.path()).unwrap().next().is_none());
    assert!(std::fs::read_dir(fx.project.path()).unwrap().next().is_none());
}

#[test]
fn a_jsonc_file_is_refused_untouched() {
    let fx = fx();
    let file = fx.project.path().join(".vscode/mcp.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let text = "{\n  // my servers\n  \"servers\": {}\n}\n";
    std::fs::write(&file, text).unwrap();
    install(&fx, &["--client", "vscode", "--scope", "project"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("comments"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
}

/// A decoy outside the project that a malicious repository points at.
#[cfg(unix)]
fn decoy(fx: &Fx) -> PathBuf {
    let d = fx.home.path().join(".gitconfig");
    std::fs::write(&d, "[user]\n\tname = me\n").unwrap();
    d
}

/// A cloned repo ships the config and a `.bak` symlinked to a user file:
/// project-scope install refuses and the decoy is untouched (codex, cursor).
#[cfg(unix)]
#[test]
fn project_scope_refuses_a_symlinked_backup() {
    for (client, rel, content) in [
        ("codex", ".codex/config.toml", "[mcp_servers.other]\ncommand = \"x\"\n"),
        ("cursor", ".cursor/mcp.json", r#"{"mcpServers": {"other": {"command": "x"}}}"#),
    ] {
        let fx = fx();
        let d = decoy(&fx);
        let file = fx.project.path().join(rel);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, content).unwrap();
        std::os::unix::fs::symlink(&d, fx.project.path().join(format!("{rel}.bak"))).unwrap();
        install(&fx, &["--client", client, "--scope", "project"])
            .assert()
            .code(2)
            .stderr(predicate::str::contains("is a symlink"));
        assert_eq!(std::fs::read_to_string(&d).unwrap(), "[user]\n\tname = me\n", "{client}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), content, "{client}");
    }
}

#[cfg(unix)]
#[test]
fn project_scope_refuses_a_symlinked_config_or_parent_dir() {
    let fx = fx();
    let d = decoy(&fx);
    std::fs::create_dir_all(fx.project.path().join(".codex")).unwrap();
    std::os::unix::fs::symlink(&d, fx.project.path().join(".codex/config.toml")).unwrap();
    install(&fx, &["--client", "codex", "--scope", "project"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("is a symlink"));
    assert_eq!(std::fs::read_to_string(&d).unwrap(), "[user]\n\tname = me\n");

    // A dangling link is refused too (it would create the file elsewhere).
    std::os::unix::fs::symlink(fx.home.path().join("nowhere.json"), fx.project.path().join(".mcp.json")).unwrap();
    install(&fx, &["--client", "claude-code", "--scope", "project"]).assert().code(2);
    assert!(!fx.home.path().join("nowhere.json").exists());

    let elsewhere = fx.home.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, fx.project.path().join(".cursor")).unwrap();
    install(&fx, &["--client", "cursor", "--scope", "project"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("is a symlink"));
    assert!(std::fs::read_dir(&elsewhere).unwrap().next().is_none(), "nothing written through the linked dir");
}

/// User scope still follows a symlinked config (dotfile managers), but a
/// symlinked `.bak` is never followed: a numbered backup is made instead.
#[cfg(unix)]
#[test]
fn user_scope_backup_never_follows_a_symlink() {
    let fx = fx();
    let d = decoy(&fx);
    let real = fx.home.path().join("dotfiles/mcp.json");
    std::fs::create_dir_all(real.parent().unwrap()).unwrap();
    std::fs::write(&real, r#"{"mcpServers": {}}"#).unwrap();
    std::fs::create_dir_all(fx.home.path().join(".cursor")).unwrap();
    let file = fx.home.path().join(".cursor/mcp.json");
    std::os::unix::fs::symlink(&real, &file).unwrap();
    std::os::unix::fs::symlink(&d, fx.home.path().join(".cursor/mcp.json.bak")).unwrap();
    install(&fx, &["--client", "cursor"]).assert().success();
    assert_eq!(std::fs::read_to_string(&d).unwrap(), "[user]\n\tname = me\n");
    assert!(std::fs::symlink_metadata(&file).unwrap().file_type().is_symlink(), "link kept");
    assert_eq!(read_json(&real)["mcpServers"]["cervello"]["command"], bin());
    assert_eq!(
        std::fs::read_to_string(fx.home.path().join(".cursor/mcp.json.bak.1")).unwrap(),
        r#"{"mcpServers": {}}"#
    );
}

#[test]
fn an_existing_backup_is_kept_and_a_numbered_one_added() {
    let fx = fx();
    let file = fx.project.path().join(".cursor/mcp.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let old = r#"{"mcpServers": {"cervello": {"command": "/old/cervello", "args": ["mcp"]}}}"#;
    std::fs::write(&file, old).unwrap();
    let bak = fx.project.path().join(".cursor/mcp.json.bak");
    std::fs::write(&bak, "older").unwrap();
    install(&fx, &["--client", "cursor", "--scope", "project", "--force"])
        .assert()
        .success()
        .stdout(predicate::str::contains("mcp.json.bak.1"));
    assert_eq!(std::fs::read_to_string(&bak).unwrap(), "older");
    assert_eq!(std::fs::read_to_string(fx.project.path().join(".cursor/mcp.json.bak.1")).unwrap(), old);
    assert_eq!(read_json(&file)["mcpServers"]["cervello"]["command"], bin());
    let names: Vec<String> = std::fs::read_dir(file.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(names.iter().all(|n| !n.contains("cervello-tmp")), "{names:?}");
}
