#![allow(dead_code)]

use cervello_contract::ReviewRequest;
use cervello_engine::{Config, Engine, NullSink};
use cervello_mcp::CervelloServer;
use cervello_providers::{MockProvider, MockRule};
use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::RunningService;
use rmcp::{RoleClient, ServiceExt};
use std::path::Path;
use std::sync::Arc;

pub fn finding_json(title: &str) -> String {
    serde_json::json!({"findings":[{"category":"logic","severity":"high","confidence":0.7,"path":"app.py",
        "start_line":1,"end_line":2,"title":title,"explanation":"returns a - b","evidence_quote":"return a - b",
        "recommended_action":"use +","reproducible":true,"repro_hint":"assert add(1,1)==2"}]})
    .to_string()
}

pub fn mock(text: &str) -> Arc<MockProvider> {
    Arc::new(MockProvider::new(
        vec![MockRule { kind: "review.v2".into(), contains: None, text: text.into() }],
        "{\"findings\":[]}".into(),
    ))
}

/// An engine on `repo` using the mock provider, with `home` as its store.
pub fn engine(repo: &Path, home: &Path, provider: Arc<MockProvider>) -> Engine {
    let config = Config { default_provider: "mock".into(), ..Default::default() };
    let mut e = Engine::with_config(repo.to_path_buf(), home, config).unwrap();
    e.set_provider_override(provider);
    e
}

/// A repo whose working tree changes `add` to subtract.
pub fn changed_repo() -> tempfile::TempDir {
    let repo = cervello_testkit::repo_with_commit();
    cervello_testkit::write(repo.path(), "app.py", "def add(a, b):\n    return a - b\n");
    repo
}

/// Seed the store with one review whose single finding has `title`.
pub async fn seeded(repo: &Path, home: &Path, title: &str) -> Engine {
    let e = engine(repo, home, mock(&finding_json(title)));
    let report = e.review(&ReviewRequest::default(), &NullSink).await.unwrap();
    assert_eq!(report.findings.len(), 1, "{report:?}");
    e
}

pub async fn connect(server: CervelloServer) -> RunningService<RoleClient, ()> {
    let (server_io, client_io) = tokio::io::duplex(1 << 16);
    tokio::spawn(async move {
        let running = server.serve(server_io).await.expect("server starts");
        let _ = running.waiting().await;
    });
    ().serve(client_io).await.expect("client connects")
}

pub async fn call(client: &RunningService<RoleClient, ()>, tool: &str, args: serde_json::Value) -> CallToolResult {
    let mut params = CallToolRequestParams::new(tool.to_string());
    if let serde_json::Value::Object(map) = args {
        params = params.with_arguments(map);
    }
    client.call_tool(params).await.expect("call succeeds at the protocol level")
}

pub fn text(r: &CallToolResult) -> String {
    r.content.iter().filter_map(|c| c.as_text().map(|t| t.text.clone())).collect::<Vec<_>>().join("\n")
}
