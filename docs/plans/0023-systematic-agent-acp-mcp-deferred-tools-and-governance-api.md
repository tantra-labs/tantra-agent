# 0023 — Systematic Agent ACP/MCP API: Deferred Tool Loading, Reference Chaining, Provenance & Action Governance

**Status**: Proposed (2026-12-30)  
**Master Plan**: root [`0037`](../../../docs/plans/0037-systematic-categorized-api-architecture.md)  
**Target Scope**: `tantra-agent` (`tantra-agent-core`, `tantra-agent-tools`, `tantra-agent-chat-tools`, `tantra-agent-chat`, `tantra-agent-mcp`, `tantra-agent-acp`)

---

## 0. Executive Summary & Objective

Harden `tantra-agent` (L3 AI Agent, strictly preserving CI dependency rules `R1`–`R4`) across Category `C11` by synthesizing the strongest agent API designs from `$HOME/tmp/{Trading-R1,artha,OpenTerminalUI,openalgo}`: two-tier `core` vs `deferred` tool loading (`load_tool`), server-side output reference chaining (`prev:<call_id>.<path>`), context-budgeted `Provenance` tool envelopes, static read-vs-write tool trait separation, prompt-injection trust wrappers, MCP read-only/kill-switch gates, and expiring human-confirmable `ActionProposal` wiring.

---

## 1. Context & Gaps Covered

| Gap | Summary |
|---|---|
| [`0031`](../gaps/0031-deferred-tool-catalog-reference-chaining-and-provenance.md) | Two-tier `core` vs `deferred` tool catalog (`load_tool`), `prev:<call_id>.<path>` server-side reference chaining, `Provenance` metadata, and context-budgeted field/strike projections |
| [`0032`](../gaps/0032-static-read-write-tool-split-mcp-kill-switch-and-proposals.md) | Static read vs write `ToolTraits`, prompt-injection trust envelope, `retry_safe: false` on write timeouts, MCP read-only & kill-switch hooks, expiring `ActionProposal` approval flow, and generated `runtime_ops.rs` parity |

---

## 2. Component Specifications & Phases

### Phase 1 — Token-Efficient Tool Discovery, Chaining & Provenance (`0031`)
1. **Two-Tier Tool Catalog (`core` vs `deferred`)**:
   - Keep ~12 high-frequency read/discovery tools in `core` full JSON Schema; register specialized quant/options/portfolio/study tools as 1-line `<160 char` `deferred` summaries activated on demand via pure `load_tool(names: Vec<String>)` in `tantra-agent-tools` (`Trading-R1` pattern).
2. **Server-Side Reference Chaining (`prev:<call_id>.<path>`)**:
   - Store bounded per-turn tool outputs in session `EvidenceStore` (`64 KiB` text cap, structured JSON retained server-side) and resolve `prev:<call_id>.<json_path>` references before tool input deserialization so bulk OHLCV/chains pass from data tools to compute tools without round-tripping through LLM tokens.
3. **Provenance & Context-Budgeted Projections**:
   - Wrap tool responses with `tantra_core::Provenance` (`source`, `quality`, `as_of`, `age_ms`), auto-downsample >500-bar history summaries unless chained via `prev:`, and trim option chains to `±width` strikes around ATM (`Artha`/`Quantcept` pattern).

### Phase 2 — Static Read/Write Split, MCP Kill Switch & Action Proposals (`0032`)
1. **Static `ToolRiskClass` & Prompt-Injection Trust Envelope**:
   - Split mixed CRUD tools into separate static `ReadOnly` (`concurrency_safe: true`) vs `ProposalWrite` (`concurrency_safe: false`, `confirm_required: true`) tools; never mix read and mutation branches behind one tool name.
   - Wrap untrusted external/market data in MCP responses with a machine-readable trust header and mark write transport timeouts `retry_safe: false` (`OpenAlgo` MCP pattern).
2. **MCP Read-Only Mode, Kill Switch & Expiring `ActionProposal`s**:
   - Enforce `TANTRA_MCP_READ_ONLY` startup lock and runtime `KillSwitchScope::Mcp` check; emit expiring `ActionProposal`s (`expires_at`, `Caller`-scoped, `Decision` schema-validated) routed to `/api/v2/approvals` and `RiskEngine`, regenerating `tantra-agent-mcp/src/runtime_ops.rs` against full `C1`–`C11` `openapi.v2.json`.

### Verification
- `tantra-agent-chat/tests/dependency_rules.rs` (`R1`–`R4`) untouched and green, negative prompt-injection/expired-proposal/read-only-MCP security tests in `tests/`, `cargo fmt --check`, `cargo clippy --workspace --all-targets --profile prod -- -D warnings`, `make prod`.
