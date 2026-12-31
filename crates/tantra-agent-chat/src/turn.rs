//! Turn state machine, tool dispatch loop, and execution policies.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use futures::StreamExt;
use rust_decimal::Decimal;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use tantra_agent_core::{
    DataReferenceStore, PersistedMessage, RefReader, SessionId, SessionStore, ToolError, ToolSpec,
};
use tantra_agent_llm::{
    ChatMessage, ChatRequest, ChatStreamEvent, LlmProvider, LlmToolCall, LlmToolResult,
    MessagePart, StopReason, Usage,
};
use tantra_agent_replay::hash_request;

use crate::cancel::CancellationToken;
use crate::context::{
    ContextBudget, MAX_TOOL_OUTPUT_BYTES, ToolDisclosurePolicy, build_progressive_tool_view,
    compact_tool_history, compute_session_cost, estimate_request_tokens,
    extract_described_tool_name, history_to_chat_messages, is_describe_tool_name,
    truncate_json_structurally, wrap_tool_result_envelope,
};
use crate::delegate::CoordinationMode;
use crate::error::{ChatError, ChatErrorView};
use crate::event::{
    CallId, SessionEvent, ToolCallView, ToolDisplay, ToolOutcome, TurnId, TurnOutcome,
};
use crate::permission::{
    ConfirmOverride, PermissionDecision, PermissionPolicy, PermissionPrompt, PermissionResponder,
    ToolRisk,
};
use crate::tool::{PlanContext, ToolContext, ToolSet};

fn bound_json_payload(value: &Value) -> Value {
    truncate_json_structurally(value, MAX_TOOL_OUTPUT_BYTES)
}

/// Point at which a turn was cancelled.
#[derive(Debug, Clone)]
pub enum CancelPoint {
    /// Cancelled before sending prompt to provider.
    BeforeRequest,
    /// Cancelled while streaming text from provider.
    Streaming {
        /// Accumulated partial text up to cancellation.
        partial_text: String,
    },
    /// Cancelled during tool dispatch.
    Dispatching {
        /// Requested calls.
        calls: Vec<LlmToolCall>,
        /// Completed results so far.
        done: Vec<LlmToolResult>,
    },
}

/// Internal states of the turn state machine (§5.4).
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub(crate) enum TurnState {
    Preparing,
    Requesting {
        round: u32,
        attempt: u32,
        compacted: bool,
    },
    Streaming {
        round: u32,
        attempt: u32,
    },
    Committing {
        round: u32,
        message: ChatMessage,
        thinking: String,
        stop_reason: StopReason,
        usage: Usage,
        effective_system_prompt: String,
        effective_tools: Vec<ToolSpec>,
    },
    Dispatching {
        round: u32,
        calls: Vec<LlmToolCall>,
    },
    Cancelling {
        at: CancelPoint,
    },
    Finished(TurnOutcome),
}

/// Configuration parameters for conversational turn loops.
#[derive(Clone)]
pub struct TurnConfig {
    /// Maximum autonomous inference rounds before forcing a pause.
    pub max_rounds: u32,
    /// Mid-stream retry attempts for retryable errors.
    pub stream_retries: u32,
    /// Default execution timeout for tools.
    pub default_tool_timeout: Duration,
    /// Interactive or unattended permission policy.
    pub permission_policy: PermissionPolicy,
    /// Optional reference store reader used to resolve `DisplayBlock::Chart` URIs
    /// into bounded inline series for chat clients.
    pub ref_reader: Option<Arc<dyn RefReader>>,
    /// Optional reference store used when compacting aged tool results into `$tantra/ref/...` URIs.
    pub ref_store: Option<Arc<DataReferenceStore>>,
    /// Optional hard token ceiling across rounds in one turn (gap 0013).
    pub max_total_tokens: Option<u32>,
    /// Optional hard session cost ceiling in currency units computed with [`Decimal`] (gap 0013).
    pub max_session_cost: Option<Decimal>,
    /// Optional `(input_per_1k, output_per_1k)` token pricing for cost accounting.
    pub cost_per_1k_tokens: Option<(Decimal, Decimal)>,
    /// Progressive tool schema disclosure policy (gap 0024).
    pub disclosure: ToolDisclosurePolicy,
    /// Multi-agent specialist coordination mode (gap 0025).
    pub coordination_mode: CoordinationMode,
}

impl std::fmt::Debug for TurnConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TurnConfig")
            .field("max_rounds", &self.max_rounds)
            .field("stream_retries", &self.stream_retries)
            .field("default_tool_timeout", &self.default_tool_timeout)
            .field("permission_policy", &self.permission_policy)
            .field("has_ref_reader", &self.ref_reader.is_some())
            .field("has_ref_store", &self.ref_store.is_some())
            .field("max_total_tokens", &self.max_total_tokens)
            .field("max_session_cost", &self.max_session_cost)
            .field("disclosure", &self.disclosure)
            .field("coordination_mode", &self.coordination_mode)
            .finish()
    }
}

impl TurnConfig {
    /// Attach a reference reader for resolving `DisplayBlock::Chart` series refs.
    pub fn with_ref_reader(mut self, ref_reader: Arc<dyn RefReader>) -> Self {
        self.ref_reader = Some(ref_reader);
        self
    }

