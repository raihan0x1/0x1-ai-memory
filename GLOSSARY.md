# 0x1-ai-memory

Local-first, cross-agent persistent memory for coding agents, run as a single local binary with an embedded Web UI.

## Language

**Daemon**:
The local background process that hosts the HTTP API, MCP endpoint, live event stream, and embedded Web UI.
_Avoid_: Server, background worker, backend

**Onboarding**:
The guided first-run flow in the Web UI that walks a new user through connecting AI clients and choosing memory engine settings before entering the main dashboard.
_Avoid_: Setup wizard, first-run screen, intro flow

**CLI Setup**:
The terminal command for inspecting and wiring local AI clients without using the Web UI.
_Avoid_: Setup wizard, onboarding

**Port Mismatch**:
The state in which a connected AI client's saved configuration points to a different Daemon port than the currently active port.
_Avoid_: Outdated config, stale port

**Auto-Start**:
The opt-in OS login service configuration that starts the Daemon automatically after a machine reboot without blocking explicit stops.
_Avoid_: Startup script, background daemon, login hook

**Client**:
An AI coding agent whose hooks the Daemon receives and into which it injects memories, such as Claude Code, Codex or Antigravity.
_Avoid_: Provider, host, app

**Host**:
The application that launches a Client, such as T3 Code, Orca or a terminal; the Daemon records it but never captures from it directly.
_Avoid_: Client, harness, wrapper

**Active Session**:
A session that has not ended and has had activity within the last 30 minutes; any other unended session is idle.
_Avoid_: Open session, live session

**Turn End**:
The agent's final message at the close of one turn.
_Avoid_: Turn stop, Distill

**Raw Event**:
One piece of activity captured from a **Client**, such as a prompt, tool use, tool error, or turn end, that may become **Distillation** input.
_Avoid_: Log line, log entry

**Distillation**:
The Daemon's background process that turns a session's captured activity into memories.
_Avoid_: Summarization, extraction

**Distillation Batch**:
The ordered set of **Raw Events** included in one **Distillation** call.
_Avoid_: Chunk, job, queue item

**Pending**:
The state of a **Raw Event** that is eligible for **Distillation** and waiting for an automatic attempt or retry.
_Avoid_: Queued, new

**Processed**:
The state of a **Raw Event** whose **Distillation** succeeded and whose resulting memories were stored; it is never offered to **Distillation** again.
_Avoid_: Distilled, consumed, done

**Deferred**:
The state of a **Raw Event** that cannot be distilled yet because of the current provider, budget, privacy, or paused state; it remains eligible for **Distillation** once the condition clears.
_Avoid_: Skipped, dropped

**Failed**:
The state of a **Raw Event** whose **Distillation** attempts ran out without succeeding; it is not **Processed** and remains available for a manual retry or discard.
_Avoid_: Lost, errored

**Discarded**:
A **Raw Event** deliberately removed without **Distillation**, either by the user or by retention.
_Avoid_: Expired, lost

**Briefing**:
The set of memories the Daemon gives a new session before its first prompt.
_Avoid_: Session-start context, preamble

**Handoff**:
The part of a Briefing that tells a new session what other recent sessions in the same project were doing, and how long ago.
_Avoid_: Continuation, context transfer, resume

**Recall**:
One instance of the Daemon placing a stored memory into an agent's context, either as part of a Briefing or in response to a prompt.
_Avoid_: Injection, retrieval, hit

**Superseded**:
The status of a memory that a newer memory replaced as a whole; it is kept as history and no longer appears in a **Recall**.
_Avoid_: Outdated, deleted, archived

**Correction**:
A warning attached to a still active memory that a newer memory replaced one phrase of it; the original text stays unchanged and every **Recall** shows both. On a pinned memory it is a question that only the user settles.
_Avoid_: Edit, patch, amendment

**Memory Review**:
The Daemon's check of one distilled memory against its session events before storing it, which keeps out guesses, contradicted claims, and notes that only matter right now.
_Avoid_: Filter, validation, quality gate

**Replacement Check**:
The Daemon's background comparison of one new memory with similar older ones, which ends in **Superseded** memories, **Corrections**, or no change.
_Avoid_: Conflict detection, deduplication

**Recall Footprint**:
The size (bytes and estimated tokens) the Daemon itself adds to a Client's context through a Briefing or prompt Recall.
_Avoid_: Injection overhead, prompt bloat, context tax

**Daemon Usage**:
Tokens, cache hits, and cost consumed by the Daemon's own Distillation and embedding LLM calls.
_Avoid_: Session cost, client spend, overall usage

**Client Session Usage**:
Tokens, cache hit rate, Call-1 size, and cache-drop signals captured passively from a Client's own coding session.
_Avoid_: Daemon usage, billing, host telemetry
