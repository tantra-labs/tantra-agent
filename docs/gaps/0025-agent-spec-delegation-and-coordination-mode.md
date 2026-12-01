# 0025 — `AgentSpec` specialists are prompts only: no `DelegateTool`, `CoordinationMode`, or allowlist enforcement

**Status**: open
**Area**: `tantra-agent-chat`, `tantra-agent-acp`, `tantra-runtime` (medium)
**Plan**: `0022` (implemented; see [plans index](../plans/README.md)) Phase B item 2 follow-up; root design [`0005`](../../../docs/design/0005-agent-orchestration-over-acp.md) §4.3 / P3

## What's missing

Plan 0022 B2 added `tantra_agent_core::AgentSpec` and four specialists in `tantra-agent-prompt` (now `tantra_agent_core::prompt::specialists`): `portfolio_auditor`, `capital_allocator`, `options_suitability_analyst` and `sip_swing_planner`. They are used in two ways today: as MCP `prompts/get` text, and as a chat `base_prompt`. Nothing yet:

- runs a specialist as a nested, budgeted turn (`DelegateTool`, one per spec);
- merges specialists inline (`CoordinationMode::{Delegate, Inline}`, chosen per model in `tantra.jsonc`);
- restricts a specialist's turn to its `tools` allowlist (∩ host tools) or applies its `AgentBudget`;
- parses the specialist's output strictly against its `OutputContract`.

So each allowlist works only as advice written into the prompt.

## Why

Design 0005 P3 (delegation and the turn blackboard) is a chat-engine feature. B2 needed only the specs as data, to drive MCP prompts and the replay tests.

## How to close it

Implement design 0005 §4.3 P3:

1. Add `DelegateTool` in `tantra-agent-chat`. It runs a nested `run_turn` with the restricted `ToolSet`, a child `CancellationToken`, the host permission flow (no escalation), and the spec's budget. It returns output parsed against the `OutputContract`.
2. Add `CoordinationMode` and a specialist registry from `tantra.jsonc` in `tantra-runtime`.
3. Tests: scripted-LLM runs in both modes, a test showing allowlist enforcement (a tool outside the allowlist cannot be called), and budget cut-off.
