//! `cervello login | ticket | session` against a fake Cervello server.

use assert_cmd::Command;
use predicates::prelude::*;
use serde_json::{Value, json};
use wiremock::matchers::{body_partial_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const TOKEN: &str = "cv_test_token";

fn cervello(home: &std::path::Path) -> Command {
    let mut c = Command::cargo_bin("cervello").unwrap();
    c.arg("--home").arg(home).env_remove("CERVELLO_SERVER").env_remove("CERVELLO_TOKEN").env("CERVELLO_POLL_MS", "10");
    c
}

async fn run(c: Command) -> assert_cmd::assert::Assert {
    let mut c = c;
    tokio::task::spawn_blocking(move || c.assert()).await.unwrap()
}

async fn server() -> MockServer {
    let s = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/sessions"))
        .and(query_param("limit", "1"))
        .and(header("X-API-Key", TOKEN))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"sessions": []})))
        .mount(&s)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/sessions"))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({"detail": "bad key"})))
        .mount(&s)
        .await;
    s
}

async fn logged_in(s: &MockServer) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let mut c = cervello(home.path());
    c.args(["login", &s.uri()]).env("CERVELLO_TOKEN", TOKEN);
    run(c)
        .await
        .success()
        .stdout(predicate::str::contains("Logged in to"))
        .stdout(predicate::str::contains(format!("Web app: {}/app ", s.uri())));
    home
}

/// Answers each GET with the next session state, then repeats the last one.
struct Sequence(std::sync::Mutex<Vec<Value>>);

impl Respond for Sequence {
    fn respond(&self, _: &Request) -> ResponseTemplate {
        let mut v = self.0.lock().unwrap();
        let next = if v.len() > 1 { v.remove(0) } else { v[0].clone() };
        // A value that already has the envelope is sent as is.
        let body = if next.get("session").is_some() { next } else { json!({"session": next, "pr_draft": null}) };
        ResponseTemplate::new(200).set_body_json(body)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn login_saves_a_private_file_and_rejects_a_bad_token() {
    let s = server().await;
    let home = logged_in(&s).await;
    let file = home.path().join("server.toml");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    }

    let other = tempfile::tempdir().unwrap();
    let mut c = cervello(other.path());
    c.args(["login", &s.uri()]).env("CERVELLO_TOKEN", "cv_wrong");
    run(c)
        .await
        .failure()
        .stderr(predicate::str::contains("token rejected"))
        .stderr(predicate::str::contains("invite-only during the pilot — request it at https://www.cervellolab.xyz"));
    assert!(!other.path().join("server.toml").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn ticket_files_and_follows_the_run_to_the_pull_request() {
    let s = server().await;
    let home = logged_in(&s).await;
    Mock::given(method("POST"))
        .and(path("/api/sessions"))
        .and(header("X-API-Key", TOKEN))
        .and(body_partial_json(json!({"title": "Add hello.py", "repo_label": "acme/web"})))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"id": "ses_1", "status": "pending", "repo_label": "acme/web"})),
        )
        .expect(1)
        .mount(&s)
        .await;
    let pr = "https://github.com/acme/web/pull/7";
    let states = vec![
        json!({"id": "ses_1", "status": "executing"}),
        json!({"id": "ses_1", "status": "completed", "review": {"pr_url": pr, "findings_count": 2, "model": "gemini-x", "posted": true}}),
    ];
    Mock::given(method("GET")).and(path("/api/sessions/ses_1")).respond_with(Sequence(states.into())).mount(&s).await;

    let mut c = cervello(home.path());
    c.args(["ticket", "Add hello.py\nwith a test", "--on", "acme/web"]);
    run(c)
        .await
        .success()
        .stdout(predicate::str::contains(format!("Pull request: {pr}")))
        .stdout(predicate::str::contains("2 finding(s) by gemini-x, posted on the PR"))
        .stdout(predicate::str::contains("Session ses_1"));
}

