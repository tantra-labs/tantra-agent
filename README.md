# व्यापार・代理 tantra-agent

> *AI Agent & Autonomous Research Engine for the Tantra Platform.*

Autonomous quantitative research, LLM decision reasoning, prompt replay cassettes, Model Context Protocol (MCP) server, and genetic strategy synthesis.

## Architecture & Subcrates (13 crates)

- `tantra-agent-core` — Shared AI traits (`LlmProvider`, `PromptBuilder`, `DecisionValidator`), grounding validators, `memory` (`MemoryEngine`, `UserMemory`), and `prompt` (templates, personas, specialists, section renderers)
- `tantra-agent-llm` — Cloud & local LLM client adapters (Anthropic Claude, OpenAI, Gemini, Ollama)
- `tantra-agent-replay` — SHA-256 prompt/completion cassette store for deterministic backtest replay
- `tantra-agent-trader-loop` — Event-driven trader loop wiring LLM reasoning to `tantra-risk`
- `tantra-agent-research` — Autonomous hypothesis generation & walk-forward research loop
- `tantra-agent-analytics` — Reasoning attribution, Deflated Sharpe Ratio (DSR), performance analytics, `forecast` (ARIMA/ETS/Theta/TBATS/GBDT) and `panel` econometrics
- `tantra-agent-genetic` — StockSharp Odysseus genetic strategy synthesizer & parameter mutator
- `tantra-agent-mcp` — Model Context Protocol (`rmcp`) server & tool endpoints
- `tantra-agent-tools` — Typed `AgentTool` registry for screener, depth, and portfolio queries, plus `plugins` (manifest & capability discovery)
- `tantra-agent-report` — Embedded Typst / Markdown tearsheet & research report compiler
- `tantra-agent-chat` — Multi-turn chat conversation manager & session orchestration
- `tantra-agent-chat-tools` — Chat tool wiring (only Tier 3A crate allowed to depend on `tantra-ledger`)
- `tantra-agent-acp` — Agent Client Protocol (ACP) adapter

## Invariants

- **Untrusted AI Principle**: LLMs are treated strictly as untrusted decision proposers; all completions are validated into `tantra_core::Decision` and gated by `tantra_risk::RiskEngine`.
- **Deterministic Replay**: Every prompt, completion, seed, and temperature is SHA-256 cassette hashed.
- **Strict Decimals**: Zero floating-point arithmetic across all calculations.

## Build & Test

```bash
make prod
make check
make test
```

License: AGPL-3.0.
