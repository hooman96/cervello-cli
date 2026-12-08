//! Platform tools: `ticket`, `session` and `sessions` on the Cervello server
//! the user logged in to. Registered only when a login existed at start;
//! with [`Platform::Saved`] the login is read again on every call, so a later
//! `cervello login` or `cervello logout` takes effect without a restart.
//!
//! The contract (names, arguments, result fields) is shared with the remote
//! MCP server; keep the two in step. Server text is untrusted: it is cleaned
//! in structured content and fenced (`cervello-server-<nonce>`) in text. The
//! token never appears in output: `cervello_server_client` errors omit it.

use crate::fence::{clean_line, fenced_server};
use crate::tools::{CervelloServer, tool_error, tool_ok};
use cervello_server_client::{Client, Error, NewTicket, load, valid_session_id};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::schemars::{self, JsonSchema};
use rmcp::{ErrorData, tool, tool_router};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Where the platform tools get their server login.
pub enum Platform {
    /// The login saved under `home` (or `CERVELLO_SERVER` + `CERVELLO_TOKEN`),
    /// read again on every call. `url` is the server at start, for the
    /// instructions only.
    Saved { home: PathBuf, url: String },
    /// One fixed client (tests).
    Fixed(Arc<Client>),
}

impl Platform {
    /// The saved login under `home`, or `None` when there is none. Any other
    /// problem with the login is returned (it never contains the token).
    pub fn saved(home: &Path) -> Result<Option<Self>, Error> {
        match load(home) {
            Ok(l) => Ok(Some(Platform::Saved { home: home.to_path_buf(), url: l.url })),
            Err(Error::NotLoggedIn) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The server URL at start (never the token).
    pub fn url(&self) -> &str {
        match self {
            Platform::Saved { url, .. } => url,
            Platform::Fixed(c) => c.url(),
        }
    }

    /// A client for the current login.
    fn client(&self) -> Result<Arc<Client>, CallToolResult> {
        match self {
            Platform::Fixed(c) => Ok(c.clone()),
            Platform::Saved { home, .. } => match load(home) {
                Ok(l) => Client::new(l).map(Arc::new).map_err(|e| tool_error(e.to_string())),
                Err(Error::NotLoggedIn) => {
                    Err(tool_error("not logged in any more; ask the user to run `cervello login` in their terminal"))
                }
                Err(e) => Err(tool_error(e.to_string())),
            },
        }
    }
}

impl From<Client> for Platform {
    fn from(c: Client) -> Self {
        Platform::Fixed(Arc::new(c))
    }
}

const DEFAULT_LIMIT: i64 = 10;
const MAX_LIMIT: i64 = 50;
/// Titles listed by `sessions` are cut to this many characters.
const LIST_TITLE_CHARS: usize = 200;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TicketArgs {
    /// What to change, in plain words (bug report, feature request, task). The full text is sent as the ticket body.
    #[schemars(length(max = 20000))]
    pub text: String,
    /// Short title; defaults to the first line of `text`.
    #[schemars(length(max = 200))]
    pub title: Option<String>,
    /// Target repository as `owner/name`; defaults to the one in the user's server settings.
    #[schemars(pattern(r"^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$"))]
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SessionArgs {
    /// Session id returned by `ticket` or listed by `sessions`.
    pub session_id: String,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct SessionsArgs {
    /// How many recent sessions to list (1-50, default 10).
    #[schemars(range(min = 1, max = 50))]
    pub limit: Option<i64>,
}

/// A client error as a tool error. Server text is fenced; nothing holds the token.
fn platform_error(e: Error) -> CallToolResult {
    match e {
        Error::Setup { url, code, message } => tool_error(format!(
            "the server refused the request\n{}\nFix it in {url}/app#/settings",
            fenced_server(&format!("error_code: {}\n{message}", clean_line(&code)))
        )),
        Error::Http { status, detail } => {
            tool_error(format!("the server returned HTTP {status}\n{}", fenced_server(&detail)))
        }
        other => tool_error(other.to_string()),
    }
}

/// Status words are shown outside the fence, so only `[a-z_]` passes.
fn status_of(v: &Value) -> String {
    match v.as_str() {
        Some(s) if !s.is_empty() && s.len() <= 40 && s.chars().all(|c| c.is_ascii_lowercase() || c == '_') => s.into(),
        _ => "unknown".into(),
    }
}

/// The first string among `candidates`, cleaned to one line.
fn first_str<'a>(candidates: impl IntoIterator<Item = &'a Value>) -> Option<String> {
    candidates.into_iter().filter_map(Value::as_str).map(clean_line).find(|s| !s.is_empty())
}

/// An `http(s)://` link with no whitespace, else nothing.
fn link(v: Option<String>) -> Option<String> {
    v.filter(|u| (u.starts_with("https://") || u.starts_with("http://")) && !u.contains(char::is_whitespace))
}

fn pr_url(s: &Value) -> Option<String> {
    link(first_str([&s["review"]["pr_url"], &s["artifacts"]["github_pr_url"], &s["pr_url"], &s["pr"]["url"]]))
}

fn title(s: &Value) -> String {
    let t = first_str([&s["title"], &s["ticket"]["title"]]).unwrap_or_default();
    t.chars().take(LIST_TITLE_CHARS).collect()
}

fn session_id(s: &Value) -> Option<String> {
    first_str([&s["id"], &s["session_id"]]).filter(|id| valid_session_id(id))
}

impl CervelloServer {
    fn client(&self) -> Result<Arc<Client>, CallToolResult> {
        match &self.platform {
            Some(p) => p.client(),
            None => Err(tool_error("not logged in; ask the user to run `cervello login` in their terminal")),
        }
    }
}

#[tool_router(router = platform_router, vis = "pub(crate)")]
impl CervelloServer {
    #[tool(description = "File a ticket on the Cervello server: it writes the change and opens a reviewed pull \
                          request (only a person merges). Returns at once with the session id; follow it with \
                          `session`.")]
    async fn ticket(&self, Parameters(args): Parameters<TicketArgs>) -> Result<CallToolResult, ErrorData> {
        let client = match self.client() {
            Ok(c) => c,
            Err(r) => return Ok(r),
        };
        // `file_ticket` checks the caps and the repo format before sending.
        let t = NewTicket { text: args.text, title: args.title, repo: args.repo };
        let s = match client.file_ticket(&t).await {
            Ok(s) => s,
            Err(e) => return Ok(platform_error(e)),
        };
        let Some(id) = session_id(&s) else {
            return Ok(tool_error("the server did not return a valid session id"));
        };
        let status = status_of(&s["status"]);
        let url = client.session_link(&id);
        let text = format!("filed session {id} ({status}); follow it with the session tool: {url}");
        Ok(tool_ok(json!({"session_id": id, "status": status, "url": url}), text))
    }

    #[tool(description = "Show one Cervello server session (a filed ticket): status, failing step, pull request \
                          link or error.")]
    async fn session(&self, Parameters(args): Parameters<SessionArgs>) -> Result<CallToolResult, ErrorData> {
        let client = match self.client() {
            Ok(c) => c,
            Err(r) => return Ok(r),
        };
        if !valid_session_id(&args.session_id) {
            return Ok(tool_error("session_id must be 1-128 letters, digits, '_' or '-'"));
        }
        let s = match client.session(&args.session_id).await {
            Ok(s) => s,
            Err(e) => return Ok(platform_error(e)),
        };
        let id = args.session_id;
        let status = status_of(&s["status"]);
        let url = client.session_link(&id);
        let mut out = Map::new();
        out.insert("session_id".into(), json!(id));
        out.insert("status".into(), json!(status));
        let mut details = Vec::new();
        let step = first_str([&s["failure"]["step"], &s["step"]]);
        let error = first_str([&s["failure"]["error_code"], &s["error_code"], &s["error"]]);
        for (key, value) in [("step", step), ("pr_url", pr_url(&s)), ("error", error)] {
            if let Some(v) = value {
                details.push(format!("{key}: {v}"));
                out.insert(key.into(), json!(v));
            }
        }
        out.insert("url".into(), json!(url));
        let mut text = format!("session {id}: {status}\n{url}");
        if !details.is_empty() {
            text.push('\n');
            text.push_str(&fenced_server(&details.join("\n")));
        }
        Ok(tool_ok(Value::Object(out), text))
    }

    #[tool(description = "List recent Cervello server sessions (filed tickets), newest first.")]
    async fn sessions(&self, Parameters(args): Parameters<SessionsArgs>) -> Result<CallToolResult, ErrorData> {
        let client = match self.client() {
            Ok(c) => c,
            Err(r) => return Ok(r),
        };
        let limit = args.limit.unwrap_or(DEFAULT_LIMIT);
        if !(1..=MAX_LIMIT).contains(&limit) {
            return Ok(tool_error(format!("limit must be between 1 and {MAX_LIMIT}")));
        }
        let list = match client.sessions(limit as u32).await {
            Ok(l) => l,
            Err(e) => return Ok(platform_error(e)),
        };
        let mut rows = Vec::new();
        let mut lines = Vec::new();
        for s in list.iter().take(limit as usize) {
            let Some(id) = session_id(s) else { continue };
            let status = status_of(&s["status"]);
            let title = title(s);
            let mut row = json!({"session_id": id, "status": status, "title": title});
            let mut line = format!("- {id} [{status}] {title}");
            if let Some(pr) = pr_url(s) {
                line.push_str(&format!(" ({pr})"));
                row["pr_url"] = json!(pr);
            }
            rows.push(row);
            lines.push(line);
        }
        let n = rows.len();
        let mut text = format!("{n} session{}", if n == 1 { "" } else { "s" });
        if n > 0 {
            text.push('\n');
            text.push_str(&fenced_server(&lines.join("\n")));
        }
        Ok(tool_ok(json!({"sessions": rows}), text))
    }
}
