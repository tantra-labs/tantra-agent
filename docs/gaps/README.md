# Gap Index — `tantra-agent`

Per workspace rule `.agents/rules/gap-tracking.md`:
- **Gaps** (`docs/gaps/XXXX-*.md`): individual missing features, stubs, or rule violations.
- **Plans** (`docs/plans/XXXX-*.md`): collections of gaps.
- Numbering is per-repo, sequential, never reused.

## Open Gaps

| # | Title | Area |
|---|---|---|
| [0030](0030-ai-strategy-builder-technicals-and-trial-tools.md) | AI Strategy Builder, bulk technicals snapshot, temp portfolio & trial scratchpad tools (root plan `0035`) | `tantra-agent-{core,chat-tools,mcp,chat}` |
| [0031](0031-deferred-tool-catalog-reference-chaining-and-provenance.md) | Eager 30+ MCP/chat tool schema bloat, missing `prev:` server-side reference chaining, and un-provenanced tool payloads (plan `0023`, root plan `0037`) | `tantra-agent-{core,tools,chat-tools,chat,mcp}` |
| [0032](0032-static-read-write-tool-split-mcp-kill-switch-and-proposals.md) | Mixed read/write tool schemas, missing MCP read-only/kill-switch guard & `retry_safe: false` flag, and partial `runtime_ops.rs` coverage (plan `0023`, root plan `0037`) | `tantra-agent-{tools,chat-tools,mcp,acp}` |

## Closed Gaps

Closed and merged gaps are not listed here. Their records (closing commits, follow-ups) live in git history: `git log -p -- docs/gaps/README.md`. Numbers used so far, never reused: 0001, 0002, 0003, 0004, 0005, 0006, 0007, 0008, 0009, 0010, 0011, 0012, 0013, 0014, 0015, 0016, 0017, 0018, 0019, 0020, 0021, 0022, 0023, 0024, 0025, 0026, 0027, 0028, 0029.
