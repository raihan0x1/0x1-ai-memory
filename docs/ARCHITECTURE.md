# `0x1-ai-memory` — Architecture & Design Specification

> **Goal:** A local-first, open-source, cross-agent persistent memory engine shipped as a **single Rust binary (`0x1-memory`)** with an embedded localhost Web UI. Connects **Claude Code**, **Codex CLI/App**, **Antigravity**, **OpenCode**, and any MCP client to one unified, ultra-lean, anti-drain memory store.

Primary research backing every integration detail:
- [`docs/research/claude-mem-analysis.md`](research/claude-mem-analysis.md) — source audit of `thedotmack/claude-mem` v16.1.2 (6 quota-drain root causes, schema bloat, 3-runtime friction).
- [`docs/research/client-integrations.md`](research/client-integrations.md) — primary-source verification & T3 Code (`0.1.11`) `app.asar` reverse engineering.

---

## 1. Core Design Principles (Anti-`claude-mem` Invariants)

1. **Single Binary, Zero Extra Runtimes:** One Rust executable (`0x1-memory`) provides the background daemon (`axum`), Streamable HTTP & stdio MCP server, <5ms hook CLI shims, SQLite + FTS5 + `sqlite-vec` storage, lazy in-process ONNX embeddings (`fastembed`), and the embedded React/Vite Web UI (`rust-embed`). No Python, no `uvx`, no Chroma sidecar, no Node/Bun required.
2. **Hybrid Per-Turn Anti-Drain Capture:**
   - During active coding, hook shims record raw events to SQLite in **<5ms at 0 LLM tokens** (deterministic secret scrubbing + head/tail truncation).
   - Background LLM distillation runs **once per completed turn (`Stop`)**, on idle timeout / crash recovery, or on `PreCompact` — using a **stateless compact prompt** (never $O(N^2)$ conversation replay, never per-`Read`/`Grep` firing, never hidden oversized-field compression sub-calls).
   - Each memory it produces gets one **Memory Review** call before it is stored, plus one short call when it resembles a stored memory (`src/review.rs`, `docs/adr/0008-memory-review.md`).
   - Agents and users can also call MCP `memory_save` explicitly at any time.
3. **Decoupled Memory Engine & Strict Zero Silent Fallback:**
   - Default providers: Direct API / Local LLM (**OpenRouter**, **Gemini**, **OpenAI-compatible / Ollama**).
   - **Zero-LLM Safe Mode:** Without any API key, raw capture, hybrid search (FTS5 + local ONNX), and explicit `memory_save` work seamlessly.
   - **Opt-In CLI Passthrough:** `claude -p`, `codex exec`, and `agy -p` are strictly opt-in with mandatory recursion guard (`OX1_MEMORY_INTERNAL=1`) and isolation flags (`--no-session-persistence` / `--ephemeral`, hooks & MCP disabled).
   - **Hard Invariant:** Never silently fall back to a user's Claude/Codex/Antigravity coding subscription when an API provider errors or hits rate limits. Distillation, API embeddings, and provider tests check recorded UTC-day usage before dispatch and record the attempt in `usage_ledger`. Each limit can be disabled with `0`. An in-flight call can exceed the threshold.
4. **Ultra-Lean Progressive Disclosure Recall:**
   - `SessionStart` injects a compact **~300–500 token briefing** (pinned memories + 5–8 recent cross-AI headlines for this project + global user preferences). On post-compaction resume (`SessionStart` with `source="compact"` on Claude Code/Codex, and `PreCompact` on OpenCode), it also appends a deterministic **Compaction Resume Snapshot** (<300 tokens, 0 LLM calls) built from the active session's `raw_events` (branch, recently touched files, recent errors, prompts, commands, and saved session memories).
   - Every Briefing, prompt Recall and MCP `memory_search` result is time-anchored (`src/clock.rs`): a `Generated at <local time> UTC<offset>` line, and per memory its last-updated local time with its age relative to that moment, e.g. `19:06, 14m before this briefing`. Agents can then tell minutes ago from yesterday.
   - Exactly **5 compact MCP tools**: `memory_search`, `memory_get`, `memory_timeline`, `memory_save`, `memory_update`.
   - No intrusive `PreToolUse` File Read Gate.
