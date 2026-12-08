//! Model Context Protocol transports: Stdio and SSE (Task 3.1).
//!
//! Security hardening (Gap 0016, Plan 0019 P1.5):
//! - Fail-closed authentication via [`McpAuth`] (`401 Unauthorized` when missing/invalid).
//! - Non-loopback binds refuse to start without configured [`McpAuth`].
//! - Bounded SSE channels (`SSE_CHANNEL_CAPACITY`) with drop-guard unregistration.
//! - Server-issued SSE session IDs bound to the authenticated caller (`403 Forbidden` on
//!   cross-caller access, `404 Not Found` on unknown sessions).
//! - Explicit request body cap (`MAX_HTTP_BODY_BYTES`) and `Origin` header validation.

use std::collections::HashMap;
use std::convert::Infallible;
use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;

use async_trait::async_trait;
use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::stream::{self, StreamExt};
use serde::Deserialize;
use serde_json::json;
use tantra_agent_core::SessionId;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{Mutex, mpsc};
use uuid::Uuid;

use crate::error::McpError;
use crate::library_http::with_caller_token;
use crate::server::{McpServer, RpcError, RpcMessage};

/// Bounded capacity per SSE client event stream.
pub const SSE_CHANNEL_CAPACITY: usize = 256;

/// Maximum accepted HTTP request body size (1 MiB).
pub const MAX_HTTP_BODY_BYTES: usize = 1024 * 1024;

// ---------------------------------------------------------------------------
// 1. Stdio Transport
// ---------------------------------------------------------------------------

/// Runs the MCP JSON-RPC 2.0 loop over any async reader and writer (e.g. stdin/stdout).
pub async fn run_stdio_transport<R, W>(
    server: Arc<McpServer>,
    mut reader: R,
    mut writer: W,
) -> Result<(), McpError>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut line = String::new();

    loop {
        line.clear();
        let bytes_read = reader.read_line(&mut line).await?;
        if bytes_read == 0 {
            // EOF reached
            break;
        }

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let response = match serde_json::from_str::<RpcMessage>(trimmed) {
            Ok(msg) => server.handle_message(&msg).await,
            Err(e) => Some(RpcMessage::Response {
                id: json!(null),
                result: None,
                error: Some(RpcError::parse_error(format!("Malformed JSON: {e}"))),
            }),
        };

        if let Some(resp) = response {
            let serialized = serde_json::to_string(&resp)?;
            writer.write_all(serialized.as_bytes()).await?;
            writer.write_all(b"\n").await?;
            writer.flush().await?;
        }
    }

    Ok(())
}

/// Run the stdio server connecting directly to process stdin and stdout.
pub async fn run_stdio_server(server: Arc<McpServer>) -> Result<(), McpError> {
    let stdin = tokio::io::BufReader::new(tokio::io::stdin());
    let stdout = tokio::io::stdout();
    run_stdio_transport(server, stdin, stdout).await
}

// ---------------------------------------------------------------------------
// 2. Authentication & Caller Identity
// ---------------------------------------------------------------------------

/// Authenticated MCP caller identity (secret token redacted in `Debug`).
#[derive(Clone, PartialEq, Eq)]
pub struct McpCaller {
    /// Principal / caller identifier.
    pub id: String,
    /// Raw bearer credential (if presented), forwarded per request and redacted in logs.
    pub token: Option<String>,
}

impl fmt::Debug for McpCaller {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpCaller")
            .field("id", &self.id)
            .field("token", &self.token.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

/// Authentication error returned by [`McpAuth`].
#[derive(Debug, Clone, thiserror::Error)]
pub enum McpAuthError {
    /// Missing or invalid bearer / JWT credentials.
    #[error("unauthorized: {0}")]
    Unauthorized(String),
}

/// Fail-closed authenticator for the HTTP/SSE MCP transport.
#[async_trait]
pub trait McpAuth: Send + Sync {
    /// Authenticate incoming HTTP headers and return the caller identity.
    async fn authenticate(&self, headers: &HeaderMap) -> Result<McpCaller, McpAuthError>;
}

/// Constant-time string comparison for fixed-token bearer authentication.
fn ct_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let max_len = ab.len().max(bb.len());
    let mut diff = ab.len() ^ bb.len();
    for i in 0..max_len {
        let x = ab.get(i).copied().unwrap_or(0);
        let y = bb.get(i).copied().unwrap_or(0);
        diff |= (x ^ y) as usize;
    }
    diff == 0
}

/// Static bearer-token authenticator mapping bearer tokens to caller principals.
#[derive(Clone)]
pub struct BearerTokenAuth {
    /// `(token, caller_id)` pairs (token redacted in `Debug`).
    tokens: Vec<(String, String)>,
}

impl fmt::Debug for BearerTokenAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BearerTokenAuth")
            .field("caller_count", &self.tokens.len())
            .finish()
    }
}

