//! Specialist delegation (`DelegateTool`) and coordination mode support
//! (gap 0025, design 0005 §4.3 P3).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use tantra_agent_core::{AgentSpec, SessionStore, ToolError, ToolOutput, ToolSpec};
use tantra_agent_llm::LlmProvider;

use crate::cancel::CancellationToken;
use crate::event::{SessionEvent, TurnId};
use crate::permission::{ConfirmOverride, PermissionPolicy, ToolRisk, ToolTraits};
use crate::testing::InMemorySessionStore;
use crate::tool::{ChatTool, PlanContext, ToolContext, ToolPlan, ToolSet};
use crate::turn::{TurnConfig, run_turn};

/// Specialist coordination mode configured per model or session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoordinationMode {
    /// Run each specialist as a separate nested, budgeted turn via [`DelegateTool`].
    #[default]
    Delegate,
    /// Merge specialist prompts and tool allowlists inline into the coordinator session.
    Inline,
}

/// Optional custom validator callback for specialist [`OutputContract`] payloads.
pub type OutputValidator = Arc<dyn Fn(&Value) -> Result<(), String> + Send + Sync>;

/// Tool that executes an [`AgentSpec`] specialist inside an isolated, budgeted
/// nested [`run_turn`] without permission escalation (gap 0025).
pub struct DelegateTool {
    spec: ToolSpec,
    agent_spec: AgentSpec,
    parent_tools: ToolSet,
    provider: Arc<dyn LlmProvider>,
    session_store: Arc<dyn SessionStore>,
    host_config: TurnConfig,
    validator: Option<OutputValidator>,
}

impl DelegateTool {
    /// Construct a [`DelegateTool`] named `delegate_<spec.id>` backed by the host
    /// tool set, LLM provider, and non-escalating turn config.
    pub fn new(
        agent_spec: AgentSpec,
        parent_tools: ToolSet,
        provider: Arc<dyn LlmProvider>,
        host_config: TurnConfig,
    ) -> Self {
        let tool_name = format!("delegate_{}", agent_spec.id);
        let spec = ToolSpec::new(
            tool_name,
            format!(
                "Delegate a bounded sub-task to specialist `{}`: {}",
                agent_spec.id, agent_spec.description
            ),
            json!({
                "type": "object",
                "properties": {
                    "task": {
                        "type": "string",
                        "description": "Concrete research or analysis task for the specialist"
                    },
                    "context": {
                        "type": "object",
                        "description": "Optional structured JSON context forwarded to the specialist"
                    }
                },
                "required": ["task"]
            }),
        );
        Self {
            spec,
            agent_spec,
            parent_tools,
            provider,
            session_store: Arc::new(InMemorySessionStore::new()),
            host_config,
            validator: None,
        }
    }

    /// Override the session store used for the child turn (defaults to an isolated
    /// in-memory store).
    pub fn with_session_store(mut self, store: Arc<dyn SessionStore>) -> Self {
        self.session_store = store;
        self
    }

    /// Attach an extra output validator invoked in addition to [`OutputContract::validate_json`].
    pub fn with_output_validator(mut self, validator: OutputValidator) -> Self {
        self.validator = Some(validator);
        self
    }

    /// Allowed child [`ToolSet`]: intersection of `parent_tools` and `agent_spec.allows`.
    pub fn child_tools(&self) -> ToolSet {
        self.parent_tools
            .filtered(|name| self.agent_spec.allows(name))
    }

    /// Child [`PermissionPolicy`]: preserves host policy without escalation
    /// (`NonInteractive` allowlist is intersected with `agent_spec.allows`).
    pub fn child_permission_policy(&self) -> PermissionPolicy {
        match &self.host_config.permission_policy {
            PermissionPolicy::Interactive => PermissionPolicy::Interactive,
            PermissionPolicy::NonInteractive { allow } => PermissionPolicy::NonInteractive {
                allow: allow
                    .iter()
                    .filter(|name| self.agent_spec.allows(name))
                    .cloned()
                    .collect(),
            },
        }
    }
}

