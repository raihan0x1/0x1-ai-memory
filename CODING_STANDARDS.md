# Coding Standards

Judgement-call invariants for code review in `0x1-ai-memory`. Mechanical rules (`clippy.toml`, `string_slice`, shell lint, asset parity, `<RimSelect />`, number `step` validation, leaked secret/IP guard, async blocking `rust:S7487`, POSIX modes `rust:S2612`, launcher fixed system paths, same-origin UI `fetch`, workflow SHA pinning & `--locked`) are enforced automatically by `./scripts/check.sh`, `scripts/sonar-guard.py`, and CI.

## 1. Non-reentrant SQLite `Mutex` discipline (`src/db/`)

`MemoryDb` (`memories.rs`, `search.rs`, `graph.rs`, `sessions.rs`, `usage.rs`, `portable.rs`) guards a single `rusqlite::Connection` behind `std::sync::Mutex`. Never call another `&self` method that locks `self.conn` while a `MutexGuard` is already held (non-reentrant deadlock). Pass `&Connection` into `*_locked` helpers instead.

## 2. Outbound privacy, scrubbing & budget choke-points

Every code path that sends text off-machine — LLM distillation (`src/llm.rs`), API embeddings (`src/embed.rs`), bounded prompt hooks (`src/hooks.rs`), or opt-in CLI subprocesses — must:

- Run `scrub::redact_secrets` **before** persistence, cache lookup, or dispatch.
- Respect project `privacy_mode == "local_only"` / `"paused"` via `is_external_destination()`, `is_local_base_url()`, `is_local_embedding_base_url()`, and `resolve_embedding_api_key()` credential isolation.
- Enforce daily token & USD caps and record every non-cached API attempt (`ok`, `budget_blocked`, `error`) in `usage_ledger`.
- Never silently fall back to another provider or coding-agent subscription when a configured provider fails.

## 3. Safe external client config mutation (`src/connectors/`)

Mutating external AI client configs (`~/.claude*`, `~/.codex*`, `~/.gemini*`, `~/.config/opencode*`) must always:

- Create a timestamped backup before writing.
- Fail safely if an existing config file cannot be parsed as valid JSON/TOML — never overwrite corrupt user config with `{}`.
- Write atomically (write temp file in same directory, then rename).
- Strip or disable recursive hooks/MCP servers when invoking CLI providers (`OX1_MEMORY_INTERNAL=1`, `-c mcp_servers={}`).

## 4. Localhost-only HTTP boundary (`src/server.rs`)

The daemon binds exclusively to `127.0.0.1`. Keep both CORS origin filtering and the `Host`/`Origin` middleware strict to localhost so arbitrary browser pages cannot invoke `/api/*`, `/mcp`, or `/v1/hooks/*` via DNS rebinding or cross-origin requests.

## 5. Embedded Rim UI consistency (`ui/src/`)

- Every data panel handles all 4 states cleanly: `loading`, `empty`, `error`, and `full`.
- Parse backend timestamps as explicit UTC (`Z` suffix) before local formatting.

## 6. Daemon lifecycle & atomic binary replacement (`src/daemon.rs`, `src/updater.rs`, `scripts/`)

- Delegate `start`, `restart`, and local installs to the active OS service manager (`launchd` / `systemd --user`) whenever **Auto-Start** is enabled on the target port, rather than spawning inside the caller GUI app coalition.
- Under `launchd` / `systemd`, self-update must exit with `SELF_UPDATE_RESTART_EXIT_CODE` (`75`) instead of spawning a child process, and `AutoStartManager::disable()` must skip `bootout` when invoked inside the supervised Daemon itself.
- Replace installed binaries atomically via a same-directory temp file and `rename` / `mv -f` (never overwrite Mach-O executables in-place with `cp`).

## 7. Daemon `raw_events` & Client-activity queries (`src/db/`, `ADR-0003`)

- When adding a new Daemon-produced `raw_events.event_type` (stored in the terminal `processed` lifecycle state, e.g. `recall`, `distill_result`, `cache_drop`, `model_switch`), never touch `sessions.last_turn_at` and audit every "Client activity" query (such as `query_handoff_sessions_locked`) so Daemon rows do not masquerade as Client turns.
