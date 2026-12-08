# 0014 — Real Trade Suggestion, `trade_plan`, & `chart_patterns` MCP Tools

**Status**: Partial — Agent Ports & Tools Implemented (`2773d26`, `477b333` on 2026-12-08); Runtime Wiring Open

## 0. Executive Summary & Remaining Scope

All `tantra-agent` ports, chat updates, and MCP tools are implemented and verified:

- **Ports (`tantra-agent-core::trade_plan_ports`, `2773d26`)**: `TradePlanPort`, `PatternPort`, strict `TradePlanOverrides` (`#[serde(deny_unknown_fields)]`), and `UnavailableTradePlanPort` / `UnavailablePatternPort`.
- **Chat tool (`tantra-agent-chat-tools::strategy`, `477b333`)**: `TradeSuggestionTool` (`strategy_suggest`) wired to `TradePlanPort` with decimal string `capital`/`risk_pct`, `use_pattern`, strict overrides, `untrusted_output()`, and fixed `"strategy_suggest"` output/error tool naming.
- **MCP tools (`tantra-agent-mcp`, `477b333`)**: `trade_plan`, `trade_plan_presets`, and `chart_patterns` (`ToolRisk::ReadOnly`, bounded payloads) verified with negative override tests and golden fixtures in `hardening_and_screener_tests`.

## Remaining Work (Upstream / Wave 3 Runtime)

- Implement concrete `TradePlanPort` and `PatternPort` in [`tantra-runtime` plan 0006](../../../tantra-runtime/docs/plans/0006-trade-manager-backtest-and-synthetic-brackets.md) P5 and attach via `McpServer::with_trade_plan_port` / `with_pattern_port` and `TradeSuggestionTool::with_plan_port`.
- Remove legacy `StrategyRunner` fallback in `TradeSuggestionTool` once runtime wiring replaces all legacy `create_strategy_tools` callers.
