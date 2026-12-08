//! `cervello login | logout | ticket | session`: terminal front end for
//! `cervello_server_client`, which owns the login file and the HTTP calls.

use anyhow::{anyhow, bail};
use cervello_server_client::{
    ACCESS_HINT, Client, Login, NewTicket, load, parse_url, pr_url, review_running, save, title_of, valid_session_id,
};
use serde_json::Value;
use std::io::{BufRead, IsTerminal, Write};
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

/// The login for `cervello mcp`'s platform tools: `None` without one. The
/// tools read it again on every call. A broken login only turns them off
/// (one stderr line, no token).
pub fn platform(home: &Path) -> Option<cervello_mcp::Platform> {
    cervello_mcp::Platform::saved(home).unwrap_or_else(|e| {
        eprintln!("cervello mcp: platform tools off: {e}");
        None
    })
}

pub fn logout(home: &Path) -> anyhow::Result<()> {
    if cervello_server_client::remove(home)? {
        println!("Logged out.");
    } else {
        println!("Not logged in.");
    }
    Ok(())
}

/// Read the token without echoing it when stdin is a terminal.
fn read_token() -> anyhow::Result<String> {
    let tty = std::io::stdin().is_terminal();
    if tty {
        eprintln!("No access token yet? {ACCESS_HINT}");
        eprint!("Access token (starts with cv_; input hidden): ");
        std::io::stderr().flush()?;
        let _ = std::process::Command::new("stty").arg("-echo").status();
    }
    let mut line = String::new();
    let read = std::io::stdin().lock().read_line(&mut line);
    if tty {
        let _ = std::process::Command::new("stty").arg("echo").status();
        eprintln!();
    }
    read?;
    let token = line.trim().to_string();
    if token.is_empty() {
        bail!("no token given. {ACCESS_HINT}");
    }
    Ok(token)
}

/// Log in to `raw_url`, or to the hosted platform when none is given.
pub async fn login(home: &Path, raw_url: Option<&str>) -> anyhow::Result<()> {
    let url = parse_url(raw_url.unwrap_or(cervello_server_client::DEFAULT_SERVER))?;
    let token = match std::env::var("CERVELLO_TOKEN") {
        Ok(t) if !t.trim().is_empty() => t.trim().to_string(),
        _ => read_token()?,
    };
    let client = Client::new(Login { url: url.clone(), token })?;
    client.get("/api/sessions?limit=1").await?;
    save(home, client.login())?;
    println!("Logged in to {url}.");
    println!("Web app: {} (the sessions you file here appear there too).", client.app_link());
    if let Ok(setup) = client.get("/api/pilot/setup").await {
        if setup["ready"].as_bool() == Some(true) {
            println!("Ready: file a ticket with `cervello ticket \"<what to change>\"`.");
        } else {
            println!(
                "Finish setup in {}#/settings (model key and GitHub token), then file a ticket.",
                client.app_link()
            );
        }
    }
    Ok(())
}

pub struct TicketArgs<'a> {
    pub text: &'a str,
    pub body: Option<String>,
    pub repo: Option<&'a str>,
    pub wait: bool,
    pub json: bool,
}

pub async fn ticket(home: &Path, a: TicketArgs<'_>) -> anyhow::Result<ExitCode> {
    let client = Client::new(load(home)?)?;
    let title = title_of(a.text);
    if title.is_empty() {
        bail!("describe the change, e.g. cervello ticket \"Add input validation to parse_date\"");
    }
    let t = NewTicket {
        text: a.body.unwrap_or_else(|| a.text.to_string()),
        title: Some(title),
        repo: a.repo.map(str::to_string),
    };
    let s = client.file_ticket(&t).await?;
    let id = s["id"]
        .as_str()
        .filter(|id| valid_session_id(id))
        .ok_or_else(|| anyhow!("server did not return a valid session id"))?
        .to_string();
    if !a.wait {
        if a.json {
            println!("{}", serde_json::to_string_pretty(&s)?);
        } else {
            println!(
                "Filed {id} on {}. Follow it: cervello session {id} --wait",
                s["repo_label"].as_str().unwrap_or("?")
            );
        }
        return Ok(ExitCode::SUCCESS);
    }
    if !a.json {
        eprintln!(
            "Filed {id} on {}. Ctrl-C stops watching; the run continues on the server.",
            s["repo_label"].as_str().unwrap_or("?")
        );
    }
    watch(&client, &id, a.json).await
}

