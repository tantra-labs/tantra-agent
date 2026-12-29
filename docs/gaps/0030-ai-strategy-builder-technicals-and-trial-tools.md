# Gap 0030 — AI Strategy Builder, Bulk Technicals, Temp Portfolio & Trial Scratchpad Tools

- **Status**: Open (2026-12-28)
- **Plan**: root [`0035`](../../../docs/plans/0035-ai-autonomous-strategy-builder-and-recommendation.md) (`0027` §4)
- **Target Scope**: `tantra-agent-core`, `tantra-agent-chat-tools`, `tantra-agent-mcp`, `tantra-agent-chat`

## Problem

`tantra-agent` has `watchlist_manage`, `catalog_screen`, read-only `PortfolioReader`, and single-symbol `strategy_loop_{eval,sweep}`, but lacks tools for temporary portfolio creation, declarative Strategy Builder execution/optimization, bulk technicals inspection, and comparing multiple optimization trials across context compaction.

## Required Changes

1. **Temp Portfolio Tools**: Add `PortfolioWritePort` + `create_temp_portfolio` / `delete_temp_portfolio` (`ToolRisk::LocalWrite`, strictly `ephemeral: true`, `Caller`-scoped).
2. **Strategy Builder Tools**: Add `strategy_builder_validate`, `strategy_builder_run`, and `strategy_builder_sweep` backed by `StrategyBuilderSpec` (supporting `watchlist_id` / `temp_portfolio_id`) and surfacing diagnostic attribution.
3. **Bulk Technicals Snapshot Tool**: Add `compute_technicals_snapshot` returning causal `Decimal` indicators, ATR/ADR%, regime state, and pattern hits across a watchlist/portfolio in one call.
4. **Session Trial Scratchpad**: Add session-scoped `record_trial` and `compare_trials` tools so the agent can iterate on parameters and recommend the best configuration without losing prior trials to `compact_tool_history`.
5. Register new tools in `UnifiedToolCatalog`, MCP bridge, and golden schema tests.

## Verification

- `make prod` and `tantra-agent-mcp` / `tantra-agent-chat-tools` test suites pass.
