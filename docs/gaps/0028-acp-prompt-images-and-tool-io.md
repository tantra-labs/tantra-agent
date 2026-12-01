# 0028 — ACP drops prompt images and carries no tool input/output

**Status**: open (2026-12-01)
**Area**: `crates/tantra-agent-acp/src/agent.rs` (`prompt_text`, `handle_event`) · **Severity**: medium
**Consumer**: `tantra-ui-web` gap 0089 (AgentPane on `/api/v2/acp`)

## What's stubbed or hardcoded

- `prompt_text` keeps only `ContentBlock::Text`; image blocks in `session/prompt` are dropped, so
  attachments never reach `run_turn` (the `/ws/chat` path passes them as `MessagePart`s).
- `ToolStarted` becomes a `tool_call` with only a summary title and `_meta.tantra.tool`; `ToolFinished`
  becomes a `tool_call_update` with a one-line detail and `_meta.tantra.blocks`. Neither sets
  `rawInput` / `rawOutput`, so a client cannot show tool arguments or raw results.

## Why

The ACP host was written for terminal clients that render text and blocks only.

## How to close it

1. Map `ContentBlock::Image` (and resource links) to `MessagePart` attachments in `run_prompt`.
2. Set `raw_input` on `tool_call` and `raw_output` on `tool_call_update` (bounded, like the chat
   socket's payloads).
3. Then `tantra-ui-web` can send attachment turns over ACP too (it keeps `/api/chat` for them until then).