5. **Cross-Agent by Default & Clean Scoping:**
   - **2-Tier Scope:** `project` (unified by normalized git remote URL or canonical repo path so worktrees & all 4 clients hit the same project) + `global` (personal coding style/preferences across repos).
   - Cross-client sharing is **ON by default**; every memory carries `source_client` (`claude-code` | `codex` | `antigravity` | `opencode` | `mcp`) and lifecycle status (`active` | `pinned` | `superseded` | `archived`).
6. **Security & Privacy at the Boundary:**
   - Deterministic secret redaction (API keys, Bearer tokens, `.env` assignments, `*_TOKEN=` values of 16+ non-numeric characters, API-key style headers, passwords in URL userinfo, JWTs, PEM private keys, `<private>...</private>` blocks) runs **before** persistence or LLM dispatch. Raw-event payloads are truncated per field, so stored JSON stays valid.
   - When rules are added, a one-time re-scrub (`rescrub_v1` meta flag) runs on open: it logs a dry-run count, writes `memory.db.pre-rescrub-<UTC>.backup` (mode 600) next to the database, then rewrites affected raw events and memories. FTS triggers keep search in sync; `updated_at` is left unchanged.
   - Per-project `privacy_mode`: `full` (local DB + configured providers), `local_only` (local DB, on-device embeddings, and eligible loopback providers), or `paused` (no capture). Use trusted loopback servers that perform inference on-device for `local_only`.

---

## 2. System Topology

```text
  Claude Code        Codex CLI / App       Antigravity
  (~/.claude)          (~/.codex)          (~/.gemini)
   │      ▲             │      ▲            │      ▲
   │hooks │MCP          │hooks │MCP         │hooks │MCP
   ▼      │             ▼      │            ▼      │
 ┌─────────────────────────────────────────────────────────────────────────┐
 │              `0x1-memory` Single Rust Binary (127.0.0.1:10101)          │
 │                                                                         │
 │  CLI Hook Shim (<5ms) ──► POST /v1/hooks/{claude|codex|antigravity}     │
 │  Streamable HTTP MCP  ──► POST /mcp (5 tools, JSON-RPC 2.0)             │
 │  REST API & SSE       ──► /api/*  &  /api/stream                        │
 │  Embedded Web UI      ──► /*  (React + Vite + Tailwind via rust-embed)  │
 │                                                                         │
 │  ┌──────────────┐  ┌─────────────────────┐  ┌────────────────────────┐ │
 │  │ Secret Scrub │─►│ SQLite (WAL)        │◄─│ Async Distill Worker   │ │
 │  │ & Truncator  │  │  • 9 core tables    │  │  • Per-turn batching   │ │
 │  └──────────────┘  │  • FTS5 (BM25)      │  │  • Budget Guardrail    │ │
 │                    │  • sqlite-vec (384) │  │  • OpenRouter/Gemini/  │ │
 │                    │  • fastembed (ONNX) │  │    Ollama/Opt-in CLI   │ │
 │                    └─────────────────────┘  └────────────────────────┘ │
 └─────────────────────────────────────────────────────────────────────────┘
```

- **Default data directory:** `~/.0x1-memory/` (`memory.db`, `backups/`, `models/`, `vault/`, `sync.age.key`, `daemon.pid`, `daemon.log`).
- **Default bind:** `127.0.0.1:10101` (configurable via `--port` or `OX1_MEMORY_PORT`). Localhost-only; never exposed on `0.0.0.0`.

---

## 3. SQLite Storage Schema (9 Core Tables + 2 Search Indexes)

Designed to stay clean and cloud-sync-ready (UUIDv7/ULID-friendly string IDs, explicit timestamps, soft lifecycle states):