    /// Attach a [`DataReferenceStore`] for exporting compacted tool payloads during a turn.
    pub fn with_ref_store(mut self, ref_store: Arc<DataReferenceStore>) -> Self {
        self.ref_reader.get_or_insert_with(|| ref_store.clone());
        self.ref_store = Some(ref_store);
        self
    }

    /// Set a cumulative token budget for the turn.
    pub fn with_max_total_tokens(mut self, max_total_tokens: u32) -> Self {
        self.max_total_tokens = Some(max_total_tokens);
        self
    }

    /// Set a `Decimal` cost ceiling together with per-1k token pricing.
    pub fn with_cost_cap(
        mut self,
        max_session_cost: Decimal,
        input_per_1k: Decimal,
        output_per_1k: Decimal,
    ) -> Self {
        self.max_session_cost = Some(max_session_cost);
        self.cost_per_1k_tokens = Some((input_per_1k, output_per_1k));
        self
    }

    /// Set the progressive tool disclosure policy for this turn.
    pub fn with_disclosure(mut self, disclosure: ToolDisclosurePolicy) -> Self {
        self.disclosure = disclosure;
        self
    }

    /// Set the specialist coordination mode (`Delegate` or `Inline`).
    pub fn with_coordination_mode(mut self, mode: CoordinationMode) -> Self {
        self.coordination_mode = mode;
        self
    }
}

impl Default for TurnConfig {
    fn default() -> Self {
        Self {
            max_rounds: 24,
            stream_retries: 2,
            default_tool_timeout: Duration::from_secs(30),
            permission_policy: PermissionPolicy::Interactive,
            ref_reader: None,
            ref_store: None,
            max_total_tokens: None,
            max_session_cost: None,
            cost_per_1k_tokens: None,
            disclosure: ToolDisclosurePolicy::default(),
            coordination_mode: CoordinationMode::default(),
        }
    }
}

