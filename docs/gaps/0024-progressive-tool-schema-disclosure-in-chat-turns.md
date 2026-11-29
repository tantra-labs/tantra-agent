# 0024 — Chat turns still send every tool schema; two-tier discovery is advisory only

**Status**: open
**Area**: `tantra-agent-chat` (turn/prompt assembly), `tantra-agent-core` (`UnifiedToolCatalog`) (medium)
**Plan**: [`0022`](../plans/0022-unified-mcp-acp-autonomous-research-and-dossier-workflow.md) Phase A item 3 follow-up

## What's missing

Plan 0022 A3 gave both surfaces one `UnifiedToolCatalog`. `McpServer::catalog()` merges the MCP quant tools with the read-only chat tools. On the chat side, `register_quant_chat_tools` mounts the MCP quant tools and the `tantra_search_tools` / `tantra_describe_tool` / `tantra_read_result` discovery tools.

But the chat turn still serializes the full JSON schema of **every** registered tool (about 75 once quant tools are mounted) into each LLM request. The discovery tools exist, yet the model never needs them, and context usage grows with the catalog instead of with what the turn uses.

## Why

Trimming schemas per turn changes `tantra-agent-chat` turn assembly: it decides which specs go into a request and lets a turn "load" a tool after `tantra_describe_tool`. That is a separate design decision from merging the catalogs, so it was split out of A3.

## How to close it

1. Add a per-turn tool exposure policy to `TurnConfig`. Always send a small core set: the discovery tools plus pinned tools. Send the full schemas of tools the model has `describe`d (or that it called earlier in the session); every other tool appears only as a one-line catalog entry.
2. Let a call to a known but unloaded tool load its schema and retry once, instead of failing.
3. Tests: a turn's request carries only the core set, a `tantra_describe_tool` call adds that tool's schema to the next request, and the replay prompt hashes stay stable.