1. **`projects`**: `id`, `name`, `remote_url`, `root_paths_json`, `privacy_mode` (`full|local_only|paused`), `created_at`, `updated_at`.
2. **`sessions`**: `id`, `project_id`, `source_client`, `host` (nullable **Host**: `t3-code`, `orca` or `terminal`, detected by the hook forwarder from `CLAUDE_CODE_ENTRYPOINT`, `T3CODE_THREAD_ID` or `ORCA_PANE_KEY` and sent as `ox1_host`), `external_session_id` (unique per client), `branch`, `started_at`, `ended_at`, `last_turn_at`, `status` (stored `active|ended`). The Sessions API derives `ended`, `active` (an **Active Session**: activity within 30 minutes) or `idle` when read, and the active-sessions metric uses the same rule.
3. **`raw_events`**: `id`, `session_id`, `project_id`, `source_client`, `event_type` (`prompt|tool_use|tool_error|turn_stop`), `tool_name`, `payload_json` (redacted & truncated), `state` (`pending|deferred|processed|failed|discarded`), `deferred_reason` (nullable), `deferred_at` (nullable), `created_at`. Processed events expire after `raw_event_retention_days` (default 14); every remaining Raw Event, including Deferred and Failed ones, is hard-deleted after twice that duration.
4. **`memories`**: `id`, `scope` (`project|global`), `project_id`, `session_id`, `source_client`, `memory_type` (`decision|bugfix|architecture|preference|pattern|session_summary`), `title`, `summary`, `content`, `files_json`, `tags_json`, `status` (`active|pinned|superseded|archived|deleted`), `superseded_by`, `corrections_json` (**Corrections**: `quote`, `now`, `by_memory_id`, `created_at`), `corrected_at`, `created_at`, `updated_at`, `deleted_at`. A Correction never changes the memory text or `updated_at`; import and sync merge corrections by `corrected_at`. Deleting a memory records a cleared tombstone (`status = 'deleted'`, `deleted_at` timestamp, dropped vector & FTS text) so deletions replicate safely without resurrecting deleted entries during multi-device sync.
   - **`memories_fts`**: FTS5 (`unicode61`) virtual table synced via triggers on `title`, `summary`, `content`, `tags_json`, `files_json`.
   - **`memories_fts_trigram`**: FTS5 (`trigram`) virtual table synced via triggers on `title`, `tags_json`, `files_json` (one-time backfilled via `_meta:trigram_fts_v1`) so substring paths, filenames, and camelCase/snake_case identifiers rank directly in RRF.
   - **`memories_vec`**: `sqlite-vec` `vec0` virtual table storing `float[384]` embeddings (`AllMiniLML6V2Q` via `fastembed` local ONNX, or OpenAI-compatible/Gemini API embeddings truncated & L2-normalized to 384d MRL via `fit_to_dim`), backed by a 64-entry LRU query cache, `350 ms`-bounded prompt-hook recall with model-calibrated relevance gates, and semantic near-duplicate distillation checks (`cos_dist <= 0.14`).
   - **Hybrid Ranking (`src/db/search.rs`)**: Reciprocal Rank Fusion fusing BM25 (`memories_fts` `RRF_K = 10`, `memories_fts_trigram` `RRF_K = 15`) + adaptive `sqlite-vec` KNN (`distance <= min(0.85, best_dist + 0.22)` isolated to active `model_sig`), boosted for `pinned` status and recency, excluding `superseded`/`archived` by default (`--explain` / `?explain=true` exposes per-hit rank breakdown including `trigram_rank`).
5. **`usage_ledger`**: `id`, `provider`, `model`, `operation` (`distill|review|replace|embed|test`), `input_tokens`, `output_tokens`, `cache_read_tokens`, `cache_creation_tokens`, `estimated_cost_usd`, `cost_known` (`1` when provider-reported, free/local, or matched in the pricing table; `0` when unknown so the UI renders `—` instead of a fabricated guess), `session_id`, `status` (`ok|error|budget_blocked`), `error_message`, `created_at`.
   - **`replacement_checks`**: `memory_id`, `attempts`, `next_attempt_at`, `created_at`. New memories waiting for a **Replacement Check** (`src/replace.rs`); local to the machine and never synced. See `docs/adr/0007-replacement-checks.md`.
