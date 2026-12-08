//! ACP agent side: serves `run_turn` over the Agent Client Protocol.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::*;
use agent_client_protocol::v1::{ConnectionTo, Responder};
use agent_client_protocol::{Agent, ByteStreams, Client, Error, UntypedMessage};
use serde_json::{Value, json};
use tantra_agent_chat::context::{MAX_TOOL_OUTPUT_BYTES, truncate_json_structurally};
use tantra_agent_chat::{
    CancellationToken, ChatError, PermissionDecision, SessionEvent, ToolOutcome, ToolSet,
    TurnConfig, TurnId, TurnOutcome, run_turn,
};
use tantra_agent_core::{NewSession, PersistedMessage, SessionStore};
use tantra_agent_llm::MessagePart;
use tokio::sync::{Mutex, mpsc};
use tokio::time::Instant;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

use crate::binder::SessionBinder;
use crate::catalog::ModelCatalog;
use crate::error::AcpError;
use crate::meta::{read_tantra, tantra_meta};

/// Default idle timeout after which an inactive ACP session is reaped (Gap 0017).
pub const DEFAULT_SESSION_IDLE_TTL: Duration = Duration::from_secs(30 * 60);

/// Maximum aggregate base64 image attachment bytes accepted per `session/prompt` turn (Gap 0028).
const MAX_PROMPT_IMAGE_BYTES: usize = 10 * 1024 * 1024;

/// Everything the agent needs from its host (composition root).
pub struct AgentHost {
    pub system_prompt: String,
    pub tools: Arc<ToolSet>,
    pub store: Arc<dyn SessionStore>,
    pub catalog: Arc<dyn ModelCatalog>,
    pub turn_config: TurnConfig,
    pub max_sessions: usize,
}

struct SessionState {
    model: String,
    history: Vec<PersistedMessage>,
    grants: HashSet<String>,
    cancel: Option<CancellationToken>,
    turn: u64,
    busy: bool,
    bound: Option<tantra_agent_core::SessionId>,
    last_active: Instant,
}

type Sessions = Arc<Mutex<HashMap<String, SessionState>>>;

