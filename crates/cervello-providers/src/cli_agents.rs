//! Personal, self-hosted route that uses the user's own subscription by driving
//! their installed, logged-in coding CLI (`claude -p`, `codex exec`).
//! Cervello never reads, stores or forwards a credential: the CLI authenticates
//! itself. Runs in an empty temp dir with no tools (Claude) or a read-only
//! sandbox (Codex), so it can only answer the prompt it is given.

use crate::{Completion, CompletionRequest, ModelProvider, ProviderError, Role};
use async_trait::async_trait;
use serde_json::Value;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliFlavor {
    Claude,
    Codex,
}

impl CliFlavor {
    fn install_hint(self) -> &'static str {
        match self {
            CliFlavor::Claude => "install Claude Code (https://claude.com/claude-code) and run `claude` once to log in",
            CliFlavor::Codex => "install the Codex CLI (`npm install -g @openai/codex`) and run `codex login`",
        }
    }

    fn login_hint(self) -> &'static str {
        match self {
            CliFlavor::Claude => "is it logged in? run `claude` once and use /login",
            CliFlavor::Codex => "is it logged in? run `codex login`",
        }
    }

    /// API-key env vars removed from the child so it uses the subscription login.
    fn scrubbed_env(self) -> &'static [&'static str] {
        match self {
            CliFlavor::Claude => &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"],
            CliFlavor::Codex => &["OPENAI_API_KEY"],
        }
    }
}

pub struct CliAgentProvider {
    name: String,
    flavor: CliFlavor,
    command: String,
    model: String,
    timeout: Duration,
}

