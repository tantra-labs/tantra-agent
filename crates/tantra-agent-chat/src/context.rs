//! Context budget estimation, oldest-tool-result compaction, cost accounting,
//! structural JSON truncation, spotlighting, and progressive tool disclosure
//! (gaps 0013, 0014, 0024).

use std::collections::HashSet;

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use tantra_agent_core::{
    DEFAULT_REF_TTL_SECS, DataReferenceStore, PersistedMessage, SessionId, ToolSpec,
};
use tantra_agent_llm::{ChatMessage, ChatRole, LlmToolCall, Usage};

use crate::tool::ToolSet;

/// 64 KiB cap per tool result payload.
pub const MAX_TOOL_OUTPUT_BYTES: usize = 64 * 1024;

/// Built-in discovery tool names that always remain visible under
/// [`ToolDisclosurePolicy::Progressive`].
const DISCOVERY_TOOL_NAMES: &[&str] = &[
    "tantra_search_tools",
    "tantra_describe_tool",
    "tantra_read_result",
    "tantra_list_tools",
    LOAD_TOOLS_NAME,
];

/// Built-in multi-name schema loader tool (tantra-agent gap 0031, plan 0023).
pub const LOAD_TOOLS_NAME: &str = "tantra_load_tools";
/// Max names accepted by one `tantra_load_tools` call (tantra-agent gap 0031, plan 0023).
pub const MAX_LOAD_TOOLS: usize = 16;

/// Default pinned core tools for production Progressive disclosure (tantra-agent gap 0031, plan 0023).
pub const DEFAULT_CORE_TOOLS: &[&str] = &[
    "market_quote",
    "market_history",
    "market_indicators",
    "market_search",
    "market_depth",
    "screener_scan",
    "portfolio_view",
    "positions_view",
    "orders_view",
    "pnl_view",
    "news_search",
    "research_calc",
];

/// Spec of the built-in `tantra_load_tools` tool (tantra-agent gap 0031, plan 0023).
pub fn load_tools_spec() -> ToolSpec {
    ToolSpec::new(
        LOAD_TOOLS_NAME,
        "Load full schemas for the named deferred tools so they can be called next round.",
        serde_json::json!({
            "type": "object",
            "properties": {
                "names": {
                    "type": "array",
                    "items": {"type": "string"},
                    "minItems": 1,
                    "maxItems": MAX_LOAD_TOOLS,
                    "description": "Exact tool names from the Additional Available Tools list"
                }
            },
            "required": ["names"],
            "additionalProperties": false
        }),
    )
}

/// Progressive tool-schema exposure policy for a turn (gap 0024).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ToolDisclosurePolicy {
    /// Send the full schema for every tool in the snapshot (legacy behaviour).
    #[default]
    All,
    /// Send full schemas only for discovery + `core_tools` + already-loaded tools;
    /// list remaining tools as compact one-line entries until `tantra_describe_tool`
    /// or direct invocation loads them.
    Progressive {
        /// Additional pinned tool names whose schemas are always included up front.
        core_tools: Vec<String>,
    },
}

impl ToolDisclosurePolicy {
    /// Production default: Progressive with [`DEFAULT_CORE_TOOLS`] (tantra-agent gap 0031, plan 0023).
    pub fn progressive_default() -> Self {
        Self::Progressive {
            core_tools: DEFAULT_CORE_TOOLS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
        }
    }
}

/// Token budget derived from the active [`LlmProvider::context_window`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextBudget {
    /// Model maximum context window in tokens.
    pub context_window: usize,
    /// Tokens reserved for model output generation.
    pub reserved_output_tokens: usize,
}

impl ContextBudget {
    /// Derive a [`ContextBudget`] for `context_window` tokens.
    pub fn for_window(context_window: usize) -> Self {
        let reserved = (context_window / 5).min(4096);
        Self {
            context_window,
            reserved_output_tokens: reserved,
        }
    }

    /// Maximum estimated input tokens permitted before compaction or abort.
    pub fn input_limit(&self) -> usize {
        self.context_window
            .saturating_sub(self.reserved_output_tokens)
            .max(1)
    }
}

/// Estimate tokens from byte length (~4 bytes per token, rounded up).
fn approx_tokens_for_bytes(bytes: usize) -> usize {
    if bytes == 0 { 0 } else { bytes.div_ceil(4) }
}