struct Prep {
    model: String,
    history: Vec<PersistedMessage>,
    grants: HashSet<String>,
    turn: u64,
    token: CancellationToken,
    bound: Option<tantra_agent_core::SessionId>,
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn invalid(msg: impl Into<String>) -> Error {
    Error::new(ErrorCode::InvalidParams, msg.into())
}

fn models_value(host: &AgentHost) -> Value {
    json!({ "models": host.catalog.models(), "defaultModel": host.catalog.default_model() })
}

/// Serve one ACP connection over the given byte streams until it closes, using
/// [`DEFAULT_SESSION_IDLE_TTL`] for idle-session reclamation.
pub async fn serve(
    host: Arc<AgentHost>,
    reader: impl tokio::io::AsyncRead + Send + Unpin + 'static,
    writer: impl tokio::io::AsyncWrite + Send + Unpin + 'static,
    binder: Option<Arc<dyn SessionBinder>>,
) -> Result<(), AcpError> {
    serve_with_idle_ttl(host, reader, writer, binder, DEFAULT_SESSION_IDLE_TTL).await
}

/// Serve one ACP connection with an explicit idle-session TTL for background reclamation.
pub async fn serve_with_idle_ttl(
    host: Arc<AgentHost>,
    reader: impl tokio::io::AsyncRead + Send + Unpin + 'static,
    writer: impl tokio::io::AsyncWrite + Send + Unpin + 'static,
    binder: Option<Arc<dyn SessionBinder>>,
    idle_ttl: Duration,
) -> Result<(), AcpError> {
    let sessions: Sessions = Arc::new(Mutex::new(HashMap::new()));

    // Spawn idle-TTL sweeper task (reaps non-busy sessions and releases caller bindings).
    let sweep_interval = (idle_ttl / 2).clamp(Duration::from_millis(5), Duration::from_secs(30));
    let _sweeper_guard = AbortOnDrop({
        let s_sweep = Arc::clone(&sessions);
        let b_sweep = binder.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(sweep_interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                let now = Instant::now();
                let expired: Vec<(String, Option<tantra_agent_core::SessionId>)> = {
                    let mut guard = s_sweep.lock().await;
                    let stale_keys: Vec<String> = guard
                        .iter()
                        .filter(|(_, st)| {
                            !st.busy && now.duration_since(st.last_active) >= idle_ttl
                        })
                        .map(|(k, _)| k.clone())
                        .collect();
                    stale_keys
                        .into_iter()
                        .filter_map(|k| guard.remove(&k).map(|st| (k, st.bound)))
                        .collect()
                };
                for (sid_str, bound) in expired {
                    tracing::info!(acp_session_id = %sid_str, "reaping idle ACP session");
                    if let (Some(b), Some(sid)) = (b_sweep.as_deref(), bound) {
                        b.release(sid).await;
                    }
                }
            }
        })
    });

    let h_init = host.clone();
    let h_new = host.clone();
    let s_new = sessions.clone();
    let b_new = binder.clone();
    let h_load = host.clone();
    let s_load = sessions.clone();
    let b_load = binder.clone();
    let can_load = binder.is_some();
    let s_close = sessions.clone();
    let b_close = binder.clone();
    let h_prompt = host.clone();
    let s_prompt = sessions.clone();
    let s_cancel = sessions.clone();
    let h_any = host.clone();
    let s_any = sessions.clone();
    let b_any = binder.clone();

    let agent = Agent
        .v1()
        .name("tantra")
        .on_receive_request(
            async move |_req: InitializeRequest,
                        responder: Responder<InitializeResponse>,
                        _cx: ConnectionTo<Client>| {
                responder.respond(
                    InitializeResponse::new(ProtocolVersion::V1)
                        .agent_capabilities(
                            AgentCapabilities::new()
                                .load_session(can_load)
                                .prompt_capabilities(PromptCapabilities::new().image(true)),
                        )
                        .agent_info(
                            Implementation::new("tantra", env!("CARGO_PKG_VERSION"))
                                .title("Tantra".to_string()),
                        )
                        .meta(tantra_meta(models_value(&h_init))),
                )
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: NewSessionRequest,
                        responder: Responder<NewSessionResponse>,
                        _cx: ConnectionTo<Client>| {
                match new_session(&h_new, &s_new, b_new.as_deref(), &req).await {
                    Ok(resp) => responder.respond(resp),
                    Err(e) => responder.respond_with_error(e),
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: LoadSessionRequest,
                        responder: Responder<LoadSessionResponse>,
                        cx: ConnectionTo<Client>| {
                match load_session(&h_load, &s_load, b_load.as_deref(), &req, &cx).await {
                    Ok(resp) => responder.respond(resp),
                    Err(e) => responder.respond_with_error(e),
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: CloseSessionRequest,
                        responder: Responder<CloseSessionResponse>,
                        _cx: ConnectionTo<Client>| {
                match close_session_by_id(&s_close, b_close.as_deref(), &req.session_id.0).await {
                    Ok(()) => responder.respond(CloseSessionResponse::new()),
                    Err(e) => responder.respond_with_error(e),
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: PromptRequest,
                        responder: Responder<PromptResponse>,
                        cx: ConnectionTo<Client>| {
                let prep = match prepare_prompt(&s_prompt, &req).await {
                    Ok(p) => p,
                    Err(e) => return responder.respond_with_error(e),
                };
                let host = h_prompt.clone();
                let sessions = s_prompt.clone();
                let cx2 = cx.clone();
                cx.spawn(async move {
                    run_prompt(host, sessions, req, prep, responder, cx2).await;
                    Ok(())
                })
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_notification(
            async move |n: CancelNotification, _cx: ConnectionTo<Client>| {
                let guard = s_cancel.lock().await;
                if let Some(token) = guard.get(&*n.session_id.0).and_then(|s| s.cancel.as_ref()) {
                    token.cancel();
                }
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |req: UntypedMessage,
                        responder: Responder<Value>,
                        _cx: ConnectionTo<Client>| {
                match ext_method(&h_any, &s_any, b_any.as_deref(), req.method(), req.params()).await
                {
                    Ok(v) => responder.respond(v),
                    Err(e) => responder.respond_with_error(e),
                }
            },
            agent_client_protocol::on_receive_request!(),
        );

    let result = agent
        .connect_to(ByteStreams::new(writer.compat_write(), reader.compat()))
        .await;
    // Connection closed (any outcome): release every caller binding made for it.
    if let Some(binder) = &binder {
        let drained: Vec<_> = sessions.lock().await.drain().collect();
        for (_, st) in drained {
            if let Some(sid) = st.bound {
                binder.release(sid).await;
            }
        }
    }
    result?;
    Ok(())
}

async fn close_session_by_id(
    sessions: &Sessions,
    binder: Option<&dyn SessionBinder>,
    session_id: &str,
) -> Result<(), Error> {
    let removed = sessions.lock().await.remove(session_id);
    let Some(st) = removed else {
        return Err(invalid("unknown session"));
    };
    if let Some(token) = st.cancel {
        token.cancel();
    }
    if let (Some(b), Some(sid)) = (binder, st.bound) {
        b.release(sid).await;
    }
    Ok(())
}

async fn new_session(
    host: &AgentHost,
    sessions: &Sessions,
    binder: Option<&dyn SessionBinder>,
    req: &NewSessionRequest,
) -> Result<NewSessionResponse, Error> {
    let model = read_tantra(&req.meta)
        .and_then(|v| v.get("model"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| host.catalog.default_model());
    host.catalog
        .provider(&model)
        .map_err(|_| invalid(format!("unknown model: {model}")))?;
    let limit_reached = || invalid(format!("session limit reached ({})", host.max_sessions));
    // Check the limit, then do the store and binder I/O without holding the sessions lock, so
    // prompts and cancels on this connection are not stalled behind it.
    if sessions.lock().await.len() >= host.max_sessions {
        return Err(limit_reached());
    }
    let (id, bound) = match binder {
        None => (format!("tantra-{}", uuid::Uuid::new_v4()), None),
        Some(b) => {
            let sid = tantra_agent_core::SessionId::new();
            // Bind before creating the store row, so a refused bind leaves no orphan row.
            if !b.bind(sid).await {
                return Err(invalid("session could not be bound to the caller"));
            }
            let scope = b.scope();
            let created = host
                .store
                .create(NewSession {
                    id: sid,
                    profile: scope.profile,
                    mode: scope.mode,
                    provider: model.clone(),
                    model: model.clone(),
                    title: None,
                })
                .await;
            if let Err(e) = created {
                b.release(sid).await;
                return Err(Error::new(ErrorCode::InternalError, e.to_string()));
            }
            (sid.0.to_string(), Some(sid))
        }
    };
    let mut guard = sessions.lock().await;
    if guard.len() >= host.max_sessions {
        drop(guard);
        if let (Some(b), Some(sid)) = (binder, bound) {
            b.release(sid).await;
        }
        return Err(limit_reached());
    }
    guard.insert(
        id.clone(),
        SessionState {
            model: model.clone(),
            history: Vec::new(),
            grants: HashSet::new(),
            cancel: None,
            turn: 0,
            busy: false,
            bound,
            last_active: Instant::now(),
        },
    );
    Ok(NewSessionResponse::new(SessionId::new(id)).meta(tantra_meta(json!({ "model": model }))))
}

/// Text of a persisted message for replay: user `content.text`, assistant `content.text`.
fn replay_update(msg: &PersistedMessage) -> Option<SessionUpdate> {
    let text = msg.content.get("text")?.as_str()?;
    if text.is_empty() {
        return None;
    }
    match msg.role.as_str() {
        "user" => Some(SessionUpdate::UserMessageChunk(text_chunk(
            text.to_string(),
        ))),
        "assistant" => Some(SessionUpdate::AgentMessageChunk(text_chunk(
            text.to_string(),
        ))),
        _ => None,
    }
}

async fn load_session(
    host: &AgentHost,
    sessions: &Sessions,
    binder: Option<&dyn SessionBinder>,
    req: &LoadSessionRequest,
    cx: &ConnectionTo<Client>,
) -> Result<LoadSessionResponse, Error> {
    let binder =
        binder.ok_or_else(|| invalid("session/load is not supported on this connection"))?;
    let acp_id = req.session_id.0.to_string();
    let sid = acp_id
        .parse::<uuid::Uuid>()
        .map(tantra_agent_core::SessionId)
        .map_err(|_| invalid("invalid session id"))?;
    let limit_reached = || invalid(format!("session limit reached ({})", host.max_sessions));
    // Reserve the id under the lock before any I/O: a second load of the same id on this
    // connection is refused here, so it can neither double-bind nor replay the transcript twice.
    {
        let mut guard = sessions.lock().await;
        if guard.contains_key(&acp_id) {
            return Err(invalid("session already open"));
        }
        if guard.len() >= host.max_sessions {
            return Err(limit_reached());
        }
        guard.insert(
            acp_id.clone(),
            SessionState {
                model: String::new(),
                history: Vec::new(),
                grants: HashSet::new(),
                cancel: None,
                turn: 0,
                busy: true,
                bound: None,
                last_active: Instant::now(),
            },
        );
    }
    let unreserve = || async {
        sessions.lock().await.remove(&acp_id);
    };
    // One error for every refusal, so a caller cannot tell a session in another scope (or owned
    // by another caller) from one that does not exist; store failures are logged, not echoed.
    let not_found = || invalid("session not found");
    let store_failed = |e: &dyn std::fmt::Display| {
        tracing::warn!("acp session/load store error: {e}");
        Error::new(ErrorCode::InternalError, "session store unavailable")
    };
    let info = match host.store.get(sid).await {
        Ok(Some(info)) if info.profile == binder.scope().profile && !info.archived => info,
        Ok(_) => {
            unreserve().await;
            return Err(not_found());
        }
        Err(e) => {
            unreserve().await;
            return Err(store_failed(&e));
        }
    };
    if !binder.bind(sid).await {
        unreserve().await;
        return Err(not_found());
    }
    let history: Vec<PersistedMessage> = match host.store.messages(sid).await {
        Ok(msgs) => msgs.into_iter().map(|(_, m)| m).collect(),
        Err(e) => {
            unreserve().await;
            binder.release(sid).await;
            return Err(store_failed(&e));
        }
    };
    let model = if host.catalog.provider(&info.model).is_ok() {
        info.model.clone()
    } else {
        host.catalog.default_model()
    };
    for update in history.iter().filter_map(replay_update) {
        if let Err(e) =
            cx.send_notification(SessionNotification::new(req.session_id.clone(), update))
        {
            tracing::warn!("acp history replay failed: {e}");
        }
    }
    let turn = history.iter().filter(|m| m.role == "user").count() as u64;
    sessions.lock().await.insert(
        acp_id,
        SessionState {
            model,
            history,
            grants: HashSet::new(),
            cancel: None,
            turn,
            busy: false,
            bound: Some(sid),
            last_active: Instant::now(),
        },
    );
    Ok(LoadSessionResponse::new())
}

async fn prepare_prompt(sessions: &Sessions, req: &PromptRequest) -> Result<Prep, Error> {
    let mut guard = sessions.lock().await;
    let st = guard
        .get_mut(&*req.session_id.0)
        .ok_or_else(|| invalid("unknown session"))?;
    if st.busy {
        return Err(invalid("a prompt is already running"));
    }
    st.busy = true;
    st.turn += 1;
    st.last_active = Instant::now();
    let token = CancellationToken::new();
    st.cancel = Some(token.clone());
    Ok(Prep {
        model: st.model.clone(),
        history: st.history.clone(),
        grants: st.grants.clone(),
        turn: st.turn,
        token,
        bound: st.bound,
    })
}

async fn clear_busy(sessions: &Sessions, sid: &str) {
    if let Some(st) = sessions.lock().await.get_mut(sid) {
        st.busy = false;
        st.cancel = None;
        st.last_active = Instant::now();
    }
}

fn extract_prompt(req: &PromptRequest) -> Result<(String, Vec<MessagePart>), Error> {
    let mut texts: Vec<String> = Vec::new();
    let mut parts: Vec<MessagePart> = Vec::new();
    let mut image_bytes: usize = 0;

    for block in &req.prompt {
        match block {
            ContentBlock::Text(t) => texts.push(t.text.clone()),
            ContentBlock::Image(img) => {
                if img.data.is_empty() {
                    return Err(invalid("image content block has empty data"));
                }
                if img.mime_type.trim().is_empty() {
                    return Err(invalid("image content block has empty mimeType"));
                }
                image_bytes = image_bytes.saturating_add(img.data.len());
                if image_bytes > MAX_PROMPT_IMAGE_BYTES {
                    return Err(invalid(format!(
                        "image attachments exceed {MAX_PROMPT_IMAGE_BYTES} byte limit"
                    )));
                }
                parts.push(MessagePart::Image {
                    mime_type: img.mime_type.clone(),
                    data: img.data.clone(),
                });
            }
            ContentBlock::ResourceLink(link) => {
                texts.push(format!("[resource: {} ({})]", link.name, link.uri));
            }
            _ => {}
        }
    }

    Ok((texts.join("\n"), parts))
}

async fn run_prompt(
    host: Arc<AgentHost>,
    sessions: Sessions,
    req: PromptRequest,
    prep: Prep,
    responder: Responder<PromptResponse>,
    cx: ConnectionTo<Client>,
) {
    let sid = req.session_id.clone();
    let sid_str = sid.0.to_string();
    let (text, parts) = match extract_prompt(&req) {
        Ok(p) => p,
        Err(e) => {
            clear_busy(&sessions, &sid_str).await;
            let _ = responder.respond_with_error(e);
            return;
        }
    };

    let provider = match host.catalog.provider(&prep.model) {
        Ok(p) => p,
        Err(e) => {
            clear_busy(&sessions, &sid_str).await;
            let _ =
                responder.respond_with_error(Error::new(ErrorCode::InternalError, e.to_string()));
            return;
        }
    };

    let (tx, mut rx) = mpsc::channel::<SessionEvent>(256);
    let turn_fut = run_turn(
        prep.bound,
        TurnId(prep.turn),
        &host.system_prompt,
        prep.history,
        &text,
        parts,
        &host.tools,
        provider,
        host.store.clone(),
        tx,
        &host.turn_config,
        prep.token,
        prep.grants,
    );
    let pump = async {
        while let Some(ev) = rx.recv().await {
            if let Err(e) = handle_event(&cx, &sid, ev).await {
                tracing::warn!("acp event delivery failed: {e}");
            }
        }
    };
    let (result, ()) = tokio::join!(turn_fut, pump);

    let response = match result {
        Ok((outcome, history, grants)) => {
            if let Some(st) = sessions.lock().await.get_mut(&sid_str) {
                st.history = history;
                st.grants = grants;
            }
            match outcome {
                TurnOutcome::Completed => Ok(StopReason::EndTurn),
                TurnOutcome::MaxTokens => Ok(StopReason::MaxTokens),
                TurnOutcome::Refused { .. } => Ok(StopReason::Refusal),
                TurnOutcome::RoundLimit { .. } => Ok(StopReason::MaxTurnRequests),
                TurnOutcome::Stopped | TurnOutcome::Cancelled => Ok(StopReason::Cancelled),
                TurnOutcome::Failed { error } => Err(error.message),
                #[allow(unreachable_patterns)]
                _ => Ok(StopReason::EndTurn),
            }
        }
        Err(e) => Err(ChatError::to_string(&e)),
    };
    clear_busy(&sessions, &sid_str).await;
    let _ = match response {
        Ok(stop) => responder.respond(PromptResponse::new(stop)),
        Err(msg) => responder.respond_with_error(Error::new(ErrorCode::InternalError, msg)),
    };
}

fn text_chunk(text: String) -> ContentChunk {
    ContentChunk::new(ContentBlock::from(text))
}

async fn handle_event(
    cx: &ConnectionTo<Client>,
    sid: &SessionId,
    ev: SessionEvent,
) -> Result<(), Error> {
    let update = match ev {
        SessionEvent::TextDelta { text, .. } => SessionUpdate::AgentMessageChunk(text_chunk(text)),
        SessionEvent::ThinkingDelta { text, .. } => {
            SessionUpdate::AgentThoughtChunk(text_chunk(text))
        }
        SessionEvent::ToolStarted {
            call_id,
            name,
            summary,
            raw_input,
            ..
        } => {
            let mut tc = ToolCall::new(ToolCallId::new(call_id.0), summary)
                .name(name.clone())
                .kind(ToolKind::Other)
                .status(ToolCallStatus::InProgress)
                .meta(tantra_meta(json!({ "tool": name })));
            if let Some(input) = raw_input {
                tc = tc.raw_input(truncate_json_structurally(&input, MAX_TOOL_OUTPUT_BYTES));
            }
            SessionUpdate::ToolCall(tc)
        }
        SessionEvent::ToolFinished {
            call_id,
            name,
            outcome,
            elapsed_ms,
            blocks,
            raw_output,
            ..
        } => {
            let (status, detail) = match outcome {
                ToolOutcome::Success => (ToolCallStatus::Completed, "ok".to_string()),
                ToolOutcome::Error(m) | ToolOutcome::Denied(m) => (ToolCallStatus::Failed, m),
                #[allow(unreachable_patterns)]
                _ => (ToolCallStatus::Failed, "failed".to_string()),
            };
            let blocks_v = serde_json::to_value(&blocks).unwrap_or_else(|_| json!([]));
            let mut fields = ToolCallUpdateFields::new()
                .name(name.clone())
                .status(status)
                .content(vec![ToolCallContent::from(detail)]);
            if let Some(output) = raw_output {
                fields =
                    fields.raw_output(truncate_json_structurally(&output, MAX_TOOL_OUTPUT_BYTES));
            }
            SessionUpdate::ToolCallUpdate(
                ToolCallUpdate::new(ToolCallId::new(call_id.0), fields).meta(tantra_meta(json!({
                    "blocks": blocks_v,
                    "elapsedMs": elapsed_ms,
                    "tool": name
                }))),
            )
        }
        SessionEvent::PermissionRequested(mut prompt) => {
            let decision = ask_permission(
                cx,
                sid,
                &prompt.tool,
                &prompt.summary,
                &prompt.input,
                prompt.allow_session_grant,
            )
            .await;
            if let Some(responder) = prompt.responder.take() {
                if let Err(e) = responder.respond(decision) {
                    tracing::warn!("permission responder failed: {e}");
                }
            }
            return Ok(());
        }
        _ => return Ok(()),
    };
    cx.send_notification(SessionNotification::new(sid.clone(), update))
}

async fn ask_permission(
    cx: &ConnectionTo<Client>,
    sid: &SessionId,
    tool: &str,
    summary: &str,
    input: &Value,
    allow_session_grant: bool,
) -> PermissionDecision {
    let deny = || PermissionDecision::Deny {
        feedback: Some("rejected by client".to_string()),
    };
    let req = RequestPermissionRequest::new(
        sid.clone(),
        ToolCallUpdate::new(
            ToolCallId::new(format!("perm-{tool}")),
            ToolCallUpdateFields::new()
                .title(summary.to_string())
                .raw_input(input.clone()),
        ),
        {
            let mut options = vec![PermissionOption::new(
                PermissionOptionId::new("allow_once"),
                "Allow once",
                PermissionOptionKind::AllowOnce,
            )];
            if allow_session_grant {
                options.push(PermissionOption::new(
                    PermissionOptionId::new("allow_always"),
                    "Allow always",
                    PermissionOptionKind::AllowAlways,
                ));
            }
            options.push(PermissionOption::new(
                PermissionOptionId::new("reject_once"),
                "Reject",
                PermissionOptionKind::RejectOnce,
            ));
            options
        },
    );
    match cx.send_request(req).block_task().await {
        Ok(resp) => match resp.outcome {
            RequestPermissionOutcome::Selected(s) => match &*s.option_id.0 {
                "allow_once" => PermissionDecision::AllowOnce,
                "allow_always" if allow_session_grant => {
                    tracing::info!(
                        session_id = %sid.0,
                        tool = %tool,
                        decision = "allow_always",
                        "acp session permission granted"
                    );
                    PermissionDecision::AllowForSession
                }
                "allow_always" => PermissionDecision::AllowOnce,
                _ => deny(),
            },
            _ => deny(),
        },
        Err(_) => deny(),
    }
}

async fn ext_method(
    host: &AgentHost,
    sessions: &Sessions,
    binder: Option<&dyn SessionBinder>,
    method: &str,
    params: &Value,
) -> Result<Value, Error> {
    match method {
        "_tantra/models" => Ok(models_value(host)),
        "_tantra/set_model" => {
            let sid = params
                .get("sessionId")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("missing sessionId"))?;
            let model = params
                .get("model")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("missing model"))?;
            host.catalog
                .provider(model)
                .map_err(|_| invalid(format!("unknown model: {model}")))?;
            let mut guard = sessions.lock().await;
            let st = guard
                .get_mut(sid)
                .ok_or_else(|| invalid("unknown session"))?;
            st.model = model.to_string();
            st.last_active = Instant::now();
            Ok(json!({ "model": model }))
        }
        "_tantra/close_session" => {
            let sid = params
                .get("sessionId")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("missing sessionId"))?;
            close_session_by_id(sessions, binder, sid).await?;
            Ok(json!({ "closed": true, "sessionId": sid }))
        }
        _ => Err(Error::method_not_found()),
    }
}
