#![allow(clippy::result_large_err, clippy::collapsible_if)]

//! # tantra-agent-core
//!
//! Core domain traits, closed decision parser, grounding checks, and verified indicator catalog.
//!
//! # Core Capabilities
//! - Closed decision grammar parser with `serde(deny_unknown_fields)` enforcement.
//! - Pre-trade price grounding checks against instrument [`tantra_core::PriceBand`] and price collars.
//! - Mandatory SEBI `algo_id` validation (`^[A-Z0-9_]{4,32}$`).
//! - Integration with [`tantra_risk::RiskEngine`].
//! - Verified mathematical [`IndicatorCatalog`] preventing hallucinations.
//! - Deterministic prompt hashing, structured section assembly, and template rendering.
//! - Persistence ports (`SessionStore`, `MemoryStore`) decoupled from concrete runtimes.
//! - Autonomous scheduled job engine (`jobs`) with cron evaluation, multi-dimensional
//!   budget enforcement, and an explicit human approval gate.
//! - Local financial memory engine (`memory`) layered over the `MemoryStore` port,
//!   including per-profile recall budgeters (`UserMemory`).

pub mod agent_spec;
pub mod decision;
pub mod dossier_sink;
pub mod error;
pub mod evidence;
pub mod indicators;
pub mod jobs;
pub mod jq;
pub mod library;
pub mod memory;
pub mod ports;
pub mod prompt;
pub mod quant_ports;
pub mod ref_store;
pub mod result;
pub mod run_jobs;
pub mod screener_ports;
pub mod strategy_loop;
pub mod tool;
pub mod tool_catalog;
pub mod trade_plan_ports;
pub mod view;

pub use agent_spec::{AgentBudget, AgentSpec, OutputContract, SpecPrompt, SpecPromptArgument};
pub use decision::{
    DecisionParser, SEBI_ALGO_ID_REGEX, extract_json_payload, is_valid_sebi_algo_id,
};
pub use dossier_sink::{
    DossierSinkError, DossierSinkPort, PublishedDossier, ResearchProgressEvent,
    ResearchProgressSink, ResearchStepStatus,
};
pub use error::{CatalogError, DecisionError};
pub use evidence::{
    EvidenceStore, MAX_EVIDENCE_ENTRIES, MAX_EVIDENCE_ENTRY_BYTES, MAX_EVIDENCE_TOTAL_BYTES,
    MAX_PREV_REF_DEPTH, PREV_REF_GUIDE, PREV_REF_PREFIX, PrevRefError,
};
pub use indicators::{
    IndicatorCatalog, IndicatorCategory, IndicatorInvocation, IndicatorSpec, ParameterSpec,
    StrategySpec, validate_spec_indicators,
};
pub use jq::{JqError, apply_jq_filter};
pub use memory::{MemoryCategory, MemoryEngine, MemoryFact, UserMemory};
pub use ports::{
    MemoryEntry, MemoryId, MemoryKind, MemoryOrigin, MemoryProfile, MemoryQuery, MemoryStore,
    MessageSeq, NewMemory, NewSession, PersistedMessage, ProfileBudget, RuntimeMode, SaveOutcome,
    ScoredMemory, SessionFilter, SessionId, SessionInfo, SessionScope, SessionStore, StoreError,
    StoreErrorKind,
};
pub use prompt::{
    DefaultPromptBuilder, PROMPT_TEMPLATE_VERSION, Placement, PromptAssembly, PromptBuilder,
    PromptHash, PromptSection, PromptTemplate, TOOL_RESULT_TRUST_CONTRACT, compute_prompt_hash,
    compute_versioned_prompt_hash, default_assemble, hash_prompt_hex, sha256_hex,
};
pub use quant_ports::{
    AllocationEnginePort, AllocationObjectiveSpec, AllocationProblem, MultiPeriodConfig,
    MultiPeriodPlan, MultiPeriodStep, OptionGreeks, OptionPricingParams, OptionPricingPort,
    QuantPortError, WeightBound,
};
pub use ref_store::{
    DEFAULT_REF_TTL_SECS, DataReferenceStore, MAX_CHART_SERIES_POINTS, MAX_REF_STORE_ENTRIES,
    RefEntry, RefReader, extract_chart_series,
};
pub use result::{
    CodeDiffHunk, DisplayBlock, ExecutionMeta, MetricItem, ResultStatus, TantraResultEnvelope,
    ViewKind,
};
pub use run_jobs::{BacktestJobRequest, RunJobPort, SweepJobRequest};
pub use screener_ports::{
    AlertDigestPrefs, AlertEvent, AlertPresetInfo, AlertRule, AlertRuleCondition, AlertRulePort,
    AlertRuleSpec, AlertRuleUpdate, InstrumentClassification, QvmScore, ResearchPortError,
    ScreenCatalogEntry, ScreenerPort, UnavailableScreenerPort, UniversePort, UniverseResolveResult,
    Watchlist, WatchlistPort,
};
pub use strategy_loop::{
    SceneAnnotateRequest, StrategyHedgeRequest, StrategyLoopBounds, StrategyLoopEvalRequest,
    StrategyLoopPort, StrategyLoopPortError, StrategyLoopPortErrorKind, StrategyLoopSweepRequest,
    scene_annotation,
};
pub use tool::{ToolCall, ToolError, ToolOutput, ToolSpec};
pub use tool_catalog::{CatalogEntry, ToolOrigin, UnifiedToolCatalog};
pub use trade_plan_ports::{
    PatternPort, PatternScanRequest, TradePlanOverrides, TradePlanPort, TradePlanPresetInfo,
    TradePlanRequest, UnavailableTradePlanPort,
};
pub use view::{PresentViewRequest, ViewError, present_view};