impl BearerTokenAuth {
    /// Construct an authenticator accepting one token for `caller_id`.
    pub fn single(token: impl Into<String>, caller_id: impl Into<String>) -> Self {
        let t = token.into();
        let tokens = if t.trim().is_empty() {
            Vec::new()
        } else {
            vec![(t, caller_id.into())]
        };
        Self { tokens }
    }

    /// Construct an authenticator from `(token, caller_id)` pairs.
    pub fn new(entries: impl IntoIterator<Item = (String, String)>) -> Self {
        let tokens = entries
            .into_iter()
            .filter(|(t, c)| !t.trim().is_empty() && !c.trim().is_empty())
            .collect();
        Self { tokens }
    }
}

#[async_trait]
impl McpAuth for BearerTokenAuth {
    async fn authenticate(&self, headers: &HeaderMap) -> Result<McpCaller, McpAuthError> {
        let raw = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| McpAuthError::Unauthorized("missing Authorization header".into()))?;
        let token = raw
            .strip_prefix("Bearer ")
            .or_else(|| raw.strip_prefix("bearer "))
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| McpAuthError::Unauthorized("expected Bearer token".into()))?;

        // Check every configured token to avoid timing side-channels.
        let mut matched_caller: Option<&str> = None;
        for (expected, caller_id) in &self.tokens {
            if ct_eq(token, expected) {
                matched_caller = Some(caller_id.as_str());
            }
        }
        match matched_caller {
            Some(id) => Ok(McpCaller {
                id: id.to_string(),
                token: Some(token.to_string()),
            }),
            None => Err(McpAuthError::Unauthorized("invalid bearer token".into())),
        }
    }
}

// ---------------------------------------------------------------------------
// 3. Server-Sent Events (SSE) & HTTP Transport
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct SseSessionEntry {
    caller_id: String,
    mcp_session: SessionId,
    tx: mpsc::Sender<String>,
}

/// Session state for SSE clients (bounded channels, caller-scoped ownership).
pub struct SseSessionManager {
    sessions: Mutex<HashMap<String, SseSessionEntry>>,
}

impl Default for SseSessionManager {
    fn default() -> Self {
        Self::new()
    }
}

impl SseSessionManager {
    pub fn new() -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
        }
    }

    /// Number of currently active SSE sessions.
    pub async fn session_count(&self) -> usize {
        self.sessions.lock().await.len()
    }

    /// Register a new SSE stream owned by `caller_id` and assign a server-side [`SessionId`].
    pub async fn register_for_caller(
        &self,
        session_id: String,
        caller_id: impl Into<String>,
        tx: mpsc::Sender<String>,
    ) -> SessionId {
        let mcp_session = SessionId::new();
        self.sessions.lock().await.insert(
            session_id,
            SseSessionEntry {
                caller_id: caller_id.into(),
                mcp_session,
                tx,
            },
        );
        mcp_session
    }

    /// Register an unauthenticated loopback SSE stream (local development helper).
    pub async fn register(&self, session_id: String, tx: mpsc::Sender<String>) -> SessionId {
        self.register_for_caller(session_id, "loopback", tx).await
    }

    /// Remove a closed or disconnected SSE session.
    pub async fn unregister(&self, session_id: &str) {
        self.sessions.lock().await.remove(session_id);
    }

    /// Verify that `session_id` exists and belongs to `caller_id`.
    pub async fn verify_session(
        &self,
        session_id: &str,
        caller_id: &str,
    ) -> Result<SessionId, McpError> {
        let map = self.sessions.lock().await;
        let entry = map
            .get(session_id)
            .ok_or_else(|| McpError::SessionNotFound(session_id.to_string()))?;
        if entry.caller_id != caller_id {
            return Err(McpError::Unauthorized(format!(
                "session {session_id} does not belong to caller"
            )));
        }
        Ok(entry.mcp_session)
    }

    /// Deliver an SSE message to `session_id` after verifying caller ownership.
    pub async fn send_message_for_caller(
        &self,
        session_id: &str,
        caller_id: &str,
        message: String,
    ) -> Result<(), McpError> {
        let sender = {
            let map = self.sessions.lock().await;
            let entry = map
                .get(session_id)
                .ok_or_else(|| McpError::SessionNotFound(session_id.to_string()))?;
            if entry.caller_id != caller_id {
                return Err(McpError::Unauthorized(format!(
                    "session {session_id} does not belong to caller"
                )));
            }
            entry.tx.clone()
        };

        sender
            .send(message)
            .await
            .map_err(|e| McpError::Transport(format!("Failed to send SSE event: {e}")))
    }

    /// Deliver a message for a loopback session (backward-compatible helper).
    pub async fn send_message(&self, session_id: &str, message: String) -> Result<(), McpError> {
        self.send_message_for_caller(session_id, "loopback", message)
            .await
    }
}

