//! The client against a fake server: envelopes, error mapping, no token leaks.

use cervello_server_client::{Client, Error, Login, NewTicket, load, remove, save};
use serde_json::json;
use wiremock::matchers::{body_partial_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TOKEN: &str = "cv_client_test_token";

fn client(url: &str) -> Client {
    Client::new(Login { url: url.into(), token: TOKEN.into() }).unwrap()
}

#[tokio::test]
async fn session_is_unwrapped_and_sessions_listed() {
    let s = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/sessions/ses_1"))
        .and(header("X-API-Key", TOKEN))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"session": {"id": "ses_1", "status": "executing"}})),
        )
        .mount(&s)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/sessions"))
        .and(query_param("limit", "3"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"sessions": [{"id": "a"}, {"id": "b"}]})))
        .mount(&s)
        .await;
    let c = client(&s.uri());
    assert_eq!(c.session("ses_1").await.unwrap()["status"], "executing");
    assert_eq!(c.sessions(3).await.unwrap().len(), 2);
    assert!(matches!(c.session("../x").await, Err(Error::Invalid(_))));
}

#[tokio::test]
async fn file_ticket_posts_the_checked_body() {
    let s = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/sessions"))
        .and(body_partial_json(json!({"title": "Fix it", "body": "Fix it\nplease", "repo_label": "a/b"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": "ses_9", "status": "pending"})))
        .expect(1)
        .mount(&s)
        .await;
    let t = NewTicket { text: "Fix it\nplease".into(), title: None, repo: Some("a/b".into()) };
    assert_eq!(client(&s.uri()).file_ticket(&t).await.unwrap()["id"], "ses_9");
}

#[tokio::test]
async fn errors_are_mapped_and_never_carry_the_token() {
    let s = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/sessions/denied"))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({"detail": "bad key"})))
        .mount(&s)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/sessions/setup"))
        .respond_with(
            ResponseTemplate::new(409)
                .set_body_json(json!({"detail": {"error_code": "llm_key_required", "message": "Add a key."}})),
        )
        .mount(&s)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/sessions/boom"))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({"detail": "kaput"})))
        .mount(&s)
        .await;
    let c = client(&s.uri());
    let e = c.session("denied").await.unwrap_err();
    assert!(matches!(e, Error::Unauthorized { .. }));
    assert!(e.to_string().contains("token rejected") && e.to_string().contains("cervello login"), "{e}");
    assert!(matches!(c.session("setup").await.unwrap_err(), Error::Setup { code, .. } if code == "llm_key_required"));
    assert!(matches!(c.session("boom").await.unwrap_err(), Error::Http { status: 500, .. }));

    let dead = client("http://127.0.0.1:9");
    let e = dead.session("x").await.unwrap_err();
    assert!(matches!(e, Error::Network { .. }), "{e:?}");
    for e in [e.to_string(), format!("{e:?}"), format!("{:?}", c.login())] {
        assert!(!e.contains(TOKEN), "{e}");
    }
}

#[test]
fn login_round_trips_and_is_private() {
    let home = tempfile::tempdir().unwrap();
    // The environment overrides the saved login; skip when it is set.
    if std::env::var_os("CERVELLO_SERVER").is_some() {
        return;
    }
    assert!(matches!(load(home.path()), Err(Error::NotLoggedIn)));
    save(home.path(), &Login { url: "https://x.example".into(), token: TOKEN.into() }).unwrap();
    assert_eq!(load(home.path()).unwrap().url, "https://x.example");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(home.path().join("server.toml")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert!(remove(home.path()).unwrap());
    assert!(!remove(home.path()).unwrap());
}

/// A redirect is an error naming the target host; the token never reaches
/// the other origin (nor the same origin's redirect target).
#[tokio::test]
async fn redirects_are_not_followed_and_never_forward_the_token() {
    let (s, other) = (MockServer::start().await, MockServer::start().await);
    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"sessions": []})))
        .expect(0)
        .mount(&other)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/sessions"))
        .respond_with(ResponseTemplate::new(302).insert_header("Location", format!("{}/api/sessions", other.uri())))
        .mount(&s)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/sessions"))
        .respond_with(ResponseTemplate::new(307).insert_header("Location", "/elsewhere"))
        .mount(&s)
        .await;
    let c = client(&s.uri());
    let e = c.sessions(1).await.unwrap_err();
    assert!(matches!(e, Error::Redirect { .. }), "{e:?}");
    let msg = e.to_string();
    assert!(msg.contains("redirected to host 127.0.0.1") && msg.contains("cervello login"), "{msg}");
    assert!(!msg.contains(TOKEN));
    let e = c.file_ticket(&NewTicket { text: "x".into(), ..Default::default() }).await.unwrap_err();
    assert!(matches!(e, Error::Redirect { .. }), "{e:?}");
    assert!(other.received_requests().await.unwrap().is_empty(), "the redirect target was contacted");
}