6. **`client_connections`**: `client_id` (`claude-code|codex|antigravity|opencode`; other names are not Clients and get no row), `detected`, `connected`, `needs_manual_step`, `manual_step_hint`, `config_backup_path`, `last_heartbeat_at`, `last_event_at`, `updated_at`.
7. **`settings`**: Key-value table for core engine settings:
   - `provider` (`none|openrouter|gemini|openai_compatible|ollama|cli_claude|cli_codex|cli_agy`)
   - `model` (e.g. `google/gemini-2.5-flash-lite` or `qwen2.5-coder:7b`)
   - `base_url`
   - `api_key` (or an `env:VAR` reference), reused only for the same provider and endpoint
   - `daily_token_cap` (default `250000`, `0` disables the token limit)
   - `daily_cost_cap_usd` (default `0.50`, `0` disables the USD limit)
   - `session_start_token_budget` (default `450`, approximate size of the memory briefing injected at session start)
   - `embedding_mode` (`local_onnx|fts_only|api`)
   - `embedding_model`
   - `embedding_base_url` & `embedding_api_key` (optional isolated gateway/credentials strictly for `api` embeddings)
   - `raw_event_retention_days` (default `14`)
   - `distill_idle_seconds` (default `120`, pending sessions become eligible for recovery after this idle period without a turn-end signal)
   - `onboarding_completed` (`true|false`, auto-seeded `true` once for upgraded installs with existing data or client configs)
8. **`memory_recall_stats`**: `memory_id`, `recall_count`, `last_recalled_at`, `clients_json` — lightweight cross-agent recall telemetry incremented only when `SessionStart`, `UserPromptSubmit`/`PreInvocation`, `memory_search`, or `memory_get` serves a memory.
9. **`memory_embeddings_meta`**: `memory_rowid`, `model_sig`, `embedded_at` — isolates KNN search and semantic graph edges (`src/db/graph.rs`) to vectors produced by the active embedding model signature (`<mode>:<model>:384`) and drives background backfill of stale rows.

---

## 4. Client Integrations & CLI Setup

Every connect operation generates a dry-run diff preview, writes timestamped backups to `~/.0x1-memory/backups/`, and supports clean 1-click disconnect/rollback.

