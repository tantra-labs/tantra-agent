# 0026 — `mcp_stdio_server` has no `--runtime-url` bridge: standalone stdio MCP lacks the engines, dossier store and chat tools

**Status**: open
**Area**: `tantra-agent-mcp` (`bin/mcp_stdio_server.rs`, `client.rs`) (medium)
**Plan**: [`0022`](../plans/README.md) follow-up (implemented); root design [`0007`](../../../docs/design/0007-autonomous-verifiable-portfolio-aware-research-and-ui.md) §"External LLMs"

## What's missing

`tantra-runtime` now serves the full catalog at the authenticated, caller-scoped `POST /api/v2/mcp`: real allocation and pricing engines, `research_calc` fees, a dossier store, and read-only chat tools (runtime plan 0014 B3).

The stdio binary still builds a bare `McpServer::new()`, plus the library/loop/run-job HTTP ports when the runtime can be discovered. On it:

- `tantra_portfolio_optimize`, `tantra_multi_period_optimize`, `tantra_price_derivatives` and `publish_research_dossier` answer "not configured";
- the chat tools (portfolio, market, screener) are absent;
- a stdio session is not tied to any caller.

Stdio-only MCP hosts (Claude Desktop, Gemini CLI) therefore get a reduced toolset.

## Why

Plan 0022 inverted these engines behind ports that only the runtime composition root implements (Agent Rules R1/R4 forbid the agent tier from depending on them). Design 0007 intends stdio to become a thin authenticated proxy, not a second composition root.

## How to close it

1. Add `mcp_stdio_server --runtime-url <url>` (with `TANTRA_RUNTIME_URL` / `TANTRA_API_TOKEN` fallbacks). It should forward each stdio JSON-RPC message to `POST {url}/api/v2/mcp` with the bearer token and keep the `Mcp-Session-Id` returned by `initialize`. It sends `DELETE` on EOF and writes the replies back to stdout. Use bounded buffers and explicit HTTP timeouts.
2. Keep the current in-process mode as the fallback when no runtime is reachable, and say so in `initialize.serverInfo`.
3. Tests: a fake runtime (axum) checks that the header round-trips, that the session closes on EOF, and that a 401/404 becomes a JSON-RPC error.
