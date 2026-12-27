//! Runtime-proxy mode for the stdio MCP binary (gap 0026).
//!
//! Forwards each JSON-RPC line to the runtime's authenticated `POST /api/v2/mcp`
//! so stdio hosts (Claude Desktop, Gemini CLI) see the runtime's full catalog.
//! When the runtime is unreachable on the first message the session falls back
//! permanently to the in-process [`McpServer`].

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use thiserror::Error;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::Mutex;

use crate::error::McpError;
use crate::server::{McpServer, RpcError, RpcMessage};

/// Maximum accepted runtime response body (gap 0026).
pub const MAX_PROXY_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum accepted stdio input line; matches the runtime's 1 MiB body cap (gap 0026).
pub const MAX_PROXY_LINE_BYTES: usize = 1024 * 1024;

const SESSION_HEADER: &str = "mcp-session-id";

/// Typed failure of a forwarded request (gap 0026).
#[derive(Debug, Error)]
pub enum ProxyError {
    /// Connect failure or other pre-response transport error.
    #[error("runtime unreachable: {0}")]
    Unreachable(String),
    /// The runtime did not answer within the request timeout.
    #[error("runtime request timed out")]
    Timeout,
    /// Non-2xx HTTP status from the runtime.
    #[error("runtime returned HTTP {status}: {message}")]
    Http {
        /// HTTP status code.
        status: u16,
        /// `error.message` from the v2 envelope, or a generic text.
        message: String,
        /// `error.context.reason` from the v2 envelope, when present.
        reason: Option<String>,
    },
    /// Response body exceeded [`MAX_PROXY_RESPONSE_BYTES`].
    #[error("runtime response exceeded the size cap")]
    TooLarge,
    /// Response body was not valid JSON.
    #[error("runtime returned invalid JSON: {0}")]
    InvalidJson(String),
    /// The HTTP client could not be constructed.
    #[error("failed to build HTTP client: {0}")]
    Client(String),
}

/// JSON-RPC forwarder to the runtime's `/api/v2/mcp` endpoint (gap 0026).
pub struct RuntimeMcpProxy {
    http: reqwest::Client,
    base_url: String,
    endpoint: String,
    token: Option<String>,
    session: Mutex<Option<String>>,
    request_timeout: Duration,
}

impl std::fmt::Debug for RuntimeMcpProxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuntimeMcpProxy")
            .field("endpoint", &self.endpoint)
            .field("token", &self.token.as_ref().map(|_| "[REDACTED]"))
            .finish_non_exhaustive()
    }
}

