# Plans Index — `tantra-agent`

Per workspace rule `.agents/rules/gap-tracking.md`:
- **Gaps** (`docs/gaps/XXXX-*.md`): individual missing features, stubs, or rule violations.
- **Plans** (`docs/plans/XXXX-*.md`): collections of gaps.
- When implemented, plan documents are cleaned up from `docs/plans/` and recorded in this index.
- Numbering is per-repo, sequential, never reused.

## Active Plans

| # | Title | Target Scope | Status |
|---|---|---|---|
| [0007](0007-comprehensive-mcp-ecosystem-and-agent-implementation-guide.md) | Comprehensive MCP Ecosystem Implementation Guide & Feature Coverage Audit | `tantra-agent-mcp`, `tantra-agent-chat-tools`, `tantra-agent-analytics`, `tantra-ledger`, `tantra-market`, `tantra-strategies`, `tantra-runtime`, `tantra-data` | Active — master guide (Longbridge 164 tools, Fincept 17 engines, jesse-mcp 32 tools). Shipped 2026-11-14: **Track 1** (Ph 1–3 quant engines), **Track 2** (Ph 4–5 market depth / institutional flows / economic calendar chat tools, catalogue 19→22), **Track 3** (Ph 6–8 fundamentals / mutual funds / IPO chat-tool surface, catalogue 22→30, honest stubs citing new `tantra-data` gaps 0020–0022), **Track 4** (Ph 9–11 HMM / changepoint / copula / permutation / MPO), **Track 5** (Ph 12–14 trade-intent / strategy-CRUD / tax chat-tool surface + pure tax math, catalogue 30→32 + 2 LocalWrite trade tools, honest stubs citing runtime gap 0007 items 17–19), **Ph 15** (`_jq` filter), Ph 16 (SSE transport), **Ph 17** (stdio client = gap 0004). Open: Track 3 data ingestion (gaps 0020–0022), Track 5 deep wiring (approval-queue sink, strategy store, matched-lot bridge — runtime gap 0007 items 17–19) |
| [0012](0012-agent-roster-culmination-prism-fincept.md) | Agent Roster Culmination: Prism Insight (13) + Fincept (37) into the Tantra Persona Desk | `tantra-agent-prompt` (persona.rs), `skills/`, playbook `docs/design/agents/0001-guide.md` | Approved Design & Implementation Roadmap — 14-persona desk (9 existing + 5 new) + lenses (6 economic schools, 11 investor mentors, 20 geopolitics modes); docs/design/plan only, no code landed; UI wiring tracked by `tantra-ui` plan 0007 |
| [0019](0019-unified-acp-agent-protocol.md) | One agent protocol for TUI, web and CLI/Python SDK — ACP (Agent Client Protocol) + `_meta.tantra` extensions (DisplayBlocks, model selection); embedded or remote hosts | new `tantra-agent-acp`, `tantra-runtime-api-rest`, `tantra-ui` (TUI/CLI), `tantra-ui-web`, Python SDK | In progress (2026-11-21). Done:<br>• Phase 1 `be8b063`<br>• Phase 2 runtime `/api/v1/acp` `756d267`<br>• Phase 3 for the TUI: `connect_ws` `c91301a`, ui `86d35ee`<br>Remaining: `tantra ask` on `AcpClient`, Phases 4–6 |
| [0023](0023-systematic-agent-acp-mcp-deferred-tools-and-governance-api.md) | Systematic Agent ACP/MCP API (`C11`) — Two-tier `load_tool` deferred catalog, `prev:` server-side reference chaining, `Provenance`, static read/write split, MCP kill switch, and expiring `ActionProposal`s | `tantra-agent-{core,tools,chat-tools,chat,mcp,acp}` | Proposed (2026-12-30; root plan `0037`) |

## Implemented Plans

Implemented, retired and superseded plans are not listed here. Their records (closing commits, follow-ups) live in git history: `git log -p -- docs/plans/README.md`. Numbers used so far, never reused: 0001, 0002, 0003, 0004, 0005, 0006, 0008, 0009, 0010, 0011, 0013, 0014, 0016, 0017, 0018, 0020, 0021, 0022.