/// Estimate the token footprint of a [`ChatRequest`] payload.
pub fn estimate_request_tokens(
    system_prompt: &str,
    tools: &[ToolSpec],
    messages: &[ChatMessage],
) -> usize {
    let mut total = approx_tokens_for_bytes(system_prompt.len());
    for tool in tools {
        let schema_bytes = serde_json::to_string(&tool.parameters)
            .map(|s| s.len())
            .unwrap_or(0);
        total = total.saturating_add(
            12 + approx_tokens_for_bytes(tool.name.len() + tool.description.len() + schema_bytes),
        );
    }
    for msg in messages {
        total = total.saturating_add(4 + approx_tokens_for_bytes(msg.content.len()));
        for tc in &msg.tool_calls {
            total = total
                .saturating_add(8 + approx_tokens_for_bytes(tc.name.len() + tc.arguments.len()));
        }
    }
    total
}

/// Expand persisted history rows into [`ChatMessage`]s for an LLM request.
///
/// Handles both `"tool"` rows stored as `{"results": [LlmToolResult, ...]}`
/// (emitting one [`ChatMessage::tool`] per tool call id) and legacy single-message rows.
pub fn history_to_chat_messages(history: &[PersistedMessage]) -> Vec<ChatMessage> {
    let mut out = Vec::with_capacity(history.len());
    for pm in history {
        if pm.role == "tool" {
            if let Some(results) = pm.content.get("results").and_then(|v| v.as_array()) {
                for res in results {
                    let call_id = res
                        .get("call_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let output = res
                        .get("output")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    out.push(ChatMessage::tool(call_id, output));
                }
                continue;
            }
        }
        let role = match pm.role.as_str() {
            "user" => ChatRole::User,
            "assistant" => ChatRole::Assistant,
            "tool" => ChatRole::Tool,
            _ => ChatRole::System,
        };
        let text = pm
            .content
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let mut msg = ChatMessage {
            role,
            content: text,
            tool_calls: Vec::new(),
            tool_call_id: None,
            parts: Vec::new(),
        };
        if let Some(atts) = pm.content.get("attachments").and_then(|v| v.as_array()) {
            for att in atts {
                if let Ok(part) = serde_json::from_value(att.clone()) {
                    msg.parts.push(part);
                }
            }
        }
        if let Some(tc_array) = pm.content.get("tool_calls").and_then(|v| v.as_array()) {
            for tc in tc_array {
                if let Ok(parsed_tc) = serde_json::from_value::<LlmToolCall>(tc.clone()) {
                    msg.tool_calls.push(parsed_tc);
                }
            }
        }
        if let Some(cid) = pm.content.get("tool_call_id").and_then(|v| v.as_str()) {
            msg.tool_call_id = Some(cid.to_string());
        }
        out.push(msg);
    }
    out
}

/// Compact oldest tool result payloads into `$tantra/ref/...` stubs when estimated
/// request tokens exceed the model's [`ContextBudget`].
///
/// Returns `true` if one or more tool results were compacted.
pub fn compact_tool_history(
    history: &mut [PersistedMessage],
    system_prompt: &str,
    tools: &[ToolSpec],
    budget: ContextBudget,
    session_id: Option<SessionId>,
    ref_store: Option<&DataReferenceStore>,
    now: DateTime<Utc>,
) -> bool {
    let limit = budget.input_limit();
    if estimate_request_tokens(system_prompt, tools, &history_to_chat_messages(history)) <= limit {
        return false;
    }

    let mut compacted_any = false;
    let total_msgs = history.len();
    for msg_idx in 0..total_msgs {
        if estimate_request_tokens(system_prompt, tools, &history_to_chat_messages(history))
            <= limit
        {
            break;
        }
        let pm = &mut history[msg_idx];
        if pm.role != "tool" {
            continue;
        }
        let seq = pm.seq;
        let Some(results) = pm.content.get_mut("results").and_then(|v| v.as_array_mut()) else {
            continue;
        };
        for (res_idx, item) in results.iter_mut().enumerate() {
            let Some(output_str) = item
                .get("output")
                .and_then(|v| v.as_str())
                .map(str::to_string)
            else {
                continue;
            };
            if output_str.len() <= 160 || output_str.contains("\"_compacted\":true") {
                continue;
            }
            let call_id = item
                .get("call_id")
                .and_then(|v| v.as_str())
                .unwrap_or("call")
                .to_string();
            let ref_uri = ref_store.map(|rs| {
                let stored_value = serde_json::from_str::<Value>(&output_str)
                    .unwrap_or_else(|_| Value::String(output_str.clone()));
                let key = format!("compact_{seq}_{res_idx}_{call_id}");
                rs.export_in_session(
                    session_id,
                    key,
                    stored_value,
                    now,
                    ChronoDuration::seconds(DEFAULT_REF_TTL_SECS),
                )
            });
            let preview_end = utf8_prefix_end(&output_str, 96);
            let stub = serde_json::json!({
                "_compacted": true,
                "call_id": call_id,
                "original_bytes": output_str.len(),
                "ref": ref_uri,
                "preview": &output_str[..preview_end],
            });
            if let Some(obj) = item.as_object_mut() {
                obj.insert(
                    "output".to_string(),
                    Value::String(
                        serde_json::to_string(&stub).unwrap_or_else(|_| "{}".to_string()),
                    ),
                );
                compacted_any = true;
            }
        }
    }

    compacted_any
}

/// Exact-`Decimal` session cost computation from accumulated token usage and per-1k rates.
pub fn compute_session_cost(usage: Usage, rates: Option<(Decimal, Decimal)>) -> Decimal {
    let Some((in_per_1k, out_per_1k)) = rates else {
        return Decimal::ZERO;
    };
    let thousand = Decimal::from(1000u32);
    let in_cost = Decimal::from(usage.input_tokens) * in_per_1k / thousand;
    let out_cost = Decimal::from(usage.output_tokens) * out_per_1k / thousand;
    in_cost + out_cost
}

/// Return byte index `<= max_bytes` aligned on a valid UTF-8 char boundary.
pub fn utf8_prefix_end(s: &str, max_bytes: usize) -> usize {
    if s.len() <= max_bytes {
        return s.len();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    end
}

/// Truncate a JSON payload structurally so the serialized output always parses as
/// valid JSON and never exceeds `max_bytes` (replacing raw byte slicing in gap 0014).
pub fn truncate_json_structurally(value: &Value, max_bytes: usize) -> Value {
    let cap = max_bytes.max(64);
    if serde_json::to_string(value).is_ok_and(|s| s.len() <= cap) {
        return value.clone();
    }

    let candidate = shrink_value(value, cap);
    if serde_json::to_string(&candidate).is_ok_and(|s| s.len() <= cap) {
        return candidate;
    }

    // Hard bounded JSON fallback that guarantees valid JSON <= cap bytes.
    let total_bytes = serde_json::to_string(value).map(|s| s.len()).unwrap_or(0);
    let fallback = serde_json::json!({
        "_truncated": true,
        "original_bytes": total_bytes,
    });
    if serde_json::to_string(&fallback).is_ok_and(|s| s.len() <= cap) {
        fallback
    } else {
        Value::Object({
            let mut m = Map::new();
            m.insert("_truncated".to_string(), Value::Bool(true));
            m
        })
    }
}

fn shrink_value(value: &Value, cap: usize) -> Value {
    if serde_json::to_string(value).is_ok_and(|s| s.len() <= cap) {
        return value.clone();
    }
    match value {
        Value::String(s) => {
            let suffix = "...[truncated]";
            let str_budget = cap.saturating_sub(suffix.len() + 2);
            let end = utf8_prefix_end(s, str_budget);
            Value::String(format!("{}{suffix}", &s[..end]))
        }
        Value::Array(items) => {
            if items.is_empty() {
                return Value::Array(Vec::new());
            }
            let total = items.len();
            // Binary-search how many leading items fit alongside a `_truncated_items` marker.
            let mut lo = 0usize;
            let mut hi = total;
            let mut best = serde_json::json!([{ "_truncated_items": total }]);
            while lo <= hi {
                let mid = lo + (hi - lo) / 2;
                let mut candidate: Vec<Value> = items[..mid]
                    .iter()
                    .map(|v| shrink_value(v, (cap / (mid.max(1))).max(64)))
                    .collect();
                let omitted = total.saturating_sub(mid);
                if omitted > 0 {
                    candidate.push(serde_json::json!({
                        "_truncated_items": omitted,
                        "total_items": total,
                    }));
                }
                let val = Value::Array(candidate);
                if serde_json::to_string(&val).is_ok_and(|s| s.len() <= cap) {
                    best = val;
                    lo = mid + 1;
                } else if mid == 0 {
                    break;
                } else {
                    hi = mid - 1;
                }
            }
            best
        }
        Value::Object(map) => {
            let keys: Vec<String> = map.keys().cloned().collect();
            let field_budget = (cap / keys.len().max(1)).max(128);
            let mut shrunk = Map::new();
            for (k, v) in map {
                shrunk.insert(k.clone(), shrink_value(v, field_budget));
            }
            let val = Value::Object(shrunk.clone());
            if serde_json::to_string(&val).is_ok_and(|s| s.len() <= cap) {
                return val;
            }
            // Drop largest entries until object + `_truncated` marker fits within `cap`.
            let mut entries: Vec<(String, Value)> = shrunk.into_iter().collect();
            entries.sort_by_key(|(k, v)| {
                let len = serde_json::to_string(v).map(|s| s.len()).unwrap_or(0);
                (std::cmp::Reverse(len), k.clone())
            });
            let mut kept: Map<String, Value> = entries.into_iter().collect();
            let mut dropped = 0usize;
            while serde_json::to_string(&Value::Object(kept.clone()))
                .is_ok_and(|s| s.len() > cap.saturating_sub(48))
            {
                let Some(drop_key) = kept
                    .iter()
                    .max_by_key(|(k, v)| {
                        (
                            serde_json::to_string(v).map(|s| s.len()).unwrap_or(0),
                            (*k).clone(),
                        )
                    })
                    .map(|(k, _)| k.clone())
                else {
                    break;
                };
                kept.remove(&drop_key);
                dropped += 1;
            }
            if dropped > 0 {
                kept.insert("_truncated".to_string(), Value::Bool(true));
                kept.insert("_omitted_keys".to_string(), serde_json::json!(dropped));
            }
            Value::Object(kept)
        }
        other => other.clone(),
    }
}

/// Wrap tool result JSON inside fixed delimiter trust boundaries before passing it
/// back to the LLM (gap 0014 spotlighting envelope).
pub fn wrap_tool_result_envelope(payload: &Value, is_untrusted: bool) -> String {
    let trust = if is_untrusted { "external" } else { "internal" };
    let envelope = serde_json::json!({
        "tool_result": payload,
        "trust": trust,
    });
    let json_text = serde_json::to_string(&envelope)
        .unwrap_or_else(|_| format!("{{\"tool_result\":null,\"trust\":\"{trust}\"}}"));
    format!("<<<TANTRA_TOOL_RESULT>>>\n{json_text}\n<<<END_TANTRA_TOOL_RESULT>>>")
}

/// Partition registered tools under `policy` into active full schemas + an optional
/// compact catalog index block for inactive tools (gap 0024).
pub fn build_progressive_tool_view(
    tools: &ToolSet,
    policy: &ToolDisclosurePolicy,
    active_tools: &HashSet<String>,
) -> (Vec<ToolSpec>, Option<String>) {
    let all_specs = tools.specs();
    let ToolDisclosurePolicy::Progressive { core_tools } = policy else {
        return (all_specs, None);
    };

    let mut visible_canonical: HashSet<String> = HashSet::new();
    for name in DISCOVERY_TOOL_NAMES
        .iter()
        .copied()
        .chain(core_tools.iter().map(String::as_str))
        .chain(active_tools.iter().map(String::as_str))
    {
        if let Some(tool) = tools.get(name) {
            visible_canonical.insert(tool.spec().name.clone());
        } else {
            visible_canonical.insert(name.to_string());
        }
    }

    let mut active_specs = Vec::new();
    let mut inactive_lines = Vec::new();
    if tools.get(LOAD_TOOLS_NAME).is_none() {
        active_specs.push(load_tools_spec());
    }
    for spec in all_specs {
        if visible_canonical.contains(&spec.name) {
            active_specs.push(spec);
        } else {
            let one_line = spec
                .description
                .lines()
                .next()
                .unwrap_or("")
                .trim()
                .chars()
                .take(150)
                .collect::<String>();
            inactive_lines.push(format!("- {}: {}", spec.name, one_line));
        }
    }

    let index_section = if inactive_lines.is_empty() {
        None
    } else {
        Some(format!(
            "## Additional Available Tools\nCall `tantra_load_tools` with `{{\"names\": [\"<tool_name>\", ...]}}` (up to 16) before invoking an unloaded tool:\n{}",
            inactive_lines.join("\n")
        ))
    };

    (active_specs, index_section)
}

/// Extract the target tool name from a `tantra_describe_tool` call input.
pub fn extract_described_tool_name(input: &Value) -> Option<String> {
    ["name", "tool", "tool_name"]
        .iter()
        .find_map(|k| input.get(*k).and_then(|v| v.as_str()))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Whether `name` identifies the schema discovery tool.
pub fn is_describe_tool_name(name: &str) -> bool {
    matches!(name, "tantra_describe_tool" | "describe_tool")
}