pub async fn session(home: &Path, id: &str, wait: bool, json: bool) -> anyhow::Result<ExitCode> {
    if !valid_session_id(id) {
        bail!("{id:?} is not a session id (1-128 letters, digits, '_' or '-')");
    }
    let client = Client::new(load(home)?)?;
    if wait {
        return watch(&client, id, json).await;
    }
    let s = client.session(id).await?;
    report(&client, &s, json)
}

fn poll_interval() -> Duration {
    let ms = std::env::var("CERVELLO_POLL_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(3000u64);
    Duration::from_millis(ms.max(10))
}

/// Statuses of a run still in progress. Any other status ends `--wait`.
fn is_running(status: &str) -> bool {
    matches!(status, "pending" | "planning" | "executing" | "pr_drafted")
}

async fn watch(client: &Client, id: &str, json: bool) -> anyhow::Result<ExitCode> {
    let mut last = String::new();
    loop {
        let s = client.session(id).await?;
        let status = s["status"].as_str().unwrap_or("unknown").to_string();
        if status != last && !json {
            eprintln!("· {status}");
            last.clone_from(&status);
        }
        // The automatic review starts once the run completes; wait for it.
        let review_pending = status == "completed"
            && ((s["review"].is_null() && s["review_error_code"].is_null()) || review_running(&s));
        if !is_running(&status) && !review_pending {
            return report(client, &s, json);
        }
        tokio::time::sleep(poll_interval()).await;
    }
}

fn report(client: &Client, s: &Value, json: bool) -> anyhow::Result<ExitCode> {
    let id = s["id"].as_str().unwrap_or("?");
    let status = s["status"].as_str().unwrap_or("unknown");
    let code = match status {
        "completed" => ExitCode::SUCCESS,
        "paused_for_approval" => ExitCode::from(3),
        "failed" | "canceled" => ExitCode::from(2),
        s if is_running(s) => ExitCode::SUCCESS,
        _ => ExitCode::from(2),
    };
    if json {
        println!("{}", serde_json::to_string_pretty(s)?);
        return Ok(code);
    }
    let review = &s["review"];
    match status {
        "completed" => {
            match pr_url(s) {
                Some(pr) => println!("✓ Pull request: {pr}"),
                None => println!("✓ Completed (no pull request was opened)"),
            }
            if review_running(s) {
                println!("  Review: still running (cervello session {id} --wait follows it)");
            } else if review.is_object() {
                let n = review["findings_count"].as_u64().unwrap_or(0);
                let model = review["model"].as_str().unwrap_or("?");
                let posted = if review["posted"].as_bool() == Some(true) { "posted on the PR" } else { "not posted" };
                println!("  Review: {n} finding(s) by {model}, {posted}");
            } else if let Some(err) = s["review_error_code"].as_str() {
                println!("  Review failed: {err}");
            }
            if s["large_deletion"].as_bool() == Some(true) {
                println!("  Warning: the change deletes a large part of a file; the PR is a draft.");
            }
            if let Some(err) = s["error"].as_str() {
                println!("  Note: {err}");
            }
        }
        "paused_for_approval" => println!("Waiting for your approval: {}", client.session_link(id)),
        "canceled" => println!("✗ Canceled"),
        s if is_running(s) => println!("… Still running ({s}). Follow it: cervello session {id} --wait"),
        "failed" => {
            let f = &s["failure"];
            let code = f["error_code"].as_str().or(s["error_code"].as_str()).unwrap_or("unknown_error");
            match f["step"].as_str() {
                Some(step) => println!("✗ Failed at {step}: {code}"),
                None => println!("✗ {status}: {code}"),
            }
            println!("  Fix and retry: {}", client.session_link(id));
        }
        other => println!("✗ Unknown status {:?}; see {}", other, client.session_link(id)),
    }
    println!("  Session {id} (quote this id when you ask for help)");
    Ok(code)
}
