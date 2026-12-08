//! Specialist agent specs: data, not code paths (design 0005 §4.3).

use serde::{Deserialize, Serialize};
use serde_json::Value;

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

impl OutputContract {
    /// Strictly validate a parsed JSON output against this contract.
    ///
    /// Known domain schemas (such as `tantra_research::ResearchDossier`) are
    /// deserialized into their canonical wire types; unknown schemas still fail
    /// closed on non-object or empty JSON values.
    pub fn validate_json(&self, value: &Value) -> Result<(), String> {
        match self.schema_id.as_str() {
            "tantra_research::ResearchDossier" => {
                serde_json::from_value::<tantra_research::ResearchDossier>(value.clone())
                    .map(|_| ())
                    .map_err(|e| format!("invalid {}: {e}", self.schema_id))
            }
            _ => match value {
                Value::Object(map) if !map.is_empty() => Ok(()),
                Value::Object(_) => Err(format!(
                    "output for {} cannot be an empty JSON object",
                    self.schema_id
                )),
                _ => Err(format!(
                    "output for {} must be a JSON object",
                    self.schema_id
                )),
            },
        }
    }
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