impl RuntimeMcpProxy {
    /// Builds a proxy for `base_url`; an empty token is treated as absent (gap 0026).
    pub fn new(base_url: impl Into<String>, token: Option<String>) -> Result<Self, ProxyError> {
        let base_url = base_url.into().trim().trim_end_matches('/').to_string();
        let parsed = reqwest::Url::parse(&base_url)
            .map_err(|_| ProxyError::Client("invalid runtime URL".to_string()))?;
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(ProxyError::Client(
                "runtime URL must not embed credentials".to_string(),
            ));
        }
        let http = tantra_agent_llm::egress::http_client_builder(
            &tantra_core::EgressConfig::default(),
            None,
        )
        .map_err(|e| ProxyError::Client(e.to_string()))?
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| ProxyError::Client(e.to_string()))?;
        let token = token
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        Ok(Self {
            http,
            endpoint: format!("{base_url}/api/v2/mcp"),
            base_url,
            token,
            session: Mutex::new(None),
            request_timeout: Duration::from_secs(60),
        })
    }

    /// Overrides the per-request timeout (default 60 s) (gap 0026).
    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// Runtime base URL (without token or path).
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Forwards one raw JSON-RPC line; `Ok(None)` means no reply (gap 0026).
    pub async fn forward(&self, line: &str) -> Result<Option<Value>, ProxyError> {
        let is_initialize = serde_json::from_str::<Value>(line)
            .ok()
            .and_then(|v| {
                v.get("method")
                    .and_then(Value::as_str)
                    .map(|m| m == "initialize")
            })
            .unwrap_or(false);

        let mut req = self
            .http
            .post(&self.endpoint)
            .header("content-type", "application/json")
            .timeout(self.request_timeout)
            .body(line.to_string());
        if let Some(t) = &self.token {
            req = req.bearer_auth(t);
        }
        if let Some(s) = self.session.lock().await.clone() {
            req = req.header(SESSION_HEADER, s);
        }
        let mut resp = req.send().await.map_err(|e| {
            if e.is_timeout() {
                ProxyError::Timeout
            } else {
                ProxyError::Unreachable(e.without_url().to_string())
            }
        })?;
        let status = resp.status();
        if status.is_success() && is_initialize {
            let sid = resp
                .headers()
                .get(SESSION_HEADER)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            *self.session.lock().await = sid;
        }

        let mut body: Vec<u8> = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| {
            if e.is_timeout() {
                ProxyError::Timeout
            } else {
                ProxyError::InvalidJson(format!("response body read failed: {}", e.without_url()))
            }
        })? {
            if body.len() + chunk.len() > MAX_PROXY_RESPONSE_BYTES {
                return Err(ProxyError::TooLarge);
            }
            body.extend_from_slice(&chunk);
        }

        if !status.is_success() {
            let parsed = serde_json::from_slice::<Value>(&body).ok();
            let err = parsed.as_ref().and_then(|v| v.get("error"));
            let message = err
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
            let reason = err
                .and_then(|e| e.get("context"))
                .and_then(|c| c.get("reason"))
                .and_then(Value::as_str)
                .map(str::to_string);
            return Err(ProxyError::Http {
                status: status.as_u16(),
                message,
                reason,
            });
        }
        if body.iter().all(u8::is_ascii_whitespace) {
            return Ok(None);
        }
        serde_json::from_slice(&body)
            .map(Some)
            .map_err(|e| ProxyError::InvalidJson(e.to_string()))
    }

    /// Closes the runtime session if one is held; errors are logged and ignored (gap 0026).
    pub async fn close(&self) {
        let Some(id) = self.session.lock().await.take() else {
            return;
        };
        let mut req = self.http.delete(&self.endpoint).header(SESSION_HEADER, id);
        if let Some(t) = &self.token {
            req = req.bearer_auth(t);
        }
        if let Err(e) = req.send().await {
            eprintln!("mcp proxy: session close failed: {e}");
        }
    }
}

enum Line {
    Eof,
    Text(String),
    TooLong,
}

/// Reads one newline-terminated line, bounded at [`MAX_PROXY_LINE_BYTES`].
async fn read_bounded_line<R: AsyncBufRead + Unpin>(reader: &mut R) -> Result<Line, McpError> {
    let mut buf: Vec<u8> = Vec::new();
    let mut overflow = false;
    let mut saw_any = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            break;
        }
        saw_any = true;
        let (take, done) = match available.iter().position(|b| *b == b'\n') {
            Some(i) => (i + 1, true),
            None => (available.len(), false),
        };
        if !overflow {
            if buf.len() + take > MAX_PROXY_LINE_BYTES + 1 {
                overflow = true;
                buf.clear();
            } else {
                buf.extend_from_slice(&available[..take]);
            }
        }
        reader.consume(take);
        if done {
            break;
        }
    }
    if !saw_any {
        return Ok(Line::Eof);
    }
    if overflow {
        return Ok(Line::TooLong);
    }
    Ok(Line::Text(String::from_utf8_lossy(&buf).into_owned()))
}

async fn write_value<W: AsyncWrite + Unpin>(writer: &mut W, v: &Value) -> Result<(), McpError> {
    let s = serde_json::to_string(v)?;
    writer.write_all(s.as_bytes()).await?;
    writer.write_all(b"\n").await?;
    writer.flush().await?;
    Ok(())
}

fn set_server_info(reply: &mut Value, mode: &str, url: Option<&str>) {
    if let Some(info) = reply
        .get_mut("result")
        .and_then(|r| r.get_mut("serverInfo"))
        && let Some(obj) = info.as_object_mut()
    {
        obj.insert("mode".into(), json!(mode));
        if let Some(u) = url {
            obj.insert("runtimeUrl".into(), json!(u));
        }
    }
}