/// The server reports the review as running once the PR is open: keep
/// following until it finishes; the PR link comes from the artifacts.
#[tokio::test(flavor = "multi_thread")]
async fn watch_waits_for_a_running_review_and_takes_the_pr_from_artifacts() {
    let s = server().await;
    let home = logged_in(&s).await;
    let pr = "https://github.com/acme/web/pull/9";
    let running = json!({"session": {"id": "ses_9", "status": "completed",
        "review": {"status": "running", "pr_url": null, "model": null}},
        "artifacts": {"github_pr_url": pr}});
    let states = vec![
        running.clone(),
        running.clone(),
        json!({"session": {"id": "ses_9", "status": "completed",
            "review": {"status": "done", "pr_url": null, "findings_count": 1, "model": "gemini-x", "posted": true}},
            "artifacts": {"github_pr_url": pr}}),
    ];
    let seq = Sequence(states.into());
    Mock::given(method("GET")).and(path("/api/sessions/ses_9")).respond_with(seq).expect(3).mount(&s).await;

    let mut c = cervello(home.path());
    c.args(["session", "ses_9", "--wait"]);
    run(c)
        .await
        .success()
        .stdout(predicate::str::contains(format!("Pull request: {pr}")))
        .stdout(predicate::str::contains("1 finding(s) by gemini-x"));

    // Without --wait a running review is reported as running, with the PR.
    let s2 = server().await;
    let home2 = logged_in(&s2).await;
    Mock::given(method("GET"))
        .and(path("/api/sessions/ses_9"))
        .respond_with(ResponseTemplate::new(200).set_body_json(running))
        .mount(&s2)
        .await;
    let mut c = cervello(home2.path());
    c.args(["session", "ses_9"]);
    run(c)
        .await
        .success()
        .stdout(predicate::str::contains(format!("Pull request: {pr}")))
        .stdout(predicate::str::contains("Review: still running"));
}

#[tokio::test(flavor = "multi_thread")]
async fn setup_errors_say_what_to_fix() {
    let s = server().await;
    let home = logged_in(&s).await;
    Mock::given(method("POST"))
        .and(path("/api/sessions"))
        .respond_with(ResponseTemplate::new(409).set_body_json(json!({"detail": {
            "error_code": "llm_key_required", "message": "Add a model key in Settings → Model keys."}})))
        .mount(&s)
        .await;
    let mut c = cervello(home.path());
    c.args(["ticket", "Fix it"]);
    run(c)
        .await
        .failure()
        .stderr(predicate::str::contains("Add a model key in Settings → Model keys. (llm_key_required)"))
        .stderr(predicate::str::contains("/app#/settings"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_run_names_the_step_and_exits_2() {
    let s = server().await;
    let home = logged_in(&s).await;
    Mock::given(method("GET"))
        .and(path("/api/sessions/ses_2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"session": {"id": "ses_2", "status": "failed",
            "failure": {"step": "push", "error_code": "github_pat_read_only"}}})))
        .mount(&s)
        .await;
    let mut c = cervello(home.path());
    c.args(["session", "ses_2"]);
    run(c)
        .await
        .code(2)
        .stdout(predicate::str::contains("Failed at push: github_pat_read_only"))
        .stdout(predicate::str::contains("/app#/s/ses_2"));
}

#[tokio::test(flavor = "multi_thread")]
async fn commands_need_a_login() {
    let home = tempfile::tempdir().unwrap();
    let mut c = cervello(home.path());
    c.args(["ticket", "Fix it"]);
    run(c).await.failure().stderr(predicate::str::contains("cervello login"));
}

/// Without a URL, login targets the hosted platform; without a token it
/// says how to get one, before any request is made.
#[tokio::test(flavor = "multi_thread")]
async fn login_without_a_token_says_how_to_get_access() {
    let home = tempfile::tempdir().unwrap();
    let mut c = cervello(home.path());
    c.arg("login").write_stdin("");
    run(c)
        .await
        .failure()
        .stderr(predicate::str::contains("no token given"))
        .stderr(predicate::str::contains("request it at https://www.cervellolab.xyz"));
    assert!(!home.path().join("server.toml").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn session_ids_are_checked_and_unknown_statuses_exit_2() {
    let s = server().await;
    let home = logged_in(&s).await;
    for (id, status) in [("ses_u", "exploded"), ("ses_r", "executing")] {
        Mock::given(method("GET"))
            .and(path(format!("/api/sessions/{id}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"session": {"id": id, "status": status}})))
            .mount(&s)
            .await;
    }
    let mut c = cervello(home.path());
    c.args(["session", "../admin"]);
    run(c).await.code(2).stderr(predicate::str::contains("is not a session id"));

    let mut c = cervello(home.path());
    c.args(["session", "ses_u"]);
    run(c).await.code(2).stdout(predicate::str::contains("Unknown status \"exploded\""));
    let mut c = cervello(home.path());
    c.args(["session", "ses_u", "--json"]);
    run(c).await.code(2);
    let mut c = cervello(home.path());
    c.args(["session", "ses_u", "--wait"]);
    run(c).await.code(2);

    let mut c = cervello(home.path());
    c.args(["session", "ses_r"]);
    run(c).await.success().stdout(predicate::str::contains("Still running (executing)"));
    // Only the two valid ids reached the server.
    let hits = s.received_requests().await.unwrap();
    assert!(hits.iter().all(|r| !r.url.path().contains("admin")));
}
