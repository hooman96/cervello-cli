//! Client for a Cervello server: file a ticket, the server opens a reviewed
//! pull request. The server holds the user's model key and GitHub token;
//! this side holds only the server URL and the user's access token.
//!
//! Nothing here is used by local review: only `cervello login | ticket |
//! session` and the platform MCP tools read the login or reach the server.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The hosted Cervello platform, used by `cervello login` without a URL.
pub const DEFAULT_SERVER: &str = "https://pilot.cervellolab.xyz";

/// How to get an access token.
pub const ACCESS_HINT: &str =
    "Cervello platform access is invite-only during the pilot — request it at https://www.cervellolab.xyz";

/// File under the cervello home holding the login (mode 0600).
pub const LOGIN_FILE: &str = "server.toml";

/// Caps on ticket fields, checked before anything is sent.
pub const MAX_TICKET_TEXT_CHARS: usize = 20_000;
pub const MAX_TICKET_TITLE_CHARS: usize = 200;
const MAX_SESSION_ID_CHARS: usize = 128;
const MAX_REPO_CHARS: usize = 200;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("not logged in; run `cervello login <server url>`")]
    NotLoggedIn,
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Config(String),
    /// 401/403. The message never contains the token.
    #[error(
        "token rejected: the server did not accept your access token; run `cervello login {url}` again. {ACCESS_HINT}"
    )]
    Unauthorized { url: String },
    /// A 3xx. Redirects are never followed: the token would go to `to`.
    #[error(
        "{url} redirected to {to}; not followed, so your access token is only sent to the server you logged in to. \
         If the server moved, run `cervello login <new url>`"
    )]
    Redirect { url: String, to: String },
    #[error("cannot reach {url}: {detail}")]
    Network { url: String, detail: String },
    /// A structured server error (`detail.error_code` + `detail.message`);
    /// `message` is server text.
    #[error("{message} ({code})\nFix it in {url}/app#/settings")]
    Setup { url: String, code: String, message: String },
    /// Any other non-success status; `detail` is server text.
    #[error("server returned HTTP {status}: {detail}")]
    Http { status: u16, detail: String },
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Serialize, Deserialize)]
pub struct Login {
    pub url: String,
    pub token: String,
}

/// The token is never printed, not even in debug output.
impl std::fmt::Debug for Login {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Login").field("url", &self.url).field("token", &"<redacted>").finish()
    }
}

fn path(home: &Path) -> PathBuf {
    home.join(LOGIN_FILE)
}

/// The token is sent on every request, so it only travels over HTTPS
/// (plain HTTP is allowed for a server on this machine). A web-app link
/// (`…/app`, `…/app#/s/<id>`) is accepted and cut back to the server root.
pub fn parse_url(raw: &str) -> Result<String> {
    let url = raw.trim();
    let url = url.split(['#', '?']).next().unwrap_or(url).trim_end_matches('/');
    let url = url.strip_suffix("/app").unwrap_or(url).trim_end_matches('/');
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://").filter(|r| is_local(r)))
        .ok_or_else(|| Error::Invalid(format!("{url}: use an https:// URL (http:// only for localhost)")))?;
    if rest.is_empty() || rest.contains(char::is_whitespace) {
        return Err(Error::Invalid(format!("{url} is not a server URL")));
    }
    Ok(url.to_string())
}

fn is_local(rest: &str) -> bool {
    let host = rest.split(['/', '?']).next().unwrap_or("");
    let host = host.rsplit_once(':').filter(|(_, p)| p.chars().all(|c| c.is_ascii_digit())).map_or(host, |(h, _)| h);
    matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

/// `CERVELLO_SERVER` + `CERVELLO_TOKEN` win over the saved login.
pub fn load(home: &Path) -> Result<Login> {
    if let (Ok(url), Ok(token)) = (std::env::var("CERVELLO_SERVER"), std::env::var("CERVELLO_TOKEN")) {
        return Ok(Login { url: parse_url(&url)?, token });
    }
    let p = path(home);
    let text = match std::fs::read_to_string(&p) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(Error::NotLoggedIn),
        Err(e) => return Err(Error::Config(format!("reading {}: {e}", p.display()))),
    };
    let login: Login =
        toml::from_str(&text).map_err(|e| Error::Config(format!("parsing {}: {}", p.display(), e.message())))?;
    Ok(Login { url: parse_url(&login.url)?, ..login })
}