fn error_reply(id: &Value, err: &ProxyError) -> Value {
    let (code, status, reason) = match err {
        ProxyError::Http { status, reason, .. } => {
            let code = if *status == 401 {
                -32001
            } else if *status == 404 && reason.as_deref() == Some("mcp_session_not_found") {
                -32002
            } else {
                -32000
            };
            (code, Some(*status), reason.clone())
        }
        ProxyError::Unreachable(_) => (-32003, None, None),
        ProxyError::Timeout => (-32004, None, None),
        ProxyError::TooLarge | ProxyError::InvalidJson(_) | ProxyError::Client(_) => {
            (-32603, None, None)
        }
    };
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": err.to_string(),
            "data": {"httpStatus": status, "reason": reason},
        }
    })
}

/// Answers one line in-process, tagging `initialize` replies (gap 0026).
async fn handle_in_process<W: AsyncWrite + Unpin>(
    fallback: &McpServer,
    writer: &mut W,
    trimmed: &str,
    value: Option<&Value>,
) -> Result<(), McpError> {
    let response = match serde_json::from_str::<RpcMessage>(trimmed) {
        Ok(msg) => fallback.handle_message(&msg).await,
        Err(e) => Some(RpcMessage::Response {
            id: json!(null),
            result: None,
            error: Some(RpcError::parse_error(format!("Malformed JSON: {e}"))),
        }),
    };
    if let Some(resp) = response {
        let mut out = serde_json::to_value(&resp)?;
        let is_init = value
            .and_then(|v| v.get("method"))
            .and_then(Value::as_str)
            .is_some_and(|m| m == "initialize");
        if is_init {
            set_server_info(&mut out, "in-process", None);
        }
        write_value(writer, &out).await?;
    }
    Ok(())
}

#[derive(PartialEq)]
enum Mode {
    Undecided,
    Proxy,
    InProcess,
}

async fn drive<R, W>(
    mode: &mut Mode,
    proxy: &RuntimeMcpProxy,
    fallback: &McpServer,
    mut reader: R,
    mut writer: W,
) -> Result<(), McpError>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    loop {
        let line = match read_bounded_line(&mut reader).await? {
            Line::Eof => break,
            Line::TooLong => {
                let v = json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": {"code": -32600, "message": "request too large"}
                });
                write_value(&mut writer, &v).await?;
                continue;
            }
            Line::Text(l) => l,
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let value: Option<Value> = serde_json::from_str(trimmed).ok();

        if *mode == Mode::InProcess {
            handle_in_process(fallback, &mut writer, trimmed, value.as_ref()).await?;
            continue;
        }
        let Some(value) = value else {
            handle_in_process(fallback, &mut writer, trimmed, None).await?;
            continue;
        };

        match proxy.forward(trimmed).await {
            Ok(reply) => {
                *mode = Mode::Proxy;
                if reply.is_none()
                    && let Some(id) = value.get("id")
                {
                    let mut v = error_reply(id, &ProxyError::TooLarge);
                    v["error"]["code"] = json!(-32603);
                    v["error"]["message"] = json!("runtime returned no response");
                    write_value(&mut writer, &v).await?;
                }
                if let Some(mut reply) = reply {
                    let is_init = value
                        .get("method")
                        .and_then(Value::as_str)
                        .is_some_and(|m| m == "initialize");
                    if is_init {
                        set_server_info(&mut reply, "runtime-proxy", Some(proxy.base_url()));
                    }
                    write_value(&mut writer, &reply).await?;
                }
            }
            Err(ProxyError::Unreachable(_)) if *mode == Mode::Undecided => {
                *mode = Mode::InProcess;
                handle_in_process(fallback, &mut writer, trimmed, Some(&value)).await?;
            }
            Err(e) => {
                if *mode == Mode::Undecided {
                    *mode = Mode::Proxy;
                }
                if let Some(id) = value.get("id") {
                    write_value(&mut writer, &error_reply(id, &e)).await?;
                }
            }
        }
    }
    Ok(())
}

/// Stdio loop that proxies to the runtime, falling back to `fallback` when the
/// runtime is unreachable on the first message (gap 0026).
pub async fn run_stdio_proxy<R, W>(
    proxy: Arc<RuntimeMcpProxy>,
    fallback: Arc<McpServer>,
    reader: R,
    writer: W,
) -> Result<(), McpError>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut mode = Mode::Undecided;
    let result = drive(&mut mode, &proxy, &fallback, reader, writer).await;
    if mode == Mode::Proxy {
        proxy.close().await;
    }
    result
}
