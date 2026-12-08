//! Resilience tests for RetryPolicy, RetryingProvider, FallbackProvider,
//! context-window propagation, and Retry-After parsing (gap 0013 / resilience).

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Response, StatusCode};
use axum::routing::post;
use futures::{StreamExt, stream};
use rust_decimal_macros::dec;
use tantra_core::Decision;

use tantra_agent_llm::{
    ChatMessage, ChatRequest, ChatStreamEvent, ConfigCatalog, ConfigError, EventStream,
    FallbackProvider, LlmError, LlmProvider, LoadedConfig, ModelCatalog, OpenAiCompatibleProvider,
    RetryPolicy, RetryingProvider, SamplingFingerprint, ScriptedFakeLlm, parse_config,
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

fn chat_request() -> ChatRequest {
    ChatRequest {
        messages: vec![ChatMessage::user("hello")],
        system_prompt: None,
        tools: Vec::new(),
        temperature: None,
        max_tokens: None,
    }
}

fn sse_response(body: impl Into<String>) -> Response<Body> {
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/event-stream")
        .body(Body::from(body.into()))
        .expect("SSE response")
}

#[tokio::test]
async fn retrying_provider_retries_429_with_retry_after_on_stream_and_generate() {
    let stream_calls = Arc::new(AtomicUsize::new(0));
    let sc = Arc::clone(&stream_calls);
    let gen_calls = Arc::new(AtomicUsize::new(0));
    let gc = Arc::clone(&gen_calls);

    let app = Router::new()
        .route(
            "/stream/chat/completions",
            post(move || {
                let sc = Arc::clone(&sc);
                async move {
                    let n = sc.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        Response::builder()
                            .status(StatusCode::TOO_MANY_REQUESTS)
                            .header("retry-after", "0")
                            .body(Body::from("slow down"))
                            .expect("429")
                    } else {
                        sse_response(
                            "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                        )
                    }
                }
            }),
        )
        .route(
            "/gen/chat/completions",
            post(move || {
                let gc = Arc::clone(&gc);
                async move {
                    let n = gc.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        Response::builder()
                            .status(StatusCode::TOO_MANY_REQUESTS)
                            .header("retry-after", "0")
                            .body(Body::from("rate limit"))
                            .expect("429")
                    } else {
                        Response::builder()
                            .status(StatusCode::OK)
                            .header("content-type", "application/json")
                            .body(Body::from(
                                r#"{"choices":[{"message":{"content":"{\"action\":\"hold\"}"}}]}"#,
                            ))
                            .expect("200")
                    }
                }
            }),
        );

    let addr = spawn_router(app).await;
    let policy = RetryPolicy::new(2, Duration::from_millis(1), Duration::from_millis(50));

    let stream_inner = Arc::new(OpenAiCompatibleProvider::new(
        format!("http://{addr}/stream"),
        None,
        "m",
    ));
    let stream_retrying = RetryingProvider::new(stream_inner, policy.clone());
    let mut stream = stream_retrying
        .chat_stream(&chat_request())
        .await
        .expect("retry succeeds");
    let mut text = String::new();
    while let Some(item) = stream.next().await {
        if let Ok(ChatStreamEvent::TextDelta { text: t }) = item {
            text.push_str(&t);
        }
    }
    assert_eq!(text, "ok");
    assert_eq!(stream_calls.load(Ordering::SeqCst), 2);

    let gen_inner = Arc::new(OpenAiCompatibleProvider::new(
        format!("http://{addr}/gen"),
        None,
        "m",
    ));
    let gen_retrying = RetryingProvider::new(gen_inner, policy);
    let (_raw, decision) = gen_retrying
        .generate("hold?")
        .await
        .expect("generate retry");
    assert!(matches!(decision, Decision::Hold { .. }));
    assert_eq!(gen_calls.load(Ordering::SeqCst), 2);
}

struct MidStreamFailingProvider {
    attempts: AtomicUsize,
}

#[async_trait]
impl LlmProvider for MidStreamFailingProvider {
    fn model_name(&self) -> &str {
        "mid-fail"
    }

    async fn generate(&self, _prompt: &str) -> Result<(String, Decision), LlmError> {
        Err(LlmError::Auth)
    }

    async fn chat_stream(&self, _request: &ChatRequest) -> Result<EventStream, LlmError> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        let events: Vec<Result<ChatStreamEvent, LlmError>> = vec![
            Ok(ChatStreamEvent::TextDelta {
                text: "partial".into(),
            }),
            Err(LlmError::Transport("broken pipe mid-stream".into())),
        ];
        Ok(Box::pin(stream::iter(events)))
    }

    fn context_window(&self) -> usize {
        8192
    }
}

