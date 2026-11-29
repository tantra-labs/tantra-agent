# Plan 0022: Unified MCP & ACP Tool Catalog, Autonomous Research Specialists & Verifiable Dossier Publishing

**Status**: Agent side implemented (2026-11-29). Phase A: `a2a7e7a`, `0c42bd2`, `bf16af0`. Phase B: `88fa281`, `f0057a6`, `49f8de7`. Runtime wiring pending (runtime plan 0014 B3, gap 0041).
**Date**: 2026-11-28
**Target Scope**: `tantra-agent-core`, `tantra-agent-mcp`, `tantra-agent-chat`, `tantra-agent-chat-tools`, `tantra-agent-acp`, `tantra-agent-prompt`
**Master Plan**: [`docs/plans/0024-autonomous-portfolio-aware-verifiable-research-platform.md`](../../../docs/plans/0024-autonomous-portfolio-aware-verifiable-research-platform.md) · Extends [`docs/design/0005-agent-orchestration-over-acp.md`](../../../docs/design/0005-agent-orchestration-over-acp.md) & [`0019-unified-acp-agent-protocol.md`](0019-unified-acp-agent-protocol.md)

## 0. Executive Summary & Objective

Eliminate the split-brain tool catalog between external MCP (`tantra-agent-mcp`) and in-process ACP/Chat (`tantra-agent-chat-tools`), repair Agent Tier Rule R1/R4 dependency leaks in `tantra-agent-mcp/Cargo.toml`, retire buggy sizing/fee duplicates in `calc.rs`, and introduce a structured **7-Stage Verifiable Research Workflow** (`AgentSpec` specialist roster + `publish_research_dossier` tool) so both in-process LLMs and external Claude/Gemini MCP sessions produce identical, portfolio-aware, cryptographically verifiable `ResearchDossier`s.

## 1. Context & Gaps Covered

- [`docs/gaps/0022-unify-mcp-and-chat-tool-catalogs-and-remove-r4-deps.md`](../gaps/0022-unify-mcp-and-chat-tool-catalogs-and-remove-r4-deps.md) — Merge the 28 MCP tools and 36 chat tools behind one `UnifiedToolCatalog` in `tantra-agent-core` with two-tier discovery (`tantra_search_tools`, `tantra_describe_tool`), remove direct `tantra-ledger-allocation` / `tantra-market-pricing` deps from `tantra-agent-mcp`, and delegate `calc.rs` sizing/fees to L0 `tantra-core::sizing` + `FeeSchedulePort`.
- [`docs/gaps/0023-wealth-options-and-sip-specialist-specs-and-publish-dossier-tool.md`](../gaps/0023-wealth-options-and-sip-specialist-specs-and-publish-dossier-tool.md) — Add 4 specialist `AgentSpec`s (`portfolio_auditor`, `capital_allocator`, `options_suitability_analyst`, `sip_swing_planner`), MCP prompt/skill templates for external Claude/Gemini, and `publish_research_dossier` (`DossierSinkPort`) enforcing server-side `VerificationReceipt` validation.

## 2. Component Specifications & Phases

### Phase A — Tier-Rule Cleanup, `calc.rs` De-Duplication & Unified `ToolCatalog` (`gap 0022`)
1. Remove `tantra-ledger-allocation` and `tantra-market-pricing` from `crates/tantra-agent-mcp/Cargo.toml`; replace direct solver/pricing calls with pure port traits (`AllocationEnginePort`, `DerivativesPricingPort`, `FeeSchedulePort`, `OptionsSuitabilityPort`) in `tantra-agent-core`, wired in `tantra-runtime` and guarded in `tests/dependency_rules.rs`.
2. Delete handwritten sizing (`<= 0.1` bug + uncapped `position_value`) and hardcoded STT/GST formulas in `crates/tantra-agent-chat-tools/src/calc.rs`, delegating to `tantra_core::sizing::calculate_position_size` + `FeeSchedulePort`.
3. Mount one `UnifiedToolCatalog` (~66 tools) onto **both** `McpServer` (`tantra-agent-mcp`) and `AgentHost` (`tantra-agent-acp` / `tantra-agent-chat`), exposing two-tier discovery (`tantra_search_tools`, `tantra_describe_tool`, `tantra_read_result`) to in-process models so context windows only load full JSON schemas for relevant tools.

### Phase B — Specialist `AgentSpec`s, MCP Prompts & `publish_research_dossier` (`gap 0023`)
1. Add `DossierSinkPort` (`publish_dossier`, `get_dossier`) in `tantra-agent-core` and `publish_research_dossier` (`ToolRiskHint::LocalWrite`) validating that every `VerificationReceipt` `backtest_run_id`, `data_ref_id`, and `lakehouse_commit_sha` resolves in the active session before persisting and emitting `DisplayBlock::View(ViewSpec::ResearchDossier { dossier_id })`.
2. Extend `tantra-agent-prompt` (`AgentSpec`s + MCP `prompts/list` / `prompts/get` for external Claude/Gemini):
   - `portfolio_auditor`: Inspects caller holdings, sector weights, HHI, $N_{\text{eff}}$, and single-point accumulation risk.
   - `capital_allocator` (**UC1 — ₹1,00,000**): Screens QVM/regime candidates, optimizes discrete whole-share basket with `GroupBounds`, runs walk-forward validation, and verifies `PortfolioImpactDelta`.
   - `options_suitability_analyst` (**UC2 — ₹10,000**): Evaluates `fo_contracts` + `options_chain` + `options_feasibility_check` + `PayoffCurveSpec`, issuing either a verified defined-risk trade or an explicit `SuitabilityVerdict::Refused` + capital-appropriate alternatives.
   - `sip_swing_planner` (**UC3 — ₹10,000/mo × 24m**): Runs `multi_period_cashflow_optimize` + `run_cashflow_backtest` + `tantra_monte_carlo`, reporting `XIRR` vs `TWRR`, carry-forward cash, and 24-month diversification trajectory.
