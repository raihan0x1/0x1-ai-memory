# Service-manager supervision, coalition isolation, and supervised restart handoff

We delegate background **Daemon** startup, restarts, and self-updates to the active OS service manager (`launchd` on macOS, `systemd --user` on Linux) whenever **Auto-Start** is enabled on the target port, instead of spawning a grandchild inside the caller's process coalition.

## Context

- On macOS, calling `setpgid(0, 0)` (`process_group(0)`) detaches from the terminal process group but leaves the child inside the spawning GUI app's App Coalition (`Claude.app`, `Antigravity`, `Ghostty`, `Orca`, etc.). When that GUI app quits or is force-quit, macOS terminates all subordinate processes in its coalition with `SIGTERM`, killing the Daemon even though `com.0x1.memory.plist` is enabled.
- Under `launchd` (`KeepAlive: { SuccessfulExit: false }`) or `systemd --user` (`KillMode=control-group`), spawning the new binary as a child during self-update and exiting `0` causes the supervisor to kill the newly spawned child and leave the Daemon stopped.
- The binary crate target is `0x1_memory` (`[[bin]] name = "0x1-memory"`), so a default tracing filter of `ox1_memory=info` silently dropped lifecycle logs emitted from `src/main.rs`.

## Decision

1. **Delegate `start`, `restart`, and local installs to `AutoStartManager::try_start_managed()`**:
   - When **Auto-Start** is enabled, the binary is not a dev build (`target/debug` or `target/release`), and the configured service port matches, `0x1-memory start` starts/restarts via `launchctl bootstrap` / `launchctl kickstart -k -p` (`ThrottleInterval = 2` in the plist) on macOS or `systemctl --user restart` on Linux.
   - `AutoStartManager::enable()` loads the macOS LaunchAgent (`launchctl bootstrap`) if not yet loaded; `AutoStartManager::disable()` runs `launchctl bootout` only when `current_service_supervisor() != Some("launchd")` so toggling Auto-Start off from the Web UI never kills the active HTTP server mid-response.
2. **Exit non-zero (`SELF_UPDATE_RESTART_EXIT_CODE = 75`) for supervised self-updates**:
   - When `current_service_supervisor()` is `Some("launchd" | "systemd")`, `UpdateManager::start_self_update()` skips spawning a child binary and exits with code `75`, triggering the supervisor to launch the newly replaced binary in a clean service coalition.
3. **Log lifecycle transitions and expose supervision status**:
   - `run_serve()` configures `ox1_memory=info,0x1_memory=info,tower_http=warn` and emits `Daemon started` / `Daemon stopped` (`reason = SIGTERM | SIGINT | api_or_update | self_update_restart`, `exit_code`) under `target: "ox1_memory::daemon"`.
   - `/health`, `/api/daemon`, `0x1-memory start`, and `0x1-memory status` report `pid` and `supervisor` (and warn when running unmanaged despite Auto-Start being enabled).

## Consequences

- Supervised Daemons survive parent GUI app quits/force-quits and auto-restart on unexpected crashes while respecting clean `0x1-memory stop` (exit `0`).
- Unmanaged fallback (`spawn_background`) remains available when Auto-Start is disabled or for dev builds, with explicit unmanaged warnings in CLI status.
- Installed Mach-O binaries on Apple Silicon must still be replaced atomically via a same-directory temp file and `mv -f` / `rename` (never in-place `cp`) to preserve kernel code-signature validation (`Taskgated Invalid Signature`).
