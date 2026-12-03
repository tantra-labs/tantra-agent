//! Secret-redaction, size-cap and error-hygiene tests for `OpenAiCompatibleProvider`
//! (tantra-agent gap 0015).

use std::net::SocketAddr;

use axum::Router;
use axum::body::Body;
use axum::http::{Response, StatusCode};
use axum::routing::post;
use futures::StreamExt;

use tantra_agent_llm::openai_compat::MAX_SSE_LINE_BYTES;
use tantra_agent_llm::{
    ChatMessage, ChatRequest, ChatStreamEvent, LlmError, LlmProvider, OpenAiCompatibleProvider,
};

async fn spawn_router(app: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let addr = listener.local_addr().expect("listener local address");
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("axum server");
    });
    addr
}

fn request() -> ChatRequest {
    ChatRequest {
        messages: vec![ChatMessage::user("hello")],
        system_prompt: None,
        tools: Vec::new(),
        temperature: None,
        max_tokens: None,
    }
}

fn sse(body: String) -> Response<Body> {
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/event-stream")
        .body(Body::from(body))
        .expect("build SSE response")
}

async fn last_stream_error(provider: &OpenAiCompatibleProvider) -> Option<LlmError> {
    let mut stream = provider.chat_stream(&request()).await.expect("chat_stream");
    let mut err = None;
    while let Some(item) = stream.next().await {
        if let Err(e) = item {
            err = Some(e);
        } else if let Ok(ChatStreamEvent::MessageEnd { .. }) = item {
            break;
        }
    }
    err
}

#[test]
fn debug_redacts_api_key() {
    let p = OpenAiCompatibleProvider::new("http://x/v1", Some("sk-live-SECRET123".into()), "m");
    let dbg = format!("{p:?}");
    assert!(!dbg.contains("sk-live-SECRET123"));
    assert!(dbg.contains("[REDACTED]"));
}

#[tokio::test]
async fn stream_total_cap_yields_response_too_large() {
    let big = "a".repeat(10_000);
    let line = format!(
        "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{big}\"}},\"finish_reason\":null}}]}}\n\n"
    );
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move || {
            let line = line.clone();
            async move { sse(line) }
        }),
    );
    let addr = spawn_router(app).await;
    let provider = OpenAiCompatibleProvider::new(format!("http://{addr}/v1"), None, "m")
        .with_max_response_bytes(4096);
    let err = last_stream_error(&provider).await;
    assert!(
        matches!(err, Some(LlmError::ResponseTooLarge { .. })),
        "{err:?}"
    );
}

#[tokio::test]
async fn single_sse_line_without_newline_is_capped() {
    let body = format!("data: {}", "a".repeat(MAX_SSE_LINE_BYTES + 1024));
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move || {
            let body = body.clone();
            async move { sse(body) }
        }),
    );
    let addr = spawn_router(app).await;
    let provider = OpenAiCompatibleProvider::new(format!("http://{addr}/v1"), None, "m");
    let err = last_stream_error(&provider).await;
    assert!(
        matches!(err, Some(LlmError::ResponseTooLarge { .. })),
        "{err:?}"
    );
}

#[tokio::test]
async fn complete_oversized_sse_line_is_capped() {
    let body = format!("data: {}\n\n", "a".repeat(MAX_SSE_LINE_BYTES + 1024));
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move || {
            let body = body.clone();
            async move { sse(body) }
        }),
    );
    let addr = spawn_router(app).await;
    let provider = OpenAiCompatibleProvider::new(format!("http://{addr}/v1"), None, "m");
    let err = last_stream_error(&provider).await;
    assert!(
        matches!(err, Some(LlmError::ResponseTooLarge { .. })),
        "{err:?}"
    );
}

#[tokio::test]
async fn streaming_503_keeps_upstream_message() {
    let app = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            Response::builder()
                .status(StatusCode::SERVICE_UNAVAILABLE)
                .header("content-type", "application/json")
                .body(Body::from(
                    "{\"error\":{\"message\":\"upstream overloaded\"}}",
                ))
                .expect("build response")
        }),
    );
    let addr = spawn_router(app).await;
    let provider = OpenAiCompatibleProvider::new(format!("http://{addr}/v1"), None, "m");
    let res = provider.chat_stream(&request()).await;
    match res {
        Err(LlmError::Transport(msg)) => assert!(msg.contains("upstream overloaded"), "{msg}"),
        other => panic!("unexpected: {:?}", other.map(|_| ())),
    }
}

#[tokio::test]
async fn generate_body_over_cap_is_rejected() {
    let big = "a".repeat(10_000);
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move || {
            let big = big.clone();
            async move {
                Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "application/json")
                    .body(Body::from(format!("{{\"pad\":\"{big}\"}}")))
                    .expect("build response")
            }
        }),
    );
    let addr = spawn_router(app).await;
    let provider = OpenAiCompatibleProvider::new(format!("http://{addr}/v1"), None, "m")
        .with_max_response_bytes(4096);
    let res = provider.generate("hi").await;
    assert!(
        matches!(res, Err(LlmError::ResponseTooLarge { .. })),
        "{:?}",
        res.map(|_| ())
    );
}

#[tokio::test]
async fn transport_error_omits_url() {
    let provider = OpenAiCompatibleProvider::new("http://127.0.0.1:9/v1", None, "m");
    let res = provider.chat_stream(&request()).await;
    match res {
        Err(LlmError::Transport(msg)) => {
            assert!(!msg.contains("127.0.0.1:9/v1/chat/completions"), "{msg}")
        }
        other => panic!("unexpected: {:?}", other.map(|_| ())),
    }
}