/// Write the login, readable only by the user (0600).
pub fn save(home: &Path, login: &Login) -> Result<()> {
    use std::io::Write;
    let p = path(home);
    let io = |e: std::io::Error| Error::Config(format!("writing {}: {e}", p.display()));
    let _ = std::fs::remove_file(&p);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let mut f = opts.open(&p).map_err(io)?;
    let text = toml::to_string(login).map_err(|e| Error::Config(e.to_string()))?;
    f.write_all(text.as_bytes()).map_err(io)?;
    Ok(())
}

/// Forget the saved login; `false` when there was none.
pub fn remove(home: &Path) -> std::io::Result<bool> {
    match std::fs::remove_file(path(home)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// First non-empty line (capped at 100 characters) as a ticket title.
pub fn title_of(text: &str) -> String {
    let first = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let mut t: String = first.chars().take(100).collect();
    if first.chars().count() > 100 {
        t.push('…');
    }
    t
}

/// Session ids are placed in a URL path, so only `[A-Za-z0-9_-]` is accepted.
pub fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.chars().count() <= MAX_SESSION_ID_CHARS
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// The session's pull request: the review's `pr_url`, else the
/// `artifacts.github_pr_url` the server records as soon as the PR opens
/// (the review may still be running). Server text: not yet validated.
pub fn pr_url(session: &Value) -> Option<&str> {
    [&session["review"]["pr_url"], &session["artifacts"]["github_pr_url"]]
        .into_iter()
        .filter_map(Value::as_str)
        .find(|s| !s.trim().is_empty())
}

/// True while the server's automatic review of the PR is still running.
pub fn review_running(session: &Value) -> bool {
    session["review"]["status"].as_str() == Some("running")
}

/// `owner/name`, GitHub-style characters only.
pub fn valid_repo(repo: &str) -> bool {
    let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    repo.len() <= MAX_REPO_CHARS
        && matches!(repo.split_once('/'), Some((o, n)) if ok(o) && ok(n) && !n.contains('/') && o != ".." && n != "..")
}

/// A ticket to file. `title` defaults to the first line of `text`.
#[derive(Debug, Clone, Default)]
pub struct NewTicket {
    pub text: String,
    pub title: Option<String>,
    pub repo: Option<String>,
}

impl NewTicket {
    /// The `POST /api/sessions` body, after the caps and formats are checked.
    pub fn body(&self) -> Result<Value> {
        let text = self.text.trim();
        if text.is_empty() {
            return Err(Error::Invalid("describe the change: text is empty".into()));
        }
        if self.text.chars().count() > MAX_TICKET_TEXT_CHARS {
            return Err(Error::Invalid(format!("text is too long (at most {MAX_TICKET_TEXT_CHARS} characters)")));
        }
        let title = match self.title.as_deref().map(str::trim) {
            Some(t) if t.chars().count() > MAX_TICKET_TITLE_CHARS => {
                return Err(Error::Invalid(format!("title is too long (at most {MAX_TICKET_TITLE_CHARS} characters)")));
            }
            Some(t) if !t.is_empty() => t.to_string(),
            _ => title_of(text),
        };
        let mut body = json!({"title": title, "body": self.text, "source": "manual"});
        if let Some(repo) = &self.repo {
            if !valid_repo(repo) {
                return Err(Error::Invalid(format!("repo must look like owner/name, got {repo:?}")));
            }
            body["repo_label"] = json!(repo);
        }
        Ok(body)
    }
}

pub struct Client {
    http: reqwest::Client,
    login: Login,
}

impl Client {
    pub fn new(login: Login) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .user_agent(concat!("cervello/", env!("CARGO_PKG_VERSION")))
            // Following a redirect would forward X-API-Key to wherever it points.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| Error::Config(format!("building the HTTP client: {e}")))?;
        Ok(Self { http, login })
    }

    /// The server URL (never the token).
    pub fn url(&self) -> &str {
        &self.login.url
    }

    pub fn login(&self) -> &Login {
        &self.login
    }

    async fn send(&self, req: reqwest::RequestBuilder) -> Result<Value> {
        let url = self.login.url.clone();
        let resp = req
            .header("X-API-Key", &self.login.token)
            .send()
            .await
            .map_err(|e| Error::Network { url: url.clone(), detail: e.without_url().to_string() })?;
        let status = resp.status();
        if status.is_redirection() {
            let to = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|l| l.to_str().ok())
                .and_then(|l| resp.url().join(l).ok())
                .and_then(|u| u.host_str().map(str::to_string))
                .map_or_else(|| "an unknown location".to_string(), |h| format!("host {h}"));
            return Err(Error::Redirect { url, to });
        }
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        if status.is_success() {
            return Ok(body);
        }
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(Error::Unauthorized { url });
        }
        let detail = &body["detail"];
        match (detail["error_code"].as_str(), detail["message"].as_str()) {
            (Some(code), Some(msg)) => Err(Error::Setup { url, code: code.into(), message: msg.into() }),
            _ => Err(Error::Http {
                status: status.as_u16(),
                detail: detail.as_str().unwrap_or("no details").to_string(),
            }),
        }
    }

    /// GET a path relative to the server URL, e.g. `/api/pilot/setup`.
    pub async fn get(&self, rel: &str) -> Result<Value> {
        self.send(self.http.get(format!("{}{rel}", self.login.url))).await
    }

    pub async fn post(&self, rel: &str, body: &Value) -> Result<Value> {
        self.send(self.http.post(format!("{}{rel}", self.login.url)).json(body)).await
    }

    /// `POST /api/sessions`; the created session as the server returns it.
    pub async fn file_ticket(&self, t: &NewTicket) -> Result<Value> {
        self.post("/api/sessions", &t.body()?).await
    }

    /// `GET /api/sessions/{id}`, unwrapped from its `{"session": …}`
    /// envelope. The envelope's `artifacts` (where the server records
    /// `github_pr_url`) is kept as the session's `artifacts`.
    pub async fn session(&self, id: &str) -> Result<Value> {
        if !valid_session_id(id) {
            return Err(Error::Invalid(format!(
                "session_id must be 1-{MAX_SESSION_ID_CHARS} letters, digits, '_' or '-'"
            )));
        }
        let mut v = self.get(&format!("/api/sessions/{id}")).await?;
        let Some(mut s) = v.get_mut("session").map(Value::take) else { return Ok(v) };
        if let (Some(a), Value::Object(m)) = (v.get_mut("artifacts").map(Value::take), &mut s) {
            m.entry("artifacts").or_insert(a);
        }
        Ok(s)
    }

    /// `GET /api/sessions?limit=N`: the most recent sessions.
    pub async fn sessions(&self, limit: u32) -> Result<Vec<Value>> {
        let mut v = self.get(&format!("/api/sessions?limit={limit}")).await?;
        match v.get_mut("sessions").map(Value::take) {
            Some(Value::Array(a)) => Ok(a),
            _ => Ok(Vec::new()),
        }
    }

    /// The server's web app, where the same sessions are listed.
    pub fn app_link(&self) -> String {
        format!("{}/app", self.login.url)
    }

    /// The session's page in the server's web app (its `#/s/<id>` route).
    pub fn session_link(&self, id: &str) -> String {
        format!("{}#/s/{id}", self.app_link())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_need_https_unless_local() {
        assert_eq!(parse_url("https://pilot.example.com/").unwrap(), "https://pilot.example.com");
        assert_eq!(parse_url("http://127.0.0.1:8790").unwrap(), "http://127.0.0.1:8790");
        assert_eq!(parse_url("http://localhost:8790/").unwrap(), "http://localhost:8790");
        for app in [
            "https://pilot.cervellolab.xyz/app",
            "https://pilot.cervellolab.xyz/app/",
            "https://pilot.cervellolab.xyz/app#/s/ses_1",
            "https://pilot.cervellolab.xyz/#/settings",
            "https://pilot.cervellolab.xyz/app?x=1#/settings",
        ] {
            assert_eq!(parse_url(app).unwrap(), "https://pilot.cervellolab.xyz", "{app}");
        }
        assert_eq!(parse_url("https://host.example/cervello").unwrap(), "https://host.example/cervello");
        for bad in [
            "http://pilot.example.com",
            "http://127.0.0.1.evil.com",
            "ftp://x",
            "pilot.example.com",
            "https://",
            "https://#x",
            "https:///app",
        ] {
            assert!(parse_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn default_server_is_https_and_links_use_the_app_routes() {
        assert_eq!(parse_url(DEFAULT_SERVER).unwrap(), "https://pilot.cervellolab.xyz");
        let c = Client::new(Login { url: DEFAULT_SERVER.into(), token: "t".into() }).unwrap();
        assert_eq!(c.app_link(), "https://pilot.cervellolab.xyz/app");
        assert_eq!(c.session_link("ses_1"), "https://pilot.cervellolab.xyz/app#/s/ses_1");
    }

    #[test]
    fn title_is_first_line_capped() {
        assert_eq!(title_of("\n  Fix login\nmore detail"), "Fix login");
        assert_eq!(title_of(&"x".repeat(150)).chars().count(), 101);
    }

    #[test]
    fn session_ids_and_repos_are_checked() {
        assert!(valid_session_id("ses_1-a"));
        for bad in ["", "../x", "a/b", "a?b", "a b", &"x".repeat(129)] {
            assert!(!valid_session_id(bad), "{bad}");
        }
        assert!(valid_repo("acme/web.app"));
        for bad in ["acme", "acme/", "/web", "a/b/c", "acme/we b", "../x", "a/.."] {
            assert!(!valid_repo(bad), "{bad}");
        }
    }

    #[test]
    fn ticket_body_checks_caps() {
        let t = NewTicket { text: "Fix it\nmore".into(), ..Default::default() };
        assert_eq!(t.body().unwrap()["title"], "Fix it");
        let t = NewTicket { text: "x".into(), title: Some("T".into()), repo: Some("a/b".into()) };
        let b = t.body().unwrap();
        assert_eq!((b["title"].as_str(), b["repo_label"].as_str()), (Some("T"), Some("a/b")));
        assert!(NewTicket { text: "  ".into(), ..Default::default() }.body().is_err());
        assert!(NewTicket { text: "x".repeat(20_001), ..Default::default() }.body().is_err());
        assert!(NewTicket { text: "x".into(), title: Some("t".repeat(201)), repo: None }.body().is_err());
        assert!(NewTicket { text: "x".into(), title: None, repo: Some("nope".into()) }.body().is_err());
    }

    #[test]
    fn pr_url_falls_back_to_the_artifacts() {
        let running =
            json!({"review": {"status": "running", "pr_url": null}, "artifacts": {"github_pr_url": "https://g/p/1"}});
        assert_eq!(pr_url(&running), Some("https://g/p/1"));
        assert!(review_running(&running));
        let done = json!({"review": {"status": "done", "pr_url": "https://g/p/2"}, "artifacts": {"github_pr_url": "https://g/p/1"}});
        assert_eq!(pr_url(&done), Some("https://g/p/2"));
        assert!(!review_running(&done));
        assert_eq!(pr_url(&json!({"review": {"pr_url": ""}})), None);
    }

    #[test]
    fn debug_hides_the_token() {
        let l = Login { url: "https://x".into(), token: "cv_secret".into() };
        assert!(!format!("{l:?}").contains("cv_secret"));
    }
}
