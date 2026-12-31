//! ChatAgent engine and builder.

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use rust_decimal::Decimal;
use tokio::sync::mpsc;

use tantra_agent_core::prompt::{
    DEFAULT_CHAT_BASE_PROMPT, format_day_date_prefix, render_memory_profile_section,
};
use tantra_agent_core::{
    DataReferenceStore, MemoryStore, Placement, ProfileBudget, PromptSection, RefReader,
    SessionScope, SessionStore, StoreError, default_assemble,
};
use tantra_agent_llm::LlmProvider;

use crate::context::ToolDisclosurePolicy;
use crate::delegate::CoordinationMode;
use crate::error::ChatError;
use crate::event::SessionEvent;
use crate::permission::PermissionPolicy;
use crate::session::{SessionActor, SessionEvents, SessionHandle, SessionSelector};
use crate::tool::ToolRegistry;
use crate::turn::TurnConfig;

/// Engine configuration for ChatAgent sessions.
#[derive(Debug, Clone)]
pub struct ChatConfig {
    /// Maximum autonomous rounds allowed per turn.
    pub max_rounds: u32,
    /// Mid-stream retries for transient failures.
    pub stream_retries: u32,
    /// Default execution timeout for tools.
    pub default_tool_timeout: Duration,
    /// Permission confirmation policy.
    pub permission_policy: PermissionPolicy,
    /// Base system prompt instructions.
    pub base_prompt: String,
    /// Optional cumulative token budget per turn.
    pub max_total_tokens: Option<u32>,
    /// Optional cumulative Decimal cost cap per turn.
    pub max_session_cost: Option<Decimal>,
    /// Optional `(input_per_1k, output_per_1k)` token rates for cost accounting.
    pub cost_per_1k_tokens: Option<(Decimal, Decimal)>,
    /// Progressive tool disclosure policy.
    pub disclosure: ToolDisclosurePolicy,
    /// Multi-agent coordination mode.
    pub coordination_mode: CoordinationMode,
}

impl Default for ChatConfig {
    fn default() -> Self {
        Self {
            max_rounds: 24,
            stream_retries: 2,
            default_tool_timeout: Duration::from_secs(30),
            permission_policy: PermissionPolicy::Interactive,
            base_prompt: DEFAULT_CHAT_BASE_PROMPT.to_string(),
            max_total_tokens: None,
            max_session_cost: None,
            cost_per_1k_tokens: None,
            disclosure: ToolDisclosurePolicy::progressive_default(),
            coordination_mode: CoordinationMode::default(),
        }
    }
}

/// Core conversational assistant engine (§5.3).
#[derive(Clone)]
pub struct ChatAgent {
    provider: Arc<dyn LlmProvider>,
    registry: ToolRegistry,
    session_store: Arc<dyn SessionStore>,
    memory_store: Option<Arc<dyn MemoryStore>>,
    ref_reader: Option<Arc<dyn RefReader>>,
    ref_store: Option<Arc<DataReferenceStore>>,
    config: ChatConfig,
}

impl ChatAgent {
    /// Construct a new ChatAgent builder.
    pub fn builder(
        provider: Arc<dyn LlmProvider>,
        registry: ToolRegistry,
        session_store: Arc<dyn SessionStore>,
    ) -> ChatAgentBuilder {
        ChatAgentBuilder::new(provider, registry, session_store)
    }