/// Shared app state for HTTP/SSE routes.
#[derive(Clone)]
pub struct AppState {
    pub server: Arc<McpServer>,
    pub session_manager: Arc<SseSessionManager>,
    pub auth: Option<Arc<dyn McpAuth>>,
    pub allowed_origins: Arc<Vec<String>>,
}

#[derive(Debug, Deserialize)]
pub struct MessageQuery {
    #[serde(rename = "sessionId")]
    pub session_id: Option<String>,
}

/// Construct a loopback-only unauthenticated Axum Router (for local dev / legacy tests).
///
/// For any non-loopback bind or production host, use [`create_router_with_auth`] or
/// [`bind_sse_server`] which refuses unauthenticated non-loopback sockets.
pub fn create_router(server: Arc<McpServer>) -> Router {
    let session_manager = Arc::new(SseSessionManager::new());
    router_from_state(AppState {
        server,
        session_manager,
        auth: None,
        allowed_origins: Arc::new(Vec::new()),
    })
}

/// Construct an authenticated Axum Router requiring [`McpAuth`] on `/sse`, `/message`, and `/rpc`.
pub fn create_router_with_auth(
    server: Arc<McpServer>,
    auth: Arc<dyn McpAuth>,
    session_manager: Option<Arc<SseSessionManager>>,
) -> Router {
    let session_manager = session_manager.unwrap_or_else(|| Arc::new(SseSessionManager::new()));
    router_from_state(AppState {
        server,
        session_manager,
        auth: Some(auth),
        allowed_origins: Arc::new(Vec::new()),
    })
}

/// Construct a router with custom [`AppState`] (allowing shared session inspection and origin allowlists).
pub fn create_router_with_state(state: AppState) -> Router {
    router_from_state(state)
}

/// Bind a TCP listener for the HTTP/SSE MCP transport, failing closed if `addr` is non-loopback
/// without configured [`McpAuth`].
pub async fn bind_sse_server(
    addr: SocketAddr,
    server: Arc<McpServer>,
    auth: Option<Arc<dyn McpAuth>>,
) -> Result<(tokio::net::TcpListener, Router), McpError> {
    if !addr.ip().is_loopback() && auth.is_none() {
        return Err(McpError::Unauthorized(format!(
            "refusing to bind MCP HTTP/SSE transport on non-loopback address {addr} without McpAuth"
        )));
    }
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let router = match auth {
        Some(a) => create_router_with_auth(server, a, None),
        None => create_router(server),
    };
    Ok((listener, router))
}

fn router_from_state(state: AppState) -> Router {
    Router::new()
        .route("/sse", get(sse_handler))
        .route("/message", post(message_handler))
        .route("/rpc", post(rpc_handler))
        .route("/health", get(health_handler))
        .layer(DefaultBodyLimit::max(MAX_HTTP_BODY_BYTES))
        .with_state(state)
}

fn origin_host(origin: &str) -> Option<&str> {
    let rest = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))?;
    Some(rest.split('/').next().unwrap_or(rest))
}

fn validate_origin(headers: &HeaderMap, allowed: &[String]) -> Result<(), Box<Response>> {
    let Some(origin_val) = headers.get(header::ORIGIN) else {
        return Ok(());
    };
    let Ok(origin) = origin_val.to_str() else {
        return Err(Box::new(
            (StatusCode::FORBIDDEN, "invalid Origin header").into_response(),
        ));
    };
    if allowed.iter().any(|a| a.eq_ignore_ascii_case(origin)) {
        return Ok(());
    }
    let Some(ohost) = origin_host(origin) else {
        return Err(Box::new(
            (StatusCode::FORBIDDEN, "unrecognized Origin scheme").into_response(),
        ));
    };
    if let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) {
        if ohost.eq_ignore_ascii_case(host) {
            return Ok(());
        }
    }
    let oh_name = ohost.split(':').next().unwrap_or(ohost);
    if matches!(oh_name, "127.0.0.1" | "localhost" | "[::1]")
        && headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|h| {
                let hn = h.split(':').next().unwrap_or(h);
                matches!(hn, "127.0.0.1" | "localhost" | "[::1]")
            })
    {
        return Ok(());
    }
    Err(Box::new(
        (StatusCode::FORBIDDEN, "Origin not allowed").into_response(),
    ))
}

