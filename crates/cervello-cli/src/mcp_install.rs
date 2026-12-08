//! `cervello mcp install`: add the `cervello` MCP server (this binary, args
//! `["mcp"]`) to a coding agent's config. Existing files are merged, never
//! replaced: other servers keep their text and order, a different `cervello`
//! entry is kept unless `--force`, and the old file is copied to a new
//! `<file>.bak` (`<file>.bak.<n>` when that exists) before it is rewritten.
//!
//! In project scope the repository is untrusted (it may be a fresh clone):
//! nothing is written through a symlink or outside the project root.

use anyhow::{Context, anyhow, bail};
use clap::ValueEnum;
use indexmap::IndexMap;
use serde::Serialize;
use serde_json::Value;
use serde_json::value::RawValue;
use std::path::{Path, PathBuf};

/// The server's name in every config.
pub const NAME: &str = "cervello";

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Agent {
    ClaudeCode,
    Cursor,
    Codex,
    Vscode,
}

impl Agent {
    fn label(self) -> &'static str {
        match self {
            Agent::ClaudeCode => "Claude Code",
            Agent::Cursor => "Cursor",
            Agent::Codex => "Codex",
            Agent::Vscode => "VS Code",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Scope {
    /// Every project (the agent's user config).
    User,
    /// This repository only (a config file in it).
    Project,
}

pub struct Install<'a> {
    pub agent: Agent,
    pub scope: Scope,
    pub print: bool,
    pub force: bool,
    /// Absolute path of the `cervello` binary.
    pub bin: &'a str,
    /// The user's home directory.
    pub home: &'a Path,
    /// Root of the project (for `--scope project`).
    pub project: &'a Path,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    /// JSON with servers under `key`; `typed` adds `"type": "stdio"`.
    Json { key: &'static str, typed: bool },
    /// Codex: `[mcp_servers.cervello]`.
    Toml,
}

#[derive(Debug, PartialEq, Eq)]
enum Target {
    File {
        path: PathBuf,
        format: Format,
    },
    /// Claude Code's user config is owned by `claude mcp add`.
    ClaudeCli,
}

fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn vscode_user_dir(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Code/User")
    } else if cfg!(windows) {
        env_dir("APPDATA").unwrap_or_else(|| home.join("AppData/Roaming")).join("Code/User")
    } else {
        env_dir("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config")).join("Code/User")
    }
}

fn target(i: &Install) -> Target {
    let mcp_servers = Format::Json { key: "mcpServers", typed: false };
    let (path, format) = match (i.agent, i.scope) {
        (Agent::ClaudeCode, Scope::User) => return Target::ClaudeCli,
        (Agent::ClaudeCode, Scope::Project) => {
            (i.project.join(".mcp.json"), Format::Json { key: "mcpServers", typed: true })
        }
        (Agent::Cursor, Scope::User) => (i.home.join(".cursor/mcp.json"), mcp_servers),
        (Agent::Cursor, Scope::Project) => (i.project.join(".cursor/mcp.json"), mcp_servers),
        (Agent::Codex, Scope::User) => {
            (env_dir("CODEX_HOME").unwrap_or_else(|| i.home.join(".codex")).join("config.toml"), Format::Toml)
        }
        (Agent::Codex, Scope::Project) => (i.project.join(".codex/config.toml"), Format::Toml),
        (Agent::Vscode, Scope::User) => {
            (vscode_user_dir(i.home).join("mcp.json"), Format::Json { key: "servers", typed: true })
        }
        (Agent::Vscode, Scope::Project) => {
            (i.project.join(".vscode/mcp.json"), Format::Json { key: "servers", typed: true })
        }
    };
    Target::File { path, format }
}

/// A JSON server entry, fields in the order agents document them.
#[derive(Debug, Clone, Serialize)]
struct Entry<'a> {
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    kind: Option<&'static str>,
    command: &'a str,
    args: [&'static str; 1],
}

fn entry(bin: &str, typed: bool) -> Entry<'_> {
    Entry { kind: typed.then_some("stdio"), command: bin, args: ["mcp"] }
}

/// Same server: same command and args (other keys, such as `env`, are the user's).
fn same_json(old: &Value, new: &Entry) -> bool {
    old.get("command").and_then(Value::as_str) == Some(new.command)
        && old.get("args") == Some(&serde_json::json!(new.args))
}

#[derive(Debug, PartialEq, Eq)]
enum Merge {
    Unchanged,
    Write(String),
}

fn conflict(path: &Path) -> anyhow::Error {
    anyhow!(
        "{} already has a different `{NAME}` server; pass --force to replace it (the old file is kept as .bak)",
        path.display()
    )
}