#[async_trait]
impl ChatTool for DelegateTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn traits(&self) -> ToolTraits {
        let mut max_risk = ToolRisk::ReadOnly;
        let mut untrusted = false;
        for (name, tool) in self.parent_tools.iter() {
            if self.agent_spec.allows(name) {
                let t = tool.traits();
                if t.risk > max_risk {
                    max_risk = t.risk;
                }
                untrusted |= t.untrusted_output;
            }
        }
        // Individual child tool executions still pass through the host's
        // non-escalating PermissionPolicy inside the nested turn.
        let mut traits = ToolTraits::new(max_risk).confirm(ConfirmOverride::Never);
        if untrusted {
            traits = traits.untrusted_output();
        }
        traits
    }

    fn plan(&self, input: &Value, _ctx: &PlanContext<'_>) -> Result<ToolPlan, ToolError> {
        let task = input
            .get("task")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ToolError::InvalidArguments {
                tool: self.spec().name.clone(),
                message: "`task` must be a non-empty string".to_string(),
            })?;
        Ok(ToolPlan::new(format!(
            "Delegate to `{}`: {}",
            self.agent_spec.id,
            task.chars().take(80).collect::<String>()
        )))
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput, ToolError> {
        let task = input
            .get("task")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ToolError::InvalidArguments {
                tool: self.spec().name.clone(),
                message: "`task` must be a non-empty string".to_string(),
            })?
            .to_string();

        let prompt_body = if let Some(extra) = input.get("context") {
            format!(
                "{task}\n\nStructured context:\n{}",
                serde_json::to_string_pretty(extra).unwrap_or_default()
            )
        } else {
            task
        };

        let child_tools = self.child_tools();
        let child_config = TurnConfig {
            max_rounds: self.agent_spec.budget.max_rounds.max(1),
            stream_retries: self.host_config.stream_retries,
            default_tool_timeout: self.host_config.default_tool_timeout,
            permission_policy: self.child_permission_policy(),
            ref_reader: self.host_config.ref_reader.clone(),
            ref_store: self.host_config.ref_store.clone(),
            max_total_tokens: Some(self.agent_spec.budget.max_output_tokens.max(1)),
            max_session_cost: self.host_config.max_session_cost,
            cost_per_1k_tokens: self.host_config.cost_per_1k_tokens,
            disclosure: self.host_config.disclosure.clone(),
            coordination_mode: CoordinationMode::Delegate,
        };

        // Bridge child PermissionRequested events upward to the parent session
        // channel so Interactive mode prompts without escalating privileges.
        let (child_ev_tx, mut child_ev_rx) = mpsc::channel::<SessionEvent>(256);
        let parent_ev_tx = ctx.event_tx.clone();
        let forwarder = tokio::spawn(async move {
            while let Some(ev) = child_ev_rx.recv().await {
                if let SessionEvent::PermissionRequested(prompt) = ev {
                    let _ = parent_ev_tx
                        .send(SessionEvent::PermissionRequested(prompt))
                        .await;
                }
            }
        });

        let child_cancel = CancellationToken::new();
        let wall_limit = Duration::from_secs(self.agent_spec.budget.wall_clock_secs.max(1));

        let nested_fut = run_turn(
            None,
            TurnId(ctx.turn_id.0.saturating_mul(1000).saturating_add(1)),
            &self.agent_spec.system_prompt,
            Vec::new(),
            &prompt_body,
            Vec::new(),
            &child_tools,
            Arc::clone(&self.provider),
            Arc::clone(&self.session_store),
            child_ev_tx,
            &child_config,
            child_cancel.clone(),
            Default::default(),
        );

        let result = match tokio::time::timeout(wall_limit, nested_fut).await {
            Ok(inner) => inner,
            Err(_) => {
                child_cancel.cancel();
                forwarder.abort();
                return Err(ToolError::Timeout(self.spec.name.clone()));
            }
        };
        let _ = forwarder.await;

        let (outcome, history, _grants) =
            result.map_err(|e| ToolError::Execution(self.spec.name.clone(), e.to_string()))?;

        let raw_output = history
            .iter()
            .rev()
            .find(|m| m.role == "assistant")
            .and_then(|m| m.content.get("text"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ToolError::Execution(
                    self.spec.name.clone(),
                    format!(
                        "specialist `{}` produced no assistant text",
                        self.agent_spec.id
                    ),
                )
            })?;

        let parsed: Value = serde_json::from_str(raw_output).map_err(|e| {
            ToolError::Execution(
                self.spec.name.clone(),
                format!(
                    "specialist `{}` output did not satisfy JSON contract `{}`: {e}",
                    self.agent_spec.id, self.agent_spec.output.schema_id
                ),
            )
        })?;

        self.agent_spec
            .output
            .validate_json(&parsed)
            .map_err(|e| ToolError::Execution(self.spec.name.clone(), e))?;
        if let Some(validator) = &self.validator {
            validator(&parsed).map_err(|e| ToolError::Execution(self.spec.name.clone(), e))?;
        }

        Ok(ToolOutput::ok(
            &self.spec.name,
            json!({
                "specialist": self.agent_spec.id,
                "schema_id": self.agent_spec.output.schema_id,
                "outcome": outcome,
                "output": parsed,
            }),
        ))
    }
}

/// Apply [`CoordinationMode::Inline`] by merging specialist system prompts and
/// restricting the tool snapshot to the union of declared specialist allowlists.
pub fn apply_inline_coordination(
    base_system_prompt: &str,
    specialists: &[&AgentSpec],
    tools: &ToolSet,
) -> (String, ToolSet) {
    if specialists.is_empty() {
        return (base_system_prompt.to_string(), tools.clone());
    }
    let mut prompt = String::from(base_system_prompt);
    for spec in specialists {
        prompt.push_str("\n\n## Specialist: ");
        prompt.push_str(&spec.id);
        prompt.push_str(" (output schema: ");
        prompt.push_str(&spec.output.schema_id);
        prompt.push_str(")\n");
        prompt.push_str(&spec.system_prompt);
    }
    let filtered = tools.filtered(|name| specialists.iter().any(|s| s.allows(name)));
    (prompt, filtered)
}