/// Split messages into the system prompt and one stdin document; extra turns
/// (the repair round) are rendered as a labelled transcript.
fn render(req: &CompletionRequest) -> (String, String) {
    let system: Vec<&str> =
        req.messages.iter().filter(|m| m.role == Role::System).map(|m| m.content.as_str()).collect();
    let turns: Vec<_> = req.messages.iter().filter(|m| m.role != Role::System).collect();
    let body = if turns.len() == 1 {
        turns[0].content.clone()
    } else {
        turns
            .iter()
            .enumerate()
            .map(|(i, m)| match (i, m.role) {
                (0, _) => m.content.clone(),
                (_, Role::Assistant) => format!("--- your previous reply ---\n{}", m.content),
                _ => format!("--- follow-up ---\n{}", m.content),
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    (system.join("\n\n"), body)
}

fn tail(s: &str, max: usize) -> String {
    let chars: Vec<char> = s.trim().chars().collect();
    chars[chars.len().saturating_sub(max)..].iter().collect()
}

/// The last `usage` object anywhere in a JSON value, as (input, output) tokens.
fn find_usage(v: &Value) -> Option<(u64, u64)> {
    let mut found = None;
    match v {
        Value::Object(map) => {
            if let Some(u) = map.get("usage")
                && let (Some(i), Some(o)) = (u["input_tokens"].as_u64(), u["output_tokens"].as_u64())
            {
                found = Some((i, o));
            }
            for child in map.values() {
                if let Some(u) = find_usage(child) {
                    found = Some(u);
                }
            }
        }
        Value::Array(items) => {
            for child in items {
                if let Some(u) = find_usage(child) {
                    found = Some(u);
                }
            }
        }
        _ => {}
    }
    found
}

impl CliAgentProvider {
    pub fn new(name: &str, flavor: CliFlavor, command: &str, model: &str, timeout: Duration) -> Self {
        Self { name: name.into(), flavor, command: command.into(), model: model.into(), timeout }
    }

    fn model_or_default(&self) -> String {
        if self.model.is_empty() { "(CLI default model)".into() } else { self.model.clone() }
    }

    async fn run(&self, args: &[String], input: String, cwd: &Path) -> Result<String, ProviderError> {
        let mut cmd = tokio::process::Command::new(&self.command);
        cmd.args(args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for key in self.flavor.scrubbed_env() {
            cmd.env_remove(key);
        }
        let mut child = cmd.spawn().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => {
                ProviderError::Unreachable(format!("`{}` not found: {}", self.command, self.flavor.install_hint()))
            }
            _ => ProviderError::Unreachable(format!("could not start `{}`: {e}", self.command)),
        })?;
        if let Some(mut stdin) = child.stdin.take() {
            tokio::spawn(async move {
                let _ = stdin.write_all(input.as_bytes()).await;
            });
        }
        let out = tokio::time::timeout(self.timeout, child.wait_with_output())
            .await
            .map_err(|_| ProviderError::Timeout)?
            .map_err(|e| ProviderError::BadResponse(e.to_string()))?;
        if !out.status.success() {
            return Err(ProviderError::BadResponse(format!(
                "`{}` exited with {}: {} ({})",
                self.command,
                out.status.code().map(|c| c.to_string()).unwrap_or_else(|| "a signal".into()),
                tail(&String::from_utf8_lossy(&out.stderr), 400),
                self.flavor.login_hint()
            )));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    async fn complete_claude(&self, req: &CompletionRequest, dir: &Path) -> Result<Completion, ProviderError> {
        let (system, body) = render(req);
        let mut args: Vec<String> = [
            "-p",
            "--output-format",
            "json",
            "--tools",
            "",
            "--strict-mcp-config",
            "--no-session-persistence",
            "--system-prompt",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        args.push(system);
        if !self.model.is_empty() {
            args.extend(["--model".to_string(), self.model.clone()]);
        }
        let stdout = self.run(&args, body, dir).await?;
        let v: Value = stdout
            .lines()
            .rev()
            .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
            .find(|v| v.get("result").is_some() || v.get("is_error").is_some())
            .ok_or_else(|| ProviderError::BadResponse(format!("no JSON result from claude: {}", tail(&stdout, 300))))?;
        let result = v["result"].as_str().unwrap_or_default().to_string();
        if v["is_error"].as_bool().unwrap_or(false) {
            return Err(ProviderError::BadResponse(format!("claude reported an error: {result}")));
        }
        let model_id = v["modelUsage"]
            .as_object()
            .and_then(|m| m.keys().next().cloned())
            .unwrap_or_else(|| self.model_or_default());
        Ok(Completion {
            text: result,
            // Cached input reached the model too; Claude Code caches heavily.
            prompt_tokens: ["input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"]
                .iter()
                .map(|k| v["usage"][*k].as_u64().unwrap_or(0))
                .sum(),
            completion_tokens: v["usage"]["output_tokens"].as_u64().unwrap_or(0),
            latency_ms: 0,
            model_id,
        })
    }

    async fn complete_codex(&self, req: &CompletionRequest, dir: &Path) -> Result<Completion, ProviderError> {
        let (system, body) = render(req);
        // Codex keeps its own system prompt; ours leads the input.
        let input = if system.is_empty() { body } else { format!("{system}\n\n{body}") };
        let out_dir = tempfile::tempdir().map_err(|e| ProviderError::BadResponse(e.to_string()))?;
        let last = out_dir.path().join("last-message.txt");
        let mut args: Vec<String> = [
            "exec",
            "--json",
            "-s",
            "read-only",
            "--skip-git-repo-check",
            "--ephemeral",
            "--ignore-user-config",
            "--ignore-rules",
            "--color",
            "never",
            "-C",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        args.push(dir.display().to_string());
        args.extend(["-o".to_string(), last.display().to_string()]);
        if !self.model.is_empty() {
            args.extend(["-m".to_string(), self.model.clone()]);
        }
        args.push("-".into());
        let stdout = self.run(&args, input, dir).await?;
        let text = std::fs::read_to_string(&last).unwrap_or_default();
        if text.trim().is_empty() {
            return Err(ProviderError::BadResponse(format!("codex produced no final message: {}", tail(&stdout, 300))));
        }
        let usage = stdout
            .lines()
            .rev()
            .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
            .find_map(|v| find_usage(&v));
        let (prompt_tokens, completion_tokens) = usage.unwrap_or((0, 0));
        Ok(Completion { text, prompt_tokens, completion_tokens, latency_ms: 0, model_id: self.model_or_default() })
    }
}

#[async_trait]
impl ModelProvider for CliAgentProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn model(&self) -> &str {
        &self.model
    }

    async fn complete(&self, req: &CompletionRequest) -> Result<Completion, ProviderError> {
        let started = Instant::now();
        // An empty working directory: no repo files, CLAUDE.md or project settings.
        let dir = tempfile::tempdir().map_err(|e| ProviderError::BadResponse(e.to_string()))?;
        let mut c = match self.flavor {
            CliFlavor::Claude => self.complete_claude(req, dir.path()).await?,
            CliFlavor::Codex => self.complete_codex(req, dir.path()).await?,
        };
        c.latency_ms = started.elapsed().as_millis() as u64;
        Ok(c)
    }

    /// Verifies the CLI runs (Codex also verifies its login); spends nothing.
    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        let dir = tempfile::tempdir().map_err(|e| ProviderError::BadResponse(e.to_string()))?;
        let args: Vec<String> = match self.flavor {
            CliFlavor::Claude => vec!["--version".into()],
            CliFlavor::Codex => vec!["login".into(), "status".into()],
        };
        self.run(&args, String::new(), dir.path()).await?;
        Ok(vec![self.model_or_default()])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn finds_nested_usage() {
        let v = json!({"msg": {"info": {"usage": {"input_tokens": 5, "output_tokens": 2}}}});
        assert_eq!(find_usage(&v), Some((5, 2)));
        assert_eq!(find_usage(&json!({"usage": {"total": 1}})), None);
    }
}