/// Untouched values are written back verbatim; the new entry is formatted.
#[derive(Serialize)]
#[serde(untagged)]
enum Node<'a> {
    Raw(Box<RawValue>),
    Map(IndexMap<String, Node<'a>>),
    Entry(Entry<'a>),
}

type RawMap = IndexMap<String, Box<RawValue>>;

fn merge_json(path: &Path, text: Option<&str>, key: &str, new: &Entry, force: bool) -> anyhow::Result<Merge> {
    let text = text.filter(|t| !t.trim().is_empty());
    let invalid = |e: serde_json::Error| {
        anyhow!(
            "{} is not plain JSON ({e}); comments are not supported, so add the entry by hand (see --print)",
            path.display()
        )
    };
    let top: RawMap = match text {
        Some(t) => serde_json::from_str(t).map_err(invalid)?,
        None => RawMap::new(),
    };
    let servers: RawMap = match top.get(key) {
        Some(raw) => serde_json::from_str(raw.get())
            .map_err(|_| anyhow!("`{key}` in {} is not a JSON object", path.display()))?,
        None => RawMap::new(),
    };
    if let Some(old) = servers.get(NAME) {
        let old: Value = serde_json::from_str(old.get())?;
        if same_json(&old, new) {
            return Ok(Merge::Unchanged);
        }
        if !force {
            return Err(conflict(path));
        }
    }
    let mut servers: IndexMap<String, Node> = servers.into_iter().map(|(k, v)| (k, Node::Raw(v))).collect();
    servers.insert(NAME.into(), Node::Entry(new.clone()));
    let mut top: IndexMap<String, Node> = top.into_iter().map(|(k, v)| (k, Node::Raw(v))).collect();
    top.insert(key.into(), Node::Map(servers));
    Ok(Merge::Write(serde_json::to_string_pretty(&top)? + "\n"))
}

fn merge_toml(path: &Path, text: Option<&str>, bin: &str, force: bool) -> anyhow::Result<Merge> {
    use toml_edit::{Array, DocumentMut, Item, Table, value};
    let mut doc: DocumentMut =
        text.unwrap_or("").parse().map_err(|e| anyhow!("{} is not valid TOML: {e}", path.display()))?;
    let servers = doc.entry("mcp_servers").or_insert_with(|| {
        let mut t = Table::new();
        t.set_implicit(true);
        Item::Table(t)
    });
    let servers =
        servers.as_table_like_mut().ok_or_else(|| anyhow!("`mcp_servers` in {} is not a table", path.display()))?;
    if let Some(old) = servers.get(NAME) {
        let command = old.get("command").and_then(|c| c.as_str());
        let args: Option<Vec<&str>> =
            old.get("args").and_then(|a| a.as_array()).map(|a| a.iter().filter_map(|v| v.as_str()).collect());
        if command == Some(bin) && args.as_deref() == Some(&["mcp"][..]) {
            return Ok(Merge::Unchanged);
        }
        if !force {
            return Err(conflict(path));
        }
    }
    let mut t = Table::new();
    t.insert("command", value(bin));
    t.insert("args", value(Array::from_iter(["mcp"])));
    servers.insert(NAME, Item::Table(t));
    Ok(Merge::Write(doc.to_string()))
}

/// The entry alone, as it would appear in a new file.
fn snippet(format: Format, bin: &str) -> anyhow::Result<String> {
    let path = Path::new("<new>");
    match format {
        Format::Json { key, typed } => match merge_json(path, None, key, &entry(bin, typed), false)? {
            Merge::Write(s) => Ok(s),
            Merge::Unchanged => unreachable!("a new file always changes"),
        },
        Format::Toml => match merge_toml(path, None, bin, false)? {
            Merge::Write(s) => Ok(s),
            Merge::Unchanged => unreachable!("a new file always changes"),
        },
    }
}

/// `s` quoted for a POSIX shell when it needs it.
fn sh_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+:=@".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

fn claude_add_args(bin: &str) -> Vec<String> {
    ["mcp", "add", "--scope", "user", NAME, "--", bin, "mcp"].map(str::to_string).to_vec()
}

fn run_claude(bin: &str, force: bool) -> anyhow::Result<()> {
    let manual = format!("claude {}", claude_add_args(bin).iter().map(|a| sh_quote(a)).collect::<Vec<_>>().join(" "));
    if force {
        // Absent is fine: `add` below reports anything that matters.
        let _ = std::process::Command::new("claude")
            .args(["mcp", "remove", "--scope", "user", NAME])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    let status = match std::process::Command::new("claude").args(claude_add_args(bin)).status() {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            bail!("the `claude` command was not found; install Claude Code, or run this yourself:\n  {manual}")
        }
        Err(e) => return Err(e).context("running `claude mcp add`"),
    };
    if !status.success() {
        bail!(
            "`claude mcp add` failed{}; if a `{NAME}` server already exists, pass --force to replace it",
            status.code().map(|c| format!(" (exit {c})")).unwrap_or_default()
        );
    }
    println!("Added the {NAME} MCP server to Claude Code (user scope). Restart Claude Code to load it.");
    Ok(())
}

/// `path` plus `suffix`, e.g. `mcp.json` + `.bak`.
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

fn is_symlink(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink())
}

