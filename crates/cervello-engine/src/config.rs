use anyhow::Context;
use cervello_contract::{Strategy, sha256_hex};
use cervello_git::{Git, GitCmd};
use cervello_providers::{ProviderConfig, cloud_presets, subscription_presets};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

pub const CONFIG_REL_PATH: &str = ".cervello/config.toml";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_provider_name")]
    pub default_provider: String,
    #[serde(default)]
    pub review: ReviewSettings,
    /// Merged over the built-in presets: entries here add or replace by name.
    #[serde(default = "default_providers")]
    pub providers: BTreeMap<String, ProviderConfig>,
    /// Per-tool consent recorded by `cervello init`; tools run only if `allowed`.
    #[serde(default)]
    pub checks: BTreeMap<String, ToolConsent>,
    /// Where executable verification (strategies C and D) runs.
    #[serde(default)]
    pub verify: VerifySettings,
}

/// `[verify]`: the Docker sandbox. Code and the checkpoint are sent to this
/// daemon, so (like `providers`) a committed config cannot set it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VerifySettings {
    /// `DOCKER_HOST` for the docker CLI, e.g. `ssh://user@host`; unset uses
    /// the local daemon (or the user's own `DOCKER_HOST`/`DOCKER_CONTEXT`).
    pub docker_host: Option<String>,
    /// The docker CLI: a name looked up in `PATH`, or a path.
    pub docker_bin: String,
    /// Image to run in; pinned to its digest on first use.
    pub image: String,
    /// Per run; clamped to 1..=300.
    pub timeout_secs: u64,
    /// Clamped to 64..=2048.
    pub memory_mb: u64,
    /// Clamped to 16..=512.
    pub pids_limit: u32,
    /// Clamped to 1..=2.
    pub cpus: u32,
}

impl Default for VerifySettings {
    fn default() -> Self {
        Self {
            docker_host: None,
            docker_bin: "docker".into(),
            image: "python:3.12-slim".into(),
            timeout_secs: 60,
            memory_mb: 512,
            pids_limit: 128,
            cpus: 1,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReviewSettings {
    pub token_budget: u32,
    pub max_file_bytes: u64,
    pub default_strategy: Strategy,
    pub seed: Option<u64>,
    /// gitignore-style paths to leave out (lockfiles and vendored dirs always are).
    pub exclude: Vec<String>,
    /// Diffs larger than the budget are reviewed in batches of files, at most this many.
    pub max_batches: usize,
}

impl Default for ReviewSettings {
    fn default() -> Self {
        Self {
            token_budget: 12_000,
            max_file_bytes: 262_144,
            default_strategy: Strategy::B,
            seed: Some(7),
            exclude: Vec::new(),
            max_batches: 8,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolConsent {
    pub detected: bool,
    pub allowed: bool,
    pub command: Vec<String>,
}

/// Context window requested from local Ollama models (review budget + output).
const LOCAL_CONTEXT_TOKENS: u32 = 32768;

fn default_provider_name() -> String {
    "qwen".into()
}

fn default_providers() -> BTreeMap<String, ProviderConfig> {
    let local = "http://localhost:11434";
    let mut providers = BTreeMap::from([
        ("qwen".to_string(), ProviderConfig::ollama(local, "qwen3-coder-next", LOCAL_CONTEXT_TOKENS)),
        ("glm".to_string(), ProviderConfig::ollama(local, "glm-5.3-flash", LOCAL_CONTEXT_TOKENS)),
        ("mock".to_string(), ProviderConfig::mock(None)),
    ]);
    providers.extend(cloud_presets().into_iter().map(|(n, c)| (n.to_string(), c)));
    providers.extend(subscription_presets().into_iter().map(|(n, c)| (n.to_string(), c)));
    providers
}

impl Default for Config {
    fn default() -> Self {
        Self {
            default_provider: default_provider_name(),
            review: ReviewSettings::default(),
            providers: default_providers(),
            checks: BTreeMap::new(),
            verify: VerifySettings::default(),
        }
    }
}

/// Load `.cervello/config.toml` from the repo root, or defaults if absent.
///
/// A config committed to the repository arrives with any checkout (including
/// an untrusted branch), so it may not choose where code and API keys are
/// sent, where verification runs, or which tools run: its `default_provider`,
/// `providers`, `[verify]` and `[checks]` are ignored.
pub fn load_config(repo_root: &Path) -> anyhow::Result<Config> {
    let path = repo_root.join(CONFIG_REL_PATH);
    let mut config: Config = match std::fs::read_to_string(&path) {
        Ok(text) => {
            for key in crate::user::repo_owned_keys(&text) {
                eprintln!(
                    "warning: ignoring [{key}] in {CONFIG_REL_PATH}; consent, hooks and budgets are set only in the \
                     user config (~/.cervello/config.toml, see `cervello init --consent` / `--hooks`)"
                );
            }
            toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Config::default()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    if is_committed(repo_root) {
        let defaults = Config::default();
        if config.providers != defaults.providers
            || config.default_provider != defaults.default_provider
            || config.verify != defaults.verify
            || !config.checks.is_empty()
        {
            eprintln!(
                "warning: {CONFIG_REL_PATH} is committed to the repository; ignoring its provider, [verify] and \
                 [checks] settings (configure them in an untracked copy)"
            );
        }
        config.providers = defaults.providers;
        config.default_provider = defaults.default_provider;
        config.verify = defaults.verify;
        // Tool consent must come from the user, never from the repository.
        config.checks = defaults.checks;
    } else {
        // Untracked, but still a file in the repository: a patch or tool can
        // drop it there. Anything that chooses a command to run, an endpoint
        // to send code to, a key to read, or where Docker runs is user-owned
        // (`~/.cervello/config.toml`) and ignored here.
        let mut merged = default_providers();
        for (name, p) in std::mem::take(&mut config.providers) {
            if p.command.is_some() || p.base_url.is_some() || p.api_key_env.is_some() {
                eprintln!(
                    "warning: ignoring providers.{name} in {CONFIG_REL_PATH}: a provider with command, base_url or \
                     api_key_env is defined only in the user config (~/.cervello/config.toml)"
                );
                continue;
            }
            merged.insert(name, p);
        }
        config.providers = merged;
        let defaults = VerifySettings::default();
        if config.verify.docker_bin != defaults.docker_bin || config.verify.docker_host != defaults.docker_host {
            eprintln!(
                "warning: ignoring [verify] docker_bin/docker_host in {CONFIG_REL_PATH}; set them under [verify] in \
                 the user config (~/.cervello/config.toml)"
            );
        }
        config.verify.docker_bin = defaults.docker_bin;
        config.verify.docker_host = defaults.docker_host;
    }
    Ok(config)
}

fn is_committed(repo_root: &Path) -> bool {
    Git::open(repo_root)
        .and_then(|g| g.run(&GitCmd::ShowFile { rev: "HEAD".into(), path: CONFIG_REL_PATH.into() }))
        .is_ok()
}

/// Stable hash of the effective configuration (BTreeMaps keep key order).
pub fn config_hash(config: &Config) -> String {
    sha256_hex(serde_json::to_string(config).expect("config serializes").as_bytes())
}