#[allow(clippy::result_large_err)]
async fn authenticate_request(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<McpCaller, Response> {
    validate_origin(headers, &state.allowed_origins).map_err(|b| *b)?;
    match &state.auth {
        Some(auth) => auth.authenticate(headers).await.map_err(|e| {
            (
                StatusCode::UNAUTHORIZED,
                [(header::WWW_AUTHENTICATE, "Bearer")],
                e.to_string(),
            )
                .into_response()
        }),
        None => Ok(McpCaller {
            id: "loopback".to_string(),
            token: None,
        }),
    }
}

struct SseDropGuard {
    session_id: String,
    manager: Arc<SseSessionManager>,
}

impl Drop for SseDropGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.manager.sessions.try_lock() {
            guard.remove(&self.session_id);
        } else if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let mgr = Arc::clone(&self.manager);
            let sid = self.session_id.clone();
            handle.spawn(async move {
                mgr.unregister(&sid).await;
            });
        }
    }
}

/// GET /sse handler conforming to MCP SSE transport specification.
async fn sse_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let caller = match authenticate_request(&state, &headers).await {
        Ok(c) => c,
        Err(resp) => return resp,
    };

    let session_id = Uuid::new_v4().to_string();
    let (tx, rx) = mpsc::channel::<String>(SSE_CHANNEL_CAPACITY);

    state
        .session_manager
        .register_for_caller(session_id.clone(), caller.id, tx)
        .await;

    let endpoint_uri = format!("/message?sessionId={session_id}");
    let drop_guard = SseDropGuard {
        session_id,
        manager: Arc::clone(&state.session_manager),
    };

    let initial = stream::once(futures::future::ready(Ok(Event::default()
        .event("endpoint")
        .data(endpoint_uri))));

    let stream = stream::unfold((rx, drop_guard), |(mut rx, guard)| async move {
        rx.recv().await.map(|msg| {
            (
                Ok::<Event, Infallible>(Event::default().event("message").data(msg)),
                (rx, guard),
            )
        })
    });

    Sse::new(initial.chain(stream))
        .keep_alive(KeepAlive::default())
        .into_response()
}

/// POST /message handler receiving client JSON-RPC messages for an active SSE session.
async fn message_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<MessageQuery>,
    Json(payload): Json<RpcMessage>,
) -> Response {
    let caller = match authenticate_request(&state, &headers).await {
        Ok(c) => c,
        Err(resp) => return resp,
    };

    let Some(session_id) = query.session_id.filter(|s| !s.trim().is_empty()) else {
        return (StatusCode::BAD_REQUEST, "missing sessionId query parameter").into_response();
    };

    let mcp_session = match state
        .session_manager
        .verify_session(&session_id, &caller.id)
        .await
    {
        Ok(s) => s,
        Err(McpError::SessionNotFound(msg)) => {
            return (StatusCode::NOT_FOUND, msg).into_response();
        }
        Err(McpError::Unauthorized(msg)) => {
            return (StatusCode::FORBIDDEN, msg).into_response();
        }
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };

    let resp = with_caller_token(
        caller.token,
        state
            .server
            .handle_message_in_session(&payload, Some(mcp_session)),
    )
    .await;

    if let Some(response_msg) = &resp {
        if let Ok(serialized) = serde_json::to_string(response_msg) {
            if let Err(e) = state
                .session_manager
                .send_message_for_caller(&session_id, &caller.id, serialized)
                .await
            {
                tracing::debug!(error = %e, "SSE delivery skipped");
            }
        }
    }

    match resp {
        Some(msg) => Json(msg).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

/// Direct JSON-RPC POST /rpc endpoint for non-streaming callers.
async fn rpc_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<RpcMessage>,
) -> Response {
    let caller = match authenticate_request(&state, &headers).await {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    // Deterministic caller-scoped SessionId derived from authenticated caller id when authenticated,
    // or ephemeral session on unauthenticated loopback.
    let session = if state.auth.is_some() {
        SessionId(Uuid::new_v5(&Uuid::NAMESPACE_OID, caller.id.as_bytes()))
    } else {
        SessionId::new()
    };
    let resp = with_caller_token(
        caller.token,
        state
            .server
            .handle_message_in_session(&payload, Some(session)),
    )
    .await;
    match resp {
        Some(msg) => Json(msg).into_response(),
        None => Json(json!({ "jsonrpc": "2.0", "result": null })).into_response(),
    }
}

/// GET /health endpoint.
async fn health_handler() -> &'static str {
    "tantra-agent-mcp OK"
}
