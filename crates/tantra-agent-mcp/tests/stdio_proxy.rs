//! Tests for the stdio runtime-proxy mode (gap 0026).

use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use serde_json::{Value, json};
use tantra_agent_mcp::{McpServer, RuntimeMcpProxy, run_stdio_proxy};
use tokio::sync::Mutex;

type Recorded = Arc<Mutex<Vec<(Method, Option<String>, Option<String>, String)>>>;

#[derive(Clone)]
struct Fake {
    rec: Recorded,
    /// Status to return for requests whose body contains the marker id.
    fail: Option<(String, u16, Option<&'static str>)>,
    /// Custom (status, body) for requests whose body contains the marker.
    custom: Option<(String, u16, String)>,
    no_session_header: bool,
    init_delay_ms: u64,
}

async fn handler(
    State(f): State<Fake>,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let hdr = |n: &str| {
        headers
            .get(n)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
    let body = String::from_utf8_lossy(&body).into_owned();
    f.rec.lock().await.push((
        method.clone(),
        hdr("mcp-session-id"),
        hdr("authorization"),
        body.clone(),
    ));
    if method == Method::DELETE {
        return StatusCode::NO_CONTENT.into_response();
    }
    if let Some((marker, status, b)) = &f.custom
        && body.contains(marker.as_str())
    {
        return (StatusCode::from_u16(*status).unwrap(), b.clone()).into_response();
    }
    if let Some((marker, status, reason)) = &f.fail
        && body.contains(marker.as_str())
    {
        let env = json!({"error": {"code": "x", "message": "boom",
            "context": {"reason": reason}, "retryable": false}});
        return (StatusCode::from_u16(*status).unwrap(), env.to_string()).into_response();
    }
    let v: Value = serde_json::from_str(&body).unwrap();
    let Some(id) = v.get("id") else {
        return StatusCode::ACCEPTED.into_response();
    };
    if v["method"] == "initialize" {
        if f.init_delay_ms > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(f.init_delay_ms)).await;
        }
        if f.no_session_header {
            let b =
                json!({"jsonrpc":"2.0","id":id,"result":{"serverInfo":{"name":"tantra-runtime"}}});
            return (StatusCode::OK, b.to_string()).into_response();
        }
        let b = json!({"jsonrpc":"2.0","id":id,"result":{"serverInfo":{"name":"tantra-runtime"}}});
        return (StatusCode::OK, [("mcp-session-id", "s-1")], b.to_string()).into_response();
    }
    let b = json!({"jsonrpc":"2.0","id":id,"result":{"tools":[]}});
    (StatusCode::OK, b.to_string()).into_response()
}

async fn spawn_fake(fail: Option<(String, u16, Option<&'static str>)>) -> (String, Recorded) {
    spawn_with(Fake {
        rec: Arc::default(),
        fail,
        custom: None,
        no_session_header: false,
        init_delay_ms: 0,
    })
    .await
}

async fn spawn_with(fake: Fake) -> (String, Recorded) {
    let rec: Recorded = fake.rec.clone();
    let app = Router::new()
        .route("/api/v2/mcp", any(handler))
        .with_state(fake);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, rec)
}