/// A project-scope target must not be, or sit under, a symlink inside the
/// project, nor resolve outside it: a cloned repository could otherwise point
/// the write (or the backup) at any file the user can write. Like `cervello
/// init`, `--force` does not override this.
fn guard_project(root: &Path, path: &Path) -> anyhow::Result<()> {
    let refuse = |p: &Path| {
        anyhow!("{} is a symlink; refusing to write through it in project scope (remove it and run again)", p.display())
    };
    let rel =
        path.strip_prefix(root).map_err(|_| anyhow!("{} is outside the project {}", path.display(), root.display()))?;
    let mut p = root.to_path_buf();
    for part in rel.components() {
        p.push(part);
        if is_symlink(&p) {
            return Err(refuse(&p));
        }
    }
    let bak = with_suffix(path, ".bak");
    if is_symlink(&bak) {
        return Err(refuse(&bak));
    }
    let real_root = root.canonicalize().with_context(|| format!("resolving {}", root.display()))?;
    let existing = path.ancestors().find(|a| a.exists()).unwrap_or(root);
    let real = existing.canonicalize().with_context(|| format!("resolving {}", existing.display()))?;
    if !real.starts_with(&real_root) {
        bail!("{} resolves outside the project {}; refusing to write it", path.display(), root.display());
    }
    Ok(())
}

/// Create `path` for writing; never follows or replaces an existing file or
/// symlink (O_CREAT|O_EXCL, plus O_NOFOLLOW on unix).
fn create_new(path: &Path) -> std::io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(libc::O_NOFOLLOW).mode(0o600);
    }
    o.open(path)
}

/// Write `bytes` to a new file at the first free name among `base`,
/// `base.1`, … `base.99`.
fn write_fresh(base: &Path, bytes: &[u8], perms: Option<std::fs::Permissions>) -> anyhow::Result<PathBuf> {
    use std::io::Write;
    for n in 0..100 {
        let p = if n == 0 { base.to_path_buf() } else { with_suffix(base, &format!(".{n}")) };
        match create_new(&p) {
            Ok(mut f) => {
                f.write_all(bytes).with_context(|| format!("writing {}", p.display()))?;
                if let Some(perms) = &perms {
                    f.set_permissions(perms.clone())
                        .with_context(|| format!("setting permissions on {}", p.display()))?;
                }
                return Ok(p);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("creating {}", p.display())),
        }
    }
    bail!("{} and 99 numbered siblings already exist; remove some and run again", base.display())
}