/// Executes a complete conversational assistant turn until completion or cancellation.
#[allow(clippy::too_many_arguments)]
pub async fn run_turn(
    session_id: Option<SessionId>,
    turn_id: TurnId,
    system_prompt: &str,
    mut history: Vec<PersistedMessage>,
    user_input: &str,
    attachments: Vec<MessagePart>,
    tools: &ToolSet,
    provider: Arc<dyn LlmProvider>,
    store: Arc<dyn SessionStore>,
    event_tx: mpsc::Sender<SessionEvent>,
    config: &TurnConfig,
    cancel_token: CancellationToken,
    mut session_grants: HashSet<String>,
) -> Result<(TurnOutcome, Vec<PersistedMessage>, HashSet<String>), ChatError> {
    let mut total_usage = Usage::default();
    let mut current_round = 1u32;
    let mut error_counts: HashMap<String, (String, u32)> = HashMap::new();
    let mut active_tools: HashSet<String> = HashSet::new();
    // Gap 0031 (plan 0023): per-turn tool-output store for `prev:<call_id>.<path>` chaining.
    let mut evidence = tantra_agent_core::evidence::EvidenceStore::new();
    let mut turn_tainted = false;

    // 1. Write-ahead persist user message. Image attachment parts ride along in the message
    // content (serde `MessagePart` JSON) so resumed sessions replay them faithfully.
    let user_msg_seq = (history.len() as u64) + 1;
    let user_persisted = PersistedMessage {
        seq: user_msg_seq,
        role: "user".to_string(),
        content: if attachments.is_empty() {
            serde_json::json!({ "text": user_input })
        } else {
            serde_json::json!({ "text": user_input, "attachments": attachments })
        },
        request_hash: None,
        input_tokens: None,
        output_tokens: None,
        created_at: Utc::now(),
    };

    if let Some(sid) = session_id {
        let _ = store
            .append(sid, std::slice::from_ref(&user_persisted))
            .await;
    }
    history.push(user_persisted);

    let mut turn_state = TurnState::Requesting {
        round: current_round,
        attempt: 1,
        compacted: false,
    };

    loop {
        if cancel_token.is_cancelled() {
            turn_state = TurnState::Cancelling {
                at: CancelPoint::BeforeRequest,
            };
        }

        match turn_state {
            TurnState::Preparing => {
                turn_state = TurnState::Requesting {
                    round: current_round,
                    attempt: 1,
                    compacted: false,
                };
            }

            TurnState::Requesting {
                round,
                attempt,
                compacted,
            } => {
                if round > config.max_rounds {
                    let outcome = TurnOutcome::RoundLimit {
                        limit: config.max_rounds,
                    };
                    turn_state = TurnState::Finished(outcome);
                    continue;
                }

                if let Some(max_tokens) = config.max_total_tokens {
                    if total_usage.total_tokens() >= max_tokens {
                        turn_state = TurnState::Finished(TurnOutcome::Failed {
                            error: ChatErrorView {
                                kind: "token_budget_exceeded".into(),
                                message: format!(
                                    "turn token budget exceeded ({} >= {max_tokens})",
                                    total_usage.total_tokens()
                                ),
                            },
                        });
                        continue;
                    }
                }

                if let Some(max_cost) = config.max_session_cost {
                    let spent = compute_session_cost(total_usage, config.cost_per_1k_tokens);
                    if spent >= max_cost {
                        turn_state = TurnState::Finished(TurnOutcome::Failed {
                            error: ChatErrorView {
                                kind: "cost_budget_exceeded".into(),
                                message: format!(
                                    "session cost budget exceeded ({spent} >= {max_cost})"
                                ),
                            },
                        });
                        continue;
                    }
                }

                let (effective_tool_specs, catalog_index) =
                    build_progressive_tool_view(tools, &config.disclosure, &active_tools);
                let mut effective_system_prompt = match catalog_index {
                    Some(index) => format!("{system_prompt}\n\n{index}"),
                    None => system_prompt.to_string(),
                };
                if !evidence.is_empty() {
                    effective_system_prompt.push_str("\n\n");
                    effective_system_prompt.push_str(tantra_agent_core::evidence::PREV_REF_GUIDE);
                }

                let budget = ContextBudget::for_window(provider.context_window());
                let did_compact = compact_tool_history(
                    &mut history,
                    &effective_system_prompt,
                    &effective_tool_specs,
                    budget,
                    session_id,
                    config.ref_store.as_deref(),
                    Utc::now(),
                );
                let _was_compacted = compacted || did_compact;

                let messages = history_to_chat_messages(&history);
                let est_tokens = estimate_request_tokens(
                    &effective_system_prompt,
                    &effective_tool_specs,
                    &messages,
                );
                if est_tokens > budget.input_limit() {
                    turn_state = TurnState::Finished(TurnOutcome::Failed {
                        error: ChatErrorView {
                            kind: "context_budget_exceeded".into(),
                            message: format!(
                                "request (~{est_tokens} tokens) exceeds model context budget ({} / {})",
                                budget.input_limit(),
                                budget.context_window
                            ),
                        },
                    });
                    continue;
                }

                let _ = event_tx
                    .send(SessionEvent::RoundStarted {
                        turn: turn_id,
                        round,
                    })
                    .await;

                let req = ChatRequest {
                    messages,
                    system_prompt: Some(effective_system_prompt.clone()),
                    tools: effective_tool_specs.clone(),
                    temperature: None,
                    max_tokens: None,
                };

                // Multimodal capability gate: a text-only provider receiving image attachment
                // parts answers with an explicit, honest capability notice (streamed as text so
                // it appears in the chat reply) instead of silently dropping the image bytes.
                if req.has_image_parts() && !provider.supports("vision") {
                    let notice = format!(
                        "model {} does not support image attachments",
                        provider.model_name()
                    );
                    let _ = event_tx
                        .send(SessionEvent::TextDelta {
                            turn: turn_id,
                            round,
                            text: notice.clone(),
                        })
                        .await;
                    turn_state = TurnState::Finished(TurnOutcome::Failed {
                        error: ChatErrorView {
                            kind: "capability".into(),
                            message: notice,
                        },
                    });
                    continue;
                }

                let stream_res = tokio::select! {
                    _ = cancel_token.cancelled() => {
                        turn_state = TurnState::Cancelling { at: CancelPoint::BeforeRequest };
                        continue;
                    }
                    res = provider.chat_stream(&req) => res
                };

                match stream_res {
                    Ok(mut stream) => {
                        let mut accumulated_text = String::new();
                        let mut accumulated_thinking = String::new();
                        let mut assembled_tool_calls = Vec::new();
                        let mut stream_stop_reason = StopReason::EndTurn;
                        let mut stream_usage = Usage::default();
                        let mut emitted_usage = false;

                        let mut stream_failed_err = None;

                        while let Some(item) = tokio::select! {
                            _ = cancel_token.cancelled() => {
                                None
                            }
                            next_item = stream.next() => next_item
                        } {
                            match item {
                                Ok(ChatStreamEvent::TextDelta { text }) => {
                                    accumulated_text.push_str(&text);
                                    let _ = event_tx
                                        .send(SessionEvent::TextDelta {
                                            turn: turn_id,
                                            round,
                                            text,
                                        })
                                        .await;
                                }
                                Ok(ChatStreamEvent::ThinkingDelta { text }) => {
                                    accumulated_thinking.push_str(&text);
                                    let _ = event_tx
                                        .send(SessionEvent::ThinkingDelta {
                                            turn: turn_id,
                                            round,
                                            text,
                                        })
                                        .await;
                                }
                                Ok(ChatStreamEvent::ToolCallStreaming { call_id, name }) => {
                                    let _ = event_tx
                                        .send(SessionEvent::ToolCallStreaming {
                                            turn: turn_id,
                                            round,
                                            call_id: CallId::new(call_id),
                                            name,
                                        })
                                        .await;
                                }
                                Ok(ChatStreamEvent::ToolCallChunk { .. }) => {}
                                Ok(ChatStreamEvent::ToolCallReady {
                                    call_id,
                                    name,
                                    arguments,
                                    raw_arguments,
                                    is_malformed: _,
                                }) => {
                                    let view = ToolCallView {
                                        call_id: CallId::new(call_id.clone()),
                                        name: name.clone(),
                                        arguments: arguments.clone(),
                                    };
                                    let _ = event_tx
                                        .send(SessionEvent::ToolCallReady {
                                            turn: turn_id,
                                            round,
                                            call: view,
                                        })
                                        .await;

                                    assembled_tool_calls.push(LlmToolCall {
                                        id: call_id,
                                        name,
                                        arguments: raw_arguments,
                                    });
                                }
                                Ok(ChatStreamEvent::Usage(u)) => {
                                    emitted_usage = true;
                                    stream_usage = u;
                                    let _ = event_tx
                                        .send(SessionEvent::Usage {
                                            turn: turn_id,
                                            round,
                                            usage: u,
                                        })
                                        .await;
                                }
                                Ok(ChatStreamEvent::MessageEnd {
                                    stop_reason,
                                    message,
                                    usage,
                                }) => {
                                    stream_stop_reason = stop_reason;
                                    if usage.total_tokens() > 0 || !emitted_usage {
                                        stream_usage = usage;
                                    }
                                    if !message.tool_calls.is_empty()
                                        && assembled_tool_calls.is_empty()
                                    {
                                        assembled_tool_calls = message.tool_calls;
                                    }
                                }
                                Err(err) => {
                                    stream_failed_err = Some(err);
                                    break;
                                }
                            }
                        }

                        if cancel_token.is_cancelled() {
                            turn_state = TurnState::Cancelling {
                                at: CancelPoint::Streaming {
                                    partial_text: accumulated_text,
                                },
                            };
                            continue;
                        }

                        if let Some(err) = stream_failed_err {
                            if attempt <= config.stream_retries {
                                let _ = event_tx
                                    .send(SessionEvent::RoundRetrying {
                                        turn: turn_id,
                                        round,
                                        attempt,
                                        reason: err.to_string(),
                                        discard_partial: true,
                                    })
                                    .await;
                                turn_state = TurnState::Requesting {
                                    round,
                                    attempt: attempt + 1,
                                    compacted: _was_compacted,
                                };
                                continue;
                            } else {
                                turn_state = TurnState::Finished(TurnOutcome::Failed {
                                    error: ChatErrorView {
                                        kind: "llm_stream_error".into(),
                                        message: err.to_string(),
                                    },
                                });
                                continue;
                            }
                        }

                        if !emitted_usage && stream_usage.total_tokens() > 0 {
                            let _ = event_tx
                                .send(SessionEvent::Usage {
                                    turn: turn_id,
                                    round,
                                    usage: stream_usage,
                                })
                                .await;
                        }

                        total_usage.accumulate(stream_usage);

                        let assistant_msg = if !assembled_tool_calls.is_empty() {
                            ChatMessage::assistant_with_tools(
                                accumulated_text,
                                assembled_tool_calls,
                            )
                        } else {
                            ChatMessage::assistant(accumulated_text)
                        };

                        turn_state = TurnState::Committing {
                            round,
                            message: assistant_msg,
                            thinking: accumulated_thinking,
                            stop_reason: stream_stop_reason,
                            usage: stream_usage,
                            effective_system_prompt,
                            effective_tools: effective_tool_specs,
                        };
                    }
                    Err(err) => {
                        if attempt <= config.stream_retries {
                            let _ = event_tx
                                .send(SessionEvent::RoundRetrying {
                                    turn: turn_id,
                                    round,
                                    attempt,
                                    reason: err.to_string(),
                                    discard_partial: true,
                                })
                                .await;
                            turn_state = TurnState::Requesting {
                                round,
                                attempt: attempt + 1,
                                compacted: _was_compacted,
                            };
                        } else {
                            turn_state = TurnState::Finished(TurnOutcome::Failed {
                                error: ChatErrorView {
                                    kind: "llm_request_error".into(),
                                    message: err.to_string(),
                                },
                            });
                        }
                    }
                }
            }

            TurnState::Streaming { .. } => {}

            TurnState::Committing {
                round,
                message,
                thinking,
                stop_reason,
                usage,
                effective_system_prompt,
                effective_tools,
            } => {
                // Compute canonical request hash (§5.8) over the exact prompt and tool schemas sent.
                let msgs_json = serde_json::to_value(&history).unwrap_or(Value::Null);
                let opts_json = serde_json::json!({ "model": provider.model_name() });
                let req_hash = hash_request(
                    &effective_system_prompt,
                    &effective_tools,
                    &msgs_json,
                    &opts_json,
                );

                let next_seq = (history.len() as u64) + 1;
                let mut content = serde_json::json!({
                    "text": message.content,
                    "tool_calls": message.tool_calls,
                });
                if !thinking.is_empty() {
                    content["thinking"] = Value::String(thinking);
                }
                let persisted_assistant = PersistedMessage {
                    seq: next_seq,
                    role: "assistant".to_string(),
                    content,
                    request_hash: Some(req_hash),
                    input_tokens: Some(usage.input_tokens),
                    output_tokens: Some(usage.output_tokens),
                    created_at: Utc::now(),
                };

                if let Some(sid) = session_id {
                    let _ = store
                        .append(sid, std::slice::from_ref(&persisted_assistant))
                        .await;
                }
                history.push(persisted_assistant);

                let _ = event_tx
                    .send(SessionEvent::AssistantCommitted {
                        turn: turn_id,
                        round,
                        seq: Some(next_seq),
                        stop_reason: stop_reason.clone(),
                    })
                    .await;

                if !message.tool_calls.is_empty() {
                    turn_state = TurnState::Dispatching {
                        round,
                        calls: message.tool_calls,
                    };
                } else {
                    let outcome = match stop_reason {
                        StopReason::MaxTokens => TurnOutcome::MaxTokens,
                        StopReason::Refusal | StopReason::ContentFilter => TurnOutcome::Refused {
                            reason: format!("{:?}", stop_reason),
                        },
                        _ => TurnOutcome::Completed,
                    };
                    turn_state = TurnState::Finished(outcome);
                }
            }

            TurnState::Dispatching {
                round: _,
                ref calls,
            } => {
                let mut round_results = Vec::new();

                for call in calls {
                    if cancel_token.is_cancelled() {
                        turn_state = TurnState::Cancelling {
                            at: CancelPoint::Dispatching {
                                calls: calls.clone(),
                                done: round_results.clone(),
                            },
                        };
                        break;
                    }

                    let call_id = CallId::new(call.id.clone());
                    let tool_name = call.name.clone();

                    // Built-in `tantra_load_tools` (tantra-agent gap 0031, plan 0023): handled
                    // in-process under Progressive when no registered tool owns the name.
                    if tool_name == crate::context::LOAD_TOOLS_NAME
                        && tools.get(&tool_name).is_none()
                        && matches!(config.disclosure, ToolDisclosurePolicy::Progressive { .. })
                    {
                        let started = std::time::Instant::now();
                        let (payload, is_error) = builtin_load_tools(
                            &call.arguments,
                            tools,
                            &evidence,
                            &mut active_tools,
                        );
                        let outcome = if is_error {
                            ToolOutcome::Error(payload.to_string())
                        } else {
                            ToolOutcome::Success
                        };
                        let _ = event_tx
                            .send(SessionEvent::ToolFinished {
                                turn: turn_id,
                                call_id: call_id.clone(),
                                name: tool_name.clone(),
                                outcome,
                                elapsed_ms: started.elapsed().as_millis() as u64,
                                display: None,
                                blocks: Vec::new(),
                                raw_output: Some(payload.clone()),
                            })
                            .await;
                        round_results.push(LlmToolResult {
                            call_id: call.id.clone(),
                            output: wrap_tool_result_envelope(&payload, false),
                            is_error,
                        });
                        continue;
                    }

                    let chat_tool = tools.get(&tool_name);
                    if chat_tool.is_none() {
                        let err_msg = format!("Unknown tool `{tool_name}`");
                        let _ = event_tx
                            .send(SessionEvent::ToolFinished {
                                turn: turn_id,
                                call_id: call_id.clone(),
                                name: tool_name.clone(),
                                outcome: ToolOutcome::Error(err_msg.clone()),
                                elapsed_ms: 0,
                                display: None,
                                blocks: Vec::new(),
                                raw_output: None,
                            })
                            .await;

                        round_results.push(LlmToolResult {
                            call_id: call.id.clone(),
                            output: wrap_tool_result_envelope(
                                &serde_json::json!({ "error": err_msg }),
                                false,
                            ),
                            is_error: true,
                        });
                        continue;
                    }

                    let tool = chat_tool.unwrap();
                    let canonical_name = tool.spec().name.clone();
                    let was_loaded = match &config.disclosure {
                        ToolDisclosurePolicy::All => true,
                        ToolDisclosurePolicy::Progressive { .. } => {
                            let (visible, _) = build_progressive_tool_view(
                                tools,
                                &config.disclosure,
                                &active_tools,
                            );
                            visible.iter().any(|s| s.name == canonical_name)
                        }
                    };
                    active_tools.insert(canonical_name.clone());

                    // Gap 0014: reject malformed / unparseable arguments instead of coercing to Value::Null.
                    let parsed_args = serde_json::from_str::<Value>(&call.arguments)
                        .map_err(|e| e.to_string())
                        .and_then(|v| evidence.resolve(v).map_err(|e| e.to_string()));
                    let input_val: Value = match parsed_args {
                        Ok(v) => v,
                        Err(parse_err) => {
                            let err = ToolError::InvalidArguments {
                                tool: canonical_name.clone(),
                                message: parse_err,
                            };
                            let err_msg = err.to_string();
                            let _ = event_tx
                                .send(SessionEvent::ToolFinished {
                                    turn: turn_id,
                                    call_id: call_id.clone(),
                                    name: tool_name.clone(),
                                    outcome: ToolOutcome::Error(err_msg.clone()),
                                    elapsed_ms: 0,
                                    display: None,
                                    blocks: Vec::new(),
                                    raw_output: None,
                                })
                                .await;

                            round_results.push(LlmToolResult {
                                call_id: call.id.clone(),
                                output: wrap_tool_result_envelope(
                                    &serde_json::json!({
                                        "error": err_msg,
                                        "schema_loaded": true,
                                    }),
                                    false,
                                ),
                                is_error: true,
                            });
                            continue;
                        }
                    };

                    // Progressive disclosure: if `tantra_describe_tool` names a target tool, unlock
                    // its full schema for subsequent rounds in this turn.
                    if is_describe_tool_name(&tool_name) || is_describe_tool_name(&canonical_name) {
                        if let Some(target) = extract_described_tool_name(&input_val) {
                            if let Some(resolved) = tools.get(&target) {
                                active_tools.insert(resolved.spec().name.clone());
                            }
                        }
                    }

                    if canonical_name == crate::context::LOAD_TOOLS_NAME {
                        for name in load_tools_names(&input_val).unwrap_or_default() {
                            if let Some(resolved) = tools.get(&name) {
                                active_tools.insert(resolved.spec().name.clone());
                            }
                        }
                    }

                    let traits = tool.traits();
                    let plan = match tool.plan(&input_val, &PlanContext::new(session_id.as_ref())) {
                        Ok(plan) => plan,
                        Err(err) => {
                            let msg = if !was_loaded {
                                format!(
                                    "Tool `{canonical_name}` schema loaded into context ({err}); retry with valid arguments."
                                )
                            } else {
                                err.to_string()
                            };
                            let _ = event_tx
                                .send(SessionEvent::ToolFinished {
                                    turn: turn_id,
                                    call_id: call_id.clone(),
                                    name: tool_name.clone(),
                                    outcome: ToolOutcome::Error(msg.clone()),
                                    elapsed_ms: 0,
                                    display: None,
                                    blocks: Vec::new(),
                                    raw_output: None,
                                })
                                .await;

                            round_results.push(LlmToolResult {
                                call_id: call.id.clone(),
                                output: wrap_tool_result_envelope(
                                    &serde_json::json!({ "error": msg }),
                                    false,
                                ),
                                is_error: true,
                            });
                            continue;
                        }
                    };

                    let effective_risk = plan.risk_override.unwrap_or(traits.risk);
                    let is_untrusted =
                        traits.untrusted_output || effective_risk == ToolRisk::External;

                    // Permission check (with Gap 0014 taint tracking: once any untrusted external
                    // tool has run in this turn, mutating tools must re-confirm and cannot use session grants).
                    let is_trade =
                        traits.risk == ToolRisk::Trade || effective_risk == ToolRisk::Trade;
                    let taint_blocks_grant = turn_tainted && effective_risk != ToolRisk::ReadOnly;
                    let per_call = is_trade || plan.confirm_each_call || taint_blocks_grant;
                    let needs_prompt = per_call
                        || match traits.confirm {
                            ConfirmOverride::Always => true,
                            ConfirmOverride::Never => false,
                            ConfirmOverride::Default => {
                                effective_risk != ToolRisk::ReadOnly
                                    && !session_grants.contains(&tool_name)
                            }
                        };

                    let permitted = if needs_prompt {
                        match &config.permission_policy {
                            PermissionPolicy::NonInteractive { allow } => {
                                !is_trade
                                    && !taint_blocks_grant
                                    && (allow.contains(&tool_name)
                                        || allow.contains(&canonical_name))
                            }
                            PermissionPolicy::Interactive => {
                                let (resp_tx, resp_rx) = oneshot::channel();
                                let prompt = PermissionPrompt {
                                    tool: tool_name.clone(),
                                    risk: if is_trade {
                                        ToolRisk::Trade
                                    } else {
                                        effective_risk
                                    },
                                    summary: plan.summary.clone(),
                                    input: input_val.clone(),
                                    allow_session_grant: !per_call,
                                    responder: Some(PermissionResponder::new(resp_tx)),
                                };

                                let _ = event_tx
                                    .send(SessionEvent::PermissionRequested(prompt))
                                    .await;

                                match resp_rx.await {
                                    Ok(PermissionDecision::AllowOnce) => true,
                                    Ok(PermissionDecision::AllowForSession) => {
                                        if !per_call {
                                            session_grants.insert(tool_name.clone());
                                        }
                                        true
                                    }
                                    Ok(PermissionDecision::Deny { feedback }) => {
                                        let reason = feedback
                                            .unwrap_or_else(|| "Denied by user policy".to_string());
                                        let _ = event_tx
                                            .send(SessionEvent::ToolFinished {
                                                turn: turn_id,
                                                call_id: call_id.clone(),
                                                name: tool_name.clone(),
                                                outcome: ToolOutcome::Denied(reason.clone()),
                                                elapsed_ms: 0,
                                                display: None,
                                                blocks: Vec::new(),
                                                raw_output: None,
                                            })
                                            .await;

                                        round_results.push(LlmToolResult {
                                            call_id: call.id.clone(),
                                            output: wrap_tool_result_envelope(
                                                &serde_json::json!({ "denied": reason }),
                                                false,
                                            ),
                                            is_error: true,
                                        });
                                        continue;
                                    }
                                    Ok(PermissionDecision::DenyAndStop) => {
                                        turn_state = TurnState::Finished(TurnOutcome::Stopped);
                                        break;
                                    }
                                    Err(_) => {
                                        let _ = event_tx
                                            .send(SessionEvent::ToolFinished {
                                                turn: turn_id,
                                                call_id: call_id.clone(),
                                                name: tool_name.clone(),
                                                outcome: ToolOutcome::Denied(
                                                    "Permission prompt cancelled".into(),
                                                ),
                                                elapsed_ms: 0,
                                                display: None,
                                                blocks: Vec::new(),
                                                raw_output: None,
                                            })
                                            .await;

                                        round_results.push(LlmToolResult {
                                            call_id: call.id.clone(),
                                            output: wrap_tool_result_envelope(
                                                &serde_json::json!({
                                                    "denied": "Permission prompt was dismissed"
                                                }),
                                                false,
                                            ),
                                            is_error: true,
                                        });
                                        continue;
                                    }
                                }
                            }
                        }
                    } else {
                        true
                    };

                    if !permitted {
                        let _ = event_tx
                            .send(SessionEvent::ToolFinished {
                                turn: turn_id,
                                call_id: call_id.clone(),
                                name: tool_name.clone(),
                                outcome: ToolOutcome::Denied("Not allowed by policy".into()),
                                elapsed_ms: 0,
                                display: None,
                                blocks: Vec::new(),
                                raw_output: None,
                            })
                            .await;

                        round_results.push(LlmToolResult {
                            call_id: call.id.clone(),
                            output: wrap_tool_result_envelope(
                                &serde_json::json!({
                                    "denied": "Execution denied by automated policy"
                                }),
                                false,
                            ),
                            is_error: true,
                        });
                        continue;
                    }

                    let bounded_input = bound_json_payload(&input_val);

                    // Execute tool
                    let _ = event_tx
                        .send(SessionEvent::ToolStarted {
                            turn: turn_id,
                            call_id: call_id.clone(),
                            name: tool_name.clone(),
                            summary: plan.summary,
                            eager: false,
                            raw_input: Some(bounded_input),
                        })
                        .await;

                    let tool_ctx =
                        ToolContext::new(session_id, turn_id, call_id.clone(), event_tx.clone());
                    let timeout_dur = traits.timeout.unwrap_or(config.default_tool_timeout);
                    let start_time = Instant::now();

                    let exec_fut = tool.execute(input_val, tool_ctx);
                    let mut cancelled = false;
                    let exec_res = tokio::select! {
                        _ = cancel_token.cancelled() => {
                            cancelled = true;
                            Err(ToolError::Execution(tool_name.clone(), "cancelled".into()))
                        }
                        res = tokio::time::timeout(timeout_dur, exec_fut) => match res {
                            Ok(inner) => inner,
                            Err(_) => Err(ToolError::Timeout(tool_name.clone())),
                        }
                    };

                    if cancelled {
                        turn_state = TurnState::Cancelling {
                            at: CancelPoint::Dispatching {
                                calls: calls.clone(),
                                done: round_results.clone(),
                            },
                        };
                        break;
                    }

                    let elapsed_ms = start_time.elapsed().as_millis() as u64;

                    if is_untrusted {
                        turn_tainted = true;
                    }

                    match exec_res {
                        Ok(output) => {
                            if !output.is_error() {
                                evidence.record(call.id.clone(), &output.payload);
                            }
                            let bounded_output = bound_json_payload(&output.payload);
                            let payload_json_str = serde_json::to_string(&bounded_output)
                                .unwrap_or_else(|_| "{}".into());

                            let outcome = if output.is_error() {
                                ToolOutcome::Error(payload_json_str.clone())
                            } else {
                                ToolOutcome::Success
                            };

                            let _ = event_tx
                                .send(SessionEvent::ToolFinished {
                                    turn: turn_id,
                                    call_id: call_id.clone(),
                                    name: tool_name.clone(),
                                    outcome,
                                    elapsed_ms,
                                    display: Some(ToolDisplay::Text(payload_json_str)),
                                    blocks: crate::event::resolve_display_blocks(
                                        &output.payload,
                                        config.ref_reader.as_deref(),
                                    ),
                                    raw_output: Some(bounded_output.clone()),
                                })
                                .await;

                            let envelope = wrap_tool_result_envelope(&bounded_output, is_untrusted);
                            round_results.push(LlmToolResult {
                                call_id: call.id.clone(),
                                output: envelope,
                                is_error: output.is_error(),
                            });
                        }
                        Err(err) => {
                            let mut err_str = err.to_string();

                            // Repeat error check (§5.5)
                            let entry = error_counts
                                .entry(tool_name.clone())
                                .or_insert((err_str.clone(), 0));
                            if entry.0 == err_str {
                                entry.1 += 1;
                                if entry.1 >= 3 {
                                    err_str.push_str(
                                        "\nThis tool has failed repeatedly; stop retrying and tell the user.",
                                    );
                                }
                            } else {
                                *entry = (err_str.clone(), 1);
                            }

                            let _ = event_tx
                                .send(SessionEvent::ToolFinished {
                                    turn: turn_id,
                                    call_id: call_id.clone(),
                                    name: tool_name.clone(),
                                    outcome: ToolOutcome::Error(err_str.clone()),
                                    elapsed_ms,
                                    display: None,
                                    blocks: Vec::new(),
                                    raw_output: None,
                                })
                                .await;

                            round_results.push(LlmToolResult {
                                call_id: call.id.clone(),
                                output: wrap_tool_result_envelope(
                                    &serde_json::json!({ "error": err_str }),
                                    is_untrusted,
                                ),
                                is_error: true,
                            });
                        }
                    }
                }

                if matches!(turn_state, TurnState::Cancelling { .. })
                    || matches!(turn_state, TurnState::Finished(_))
                {
                    continue;
                }

                // Persist tool results message
                let results_seq = (history.len() as u64) + 1;
                let results_persisted = PersistedMessage {
                    seq: results_seq,
                    role: "tool".to_string(),
                    content: serde_json::json!({
                        "results": round_results,
                    }),
                    request_hash: None,
                    input_tokens: None,
                    output_tokens: None,
                    created_at: Utc::now(),
                };

                if let Some(sid) = session_id {
                    let _ = store
                        .append(sid, std::slice::from_ref(&results_persisted))
                        .await;
                }
                history.push(results_persisted);

                current_round += 1;
                turn_state = TurnState::Requesting {
                    round: current_round,
                    attempt: 1,
                    compacted: false,
                };
            }

            TurnState::Cancelling { at } => {
                if let CancelPoint::Dispatching { calls, done } = at {
                    let mut completed_ids: HashSet<String> =
                        done.iter().map(|r| r.call_id.clone()).collect();
                    let mut synthetic_results = done;

                    for call in calls {
                        if !completed_ids.contains(&call.id) {
                            synthetic_results.push(LlmToolResult {
                                call_id: call.id.clone(),
                                output: "not executed: turn cancelled before call completed"
                                    .to_string(),
                                is_error: true,
                            });
                            completed_ids.insert(call.id);
                        }
                    }

                    let repair_seq = (history.len() as u64) + 1;
                    let repair_msg = PersistedMessage {
                        seq: repair_seq,
                        role: "tool".to_string(),
                        content: serde_json::json!({
                            "results": synthetic_results,
                            "synthetic": true,
                        }),
                        request_hash: None,
                        input_tokens: None,
                        output_tokens: None,
                        created_at: Utc::now(),
                    };

                    if let Some(sid) = session_id {
                        let _ = store.append(sid, std::slice::from_ref(&repair_msg)).await;
                    }
                    history.push(repair_msg);
                }

                turn_state = TurnState::Finished(TurnOutcome::Cancelled);
            }

            TurnState::Finished(outcome) => {
                let _ = event_tx
                    .send(SessionEvent::TurnEnded {
                        turn: turn_id,
                        outcome: outcome.clone(),
                        usage: total_usage,
                        rounds: current_round,
                        persisted: session_id.is_some(),
                    })
                    .await;

                return Ok((outcome, history, session_grants));
            }
        }
    }
}