| Client | MCP Wiring | Hook Wiring | Special Handling |
| :--- | :--- | :--- | :--- |
| **Claude Code** | `~/.claude.json` → `mcpServers["0x1-memory"] = { "type": "http", "url": "http://127.0.0.1:10101/mcp" }` | `~/.claude/settings.json` → `SessionStart`, `UserPromptSubmit`, `PostToolUse` (`Edit\|Write\|MultiEdit\|Bash`), `PreCompact`, `Stop`, `SessionEnd` | Auto-inherited inside T3 Code. Outputs `hookSpecificOutput.additionalContext`. |
| **Codex CLI / App** | `~/.codex/config.toml` (`toml_edit`) → `[mcp_servers.0x1_memory]` with `url` & per-tool `approval_mode = "approve"` for read tools | `~/.codex/hooks.json` (`[features] hooks = true`) with static command `<abs-bin> hook codex` | Auto-inherited inside T3 Code. **Never** emits top-level `systemMessage`. Onboarding guides user to run `/hooks` once for SHA-256 trust. |
| **Antigravity** | Atomic plugin `~/.gemini/config/plugins/0x1-memory/` (`plugin.json`, `mcp_config.json`, root `hooks.json`, `rules/AGENTS.md`) | `SessionStart`, `PreInvocation`, `PostToolUse` (`run_command\|write_file\|edit_file`), `Stop` | Outputs camelCase `injectSteps[{systemMessage:{systemMessage}}]` (`metadata` omitted: Antigravity's hook caller panics on string values in `metadata`). Deduplicates `PreInvocation` by `(conversationId, lastUserInput)`. |
| **Hosts (T3 Code, Orca)** | Inherited for Claude & Codex | None: the Daemon never reads a Host's storage | Antigravity inside T3 Code, and Orca's Antigravity chat with a non-Google sign-in, run with a private `GEMINI_HOME` and are not captured (`docs/research/client-integrations.md` §4.5). |
| **Universal MCP** | Copy-paste JSON/TOML for Streamable HTTP (`http://127.0.0.1:10101/mcp`) + `0x1-memory mcp-stdio` fallback | N/A | Works with Cursor, Windsurf, OpenCode, Zed, Cline, etc. |

---

## 5. MCP Tool Surface (5 Compact Tools)

Total tool definition footprint kept under ~550 tokens:

1. **`memory_search(query, project?, scope?, type?, client?, limit?)`** — Hybrid FTS5 + vector search returning compact rows (`id`, `title`, `summary`, `type`, `source_client`, `status`, `updated_at`, `score`, and `possibly_outdated` when it has **Corrections**).
2. **`memory_get(ids[])`** — Fetches full `content`, `files`, and `tags` for specific memory IDs.
3. **`memory_timeline(memory_id, before?, after?)`** — Returns chronological neighboring memories around an anchor ID.
4. **`memory_save(title, summary, content, type, scope?, project?, files?, tags?, supersedes_id?)`** — Explicitly stores a curated memory (and optionally supersedes an older memory).
5. **`memory_update(id, status?, title?, summary?, content?, superseded_by?, dismiss_correction_by?)`** — Pin, edit, archive, or supersede an existing memory, or remove a wrong Correction.

---

## 6. Embedded Web UI (1 SPA, Onboarding + 4 Dashboard Pages)

0. **Onboarding (`/onboarding`)**: Distraction-free 4-step first-run flow (Welcome → AI Clients with combined diff preview → Memory Engine → Ready with opt-in Auto-Start toggle). Auto-skipped once for upgraded users; re-runnable anytime.
1. **Live Stream (`/`)**: Split 2-column Activity Console — left column shows real-time SSE cross-agent memories grouped by Day/Session/Flat with clickable tags/files and drawer inspection + **Live Token & Cost Meter**; right collapsible **Pipeline Rail** shows active/recent sessions with 1-click `Distill now` / `Flush pending` and a pauseable, aggregated **Live Event Tail**.
2. **Memories (`/memories`)**: True backend hybrid search (FTS5 + vector), multi-axis grouping (`Project` / `Type` / `Session` / `File` / `Tag` / `Flat`), recall-hit sorting, interactive Canvas 2D + `d3-force` **Graph Map** with zero-LLM derived edges, a unified **Right Inspector Drawer** (edit, supersession lineage, timeline, 1-hop SVG neighborhood), and a **Briefing Preview** modal with token budget breakdown and progressive disclosure savings.
3. **Connections (`/connections`)**: Auto-detected client cards with live heartbeat status, Port Mismatch detection & 1-click Reconnect, dry-run diff preview before connect, 1-click Connect/Disconnect/Test Ping, Codex `/hooks` 1-step callout, and Universal MCP snippet.
4. **Engine & Budget (`/engine`)**: Active provider and UTC-day usage, provider and model draft settings, a synthetic distillation test, independent limits, search and briefing controls, and storage and recovery settings. The usage ledger records distillation, API embeddings, and tests. Daemon controls cover updates, login Auto-Start, and confirmed shutdown.

---

## 7. CLI Commands

- `0x1-memory` / `0x1-memory start [--port 10101] [--open]` — Start detached background Daemon (`~/.0x1-memory/daemon.pid` + `daemon.log`), idempotent if already running, and optionally open Onboarding/Web UI.
- `0x1-memory stop [--port 10101]` — Stop the background Daemon cleanly (tears down active SSE streams immediately).
- `0x1-memory restart [--port 10101] [--open]` — Restart the background Daemon.
- `0x1-memory logs [-n 50]` — Print recent lines from `~/.0x1-memory/daemon.log`.
- `0x1-memory autostart <enable|disable|status>` — Opt-in login Auto-Start (`launchd` on macOS, `systemd --user` on Linux).
- `0x1-memory serve [--port 10101] [--open] [--foreground]` — Run Daemon in foreground (HTTP API + MCP + SSE + embedded Web UI + background distillation worker).
- `0x1-memory setup [--client all|claude-code|codex|antigravity] [--yes]` — CLI Setup with diff preview & backup.
- `0x1-memory status [--json]` — Show Daemon health, Auto-Start, embedding signature coverage, connected/mismatched clients, memory count, and today's token/cost usage (`--json` emits structured output including per-operation ledger stats).
- `0x1-memory hook <claude|codex|antigravity> [event]` — Ultra-fast (<5ms) stdin→HTTP→stdout hook shim with `OX1_MEMORY_INTERNAL=1` recursion guard.
- `0x1-memory mcp-stdio` — Optional stdio MCP bridge forwarding JSON-RPC to the local Daemon (or direct SQLite fallback).
- `0x1-memory search <query> [--explain]` — Quick terminal hybrid search (`--explain` prints FTS5/KNN rank & boost breakdown).
- `0x1-memory backup [--output <path>] [--keep 10] [--list]` — Create or list atomic SQLite `VACUUM INTO` backups (`0600` permissions) with rotation.
- `0x1-memory export -o <path.json|path.jsonl|-> [--project <id>] [--no-recall-stats] [--include-tombstones] [--include-local-only]` — Export portable `schema_version: 1` bundle (excludes `settings`, `raw_events`, `memories_vec`, `client_connections`; re-scrubs secrets).
- `0x1-memory import <path|-> [--dry-run] [--remap-project <old=new>] [--no-backup]` — Create pre-import `VACUUM INTO` snapshot, remap projects by normalized Git `remote_url`, merge memories deterministically (LWW), and let the background worker rebuild vectors.
- `0x1-memory sync init [remote] [--vault-dir <dir>] [--branch main] [--encrypt] [--key-file <path>]` — Initialize per-memory Git vault (`projects/<id>.json[.age]`, `memories/<bucket>/<id>.json[.age]`), rejecting GitHub Gists and public GitHub repos.
- `0x1-memory sync [--pull] [--push] [--dry-run]` — Pull, LWW-merge, materialize dirty records (enforcing `privacy_mode == 'full'` and content-hash dirty tracking), and push.
- `0x1-memory sync keygen [--import <path>] [--force]` / `sync verify` / `sync encrypt <--enable|--disable>` — Manage `age` X25519 keys outside the vault and audit vault integrity, decryption, secret redaction, and privacy gates.

### Project retrospectives

`0x1-memory ruminate` and `0x1-memory meditate` run on demand from the current project. Both read one SQLite snapshot through the read-only profile opener. They require a known project ID with `full` privacy because the output can enter an agent's context. They exclude global and other projects' memories. Neither command starts the Daemon, reads transcript directories, makes provider calls, records Recall, or changes event state. The `memory_search` description advertises the CLI commands without adding MCP access to Raw Events.

- **Ruminate** samples the latest 500 retained, non-discarded prompts. It filters host messages and skips exact matches in uncorrected active or pinned notes. Topics need at least two shared substantive words covering two thirds of the larger vocabulary and two distinct sessions. Each includes up to three examples and two related memories. `feedback` separately samples up to five single-session prompts with English or Indonesian preference cues. Shared words can hide opposite directions or changed values. Verify before acting.
- **Meditate** compares active and pinned notes. It links Corrections to live in-project sources, groups equal summary and body text, and flags matching titles. One representative per group anchors comparisons, preferring pins then recent notes. The `review` sample adds up to five unpaired notes, prioritizing pins and frequently recalled ones. Only the user settles a questioned pin.

Each report shows at most ten groups or pairs. Check `omitted` and, for Ruminate, `more_prompts` before drawing conclusions. The concepts come from [poteto/brainmaxxing](https://github.com/poteto/brainmaxxing) (MIT, © 2026 Lauren Tan). The local queries and review heuristics are implemented independently.

---

## 8. Backup, Portable Export & Encrypted Cross-Device Sync

Designed around the findings in [`docs/research/backup-export-sync.md`](research/backup-export-sync.md):

1. **Local Atomic Backups:** Never copy an active WAL database via `cp`; snapshots always use SQLite `VACUUM INTO` into `~/.0x1-memory/backups/` with owner-only (`0600`) file permissions.
2. **Portable Migration (`schema_version: 1`):** Exports clean JSON or JSONL containing `projects` (without machine-specific `root_paths_json`), re-scrubbed `memories`, and optional `recall_stats`. Imported memories immediately populate `memories_fts` via triggers and automatically backfill local embeddings (`memories_missing_embeddings`).
3. **Private Git Vault + Optional `age` E2EE:** Sync uses a dual-layer vault with 1 file per memory ID (`mem_<uuid_v7>`) so concurrent devices create zero structural Git merge conflicts, while Last-Write-Wins (`updated_at` + deterministic tie-breakers) resolves simultaneous edits to the same memory. Projects with `local_only`/`paused`/`private` privacy are hard-excluded, public GitHub repos and Gists are blocked, and enabling `--encrypt` wraps each record file with X25519 `age` (`*.json.age`) with the private key kept outside the vault.
