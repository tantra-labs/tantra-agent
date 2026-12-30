# Gap 0032 — Mixed read/write tool schemas, missing MCP read-only/kill-switch guard & `retry_safe: false` flag, and partial `runtime_ops.rs` coverage

- **Status**: open (2026-12-30)
- **Plan**: [`0023`](../plans/0023-systematic-agent-acp-mcp-deferred-tools-and-governance-api.md) (root [`0037`](../../../docs/plans/0037-systematic-categorized-api-architecture.md))
- **Target Scope**: `tantra-agent-{tools,chat-tools,mcp,acp}`

## What's stubbed or hardcoded

1. **Mixed Read/Write Tool Traits & Unmarked Write Timeouts**: Action/CRUD tools lack a strict compile-time `ToolRiskClass::{ReadOnly, LocalWrite, ProposalWrite}` split (`$HOME/tmp/artha` pattern), and MCP write/proxy timeouts do not return `retry_safe: false` (`$HOME/tmp/openalgo` MCP safety contract), risking duplicate retries by external MCP hosts.
2. **No MCP-Specific Read-Only Lock, Kill Switch, or Expiring `ActionProposal`**: `tantra-agent-mcp` lacks a `TANTRA_MCP_READ_ONLY` enforcement gate, an MCP-scoped kill switch, prompt-injection trust framing on external text/news fields, and TTL-expiring `ActionProposal` tickets (`409` on stale confirm).
3. **11-Route Subset in `runtime_ops.rs`**: `crates/tantra-agent-mcp/src/runtime_ops.rs` binds only 11 `/studies/*` and `/backtests|/sweeps` routes, omitting typed runtime operations for options chains/Greeks, pre-trade margin/fee checks, portfolio impact/capital-gains, universes, and expiring trade proposals.

## Why

`tantra-agent-mcp` initially proxied only the indicator library and backtest runner (`design 0006` R3) while rule `R1` rightly forbids direct crate dependencies on `tantra-runtime-*`.

## How to close it

1. Enforce static `ToolRiskClass` separation on every tool definition, wrap untrusted text payloads in a prompt-injection trust envelope, and annotate write errors/timeouts with `retry_safe: false`.
2. Add `TANTRA_MCP_READ_ONLY` + MCP kill-switch checks and TTL-expiring `Caller`-scoped `ActionProposal` generation backed by `/api/v2/approvals`.
3. Extend `scripts/gen_runtime_ops.py` to generate typed contract-tested descriptors across `C2`–`C9`/`C11` from `openapi.v2.json` without violating `R1`–`R4` (`make prod`).
