//! User config: `<home>/config.toml`, next to the store. It owns what a
//! repository must never decide for the user: consent to execute code
//! (strategies C and D run in Docker), Stop-hook mode and per-call budgets.
//! These keys are ignored, with a warning, in any repository config, tracked
//! or not, because a checkout or patch can bring that file along.

use anyhow::Context;
use cervello_contract::Strategy;
use cervello_providers::ProviderConfig;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const USER_CONFIG_FILE: &str = "config.toml";

/// Top-level keys only the user config may set.
pub const USER_OWNED_KEYS: [&str; 3] = ["consent", "hooks", "budgets"];

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UserConfig {
    /// Provider used when neither `--provider` nor an untracked repository
    /// config names one (set by `cervello init --provider`).
    pub default_provider: Option<String>,
    pub consent: Consent,
    pub hooks: HookSettings,
    pub budgets: Budgets,
    /// Providers that run a command, call an endpoint or read a key env var
    /// are defined only here; they add to (or replace) the built-in presets.
    pub providers: BTreeMap<String, ProviderConfig>,
    /// Where executable verification runs (the Docker CLI and daemon).
    pub verify: UserVerify,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UserVerify {
    pub docker_bin: Option<String>,
    pub docker_host: Option<String>,
}

/// Overlay the user config on a repository's effective config: user
/// providers are added by name, and the default provider and Docker
/// binary/daemon are the user's whenever the user set them.
pub fn apply_user_config(config: &mut crate::Config, user: &UserConfig) {
    config.providers.extend(user.providers.iter().map(|(n, p)| (n.clone(), p.clone())));
    if let Some(name) = &user.default_provider {
        config.default_provider = name.clone();
    }
    if let Some(bin) = &user.verify.docker_bin {
        config.verify.docker_bin = bin.clone();
    }
    if let Some(host) = &user.verify.docker_host {
        config.verify.docker_host = Some(host.clone());
    }
}

/// Upper bound for the Stop-hook review, under the plugin's 300 s hook timeout.
pub const MAX_HOOK_SECS: u64 = 280;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Consent {
    /// Executing strategies (C, D) are allowed in every repository.
    pub docker: bool,
    /// Per repository (toplevel path): the executing strategies allowed there.
    pub execute: BTreeMap<String, Vec<Strategy>>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookMode {
    #[default]
    Off,
    Advise,
    Block,
}

impl HookMode {
    pub fn as_str(self) -> &'static str {
        match self {
            HookMode::Off => "off",
            HookMode::Advise => "advise",
            HookMode::Block => "block",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HookSettings {
    pub mode: HookMode,
    /// Strategy the Stop hook reviews with.
    pub strategy: Strategy,
}

impl Default for HookSettings {
    fn default() -> Self {
        Self { mode: HookMode::Off, strategy: Strategy::B }
    }
}

/// Wall-time caps, in seconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Budgets {
    /// One review requested through MCP.
    pub review_secs: u64,
    /// One review run by the Stop hook (it allows when exceeded).
    pub hook_secs: u64,
}

impl Default for Budgets {
    fn default() -> Self {
        Self { review_secs: 600, hook_secs: 120 }
    }
}

impl Budgets {
    pub fn hook_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.hook_secs.clamp(1, MAX_HOOK_SECS))
    }
}

impl UserConfig {
    /// Whether `strategy` may run in the repository at `repo_root`. A and B
    /// execute nothing; C and D need the user's consent.
    pub fn consents(&self, repo_root: &Path, strategy: Strategy) -> bool {
        match strategy {
            Strategy::A | Strategy::B => true,
            Strategy::C | Strategy::D => {
                self.consent.docker
                    || self.consent.execute.get(&repo_key(repo_root)).is_some_and(|s| s.contains(&strategy))
            }
        }
    }
}

fn repo_key(root: &Path) -> String {
    root.display().to_string()
}

fn path(home: &Path) -> PathBuf {
    home.join(USER_CONFIG_FILE)
}

/// The user config under `home`, or defaults if there is none.
pub fn load_user_config(home: &Path) -> anyhow::Result<UserConfig> {
    let p = path(home);
    match std::fs::read_to_string(&p) {
        Ok(text) => toml::from_str(&text).with_context(|| format!("parsing {}", p.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(UserConfig::default()),
        Err(e) => Err(e).with_context(|| format!("reading {}", p.display())),
    }
}

/// Top-level user-owned keys present in a repository config's text.
pub fn repo_owned_keys(text: &str) -> Vec<&'static str> {
    let Ok(table) = toml::from_str::<toml::Table>(text) else { return vec![] };
    USER_OWNED_KEYS.into_iter().filter(|k| table.contains_key(*k)).collect()
}

/// Allow strategies C and D in the repository at `repo_root`.
pub fn grant_execute_consent(home: &Path, repo_root: &Path) -> anyhow::Result<()> {
    update(home, |t| {
        let consent = table(t, "consent");
        let execute = table(consent, "execute");
        let list = execute.entry(repo_key(repo_root)).or_insert_with(|| toml::Value::Array(vec![]));
        let toml::Value::Array(list) = list else { anyhow::bail!("consent.execute entries must be arrays") };
        for s in ["C", "D"] {
            if !list.iter().any(|v| v.as_str() == Some(s)) {
                list.push(toml::Value::String(s.into()));
            }
        }
        Ok(())
    })
}

/// Allow strategies C and D in every repository.
pub fn grant_docker_consent(home: &Path) -> anyhow::Result<()> {
    update(home, |t| {
        table(t, "consent").insert("docker".into(), toml::Value::Boolean(true));
        Ok(())
    })
}

pub fn set_default_provider(home: &Path, name: &str) -> anyhow::Result<()> {
    update(home, |t| {
        t.insert("default_provider".into(), toml::Value::String(name.into()));
        Ok(())
    })
}

pub fn set_hook_mode(home: &Path, mode: HookMode) -> anyhow::Result<()> {
    update(home, |t| {
        table(t, "hooks").insert("mode".into(), toml::Value::String(mode.as_str().into()));
        Ok(())
    })
}

/// The sub-table `key` of `t`, created if absent (replaced if not a table).
fn table<'a>(t: &'a mut toml::Table, key: &str) -> &'a mut toml::Table {
    let v = t.entry(key.to_string()).or_insert_with(|| toml::Value::Table(Default::default()));
    if !v.is_table() {
        *v = toml::Value::Table(Default::default());
    }
    v.as_table_mut().expect("just made a table")
}