    /// Open or resume a conversation session.
    pub async fn open(
        &self,
        selector: SessionSelector,
    ) -> Result<(SessionHandle, SessionEvents), ChatError> {
        let (session_id, scope, resumed, history) = match selector {
            SessionSelector::New(scope) => (None, scope, false, Vec::new()),
            SessionSelector::Continue(scope) => {
                if let Ok(Some(recent)) = self.session_store.most_recent(&scope).await {
                    let msgs = self
                        .session_store
                        .messages(recent.id)
                        .await
                        .unwrap_or_default()
                        .into_iter()
                        .map(|(_, pm)| pm)
                        .collect();
                    (Some(recent.id), scope, true, msgs)
                } else {
                    (None, scope, false, Vec::new())
                }
            }
            SessionSelector::Resume(id) => {
                let info = self
                    .session_store
                    .get(id)
                    .await
                    .map_err(ChatError::from)?
                    .ok_or_else(|| {
                        ChatError::Store(StoreError::not_found(format!("session {id} not found")))
                    })?;
                let msgs = self
                    .session_store
                    .messages(id)
                    .await
                    .map_err(ChatError::from)?
                    .into_iter()
                    .map(|(_, pm)| pm)
                    .collect();

                let scope = SessionScope::new(info.profile, info.mode);
                (Some(id), scope, true, msgs)
            }
        };

        // Assemble stable cached prefix (§7.3, §7.4)
        let mut prefix_sections = Vec::new();
        prefix_sections.push(PromptSection::new(
            "00_date",
            Placement::CachedPrefix,
            format_day_date_prefix(Utc::now()),
        ));

        if let Some(mem_store) = &self.memory_store {
            if let Ok(profile) = mem_store.profile(ProfileBudget::default()).await {
                prefix_sections.push(render_memory_profile_section(
                    &profile.entries,
                    profile.total_count,
                ));
            }
        }

        let assembly = default_assemble(&self.config.base_prompt, &prefix_sections);
        let system_prompt = assembly.cached_prefix;

        let (cmd_tx, cmd_rx) = mpsc::channel(128);
        let (event_tx, event_rx) = mpsc::channel(1024);

        let turn_config = TurnConfig {
            max_rounds: self.config.max_rounds,
            stream_retries: self.config.stream_retries,
            default_tool_timeout: self.config.default_tool_timeout,
            permission_policy: self.config.permission_policy.clone(),
            ref_reader: self
                .ref_reader
                .clone()
                .or_else(|| self.ref_store.clone().map(|s| s as Arc<dyn RefReader>)),
            ref_store: self.ref_store.clone(),
            max_total_tokens: self.config.max_total_tokens,
            max_session_cost: self.config.max_session_cost,
            cost_per_1k_tokens: self.config.cost_per_1k_tokens,
            disclosure: self.config.disclosure.clone(),
            coordination_mode: self.config.coordination_mode,
        };

        let tool_snapshot = self.registry.snapshot();

        let actor = SessionActor::new(
            session_id,
            scope.clone(),
            system_prompt,
            history.clone(),
            tool_snapshot,
            self.provider.clone(),
            self.session_store.clone(),
            turn_config,
            cmd_rx,
            event_tx.clone(),
        );

        tokio::spawn(actor.run());

        // Emit initial SessionOpened event
        let _ = event_tx
            .send(SessionEvent::SessionOpened {
                session: session_id,
                resumed,
                history: history.len(),
                profile: scope,
                model: Some(self.provider.model_name().to_string()),
            })
            .await;

        let handle = SessionHandle::new(session_id, cmd_tx);
        let events = SessionEvents::new(event_rx);

        Ok((handle, events))
    }
}

/// Fluent builder for [`ChatAgent`].
pub struct ChatAgentBuilder {
    provider: Arc<dyn LlmProvider>,
    registry: ToolRegistry,
    session_store: Arc<dyn SessionStore>,
    memory_store: Option<Arc<dyn MemoryStore>>,
    ref_reader: Option<Arc<dyn RefReader>>,
    ref_store: Option<Arc<DataReferenceStore>>,
    config: ChatConfig,
}

impl ChatAgentBuilder {
    /// Create a new builder with required dependencies.
    pub fn new(
        provider: Arc<dyn LlmProvider>,
        registry: ToolRegistry,
        session_store: Arc<dyn SessionStore>,
    ) -> Self {
        Self {
            provider,
            registry,
            session_store,
            memory_store: None,
            ref_reader: None,
            ref_store: None,
            config: ChatConfig::default(),
        }
    }

    /// Attach an optional persistent memory store.
    pub fn memory_store(mut self, memory_store: Arc<dyn MemoryStore>) -> Self {
        self.memory_store = Some(memory_store);
        self
    }

    /// Attach an optional reference reader for resolving `DisplayBlock::Chart`
    /// `$tantra/ref/...` URIs into bounded inline series for chat clients.
    pub fn ref_reader(mut self, ref_reader: Arc<dyn RefReader>) -> Self {
        self.ref_reader = Some(ref_reader);
        self
    }

    /// Attach a full [`DataReferenceStore`] (enables both chart resolution and
    /// ref-backed context compaction of aged tool results).
    pub fn ref_store(mut self, ref_store: Arc<DataReferenceStore>) -> Self {
        self.ref_reader.get_or_insert_with(|| ref_store.clone());
        self.ref_store = Some(ref_store);
        self
    }

    /// Supply custom engine configuration.
    pub fn config(mut self, config: ChatConfig) -> Self {
        self.config = config;
        self
    }

    /// Build the configured ChatAgent.
    pub fn build(self) -> Result<ChatAgent, ChatError> {
        Ok(ChatAgent {
            provider: self.provider,
            registry: self.registry,
            session_store: self.session_store,
            memory_store: self.memory_store,
            ref_reader: self.ref_reader,
            ref_store: self.ref_store,
            config: self.config,
        })
    }
}
