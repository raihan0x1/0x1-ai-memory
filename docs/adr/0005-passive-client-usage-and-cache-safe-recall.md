# Passive Client Session Usage and Cache-Safe Recall

**Client Session Usage** (input/output tokens, cache reads/writes, cache hit rate, Call-1 size, and cache-drop or model-switch anomalies) is collected passively on **Turn End** (`Stop` / `SessionEnd`) via incremental byte-offset tail-reads of the `transcript_path` / `transcriptPath` that Claude Code, Codex, and Antigravity already pass in hook payloads, and in-band from OpenCode's `message.updated` token fields. The **Daemon** stores only numeric counters, model names, and byte offsets as aggregates on `sessions` plus lightweight anomaly rows in `raw_events` (stored in the terminal `processed` lifecycle state), strictly local-only and excluded from Git vault sync. In parallel, every **Client** connector must uphold **Cache-Safe Recall**: **Briefing** stays immutable for the life of a session, and per-prompt **Recall** attaches only to the active turn tail (never mutating the system prompt prefix), gated by a zero-LLM precision filter and measured via **Recall Footprint**.

## Considered Options

- **Exclude Client Session Usage from the Daemon entirely**: avoids vendor transcript parsing, but leaves users blind to Call-1 MCP/plugin bloat and mid-session cache drops across **Clients** unless they install and correlate separate per-vendor tools.
- **Background directory watcher + SQLite scraping + backfill**: captures historical sessions, but couples the **Daemon** to private **Host** paths (such as Orca `agy-sessions/`) and vendor SQLite schemas that drift across releases.
- **Per-API-call usage table + hard-coded coding-model pricing**: enables arbitrary drill-down and estimated USD, but balloons SQLite with hundreds of thousands of rows and produces stale/misleading dollar estimates across subscription tiers (Pro/Max/API).
- **LLM classifier for Recall gating**: could judge prompt relevance semantically, but adds per-turn latency and token cost directly inside the prompt hot path.

## Consequences

- **No background scanners or raw transcript retention**: the **Daemon** never crawls Client directories, never backfills pre-existing sessions, and never stores raw transcript text—only numeric counters, model IDs, and byte offsets. Parsers fail open when a vendor changes a JSONL field.
- **Honest cost separation**: **Daemon Usage** (`usage_ledger`, internal **Distillation** & embedding spend) stays isolated on the Engine page; **Client Session Usage** and **Recall Footprint** appear on Sessions and Stream. Client USD is displayed only when the **Client** reports it directly (e.g. OpenCode `info.cost`), never estimated from a hard-coded coding-model price table.
- **Fixed anomaly thresholds (no UI settings bloat)**: a **Cache Drop** fires on turn >= 2 after a warm cache when cache hit falls below `50%` with >= `10,000` uncached/cache-write tokens; **Heavy Call-1** flags Call-1 input/cache-write >= `25,000` tokens. Anomaly rows are stored in the terminal `processed` lifecycle state and prune with `raw_event_retention_days`.
- **Connector cache-safety invariant**: every **Client** connector carries a regression test proving per-prompt **Recall** never mutates the system prompt prefix (e.g. OpenCode appends a `synthetic: true` part to `output.parts` instead of `output.system`).
- **Zero-LLM Recall Precision Gate**: conversational/short confirmation prompts and low-relevance hits are skipped locally (<15 ms) and counted so noise reduction is measurable and benchmarked against real `memory.db` samples before shipping.
