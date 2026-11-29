# 0022 — Split-brain MCP vs Chat tool catalogs, R1/R4 dependency leak in `tantra-agent-mcp`, and `calc.rs` sizing/fee duplication

**Status**: open: agent side complete (2026-11-29: `a2a7e7a` calc.rs → tantra-core sizing + `FeeSchedulePort`; `0c42bd2` quant ports, R1/R4 exceptions retired; `bf16af0` `UnifiedToolCatalog` + chat↔MCP bridge). It closes when the `tantra-runtime` composition root wires the real `AllocationEnginePort` / `OptionPricingPort` / `FeeSchedulePort` adapters and the bridge (runtime plan 0014 B3, gap 0041). Until then those tools answer "not configured". Follow-up: [0024](0024-progressive-tool-schema-disclosure-in-chat-turns.md).
**Area**: `tantra-agent-core`, `tantra-agent-mcp`, `tantra-agent-chat-tools` (high)
**Plan**: [`0022`](../plans/0022-unified-mcp-acp-autonomous-research-and-dossier-workflow.md) (root [`0024`](../../../docs/plans/0024-autonomous-portfolio-aware-verifiable-research-platform.md), root gap [`0031`](../../../docs/gaps/0031-mcp-chat-tool-split-and-external-agent-ui-blindness.md))

## What's fragmented, duplicated, or violating rules

1. **Asymmetric tool catalogs**:
   - `tantra-agent-mcp/src/server.rs` registers 28 quant/job/library tools (`tantra_portfolio_optimize`, `tantra_walk_forward`, `tantra_price_derivatives`, `run_backtest`, `present_view`) **but zero portfolio, screener, quote, option-chain, F&O contract, fundamental, mutual-fund, or `trade_plan` tools**. External Claude/Gemini MCP sessions cannot read user holdings or scan NSE markets.
   - `tantra-agent-chat-tools/src/lib.rs` registers 36 read/loop/proposal tools **but lacks** two-tier gateway discovery (`tantra_search_tools`, `tantra_describe_tool`) and all 15+ MCP quant/validation engines.
2. **Agent Tier Rule R1/R4 violation in `tantra-agent-mcp/Cargo.toml`**: Lines 21–22 depend directly on `tantra-ledger-allocation` and `tantra-market-pricing` (unchecked by `tantra-agent-chat/tests/dependency_rules.rs`, which did not scan `tantra-agent-mcp`).
3. **Duplicate & buggy math in `tantra-agent-chat-tools/src/calc.rs`**: Re-implements position sizing (`risk_percent <= 0.1` decimal-vs-percentage ambiguity and uncapped `position_value > capital`) and Indian statutory STT/GST charges instead of calling `tantra-core::sizing` and L0 `FeeSchedulePort`.

## Why

MCP quant tools (`plan 0001`/`0007`) and chat tools (`plan 0006`) were developed independently before ACP (`plan 0019`) unified the host architecture.

## How to close it

1. Define a single transport-agnostic `UnifiedTool` & `UnifiedToolCatalog` in `tantra-agent-core` with category/keyword search (`tantra_search_tools`, `tantra_describe_tool`, `tantra_read_result`) shared identically by `McpServer` and `AgentHost` (`tantra-agent-acp` / `tantra-agent-chat`).
2. Replace direct `tantra-ledger-allocation` and `tantra-market-pricing` dependencies in `tantra-agent-mcp` with pure ports implemented in `tantra-runtime`, and extend `dependency_rules.rs` to scan **every** crate in `tantra-agent/crates/*`.
3. Replace `calc.rs` sizing and fee math with `tantra_core::sizing::calculate_position_size` and `FeeSchedulePort`.