/// Parse, edit and atomically rewrite the user config (temp file + rename),
/// keeping every key the edit does not touch. The result must still load.
fn update(home: &Path, edit: impl FnOnce(&mut toml::Table) -> anyhow::Result<()>) -> anyhow::Result<()> {
    create_private_dir(home)?;
    let p = path(home);
    let mut t: toml::Table = match std::fs::read_to_string(&p) {
        Ok(text) => toml::from_str(&text).with_context(|| format!("parsing {}", p.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Default::default(),
        Err(e) => return Err(e).with_context(|| format!("reading {}", p.display())),
    };
    edit(&mut t)?;
    let text = toml::to_string_pretty(&t)?;
    toml::from_str::<UserConfig>(&text).with_context(|| format!("{} would not load after this change", p.display()))?;
    let tmp = home.join(format!(".{USER_CONFIG_FILE}.{}.tmp", std::process::id()));
    write_private(&tmp, &text).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, &p).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })?;
    Ok(())
}

fn write_private(p: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let _ = std::fs::remove_file(p);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let mut f = opts.open(p)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()
}

/// Create `dir` (and parents) with mode 0700; an existing `dir` is
/// tightened to 0700 (it holds code snapshots, findings and consent).
pub fn create_private_dir(dir: &Path) -> anyhow::Result<()> {
    if dir.exists() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
                .with_context(|| format!("making {} private", dir.display()))?;
        }
        return Ok(());
    }
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(dir).with_context(|| format!("creating {}", dir.display()))
}
