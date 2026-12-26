#![allow(clippy::collapsible_if)]

//! # tantra-agent-mcp Model Context Protocol Quantitative Server
//!
//! Implements JSON-RPC 2.0 over Stdio and SSE transports conforming to the Model Context Protocol
//! specification (Task 3.1). Exposes quantitative tools for indicator catalog, strategy validation,
//! backtest execution, metric evaluation, strategy optimization, and decision explanation (Task 3.2).
//! Generates configuration manifests for Claude Desktop, Cursor, and Gemini CLI (Task 3.3).

pub mod chat_bridge;
pub mod client;
pub mod error;
pub mod frontier;
pub mod library_http;
pub mod runtime_ops;
pub mod runtime_proxy;
pub mod server;
pub mod tools;
#[cfg(feature = "server")]
pub mod transport;

pub use chat_bridge::{QuantChatTool, chat_tool_category, register_quant_chat_tools};
pub use client::{McpClient, McpClientError};
pub use error::McpError;
pub use frontier::{
    AgentManifestPaths, ClaudeDesktopConfig, CursorMcpConfig, GeminiMcpConfig, ManifestGenerator,
    RenderedManifests,
};
pub use library_http::{RUNTIME_ROUTES, RuntimeLibraryClient, with_caller_token};
pub use runtime_proxy::{ProxyError, RuntimeMcpProxy, run_stdio_proxy};
pub use server::{McpServer, RpcError, RpcMessage};
pub use tools::{
    AllocationToolService, AnalyticsToolService, AssetWeightResult, DerivativesPricingResult,
    DerivativesToolService, ForecastService, GarchConfig, GarchResult, IndicatorCatalogService,
    MetricsCalculatorService, MpoOptimizationResult, MpoStepResult, MpoWeightResult,
    PortfolioOptimizationResult, RegimeToolService, SpecValidatorService, VolatilityToolService,
    explain_audit_entry, list_tool_definitions,
};
#[cfg(feature = "server")]
pub use transport::{
    AppState, BearerTokenAuth, MAX_HTTP_BODY_BYTES, McpAuth, McpAuthError, McpCaller,
    SSE_CHANNEL_CAPACITY, SseSessionManager, bind_sse_server, create_router,
    create_router_with_auth, create_router_with_state, run_stdio_server, run_stdio_transport,
};