/// Extract validated `names` from a `tantra_load_tools` input (tantra-agent gap 0031, plan 0023).
fn load_tools_names(input: &Value) -> Result<Vec<String>, String> {
    let arr = input
        .get("names")
        .and_then(Value::as_array)
        .ok_or_else(|| "`names` must be an array of tool names".to_string())?;
    if arr.is_empty() {
        return Err("`names` must not be empty".into());
    }
    if arr.len() > crate::context::MAX_LOAD_TOOLS {
        return Err(format!(
            "`names` has {} entries; at most {} allowed",
            arr.len(),
            crate::context::MAX_LOAD_TOOLS
        ));
    }
    arr.iter()
        .map(|v| {
            v.as_str()
                .map(|s| s.trim().to_string())
                .ok_or_else(|| "`names` must contain only strings".to_string())
        })
        .collect()
}

/// In-process `tantra_load_tools` handler: unlocks schemas for named tools
/// (tantra-agent gap 0031, plan 0023). Returns `(payload, is_error)`.
fn builtin_load_tools(
    arguments: &str,
    tools: &crate::tool::ToolSet,
    evidence: &tantra_agent_core::evidence::EvidenceStore,
    active_tools: &mut HashSet<String>,
) -> (Value, bool) {
    let parsed = serde_json::from_str::<Value>(arguments)
        .map_err(|e| e.to_string())
        .and_then(|v| evidence.resolve(v).map_err(|e| e.to_string()))
        .and_then(|v| load_tools_names(&v));
    let names = match parsed {
        Ok(n) => n,
        Err(e) => return (serde_json::json!({ "error": e }), true),
    };
    let mut loaded = Vec::new();
    let mut unknown = Vec::new();
    for name in names {
        match tools.get(&name) {
            Some(tool) => {
                let spec = tool.spec();
                active_tools.insert(spec.name.clone());
                loaded.push(serde_json::json!({
                    "name": spec.name,
                    "description": spec.description,
                    "parameters": spec.parameters,
                }));
            }
            None => unknown.push(name),
        }
    }
    let is_error = loaded.is_empty();
    (
        serde_json::json!({
            "loaded": loaded,
            "unknown": unknown,
            "note": "Loaded tools are callable from the next round.",
        }),
        is_error,
    )
}