pub fn run(i: &Install) -> anyhow::Result<()> {
    let (path, format) = match target(i) {
        Target::ClaudeCli if i.print => {
            let args: Vec<String> = claude_add_args(i.bin).iter().map(|a| sh_quote(a)).collect();
            println!("claude {}", args.join(" "));
            return Ok(());
        }
        Target::ClaudeCli => return run_claude(i.bin, i.force),
        Target::File { path, format } => (path, format),
    };
    if i.print {
        let scope = if i.scope == Scope::User { "user" } else { "project" };
        eprintln!("# {} ({scope} scope): add this to {}", i.agent.label(), path.display());
        print!("{}", snippet(format, i.bin)?);
        return Ok(());
    }
    let project = i.scope == Scope::Project;
    if project {
        guard_project(i.project, &path)?;
    }
    let existing = match std::fs::read_to_string(&path) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let merged = match format {
        Format::Json { key, typed } => merge_json(&path, existing.as_deref(), key, &entry(i.bin, typed), i.force)?,
        Format::Toml => merge_toml(&path, existing.as_deref(), i.bin, i.force)?,
    };
    let Merge::Write(text) = merged else {
        println!("{} already runs {NAME} from {}; nothing to change.", path.display(), i.bin);
        return Ok(());
    };
    let perms = std::fs::metadata(&path).ok().map(|m| m.permissions());
    let mut backup = None;
    if let Some(old) = &existing {
        let b = write_fresh(&with_suffix(&path, ".bak"), old.as_bytes(), perms.clone())
            .with_context(|| format!("backing up {}", path.display()))?;
        backup = Some(b);
    } else if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        if project {
            guard_project(i.project, &path)?;
        }
    }
    if project {
        // A new file renamed over the target: never written through a link.
        let tmp =
            write_fresh(&with_suffix(&path, &format!(".cervello-tmp-{}", std::process::id())), text.as_bytes(), perms)?;
        if let Err(e) = std::fs::rename(&tmp, &path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e).with_context(|| format!("writing {}", path.display()));
        }
    } else {
        // In place, so a symlinked user config and its permissions survive.
        std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
    }
    match backup {
        Some(b) => println!("Added {NAME} to {} (previous version: {}).", path.display(), b.display()),
        None => println!("Created {} with the {NAME} server.", path.display()),
    }
    println!("Restart {} to load it.", i.agent.label());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BIN: &str = "/opt/cervello/bin/cervello";

    fn json(text: Option<&str>, force: bool) -> anyhow::Result<Merge> {
        merge_json(Path::new("mcp.json"), text, "mcpServers", &entry(BIN, false), force)
    }

    fn written(m: anyhow::Result<Merge>) -> String {
        match m.unwrap() {
            Merge::Write(s) => s,
            Merge::Unchanged => panic!("expected a write"),
        }
    }

    #[test]
    fn json_merge_keeps_other_servers_verbatim_and_in_order() {
        let before = "{\n  \"zeta\": 1,\n  \"mcpServers\": {\n    \"other\": {\"command\": \"x\", \"env\": {\"B\": \"1\", \"A\": \"2\"}}\n  },\n  \"alpha\": true\n}\n";
        let after = written(json(Some(before), false));
        let v: Value = serde_json::from_str(&after).unwrap();
        assert_eq!(v["mcpServers"]["cervello"], serde_json::json!({"command": BIN, "args": ["mcp"]}));
        assert!(after.contains(r#"{"command": "x", "env": {"B": "1", "A": "2"}}"#), "{after}");
        let (z, a) = (after.find("zeta").unwrap(), after.find("alpha").unwrap());
        assert!(z < a, "top-level order kept: {after}");
        assert!(after.find("\"other\"").unwrap() < after.find("\"cervello\"").unwrap());
    }

    #[test]
    fn json_merge_is_idempotent_and_refuses_a_different_entry() {
        let once = written(json(None, false));
        assert_eq!(json(Some(&once), false).unwrap(), Merge::Unchanged);
        let other = r#"{"mcpServers": {"cervello": {"command": "/old/cervello", "args": ["mcp"]}}}"#;
        let e = json(Some(other), false).unwrap_err().to_string();
        assert!(e.contains("--force"), "{e}");
        let forced: Value = serde_json::from_str(&written(json(Some(other), true))).unwrap();
        assert_eq!(forced["mcpServers"]["cervello"]["command"], BIN);
    }

    #[test]
    fn json_merge_rejects_comments_and_odd_shapes() {
        assert!(json(Some("// hi\n{}"), false).unwrap_err().to_string().contains("comments"));
        assert!(json(Some(r#"{"mcpServers": []}"#), false).is_err());
        assert!(json(Some("[]"), false).is_err());
        assert!(matches!(json(Some("  \n"), false).unwrap(), Merge::Write(_)));
    }

    #[test]
    fn toml_merge_keeps_comments_and_other_servers() {
        let before = "# my codex config\nmodel = \"o5\"\n\n[mcp_servers.other]\ncommand = \"x\" # keep me\n";
        let p = Path::new("config.toml");
        let after = match merge_toml(p, Some(before), BIN, false).unwrap() {
            Merge::Write(s) => s,
            Merge::Unchanged => panic!(),
        };
        assert!(after.starts_with(before.trim_end()), "{after}");
        let v: toml::Value = toml::from_str(&after).unwrap();
        assert_eq!(v["mcp_servers"]["cervello"]["command"].as_str(), Some(BIN));
        assert_eq!(v["mcp_servers"]["cervello"]["args"].as_array().unwrap().len(), 1);
        assert_eq!(merge_toml(p, Some(&after), BIN, false).unwrap(), Merge::Unchanged);
        assert!(merge_toml(p, Some(&after), "/other", false).is_err());
        assert!(matches!(merge_toml(p, Some(&after), "/other", true).unwrap(), Merge::Write(_)));
        assert!(merge_toml(p, Some("mcp_servers = 3"), BIN, false).is_err());
    }

    #[test]
    fn new_toml_uses_a_dotted_table_header() {
        assert_eq!(
            snippet(Format::Toml, BIN).unwrap(),
            format!("[mcp_servers.cervello]\ncommand = \"{BIN}\"\nargs = [\"mcp\"]\n")
        );
    }

    #[test]
    fn shell_quoting() {
        assert_eq!(sh_quote("/usr/bin/cervello"), "/usr/bin/cervello");
        assert_eq!(sh_quote("/Users/a b/cervello"), "'/Users/a b/cervello'");
        assert_eq!(sh_quote("it's"), r"'it'\''s'");
    }
}
