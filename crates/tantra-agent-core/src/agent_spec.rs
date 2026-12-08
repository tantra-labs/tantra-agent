//! Specialist agent specs: data, not code paths (design 0005 §4.3).

use serde::{Deserialize, Serialize};

/// Per-run budget for a specialist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentBudget {
    /// Maximum tool/LLM rounds.
    pub max_rounds: u32,
    /// Maximum output tokens.
    pub max_output_tokens: u32,
    /// Wall-clock limit in seconds.
    pub wall_clock_secs: u64,
}

/// Typed output contract of a specialist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputContract {
    /// Schema identifier, e.g. `tantra_research::ResearchDossier`.
    pub schema_id: String,
}

/// One argument of an MCP prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecPromptArgument {
    /// Argument name.
    pub name: String,
    /// Human description.
    pub description: String,
    /// Whether the argument must be supplied.
    pub required: bool,
}

/// An MCP prompt (`prompts/list` / `prompts/get`) that runs this specialist's workflow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecPrompt {
    /// Prompt name.
    pub name: String,
    /// Prompt description.
    pub description: String,
    /// Declared arguments.
    pub arguments: Vec<SpecPromptArgument>,
    /// User-message template with `{{arg}}` placeholders.
    pub template: String,
}

/// A specialist is data, not a code path: prompt + tool allowlist + budget + typed output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSpec {
    /// Stable specialist id.
    pub id: String,
    /// Short description.
    pub description: String,
    /// System prompt.
    pub system_prompt: String,
    /// Tool allowlist.
    pub tools: Vec<String>,
    /// Optional model override.
    pub model: Option<String>,
    /// Run budget.
    pub budget: AgentBudget,
    /// Output contract.
    pub output: OutputContract,
    /// Optional MCP prompt entry point.
    pub prompt: Option<SpecPrompt>,
}

impl AgentSpec {
    /// Whether `tool` is allowed (exact, or equal after adding/stripping the `tantra_` prefix).
    pub fn allows(&self, tool: &str) -> bool {
        let stripped = tool.strip_prefix("tantra_").unwrap_or(tool);
        let prefixed = format!("tantra_{stripped}");
        self.tools
            .iter()
            .any(|t| t == tool || t == stripped || *t == prefixed)
    }
}
