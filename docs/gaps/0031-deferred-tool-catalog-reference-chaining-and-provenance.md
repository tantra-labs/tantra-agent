# Gap 0031 — Eager 30+ MCP/chat tool schema bloat, missing `prev:` server-side reference chaining, and un-provenanced tool payloads

- **Status**: open (2026-12-30); item 2 done for chat (2026-12-31)
- **Plan**: [`0023`](../plans/0023-systematic-agent-acp-mcp-deferred-tools-and-governance-api.md) (root [`0037`](../../../docs/plans/0037-systematic-categorized-api-architecture.md))
- **Target Scope**: `tantra-agent-{core,tools,chat-tools,chat,mcp}`

## What's stubbed or hardcoded

1. **Eager Full-Schema Tool Prompt Bloat**: `tantra-agent-chat-tools` and `tantra-agent-mcp` (`crates/tantra-agent-mcp/src/tools.rs`, 149 KB) inject every tool's full JSON Schema upfront on every LLM turn instead of separating `core` tools from `deferred` tools discoverable via `load_tool`.
2. **No Server-Side Tool Output Chaining**: Multi-step quant workflows (fetch bars/option chain -> compute indicators/Greeks/stress test) force raw series through LLM context tokens instead of supporting server-side `prev:<call_id>.<path>` evidence references (`$HOME/tmp/Trading-R1` pattern).
3. **Missing `Provenance` & Strike/Field Pruning**: Tool responses lack standardized `tantra_core::Provenance` (`source`, `quality`, `as_of`, `age_ms`) and deterministic `±width` ATM chain / >500-bar downsampling projections (`$HOME/tmp/{artha,OpenTerminalUI}` pattern).

## Why

Chat and MCP tools accumulated across Tracks 1–5 (`plan 0007`) before token-budgeted deferred tool loading and L0 `Provenance` metadata (`core 0025`) were designed.

## How to close it

1. Partition the tool registry into `core` (always loaded) and `deferred` (1-line summary + `load_tool` activation) in pure zero-I/O `tantra-agent-tools` (preserving Rule `R3`).
2. Add bounded session `EvidenceStore` + pre-validation `prev:<call_id>.<path>` resolver in `tantra-agent-chat` and `tantra-agent-mcp`.
3. Attach `Provenance` and default field/strike/bar projections to all market, option-chain, and fundamental tool responses, tested in `tests/` (`make prod`).

## Progress

- **Already present before this gap** (gap 0024): chat progressive disclosure (`ToolDisclosurePolicy::Progressive`, `tantra_describe_tool`, `build_progressive_tool_view` in `tantra-agent-chat/src/context.rs`) and `$tantra/ref` exports (`tantra_agent_core::ref_store`). Still open from item 1: multi-name `load_tool`, `Progressive` as the default policy, and a deferred MCP `tools/list` (it still returns every full schema, `tantra-agent-mcp/src/server.rs` `"tools/list"`).
- **Item 2, chat (done 2026-12-31)**: `tantra_agent_core::evidence::EvidenceStore` (per-turn; 64 entries / 4 MiB per entry / 16 MiB total, FIFO; fail-closed `PrevRefError`) resolves whole-string `prev:<call_id>[.<path>]` arguments in `run_turn` before plan/permission/execute; `PREV_REF_GUIDE` joins the system prompt once evidence exists. Tests: `tantra-agent-core/tests/evidence_tests.rs`, `tantra-agent-chat/tests/prev_ref_chaining_tests.rs`. MCP side still open: MCP hosts own the call ids, so MCP chaining keeps using `$tantra/ref` exports until a server-issued call id is added.
- **Item 3**: open.