#[tokio::test]
async fn mid_stream_errors_after_first_token_are_not_retried_or_failed_over() {
    let primary = Arc::new(MidStreamFailingProvider {
        attempts: AtomicUsize::new(0),
    });
    let retrying = RetryingProvider::new(
        Arc::clone(&primary),
        RetryPolicy::new(3, Duration::from_millis(1), Duration::from_millis(10)),
    );
    let mut stream = retrying
        .chat_stream(&chat_request())
        .await
        .expect("first token arrived");
    let first = stream.next().await.expect("item 1").expect("ok delta");
    assert!(matches!(first, ChatStreamEvent::TextDelta { .. }));
    let second = stream.next().await.expect("item 2");
    assert!(matches!(second, Err(LlmError::Transport(_))));
    assert_eq!(primary.attempts.load(Ordering::SeqCst), 1);

    let primary2 = Arc::new(MidStreamFailingProvider {
        attempts: AtomicUsize::new(0),
    });
    let backup = Arc::new(ScriptedFakeLlm::new("backup"));
    backup.push_text_response("should not reach");
    let fallback = FallbackProvider::from_pair(Arc::clone(&primary2) as _, backup.clone());
    let mut fb_stream = fallback
        .chat_stream(&chat_request())
        .await
        .expect("first token arrived on primary");
    assert!(fb_stream.next().await.expect("delta").is_ok());
    assert!(matches!(
        fb_stream.next().await.expect("err"),
        Err(LlmError::Transport(_))
    ));
    assert_eq!(primary2.attempts.load(Ordering::SeqCst), 1);
    assert!(backup.served_requests().is_empty());
}

#[tokio::test]
async fn fallback_provider_fails_over_on_429_and_does_not_fail_over_on_auth() {
    let app = Router::new()
        .route(
            "/rl/chat/completions",
            post(|| async {
                Response::builder()
                    .status(StatusCode::TOO_MANY_REQUESTS)
                    .header("retry-after", "5")
                    .body(Body::from("rate limit"))
                    .expect("429")
            }),
        )
        .route(
            "/auth/chat/completions",
            post(|| async {
                Response::builder()
                    .status(StatusCode::UNAUTHORIZED)
                    .body(Body::from("bad key"))
                    .expect("401")
            }),
        )
        .route(
            "/ok/chat/completions",
            post(|| async {
                sse_response(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"from-backup\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                )
            }),
        );
    let addr = spawn_router(app).await;

    let rl = Arc::new(OpenAiCompatibleProvider::new(
        format!("http://{addr}/rl"),
        None,
        "primary",
    ));
    let ok = Arc::new(OpenAiCompatibleProvider::new(
        format!("http://{addr}/ok"),
        None,
        "backup",
    ));
    let chain = FallbackProvider::from_pair(rl, Arc::clone(&ok) as _);
    let mut stream = chain.chat_stream(&chat_request()).await.expect("failover");
    let mut text = String::new();
    while let Some(item) = stream.next().await {
        if let Ok(ChatStreamEvent::TextDelta { text: t }) = item {
            text.push_str(&t);
        }
    }
    assert_eq!(text, "from-backup");

    let auth = Arc::new(OpenAiCompatibleProvider::new(
        format!("http://{addr}/auth"),
        None,
        "bad-auth",
    ));
    let no_failover = FallbackProvider::from_pair(auth, ok);
    let err = no_failover.chat_stream(&chat_request()).await;
    assert!(matches!(err, Err(LlmError::Auth)));
}

#[test]
fn config_catalog_propagates_context_window_and_validates_fallbacks() {
    let cfg = r#"
    {
      "model": "local/qwen3-30b-a3b",
      "provider": {
        "local": {
          "options": { "baseURL": "http://127.0.0.1:8080/v1" },
          "models": {
            "qwen3-30b-a3b": {
              "limit": { "context": 16384, "output": 4096 },
              "fallback": ["gw/backup"]
            }
          }
        },
        "gw": {
          "options": { "baseURL": "http://127.0.0.1:8081/v1" },
          "models": {
            "backup": { "limit": { "context": 32768 } }
          }
        }
      }
    }
    "#;
    let loaded = LoadedConfig {
        config: parse_config(cfg).expect("parse"),
        sources: vec![],
        base_dir: PathBuf::from("."),
    };
    let catalog = ConfigCatalog::build(&loaded, &|_| None).expect("catalog");
    let primary = catalog.provider("local/qwen3-30b-a3b").expect("primary");
    assert_eq!(primary.context_window(), 16_384);
    assert_eq!(
        catalog
            .provider("gw/backup")
            .expect("backup")
            .context_window(),
        32_768
    );

    let bad_cfg = r#"
    {
      "model": "local/m",
      "provider": {
        "local": {
          "options": { "baseURL": "http://127.0.0.1:8080/v1" },
          "models": {
            "m": { "fallback": ["missing/model"] }
          }
        }
      }
    }
    "#;
    let bad_loaded = LoadedConfig {
        config: parse_config(bad_cfg).expect("parse"),
        sources: vec![],
        base_dir: PathBuf::from("."),
    };
    let err = ConfigCatalog::build(&bad_loaded, &|_| None)
        .map(|_| ())
        .expect_err("unknown fallback");
    assert!(matches!(err, ConfigError::UnknownFallback { .. }));
}

#[test]
fn sampling_fingerprint_propagates_through_wrappers() {
    let inner = Arc::new(
        OpenAiCompatibleProvider::new("http://127.0.0.1:8080/v1", None, "m")
            .with_sampling(Some(dec!(0.2)), Some(42))
            .with_context_window(24_000),
    );
    let retrying = Arc::new(RetryingProvider::new(inner, RetryPolicy::default()));
    let backup = Arc::new(ScriptedFakeLlm::new("backup"));
    let chain = FallbackProvider::from_pair(retrying, backup);

    assert_eq!(chain.context_window(), 24_000);
    assert_eq!(
        chain.sampling_fingerprint(),
        Some(SamplingFingerprint {
            temperature: Some(dec!(0.2)),
            seed: Some(42),
        })
    );
}