async fn run(url: &str, input: &str) -> Vec<Value> {
    let proxy = Arc::new(RuntimeMcpProxy::new(url, Some("tok".into())).unwrap());
    let mut out: Vec<u8> = Vec::new();
    run_stdio_proxy(
        proxy,
        Arc::new(McpServer::new()),
        std::io::Cursor::new(input.as_bytes().to_vec()),
        &mut out,
    )
    .await
    .unwrap();
    String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

const INIT: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#;
const LIST: &str = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#;

#[tokio::test]
async fn forwards_with_bearer_and_session_header() {
    let (url, rec) = spawn_fake(None).await;
    let out = run(&url, &format!("{INIT}\n{LIST}\n")).await;
    assert_eq!(out.len(), 2);
    assert_eq!(out[0]["result"]["serverInfo"]["mode"], "runtime-proxy");
    let r = rec.lock().await;
    assert_eq!(r[0].1, None);
    assert_eq!(r[1].1.as_deref(), Some("s-1"));
    assert_eq!(r[1].2.as_deref(), Some("Bearer tok"));
}

#[tokio::test]
async fn eof_deletes_the_session() {
    let (url, rec) = spawn_fake(None).await;
    run(&url, &format!("{INIT}\n{LIST}\n")).await;
    let r = rec.lock().await;
    let last = r.last().unwrap();
    assert_eq!(last.0, Method::DELETE);
    assert_eq!(last.1.as_deref(), Some("s-1"));
}

#[tokio::test]
async fn http_401_and_404_become_jsonrpc_errors() {
    let (url, _) = spawn_fake(Some(("\"id\":7".into(), 401, None))).await;
    let out = run(
        &url,
        "{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"tools/list\"}\n",
    )
    .await;
    assert_eq!(out[0]["id"], 7);
    assert_eq!(out[0]["error"]["code"], -32001);

    let (url, _) = spawn_fake(Some((
        "\"id\":8".into(),
        404,
        Some("mcp_session_not_found"),
    )))
    .await;
    let out = run(
        &url,
        &format!("{INIT}\n{{\"jsonrpc\":\"2.0\",\"id\":8,\"method\":\"tools/list\"}}\n"),
    )
    .await;
    assert_eq!(out[1]["id"], 8);
    assert_eq!(out[1]["error"]["code"], -32002);
    assert_eq!(out[1]["error"]["data"]["reason"], "mcp_session_not_found");
}

#[tokio::test]
async fn notification_produces_no_output() {
    let (url, _) = spawn_fake(None).await;
    let out = run(
        &url,
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
    )
    .await;
    assert!(out.is_empty());
}

#[tokio::test]
async fn unreachable_runtime_falls_back_in_process() {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    drop(l);
    let out = run(&url, &format!("{INIT}\n")).await;
    assert_eq!(out[0]["result"]["serverInfo"]["name"], "tantra-agent");
    assert_eq!(out[0]["result"]["serverInfo"]["mode"], "in-process");
}

fn base_fake() -> Fake {
    Fake {
        rec: Arc::default(),
        fail: None,
        custom: None,
        no_session_header: false,
        init_delay_ms: 0,
    }
}

#[tokio::test]
async fn string_id_is_echoed_in_error_reply() {
    let (url, _) = spawn_fake(Some(("\"id\":\"abc\"".into(), 401, None))).await;
    let out = run(
        &url,
        "{\"jsonrpc\":\"2.0\",\"id\":\"abc\",\"method\":\"tools/list\"}\n",
    )
    .await;
    assert_eq!(out[0]["error"]["code"], -32001);
    assert_eq!(out[0]["id"], "abc");
}

#[tokio::test]
async fn non_json_2xx_body_is_an_internal_error() {
    let (url, _) = spawn_with(Fake {
        custom: Some(("\"id\":3".into(), 200, "not json".into())),
        ..base_fake()
    })
    .await;
    let out = run(
        &url,
        "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/list\"}\n",
    )
    .await;
    assert_eq!(out[0]["error"]["code"], -32603);
    assert_eq!(out[0]["id"], 3);
}

#[tokio::test]
async fn empty_body_for_a_request_is_an_error() {
    let (url, _) = spawn_with(Fake {
        custom: Some(("\"id\":4".into(), 202, String::new())),
        ..base_fake()
    })
    .await;
    let out = run(
        &url,
        "{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"tools/list\"}\n",
    )
    .await;
    assert_eq!(out.len(), 1);
    assert_eq!(out[0]["error"]["code"], -32603);
    assert_eq!(out[0]["id"], 4);
}

#[tokio::test]
async fn timeout_on_first_message_does_not_fall_back() {
    let (url, _) = spawn_with(Fake {
        init_delay_ms: 2000,
        ..base_fake()
    })
    .await;
    let proxy = Arc::new(
        RuntimeMcpProxy::new(url, None)
            .unwrap()
            .with_request_timeout(std::time::Duration::from_millis(200)),
    );
    let mut out: Vec<u8> = Vec::new();
    run_stdio_proxy(
        proxy,
        Arc::new(McpServer::new()),
        std::io::Cursor::new(format!("{INIT}\n").into_bytes()),
        &mut out,
    )
    .await
    .unwrap();
    let v: Value =
        serde_json::from_str(String::from_utf8(out).unwrap().lines().next().unwrap()).unwrap();
    assert_eq!(v["error"]["code"], -32004);
    assert_ne!(v["result"]["serverInfo"]["mode"], "in-process");
}

#[tokio::test]
async fn no_delete_without_a_session() {
    let (url, rec) = spawn_with(Fake {
        no_session_header: true,
        ..base_fake()
    })
    .await;
    run(&url, &format!("{INIT}\n")).await;
    assert!(rec.lock().await.iter().all(|r| r.0 != Method::DELETE));
}

#[test]
fn credentials_in_url_are_rejected() {
    assert!(RuntimeMcpProxy::new("http://u:p@127.0.0.1:1", None).is_err());
}
