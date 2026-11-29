# 0023 — Missing autonomous wealth/options/SIP specialist `AgentSpec`s, MCP workflow prompts, and verifiable `publish_research_dossier` tool

**Status**: open: agent side complete (2026-11-29: `88fa281` `DossierSinkPort` + `publish_research_dossier` / `get_research_dossier`; `f0057a6` `AgentSpec`, 4 specialists, MCP `prompts/list`/`prompts/get`; `49f8de7` UC1–UC3 replay across chat and MCP). It closes when `tantra-runtime` implements `DossierSinkPort` over its caller-scoped dossier store (runtime plan 0014 B3, gap 0041). Follow-up: [0025](0025-agent-spec-delegation-and-coordination-mode.md).
**Area**: `tantra-agent-core`, `tantra-agent-prompt`, `tantra-agent-mcp`, `tantra-agent-acp` (high)
**Plan**: [`0022`](../plans/0022-unified-mcp-acp-autonomous-research-and-dossier-workflow.md) (root [`0024`](../../../docs/plans/0024-autonomous-portfolio-aware-verifiable-research-platform.md), root gap [`0031`](../../../docs/gaps/0031-mcp-chat-tool-split-and-external-agent-ui-blindness.md))

## What's missing

1. **No structured autonomous workflow for the 3 target use cases**: Existing prompts answer ad-hoc single-tool questions rather than orchestrating the mandatory chain (`portfolio_audit → tool/strategy discovery → anti-accumulation screen → exact-Decimal simulation/pricing + fees → 6-gate / suitability check → ResearchDossier`).
2. **No external MCP `prompts/list` / `prompts/get` playbook**: External Claude/Gemini clients connecting over MCP do not receive structured research workflow instructions or verification invariants unless manually pasted by the user.
3. **No `publish_research_dossier` tool with provenance enforcement**: `present_view` (`plan 0020`) emits lightweight UI view hints (`ViewKind`) without validating that displayed numbers, payoffs, `XIRR`, or `PortfolioImpactDelta` correspond to real `RunId`s / `DataReferenceStore` refs / Lakehouse commit SHAs.

## Why

`present_view` (`plan 0020`) and ACP orchestration (`design/0005`) established transport primitives before the L0 `ResearchDossier` & `VerificationReceipt` contract (`tantra-core` gap `0011`) was scoped.

## How to close it

1. Add `DossierSinkPort` in `tantra-agent-core` and `PublishResearchDossierTool` (`publish_research_dossier`), failing closed (`VerificationError::UnbackedClaim`) if any referenced `backtest_run_id`, `data_ref_id`, or `lakehouse_commit_sha` is missing or mismatched.
2. Add specialist `AgentSpec` definitions (`portfolio_auditor`, `capital_allocator`, `options_suitability_analyst`, `sip_swing_planner`) in `tantra-agent-prompt` and expose matching MCP `prompts/list` & `prompts/get` templates (`invest_lumpsum`, `evaluate_options_budget`, `plan_monthly_sip_swing`) on `McpServer`.
3. Add deterministic prompt-replay tests (`tantra-agent-replay`) covering all 3 use cases across both ACP and MCP.
