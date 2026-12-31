use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use ox1_memory::backup::{
    ExportFormat, ExportOptions, ImportOptions, create_backup, export_portable_bundle,
    import_portable_bundle, list_backups, parse_portable_payload, parse_remap_args,
    restore_hint_for_backup, serialize_bundle, write_bundle_to_path,
};
use ox1_memory::config::{AppPaths, DEFAULT_PORT};
use ox1_memory::connectors::ConnectorManager;
use ox1_memory::daemon::{
    AutoStartManager, SELF_UPDATE_RESTART_EXIT_CODE, current_service_supervisor, daemon_is_healthy,
    daemon_needs_upgrade, fetch_daemon_health, fetch_onboarding_completed, format_pid_entry,
    parse_pid_entry, read_log_tail, spawn_background, stop_daemon,
};
use ox1_memory::db::MemoryDb;
use ox1_memory::distill::spawn_distill_worker_with_shutdown;
use ox1_memory::embed::{Embedder, active_embedding_signature};
use ox1_memory::hooks::HookState;
use ox1_memory::llm::MemoryLlmClient;
use ox1_memory::mcp::handle_rpc;
use ox1_memory::models::{MemoryHit, SearchExplain, SearchFilter, StreamEvent};
use ox1_memory::profile::{
    apply_profile_and_stale_rules, format_dry_run_report, parse_stale_rules,
    plan_profile_apply_readonly, read_profile_readonly,
};
use ox1_memory::server::{AppState, build_router};
use ox1_memory::sync::{
    SyncConfigPatch, SyncInitOptions, SyncRunOptions, VaultSync, ensure_key_outside_vault,
    generate_age_key, import_age_key, init_sync, inspect_sync_status, load_sync_config, run_sync,
    update_sync_config, verify_vault,
};
use ox1_memory::updater::UpdateManager;
use serde_json::{Value, json};
use std::io::{self, BufRead, Read, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, watch};

#[derive(Parser)]
#[command(
    name = "0x1-memory",
    version,
    about = "Local-first, anti-drain cross-agent AI memory (Claude Code, Codex, Antigravity)"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
enum AutoStartAction {
    Enable,
    Disable,
    Status,
}

#[derive(Subcommand)]
enum ProfileSubcommand {
    /// Preview (default read-only dry-run) or apply a global profile and stale rules
    Apply {
        /// Path to file containing the profile block
        #[arg(long)]
        profile_file: Option<PathBuf>,
        /// Path to stale rules file (`<text match> | <date> | <reason>` per line)
        #[arg(long)]
        stale_file: Option<PathBuf>,
        /// Target SQLite database path (defaults to data dir memory.db)
        #[arg(long)]
        db: Option<PathBuf>,
        /// Write changes to the database (default is strictly read-only dry-run)
        #[arg(long)]
        apply: bool,
    },
}

#[derive(Subcommand)]
enum SyncSubcommand {
    /// Initialize cross-device vault directory and optional private Git remote / age encryption
    Init {
        /// Private Git repository URL or local bare path (omit for local vault directory only)
        remote: Option<String>,
        #[arg(long)]
        vault_dir: Option<PathBuf>,
        #[arg(long, default_value = "main")]
        branch: String,
        /// Enable per-file age X25519 end-to-end encryption (*.json.age)
        #[arg(long)]
        encrypt: bool,
        /// Path for the age private identity key (must stay outside the vault directory)
        #[arg(long)]
        key_file: Option<PathBuf>,
        /// Include recall counts in synced files (off by default to reduce commit churn)
        #[arg(long)]
        include_recall_stats: bool,
    },
    /// Show sync vault configuration, file counts, and key status
    Status,
    /// Verify vault manifest, decryption, secret redaction, and privacy gates
    Verify,
    /// Generate a new age key (or import an existing secret key with --import)
    Keygen {
        #[arg(long, short = 'o')]
        output: Option<PathBuf>,
        /// Overwrite an existing key file at the target path
        #[arg(long)]
        force: bool,
        /// Import an existing age identity file instead of generating a fresh keypair
        #[arg(long)]
        import: Option<PathBuf>,
    },
    /// Enable or disable per-file age encryption on an initialized sync vault
    Encrypt {
        #[arg(long)]
        enable: bool,
        #[arg(long)]
        disable: bool,
        #[arg(long)]
        key_file: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum Commands {
    /// Start the Daemon in the background (default when run with no subcommand)
    Start {
        #[arg(long, env = "OX1_MEMORY_PORT", default_value_t = DEFAULT_PORT)]
        port: u16,
        /// Open the localhost Web UI in the default browser once healthy
        #[arg(long)]
        open: bool,
    },
    /// Stop the running background Daemon cleanly
    Stop {
        #[arg(long, env = "OX1_MEMORY_PORT", default_value_t = DEFAULT_PORT)]
        port: u16,
    },
    /// Restart the background Daemon
    Restart {
        #[arg(long, env = "OX1_MEMORY_PORT", default_value_t = DEFAULT_PORT)]
        port: u16,
        /// Open the localhost Web UI in the default browser after restart
        #[arg(long)]
        open: bool,
    },
    /// Show recent Daemon log output from ~/.0x1-memory/daemon.log
    Logs {
        #[arg(long, short = 'n', default_value_t = 50)]
        lines: usize,
    },
    /// Manage opt-in OS login Auto-Start (macOS launchd / Linux systemd --user)
    Autostart {
        #[arg(value_enum)]
        action: AutoStartAction,
        #[arg(long, env = "OX1_MEMORY_PORT", default_value_t = DEFAULT_PORT)]
        port: u16,
    },
    /// Run the Daemon in the foreground (for debugging, launchd, or systemd)
    Serve {
        #[arg(long, env = "OX1_MEMORY_PORT", default_value_t = DEFAULT_PORT)]
        port: u16,
        /// Open the localhost Web UI in the default browser on startup
        #[arg(long)]
        open: bool,
        /// Explicit foreground flag (default behavior of `serve`)
        #[arg(long, default_value_t = true)]
        foreground: bool,
        /// Hidden handoff wait window (ms) while an older Daemon releases the port
        #[arg(long, hide = true, default_value_t = 0)]
        wait_port_ms: u64,
    },
    /// CLI Setup: auto-detect and connect Claude Code, Codex, Antigravity, and OpenCode from terminal
    Setup {
        /// Target client (all, claude-code, codex, antigravity, opencode)
        #[arg(long, default_value = "all")]
        client: String,
        #[arg(long, env = "OX1_MEMORY_PORT", default_value_t = DEFAULT_PORT)]
        port: u16,
        /// Apply changes without interactive confirmation prompt
        #[arg(long)]
        yes: bool,
        /// Disconnect instead of connect
        #[arg(long)]
        disconnect: bool,
    },
    /// Show Daemon status, Auto-Start, connected AI clients, memory count, and usage
    Status {
        #[arg(long, env = "OX1_MEMORY_PORT", default_value_t = DEFAULT_PORT)]
        port: u16,
        /// Emit structured JSON summary (including embedding & per-operation stats)
        #[arg(long)]
        json: bool,
    },
    /// Ultra-fast (<5ms) lifecycle hook shim called by Claude Code, Codex, Antigravity, or OpenCode
    Hook {
        /// Client name (claude, codex, antigravity, opencode)
        client: String,
        /// Optional event name override (e.g. SessionStart, Stop)
        event: Option<String>,
        #[arg(long, env = "OX1_MEMORY_PORT", default_value_t = DEFAULT_PORT)]
        port: u16,
    },
    /// Optional stdio JSON-RPC MCP server fallback for clients without Streamable HTTP
    McpStdio {
        #[arg(long, env = "OX1_MEMORY_PORT", default_value_t = DEFAULT_PORT)]
        port: u16,
    },
    /// Quick hybrid search from the terminal
    Search {
        query: String,
        #[arg(long, default_value_t = 10)]
        limit: usize,
        /// Show FTS5/KNN rank & boost breakdown per match
        #[arg(long)]
        explain: bool,
        /// Include stale/archived/superseded memories in search results
        #[arg(long)]
        include_stale: bool,
        #[arg(long, env = "OX1_MEMORY_PORT", default_value_t = DEFAULT_PORT)]
        port: u16,
    },
    /// Find recurring requests across this project's retained sessions (read-only JSON)
    Ruminate,
    /// Compare active project memories and surface unresolved corrections (read-only JSON)
    Meditate,
    /// Print the global profile block (strictly read-only) or apply profile & stale rules
    Profile {
        #[command(subcommand)]
        action: Option<ProfileSubcommand>,
        /// Target SQLite database path (defaults to data dir memory.db)
        #[arg(long)]
        db: Option<PathBuf>,
    },
    /// Create or list atomic SQLite VACUUM INTO backups
    Backup {
        /// Destination file path (defaults to ~/.0x1-memory/backups/memory.db.manual-<UTC>.backup)
        #[arg(long, short = 'o')]
        output: Option<PathBuf>,
        /// Number of managed automatic/manual backups to retain
        #[arg(long, default_value_t = 10)]
        keep: usize,
        /// List existing backups instead of creating a new one
        #[arg(long)]
        list: bool,
    },
    /// Export memories & projects to a portable schema v1 JSON or JSONL bundle
    Export {
        /// Output path (.json / .jsonl) or `-` for stdout
        #[arg(long, short = 'o')]
        output: PathBuf,
        /// Force format: json or jsonl (otherwise inferred from output extension)
        #[arg(long)]
        format: Option<String>,
        /// Export only a single project ID
        #[arg(long)]
        project: Option<String>,
        /// Omit memory_recall_stats from the portable bundle
        #[arg(long)]
        no_recall_stats: bool,
        /// Include soft-deleted memory tombstones
        #[arg(long)]
        include_tombstones: bool,
        /// Allow including local_only projects in a manual local export file
        #[arg(long)]
        include_local_only: bool,
    },
    /// Import memories & projects from a portable schema v1 JSON or JSONL file (or `-` for stdin)
    Import {
        /// Input .json/.jsonl file path or `-` for stdin
        path: PathBuf,
        /// Preview merge outcome without writing to memory.db
        #[arg(long)]
        dry_run: bool,
        /// Remap an unlinked project (`old_proj_id=new_proj_id`, repeatable)
        #[arg(long = "remap-project")]
        remap_project: Vec<String>,
        /// Skip creating a pre-import VACUUM INTO safety snapshot
        #[arg(long)]
        no_backup: bool,
    },
    /// Sync memories across devices via an encrypted or plaintext Git/GitHub vault
    Sync {
        #[command(subcommand)]
        action: Option<SyncSubcommand>,
        /// Pull remote vault updates into local memory.db
        #[arg(long)]
        pull: bool,
        /// Push local eligible memories into the sync vault
        #[arg(long)]
        push: bool,
        /// Preview pull/push operations without modifying DB, vault, or remote
        #[arg(long)]
        dry_run: bool,
        /// Remap an unlinked project during pull (`old_proj_id=new_proj_id`, repeatable)
        #[arg(long = "remap-project")]
        remap_project: Vec<String>,
    },
}

fn main() -> Result<()> {
    // UNIVERSAL RECURSION GUARD (<1ms): prevents infinite loops if opt-in CLI providers run.
    if std::env::var("OX1_MEMORY_INTERNAL").as_deref() == Ok("1") {
        println!("{{}}");
        return Ok(());
    }

    let cli = Cli::parse();
    let default_port = std::env::var("OX1_MEMORY_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_PORT);
    let command = cli.command.unwrap_or(Commands::Start {
        port: default_port,
        open: true,
    });

    // Fast path for `hook`: zero tokio runtime overhead, pure blocking HTTP POST (<5ms)!
    if let Commands::Hook {
        client,
        event,
        port,
    } = command
    {
        return run_hook_fast(&client, event.as_deref(), port);
    }

    // Strictly read-only path for `profile` (and dry-run `profile apply`): never creates dirs or starts tokio.
    if let Commands::Profile { action, db } = command {
        return run_profile_cmd(action, db);
    }
    if let Commands::Ruminate | Commands::Meditate = command {
        let mut conn = ox1_memory::profile::open_sqlite_readonly(&AppPaths::resolve()?.db_path)?;
        let review = ox1_memory::db::Retrospective::current(&mut conn)?;
        let report = if matches!(command, Commands::Ruminate) {
            review.ruminate()?
        } else {
            review.meditate()?
        };
        println!("{report}");
        return Ok(());
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let exit_code = rt.block_on(async_main(command))?;
    drop(rt);
    if exit_code != 0 {
        std::process::exit(i32::from(exit_code));
    }
    Ok(())
}

/// Ultra-fast synchronous hook shim: reads stdin JSON, posts to local daemon with 1.5s timeout.
/// Fails open (`{}`) if daemon is stopped so coding agents are NEVER blocked.
fn run_hook_fast(client: &str, event: Option<&str>, port: u16) -> Result<()> {
    let mut stdin_buf = String::new();
    let _ = io::stdin().read_to_string(&mut stdin_buf);
    let mut payload: Value = if stdin_buf.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(&stdin_buf).unwrap_or_else(|_| json!({ "raw": stdin_buf }))
    };
    if let (Some(host), Some(obj)) = (
        ox1_memory::hooks::detect_host(|k| std::env::var(k).ok()),
        payload.as_object_mut(),
    ) {
        obj.insert("ox1_host".into(), host.into());
    }

    let url = match event {
        Some(ev) if !ev.is_empty() => {
            format!("http://127.0.0.1:{port}/v1/hooks/{client}?event={ev}")
        }
        _ => format!("http://127.0.0.1:{port}/v1/hooks/{client}"),
    };

    let http = reqwest::blocking::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_millis(250))
        .timeout(Duration::from_millis(1800))
        .build();

    if let Ok(c) = http
        && let Ok(resp) = c.post(&url).json(&payload).send()
        && resp.status().is_success()
        && let Ok(text) = resp.text()
        && !text.trim().is_empty()
    {
        println!("{text}");
        return Ok(());
    }

    println!("{{}}");
    Ok(())
}

async fn async_main(cmd: Commands) -> Result<u8> {
    let paths = AppPaths::resolve()?;
    paths.ensure_dirs()?;

    match cmd {
        Commands::Start { port, open } => run_start(paths, port, open).await?,
        Commands::Stop { port } => run_stop(paths, port).await?,
        Commands::Restart { port, open } => {
            let _ = stop_daemon(&paths, port).await?;
            run_start(paths, port, open).await?;
        }
        Commands::Logs { lines } => run_logs(paths, lines)?,
        Commands::Autostart { action, port } => run_autostart(paths, action, port)?,
        Commands::Serve {
            port,
            open,
            foreground: _,
            wait_port_ms,
        } => return run_serve(paths, port, open, wait_port_ms).await,
        Commands::Setup {
            client,
            port,
            yes,
            disconnect,
        } => run_setup(paths, &client, port, yes, disconnect)?,
        Commands::Status { port, json } => run_status(paths, port, json).await?,
        Commands::McpStdio { port } => run_mcp_stdio(paths, port).await?,
        Commands::Search {
            query,
            limit,
            explain,
            include_stale,
            port,
        } => run_search(paths, &query, limit, explain, include_stale, port).await?,
        Commands::Profile { .. } | Commands::Ruminate | Commands::Meditate => unreachable!(),
        Commands::Backup { output, keep, list } => run_backup(paths, output, keep, list)?,
        Commands::Export {
            output,
            format,
            project,
            no_recall_stats,
            include_tombstones,
            include_local_only,
        } => run_export(
            paths,
            output,
            format,
            project,
            no_recall_stats,
            include_tombstones,
            include_local_only,
        )?,
        Commands::Import {
            path,
            dry_run,
            remap_project,
            no_backup,
        } => run_import(paths, path, dry_run, remap_project, no_backup)?,
        Commands::Sync {
            action,
            pull,
            push,
            dry_run,
            remap_project,
        } => run_sync_cmd(paths, action, pull, push, dry_run, remap_project).await?,
        Commands::Hook { .. } => unreachable!(),
    }
    Ok(0)
}

fn web_ui_url(base_url: &str, onboarding_done: bool) -> String {
    if onboarding_done {
        base_url.to_string()
    } else {
        format!("{base_url}/onboarding")
    }
}

async fn run_start(paths: AppPaths, port: u16, open_browser: bool) -> Result<()> {
    let base_url = format!("http://127.0.0.1:{port}");
    let current_ver = env!("CARGO_PKG_VERSION");
    let home = dirs::home_dir().context("Home directory unavailable")?;
    let bin_path =
        std::env::current_exe().context("Could not resolve 0x1-memory executable path")?;
    let autostart =
        AutoStartManager::for_current_os(home, bin_path.clone(), paths.log_path.clone(), port);

    if let Some(health) = fetch_daemon_health(port).await {
        if !daemon_needs_upgrade(health.version.as_deref(), current_ver) {
            let onboarding_done = fetch_onboarding_completed(port).await.unwrap_or(true);
            let open_url = web_ui_url(&base_url, onboarding_done);
            println!("0x1-ai-memory Daemon v{current_ver} is already running on {base_url}");
            if autostart.status().enabled && health.supervisor.is_none() {
                println!(
                    "  Note   : Daemon is running unmanaged (not via launchd/systemd). Run `0x1-memory restart` to hand off supervision."
                );
            }
            println!("  Web UI : {open_url}");
            if open_browser {
                open_in_browser(&open_url);
            }
            return Ok(());
        }
        let old_ver = health.version.as_deref().unwrap_or("unknown");
        println!("Upgrading running Daemon on {base_url} (v{old_ver} -> v{current_ver})...");
        let _ = stop_daemon(&paths, port).await?;
        if daemon_is_healthy(port).await {
            anyhow::bail!(
                "Daemon v{old_ver} is still listening on port {port} after stop attempt; run `0x1-memory stop` or kill its PID and retry"
            );
        }
    }

    let (pid, supervisor) = match autostart.try_start_managed(&paths).await? {
        Some((pid, sup)) => (pid, Some(sup)),
        None => (spawn_background(&paths, &bin_path, port).await?, None),
    };
    let onboarding_done = fetch_onboarding_completed(port).await.unwrap_or(false);
    let open_url = web_ui_url(&base_url, onboarding_done);

    if let Some(sup) = supervisor {
        println!("0x1-ai-memory Daemon running via {sup} (pid {pid})");
    } else {
        println!("0x1-ai-memory Daemon running in background (pid {pid})");
    }
    println!("  Web UI : {open_url}");
    println!("  MCP    : {base_url}/mcp");
    println!("  DB     : {}", paths.db_path.display());
    println!("  Logs   : {}", paths.log_path.display());
    println!("  Stop   : 0x1-memory stop");

    if open_browser {
        open_in_browser(&open_url);
    }
    Ok(())
}

async fn run_stop(paths: AppPaths, port: u16) -> Result<()> {
    if stop_daemon(&paths, port).await? {
        println!("0x1-ai-memory Daemon stopped (port {port}).");
    } else {
        println!("0x1-ai-memory Daemon is not running on port {port}.");
    }
    Ok(())
}

fn run_logs(paths: AppPaths, lines: usize) -> Result<()> {
    let tail = read_log_tail(&paths.log_path, lines)?;
    if tail.is_empty() {
        println!("No Daemon logs found at {}.", paths.log_path.display());
    } else {
        println!("{tail}");
    }
    Ok(())
}

fn run_autostart(paths: AppPaths, action: AutoStartAction, port: u16) -> Result<()> {
    let home = dirs::home_dir().context("Home directory unavailable")?;
    let bin_path = std::env::current_exe().unwrap_or_else(|_| "0x1-memory".into());
    let mgr = AutoStartManager::for_current_os(home, bin_path, paths.log_path, port);
    let status = match action {
        AutoStartAction::Enable => mgr.enable()?,
        AutoStartAction::Disable => mgr.disable()?,
        AutoStartAction::Status => mgr.status(),
    };
    println!(
        "Auto-Start : {} (supported={})",
        if status.enabled {
            "ENABLED"
        } else {
            "DISABLED"
        },
        status.supported
    );
    if let Some(p) = status.service_path {
        println!("Service    : {p}");
    }
    println!("Note       : {}", status.note);
    Ok(())
}

async fn run_serve(
    paths: AppPaths,
    port: u16,
    open_browser: bool,
    wait_port_ms: u64,
) -> Result<u8> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "ox1_memory=info,0x1_memory=info,tower_http=warn".into()),
        )
        .init();

    let db = MemoryDb::open(&paths.db_path)?;
    let embedder = Embedder::new(paths.models_dir.clone());
    let settings = db.get_settings().unwrap_or_default();
    if settings.embedding_mode == "local_onnx" {
        embedder.warm_local_async();
    }

    let llm = MemoryLlmClient::new();
    let (events_tx, _) = broadcast::channel::<StreamEvent>(256);
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let (distill, distill_join) = spawn_distill_worker_with_shutdown(
        db.clone(),
        embedder.clone(),
        llm.clone(),
        events_tx.clone(),
        shutdown_rx.clone(),
    );

    let home = dirs::home_dir().context("Home directory unavailable")?;
    let bin_path = std::env::current_exe().unwrap_or_else(|_| "0x1-memory".into());
    let connectors = ConnectorManager::new(
        home.clone(),
        paths.backups_dir.clone(),
        bin_path.clone(),
        port,
    );
    let autostart =
        AutoStartManager::for_current_os(home, bin_path.clone(), paths.log_path.clone(), port);
    let updater = Arc::new(UpdateManager::new(
        db.clone(),
        bin_path,
        paths.data_dir.clone(),
        paths.log_path.clone(),
        port,
        shutdown_tx.clone(),
        events_tx.clone(),
    ));

    // Seed onboarding and version state BEFORE inspect_all saves client_connections so a fresh install isn't misread as an upgrade.
    let has_clients = connectors.has_explicit_client_config();
    let onboarding_done = db.seed_onboarding_if_existing(has_clients).unwrap_or(false);
    let _ = updater.seed_version_state_on_startup(has_clients);
    let _ = connectors.inspect_all(&db);

    let state = AppState {
        db,
        embedder,
        llm,
        distill,
        connectors,
        autostart,
        updater: updater.clone(),
        events_tx,
        shutdown_tx: shutdown_tx.clone(),
        hook_state: HookState::default(),
        balance_cache: Arc::new(tokio::sync::Mutex::new(None)),
        vault_sync: VaultSync::new(),
        port,
        data_dir: paths.data_dir.clone(),
        log_path: paths.log_path.clone(),
    };

    let app = build_router(state);
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let base_url = format!("http://127.0.0.1:{port}");
    let open_url = web_ui_url(&base_url, onboarding_done);

    let listener =
        bind_with_handoff(addr, port, &base_url, open_browser, &open_url, wait_port_ms).await?;
    let Some(listener) = listener else {
        return Ok(0);
    };
    let my_pid = std::process::id();
    let _ = tokio::fs::write(&paths.pid_path, format_pid_entry(my_pid, port)).await;
    updater
        .clone()
        .spawn_background_checker(shutdown_tx.subscribe());
    tracing::info!(
        target: "ox1_memory::daemon",
        pid = my_pid,
        port,
        version = env!("CARGO_PKG_VERSION"),
        supervisor = current_service_supervisor().unwrap_or("none"),
        "Daemon started"
    );

    println!("0x1-ai-memory Daemon listening on {base_url}");
    println!("  Web UI : {open_url}");
    println!("  MCP    : {base_url}/mcp");
    println!("  DB     : {}", paths.db_path.display());

    if open_browser {
        open_in_browser(&open_url);
    }

    let shutdown_signal = Arc::new(std::sync::atomic::AtomicU8::new(0));
    let sig_tx = shutdown_tx.clone();
    let sig_code = shutdown_signal.clone();
    tokio::spawn(async move {
        let sig_name = wait_for_shutdown_signal().await;
        let code = if sig_name == "SIGTERM" { 1 } else { 2 };
        sig_code.store(code, std::sync::atomic::Ordering::Release);
        tracing::info!(
            target: "ox1_memory::daemon",
            pid = my_pid,
            signal = sig_name,
            "Shutting down 0x1-ai-memory cleanly..."
        );
        let _ = sig_tx.send(true);
    });

    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            while !*shutdown_rx.borrow() {
                if shutdown_rx.changed().await.is_err() {
                    break;
                }
            }
        })
        .await?;

    let _ = tokio::time::timeout(Duration::from_secs(5), distill_join).await;

    // Only remove daemon.pid if it still belongs to this process (avoid racing a newly spawned Daemon during self-update).
    if let Ok(raw) = tokio::fs::read_to_string(&paths.pid_path).await
        && parse_pid_entry(&raw).is_some_and(|(pid, _)| pid == my_pid)
    {
        let _ = tokio::fs::remove_file(&paths.pid_path).await;
    }

    let supervisor_restart = updater.should_exit_for_supervisor_restart();
    let reason = if supervisor_restart {
        "self_update_restart"
    } else {
        match shutdown_signal.load(std::sync::atomic::Ordering::Acquire) {
            1 => "SIGTERM",
            2 => "SIGINT",
            _ => "api_or_update",
        }
    };
    let exit_code = if supervisor_restart {
        SELF_UPDATE_RESTART_EXIT_CODE
    } else {
        0
    };
    tracing::info!(
        target: "ox1_memory::daemon",
        pid = my_pid,
        port,
        reason,
        exit_code,
        "Daemon stopped"
    );
    Ok(exit_code)
}

async fn bind_with_handoff(
    addr: SocketAddr,
    port: u16,
    base_url: &str,
    open_browser: bool,
    open_url: &str,
    wait_port_ms: u64,
) -> Result<Option<tokio::net::TcpListener>> {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(wait_port_ms);
    loop {
        match tokio::net::TcpListener::bind(addr).await {
            Ok(l) => return Ok(Some(l)),
            Err(bind_err)
                if bind_err.kind() == std::io::ErrorKind::AddrInUse
                    && wait_port_ms > 0
                    && tokio::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(bind_err) => {
                if let Some(health) = fetch_daemon_health(port).await {
                    if daemon_needs_upgrade(health.version.as_deref(), env!("CARGO_PKG_VERSION")) {
                        let old_ver = health.version.as_deref().unwrap_or("unknown");
                        anyhow::bail!(
                            "Another 0x1-ai-memory Daemon (v{old_ver}) is already listening on {base_url} while this binary is v{}. Run `0x1-memory restart` to reload.",
                            env!("CARGO_PKG_VERSION")
                        );
                    }
                    println!("0x1-ai-memory Daemon is already running on {base_url}");
                    if open_browser {
                        open_in_browser(open_url);
                    }
                    return Ok(None);
                }
                return Err(bind_err).with_context(|| {
                    format!("Failed to bind {addr} (port {port} is in use by another process)")
                });
            }
        }
    }
}

async fn wait_for_shutdown_signal() -> &'static str {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => "SIGINT",
            _ = async {
                if let Some(ref mut s) = sigterm {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => "SIGTERM",
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
        "SIGINT"
    }
}

fn open_in_browser(url: &str) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", url])
        .spawn();
}

fn run_setup(
    paths: AppPaths,
    client_arg: &str,
    port: u16,
    yes: bool,
    disconnect: bool,
) -> Result<()> {
    let db = MemoryDb::open(&paths.db_path)?;
    let home = dirs::home_dir().context("Home directory unavailable")?;
    let bin_path = std::env::current_exe().unwrap_or_else(|_| "0x1-memory".into());
    let mgr = ConnectorManager::new(home, paths.backups_dir.clone(), bin_path, port);

    let conns = mgr.inspect_all(&db)?;
    let targets: Vec<String> = if client_arg == "all" {
        conns
            .iter()
            .filter(|c| c.detected)
            .map(|c| c.client_id.clone())
            .collect()
    } else {
        vec![client_arg.to_string()]
    };

    if targets.is_empty() {
        println!("No supported AI clients detected locally. Use Universal MCP URL:");
        println!("  {}", mgr.mcp_url());
        return Ok(());
    }

    println!(
        "=== 0x1-ai-memory {} ===\n",
        if disconnect {
            "CLI Disconnect"
        } else {
            "CLI Setup"
        }
    );
    for cid in &targets {
        if let Ok(preview) = mgr.preview_connect(cid) {
            if disconnect {
                println!(
                    "[{}] Will remove 0x1-memory MCP/hooks entries (leaving all other settings intact):",
                    preview.display_name
                );
                for f in &preview.target_files {
                    println!("  - {f}");
                }
                println!();
            } else {
                println!("[{}] {}", preview.display_name, preview.summary);
                println!("{}\n", preview.diff_preview);
            }
        }
    }

    if !yes {
        print!(
            "{} {} client(s)? Backups will be saved to {} [y/N]: ",
            if disconnect { "Disconnect" } else { "Connect" },
            targets.len(),
            paths.backups_dir.display()
        );
        io::stdout().flush()?;
        let mut answer = String::new();
        io::stdin().read_line(&mut answer)?;
        if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            println!("Aborted. No files were changed.");
            return Ok(());
        }
    }

    for cid in &targets {
        let res = if disconnect {
            mgr.disconnect(cid, &db)?
        } else {
            mgr.connect(cid, &db)?
        };
        println!(
            "✓ {:<16} connected={} — {}",
            res.display_name, res.connected, res.status_note
        );
        if let Some(hint) = res.manual_step_hint {
            println!("  ↳ Action needed: {hint}");
        }
    }

    Ok(())
}

fn format_daemon_status_label(
    health: Option<&ox1_memory::daemon::DaemonHealth>,
    current_ver: &str,
    outdated: bool,
    autostart_enabled: bool,
) -> String {
    let Some(h) = health else {
        return "STOPPED".to_string();
    };
    if outdated {
        let old = h.version.as_deref().unwrap_or("unknown");
        return format!(
            "RUNNING v{old} [OUTDATED: binary is v{current_ver} — run `0x1-memory restart`]"
        );
    }
    let ver = h.version.as_deref().unwrap_or(current_ver);
    let sup_note = match h.supervisor.as_deref() {
        Some(sup) => format!("supervised by {sup}"),
        None if autostart_enabled => "unmanaged — run `0x1-memory restart` to hand off".to_string(),
        None => "unmanaged".to_string(),
    };
    format!("RUNNING v{ver} ({sup_note})")
}

async fn run_status(paths: AppPaths, port: u16, json_out: bool) -> Result<()> {
    let db = MemoryDb::open(&paths.db_path)?;
    let settings = db.get_settings()?;
    let emb_label = active_embedding_signature(&settings).unwrap_or_else(|| "fts_only".into());
    let summary = db.usage_summary(&settings, emb_label)?;
    let home = dirs::home_dir().context("Home directory unavailable")?;
    let bin_path = std::env::current_exe().unwrap_or_else(|_| "0x1-memory".into());
    let mgr = ConnectorManager::new(
        home.clone(),
        paths.backups_dir.clone(),
        bin_path.clone(),
        port,
    );
    let autostart =
        AutoStartManager::for_current_os(home, bin_path, paths.log_path.clone(), port).status();
    let conns = mgr.inspect_all(&db)?;

    let health = fetch_daemon_health(port).await;
    let current_ver = env!("CARGO_PKG_VERSION");
    let outdated = health
        .as_ref()
        .is_some_and(|h| daemon_needs_upgrade(h.version.as_deref(), current_ver));
    let sync_cfg = load_sync_config(&db, &paths).ok();

    if json_out {
        let payload = json!({
            "daemon": {
                "running": health.is_some(),
                "port": port,
                "version": health.as_ref().and_then(|h| h.version.clone()),
                "pid": health.as_ref().and_then(|h| h.pid),
                "supervisor": health.as_ref().and_then(|h| h.supervisor.clone()),
                "binary_version": current_ver,
                "outdated": outdated,
            },
            "autostart": autostart,
            "summary": summary,
            "clients": conns,
            "sync": sync_cfg,
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }

    let daemon_label =
        format_daemon_status_label(health.as_ref(), current_ver, outdated, autostart.enabled);

    println!("Daemon     : {daemon_label} (http://127.0.0.1:{port})");
    println!(
        "Auto-Start : {}",
        if autostart.enabled {
            "ENABLED"
        } else if autostart.supported {
            "DISABLED (run `0x1-memory autostart enable`)"
        } else {
            "MANUAL"
        }
    );
    println!(
        "Engine     : {} / {} (Zero silent fallback: ON)",
        summary.active_provider, summary.active_model
    );
    let emb_breakdown = if summary.embeddings_by_sig.is_empty() {
        "none".to_string()
    } else {
        summary
            .embeddings_by_sig
            .iter()
            .map(|e| format!("{}[{}]={}", e.model_sig, e.status, e.count))
            .collect::<Vec<_>>()
            .join(", ")
    };
    println!(
        "Embeddings : {} | {emb_breakdown}",
        summary.embedding_status
    );
    println!(
        "Memories   : {} active across {} project(s) ({} local_only) | {} pending / {} deferred / {} failed raw events",
        summary.total_memories,
        summary.total_projects,
        summary.local_only_projects,
        summary.pending_raw_events,
        summary.deferred_raw_events,
        summary.failed_raw_events
    );
    let token_cap = if summary.daily_token_cap > 0 {
        format!("{} tok", summary.daily_token_cap)
    } else {
        "Unlimited tokens".into()
    };
    let cost_cap = if summary.daily_cost_cap_usd > 0.0 {
        format!("${}", summary.daily_cost_cap_usd)
    } else {
        "Unlimited USD".into()
    };
    println!(
        "Today Cost : {} tokens / ${:.4} (caps: {token_cap} / {cost_cap}, UTC)",
        summary.today_total_tokens, summary.today_cost_usd
    );
    println!(
        "All-Time   : {} tokens / ${:.4} across {} call(s) (30d: {} tok / ${:.4})",
        summary.all_time_total_tokens,
        summary.all_time_cost_usd,
        summary.all_time_calls,
        summary.last_30d_total_tokens,
        summary.last_30d_cost_usd,
    );
    if let Some(ref sync_cfg) = sync_cfg
        && (sync_cfg.enabled || !sync_cfg.remote_url.is_empty())
    {
        let mode = if sync_cfg.encryption_enabled {
            "age E2EE"
        } else {
            "plaintext"
        };
        let remote = if sync_cfg.remote_url.trim().is_empty() {
            "local vault only"
        } else {
            sync_cfg.remote_url.as_str()
        };
        println!("Sync Vault : {remote} ({}, {mode})", sync_cfg.vault_dir);
    }
    println!("\nClients:");
    let mut has_mismatch = false;
    for c in conns {
        if c.port_mismatch {
            has_mismatch = true;
        }
        println!(
            "  - {:<16} detected={:<5} connected={:<5}{} | {}",
            c.display_name,
            c.detected,
            c.connected,
            if c.port_mismatch {
                " [PORT MISMATCH]"
            } else {
                ""
            },
            c.status_note
        );
    }
    if has_mismatch {
        println!(
            "\nAction needed: run `0x1-memory setup` or open http://127.0.0.1:{port}/connections to reconnect mismatched clients."
        );
    }
    Ok(())
}

async fn run_mcp_stdio(paths: AppPaths, port: u16) -> Result<()> {
    let db = MemoryDb::open(&paths.db_path)?;
    let embedder = Embedder::new(paths.models_dir);
    let (events_tx, _) = broadcast::channel::<StreamEvent>(32);
    let daemon_url = format!("http://127.0.0.1:{port}/mcp");
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap_or_default();

    let stdin = io::stdin();
    let mut stdout = io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(req): Result<Value, _> = serde_json::from_str(trimmed) else {
            continue;
        };
        // Forward to live daemon if running (so SSE UI updates stay live), else execute directly on SQLite
        let resp = match http.post(&daemon_url).json(&req).send().await {
            Ok(r) if r.status().is_success() => r.json::<Value>().await.ok(),
            _ => handle_rpc(req, &db, &embedder, &events_tx, Some("mcp-stdio")).await,
        };
        if let Some(reply) = resp {
            writeln!(stdout, "{}", serde_json::to_string(&reply)?)?;
            stdout.flush()?;
        }
    }
    Ok(())
}

fn format_explain_line(score: f64, exp: &SearchExplain) -> String {
    let fts = exp.fts_rank.map_or_else(|| "-".into(), |r| format!("#{r}"));
    let tri = exp
        .trigram_rank
        .map_or_else(|| "-".into(), |r| format!("#{r}"));
    let knn = match (exp.knn_rank, exp.knn_distance) {
        (Some(r), Some(d)) => format!("#{r} (dist={d:.3})"),
        _ => "-".into(),
    };
    let like = exp
        .like_rank
        .map_or_else(|| "-".into(), |r| format!("#{r}"));
    let sig = exp.model_sig.as_deref().unwrap_or("-");
    format!(
        "  explain: score={score:.5} fts={fts} tri={tri} knn={knn} like={like} pin={:.3} rec={:.5} sig={sig}",
        exp.pin_boost, exp.recency_boost
    )
}

fn format_stale_label(h: &MemoryHit) -> String {
    if h.status != "stale" {
        return String::new();
    }
    match (h.stale_at.as_deref(), h.stale_reason.as_deref()) {
        (Some(at), Some(reason)) => format!(" [STALE {at}: {reason}]"),
        (Some(at), None) => format!(" [STALE {at}]"),
        (None, Some(reason)) => format!(" [STALE: {reason}]"),
        (None, None) => " [STALE]".to_string(),
    }
}

fn print_search_hit(h: &MemoryHit, explain: bool) {
    let stale_label = format_stale_label(h);
    println!(
        "[{}|{}|{}] {} — {} ({}){stale_label}",
        h.source_client, h.memory_type, h.status, h.title, h.summary, h.id
    );
    if explain && let Some(ref exp) = h.explain {
        println!("{}", format_explain_line(h.score, exp));
    }
}

fn print_search_results(profile: Option<&str>, hits: &[MemoryHit], explain: bool) {
    if let Some(p) = profile {
        println!("## Profile\n{p}\n");
    }
    if hits.is_empty() {
        println!("No matching memories.");
        return;
    }
    for h in hits {
        print_search_hit(h, explain);
    }
}

async fn try_daemon_search(
    query: &str,
    limit: usize,
    explain: bool,
    include_stale: bool,
    port: u16,
) -> Option<(Option<String>, Vec<MemoryHit>)> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_millis(250))
        .timeout(Duration::from_secs(3))
        .build()
        .ok()?;
    let mut params = vec![("query", query.to_string()), ("limit", limit.to_string())];
    if explain {
        params.push(("explain", "true".into()));
    }
    if include_stale {
        params.push(("include_inactive", "true".into()));
    }
    let resp = client
        .get(format!("http://127.0.0.1:{port}/api/memories"))
        .query(&params)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let val = resp.json::<Value>().await.ok()?;
    let arr = val.get("memories")?.as_array()?;
    let profile = val
        .get("profile")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let hits = arr
        .iter()
        .filter_map(|raw| serde_json::from_value::<MemoryHit>(raw.clone()).ok())
        .collect();
    Some((profile, hits))
}

async fn run_search(
    paths: AppPaths,
    query: &str,
    limit: usize,
    explain: bool,
    include_stale: bool,
    port: u16,
) -> Result<()> {
    // Prefer running daemon for instant hybrid FTS5 + vector search; fallback to direct SQLite FTS5.
    if let Some((profile, hits)) =
        try_daemon_search(query, limit, explain, include_stale, port).await
    {
        print_search_results(profile.as_deref(), &hits, explain);
        return Ok(());
    }

    let db = MemoryDb::open(&paths.db_path)?;
    let profile = db.get_profile()?;
    let hits = db.search_memories(
        &SearchFilter {
            query: Some(query.to_string()),
            limit: Some(limit),
            explain: explain.then_some(true),
            include_inactive: include_stale.then_some(true),
            ..Default::default()
        },
        None,
    )?;
    print_search_results(profile.as_deref(), &hits, explain);
    Ok(())
}

fn run_profile_cmd(action: Option<ProfileSubcommand>, outer_db: Option<PathBuf>) -> Result<()> {
    let default_db = || Ok::<PathBuf, anyhow::Error>(AppPaths::resolve()?.db_path);
    match action {
        None => {
            let db_path = match outer_db {
                Some(p) => p,
                None => default_db()?,
            };
            match read_profile_readonly(&db_path)? {
                Some(profile) => println!("{profile}"),
                None => println!("No profile set."),
            }
            Ok(())
        }
        Some(ProfileSubcommand::Apply {
            profile_file,
            stale_file,
            db,
            apply,
        }) => {
            let db_path = match db.or(outer_db) {
                Some(p) => p,
                None => default_db()?,
            };
            run_profile_apply(db_path, profile_file, stale_file, apply)
        }
    }
}

fn run_profile_apply(
    db_path: PathBuf,
    profile_file: Option<PathBuf>,
    stale_file: Option<PathBuf>,
    apply: bool,
) -> Result<()> {
    if profile_file.is_none() && stale_file.is_none() {
        anyhow::bail!("Provide at least one of --profile-file or --stale-file");
    }
    let profile_text = match profile_file {
        Some(path) => {
            let raw = std::fs::read_to_string(&path)
                .with_context(|| format!("Failed to read profile file at {}", path.display()))?;
            let trimmed = raw.trim().to_string();
            if trimmed.is_empty() {
                anyhow::bail!("Profile file {} is empty", path.display());
            }
            Some(trimmed)
        }
        None => None,
    };
    let rules = match stale_file {
        Some(path) => {
            let raw = std::fs::read_to_string(&path).with_context(|| {
                format!("Failed to read stale rules file at {}", path.display())
            })?;
            parse_stale_rules(&raw)?
        }
        None => Vec::new(),
    };

    if !apply {
        let plan = plan_profile_apply_readonly(&db_path, profile_text.as_deref(), &rules)?;
        print!("{}", format_dry_run_report(&plan, &rules));
        return Ok(());
    }

    let db = MemoryDb::open(&db_path)?;
    let report = apply_profile_and_stale_rules(&db, profile_text.as_deref(), &rules)?;
    println!(
        "Applied changes to {}: profile_written={}, marked_stale={}, skipped={}",
        db_path.display(),
        report.profile_written,
        report.marked_stale,
        report.skipped
    );
    Ok(())
}

fn run_backup(paths: AppPaths, output: Option<PathBuf>, keep: usize, list: bool) -> Result<()> {
    if list {
        let backups = list_backups(&paths.backups_dir)?;
        if backups.is_empty() {
            println!("No backups found in {}", paths.backups_dir.display());
            return Ok(());
        }
        println!("Backups in {}:", paths.backups_dir.display());
        for b in backups {
            println!(
                "  - {:<38} [{:<10}] {:>8} bytes  {}",
                b.filename, b.kind, b.size_bytes, b.created_at
            );
        }
        return Ok(());
    }

    let db = MemoryDb::open(&paths.db_path)?;
    let res = create_backup(&db, &paths.backups_dir, output.as_deref(), "manual", keep)?;
    println!(
        "Backup created: {} ({} bytes, pruned {} old backup(s))",
        res.backup.path, res.backup.size_bytes, res.pruned
    );
    println!(
        "Restore hint  : {}",
        restore_hint_for_backup(std::path::Path::new(&res.backup.path), &paths.db_path)
    );
    Ok(())
}

fn run_export(
    paths: AppPaths,
    output: PathBuf,
    format: Option<String>,
    project: Option<String>,
    no_recall_stats: bool,
    include_tombstones: bool,
    include_local_only: bool,
) -> Result<()> {
    let to_stdout = output == std::path::Path::new("-");
    let fmt = ExportFormat::parse(format.as_deref(), (!to_stdout).then_some(output.as_path()))?;
    let db = MemoryDb::open(&paths.db_path)?;
    let bundle = export_portable_bundle(
        &db,
        &ExportOptions {
            project_id: project,
            include_recall_stats: !no_recall_stats,
            include_tombstones,
            include_local_only,
        },
    )?;

    if to_stdout {
        let payload = serialize_bundle(&bundle, fmt)?;
        print!("{payload}");
        return Ok(());
    }

    write_bundle_to_path(&bundle, &output, fmt)?;
    println!(
        "Exported {} project(s), {} memory/memories, {} recall stat(s) -> {}",
        bundle.projects.len(),
        bundle.memories.len(),
        bundle.recall_stats.len(),
        output.display()
    );
    Ok(())
}

fn run_import(
    paths: AppPaths,
    path: PathBuf,
    dry_run: bool,
    remap_project: Vec<String>,
    no_backup: bool,
) -> Result<()> {
    let raw = if path == std::path::Path::new("-") {
        let mut buf = String::new();
        io::stdin().read_to_string(&mut buf)?;
        buf
    } else {
        std::fs::read_to_string(&path)
            .with_context(|| format!("Failed to read export file at {}", path.display()))?
    };
    let bundle = parse_portable_payload(&raw)?;
    let remap_projects = parse_remap_args(&remap_project)?;
    let db = MemoryDb::open(&paths.db_path)?;
    let report = import_portable_bundle(
        &db,
        &paths.backups_dir,
        &bundle,
        &ImportOptions {
            dry_run,
            remap_projects,
            create_safety_backup: !no_backup,
            backup_kind: "pre-import".into(),
        },
    )?;

    println!(
        "{}Import summary: projects matched={}, created={}; memories inserted={}, updated={}, tombstoned={}, skipped_older={}; recall_stats={}, corrections={}",
        if report.dry_run { "[DRY-RUN] " } else { "" },
        report.projects_matched,
        report.projects_created,
        report.memories_inserted,
        report.memories_updated,
        report.memories_tombstoned,
        report.memories_skipped_older,
        report.recall_stats_merged,
        report.corrections_merged
    );
    if let Some(backup) = report.backup_path {
        println!("Safety backup : {backup}");
    }
    if report.embeddings_queued_hint > 0 {
        println!(
            "Search index  : FTS5 ready immediately; {} memory vector(s) queued for automatic local embedding",
            report.embeddings_queued_hint
        );
    }
    if !report.unmapped_local_projects.is_empty() {
        println!(
            "Unmapped non-Git projects (use --remap-project <old=new> if relocating folders): {}",
            report.unmapped_local_projects.join(", ")
        );
    }
    Ok(())
}

async fn run_sync_cmd(
    paths: AppPaths,
    action: Option<SyncSubcommand>,
    pull: bool,
    push: bool,
    dry_run: bool,
    remap_project: Vec<String>,
) -> Result<()> {
    let db_path = paths.db_path.clone();
    let db = tokio::task::spawn_blocking(move || MemoryDb::open(&db_path)).await??;

    match action {
        Some(SyncSubcommand::Init {
            remote,
            vault_dir,
            branch,
            encrypt,
            key_file,
            include_recall_stats,
        }) => {
            let res = init_sync(
                &db,
                &paths,
                SyncInitOptions {
                    remote_url: remote,
                    vault_dir,
                    branch,
                    encryption_enabled: encrypt,
                    key_file,
                    include_recall_stats,
                },
            )
            .await?;
            println!("Sync initialized:");
            println!("  Vault Dir : {}", res.status.config.vault_dir);
            println!(
                "  Remote    : {}",
                if res.status.config.remote_url.is_empty() {
                    "(local vault only)"
                } else {
                    res.status.config.remote_url.as_str()
                }
            );
            println!("  Visibility: {}", res.remote_visibility);
            println!(
                "  Encryption: {}",
                if res.status.config.encryption_enabled {
                    "enabled (age X25519)"
                } else {
                    "disabled (plaintext JSON)"
                }
            );
            if let Some(key) = res.generated_key {
                println!("\nGenerated NEW age private identity (save this securely off-device):");
                println!("  Key File  : {}", key.key_path);
                println!("  Public Key: {}", key.public_key);
                println!("  Secret Key: {}", key.secret_key);
            }
            Ok(())
        }
        Some(SyncSubcommand::Status) => {
            let st = inspect_sync_status(&db, &paths).await?;
            println!("Sync Enabled : {}", st.config.enabled);
            println!(
                "Vault Dir    : {} (exists={})",
                st.config.vault_dir, st.vault_exists
            );
            println!(
                "Remote       : {} (branch={})",
                if st.config.remote_url.is_empty() {
                    "(none)"
                } else {
                    st.config.remote_url.as_str()
                },
                st.git_branch.as_deref().unwrap_or(&st.config.branch)
            );
            println!(
                "Vault Files  : {} project(s), {} memory/memories ({} encrypted)",
                st.vault_project_files, st.vault_memory_files, st.vault_encrypted_files
            );
            println!(
                "age E2EE     : enabled={}, key_exists={}, key_path={}",
                st.config.encryption_enabled, st.key_exists, st.config.encryption_key_path
            );
            if let Some(pub_k) = st.key_public {
                println!("Public Key   : {pub_k}");
            }
            if let Some(ts) = st.config.last_sync_at {
                println!(
                    "Last Sync    : {ts} ({}) — {}",
                    st.config.last_sync_status.as_deref().unwrap_or("unknown"),
                    st.config.last_sync_message.as_deref().unwrap_or("")
                );
            }
            Ok(())
        }
        Some(SyncSubcommand::Verify) => {
            let rep = verify_vault(&db, &paths).await?;
            println!(
                "Vault Verify : {} (manifest={}, encrypted={}, key={}, projects={}, memories={})",
                if rep.ok { "OK" } else { "FAILED" },
                rep.manifest_present,
                rep.encrypted,
                rep.key_present,
                rep.projects_checked,
                rep.memories_checked
            );
            for issue in &rep.issues {
                println!("  ! {issue}");
            }
            if !rep.ok {
                anyhow::bail!("Vault verification reported {} issue(s)", rep.issues.len());
            }
            Ok(())
        }
        Some(SyncSubcommand::Keygen {
            output,
            force,
            import,
        }) => {
            let cfg = tokio::task::spawn_blocking({
                let db = db.clone();
                let paths = paths.clone();
                move || load_sync_config(&db, &paths)
            })
            .await??;
            let key_path = output.unwrap_or_else(|| PathBuf::from(&cfg.encryption_key_path));
            let vault_dir = PathBuf::from(&cfg.vault_dir);
            if let Some(src_path) = import {
                let raw = tokio::fs::read_to_string(&src_path)
                    .await
                    .with_context(|| {
                        format!("Failed to read age key from {}", src_path.display())
                    })?;
                let kp = key_path.clone();
                let vd = vault_dir.clone();
                let pub_k =
                    tokio::task::spawn_blocking(move || import_age_key(&kp, &vd, &raw)).await??;
                println!(
                    "Imported age identity -> {} (public: {pub_k})",
                    key_path.display()
                );
            } else {
                let kp = key_path.clone();
                let vd = vault_dir.clone();
                let gen_k = tokio::task::spawn_blocking(move || generate_age_key(&kp, &vd, force))
                    .await??;
                println!("Generated age key -> {}", gen_k.key_path);
                println!("  Public Key: {}", gen_k.public_key);
                println!("  Secret Key: {}", gen_k.secret_key);
            }
            Ok(())
        }
        Some(SyncSubcommand::Encrypt {
            enable,
            disable,
            key_file,
        }) => {
            if enable == disable {
                anyhow::bail!("Specify exactly one of --enable or --disable");
            }
            let st = inspect_sync_status(&db, &paths).await?;
            let target_key = key_file
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| st.config.encryption_key_path.clone());
            ensure_key_outside_vault(
                std::path::Path::new(&target_key),
                std::path::Path::new(&st.config.vault_dir),
            )?;
            let updated = update_sync_config(
                &db,
                &paths,
                SyncConfigPatch {
                    enabled: None,
                    vault_dir: None,
                    remote_url: None,
                    branch: None,
                    include_recall_stats: None,
                    encryption_enabled: Some(enable),
                    encryption_key_path: Some(target_key),
                },
            )
            .await?;
            println!(
                "Vault encryption {}: key={}, public={}",
                if updated.config.encryption_enabled {
                    "enabled"
                } else {
                    "disabled"
                },
                updated.config.encryption_key_path,
                updated.key_public.as_deref().unwrap_or("(none)")
            );
            Ok(())
        }
        None => {
            let (do_pull, do_push) = if !pull && !push {
                (true, true)
            } else {
                (pull, push)
            };
            let remap = parse_remap_args(&remap_project)?;
            let rep = run_sync(
                &db,
                &paths,
                SyncRunOptions {
                    pull: do_pull,
                    push: do_push,
                    dry_run,
                    remap_projects: remap,
                },
            )
            .await?;
            println!("{}", rep.message);
            if let Some(imp) = rep.import_report {
                println!(
                    "  Pull merge : inserted={}, updated={}, tombstoned={}, skipped_older={}",
                    imp.memories_inserted,
                    imp.memories_updated,
                    imp.memories_tombstoned,
                    imp.memories_skipped_older
                );
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_subcommand_defaults_to_none_for_one_command_background_start() {
        let cli = Cli::try_parse_from(["0x1-memory"]).unwrap();
        assert!(cli.command.is_none());
    }

    #[test]
    fn parses_daemon_lifecycle_and_autostart_subcommands_with_port_10101() {
        assert!(matches!(
            Cli::try_parse_from(["0x1-memory", "start"])
                .unwrap()
                .command,
            Some(Commands::Start {
                port: 10101,
                open: false
            })
        ));
        assert!(matches!(
            Cli::try_parse_from(["0x1-memory", "stop"]).unwrap().command,
            Some(Commands::Stop { port: 10101 })
        ));
        assert!(matches!(
            Cli::try_parse_from(["0x1-memory", "restart", "--open"])
                .unwrap()
                .command,
            Some(Commands::Restart {
                port: 10101,
                open: true
            })
        ));
        assert!(matches!(
            Cli::try_parse_from(["0x1-memory", "logs", "-n", "25"])
                .unwrap()
                .command,
            Some(Commands::Logs { lines: 25 })
        ));
        assert!(matches!(
            Cli::try_parse_from(["0x1-memory", "serve", "--foreground"])
                .unwrap()
                .command,
            Some(Commands::Serve {
                port: 10101,
                open: false,
                foreground: true,
                wait_port_ms: 0
            })
        ));
        assert!(matches!(
            Cli::try_parse_from(["0x1-memory", "autostart", "enable"])
                .unwrap()
                .command,
            Some(Commands::Autostart {
                action: AutoStartAction::Enable,
                port: 10101
            })
        ));
    }

    #[test]
    fn parses_backup_export_import_and_sync_subcommands() {
        assert!(matches!(
            Cli::try_parse_from(["0x1-memory", "backup", "--list", "--keep", "5"])
                .unwrap()
                .command,
            Some(Commands::Backup {
                output: None,
                keep: 5,
                list: true,
            })
        ));
        assert!(matches!(
            Cli::try_parse_from([
                "0x1-memory",
                "export",
                "-o",
                "out.jsonl",
                "--no-recall-stats"
            ])
            .unwrap()
            .command,
            Some(Commands::Export {
                no_recall_stats: true,
                ..
            })
        ));
        assert!(matches!(
            Cli::try_parse_from([
                "0x1-memory",
                "import",
                "bundle.json",
                "--dry-run",
                "--remap-project",
                "a=b"
            ])
            .unwrap()
            .command,
            Some(Commands::Import {
                dry_run: true,
                no_backup: false,
                ..
            })
        ));
        assert!(matches!(
            Cli::try_parse_from([
                "0x1-memory",
                "sync",
                "init",
                "git@github.com:u/r.git",
                "--encrypt"
            ])
            .unwrap()
            .command,
            Some(Commands::Sync {
                action: Some(SyncSubcommand::Init { encrypt: true, .. }),
                ..
            })
        ));
        assert!(matches!(
            Cli::try_parse_from(["0x1-memory", "sync", "--pull", "--dry-run"])
                .unwrap()
                .command,
            Some(Commands::Sync {
                action: None,
                pull: true,
                push: false,
                dry_run: true,
                ..
            })
        ));
        assert!(matches!(
            Cli::try_parse_from(["0x1-memory", "sync", "verify"])
                .unwrap()
                .command,
            Some(Commands::Sync {
                action: Some(SyncSubcommand::Verify),
                ..
            })
        ));
        assert!(matches!(
            Cli::try_parse_from(["0x1-memory", "sync", "keygen", "--force"])
                .unwrap()
                .command,
            Some(Commands::Sync {
                action: Some(SyncSubcommand::Keygen { force: true, .. }),
                ..
            })
        ));
        assert!(matches!(
            Cli::try_parse_from(["0x1-memory", "sync", "encrypt", "--enable"])
                .unwrap()
                .command,
            Some(Commands::Sync {
                action: Some(SyncSubcommand::Encrypt {
                    enable: true,
                    disable: false,
                    ..
                }),
                ..
            })
        ));
        assert!(matches!(
            Cli::try_parse_from(["0x1-memory", "status", "--json"])
                .unwrap()
                .command,
            Some(Commands::Status { json: true, .. })
        ));
        assert!(matches!(
            Cli::try_parse_from([
                "0x1-memory",
                "search",
                "auth",
                "--explain",
                "--include-stale"
            ])
            .unwrap()
            .command,
            Some(Commands::Search {
                explain: true,
                include_stale: true,
                ..
            })
        ));
        assert!(matches!(
            Cli::try_parse_from(["0x1-memory", "profile"])
                .unwrap()
                .command,
            Some(Commands::Profile { action: None, .. })
        ));
        assert!(matches!(
            Cli::try_parse_from([
                "0x1-memory",
                "profile",
                "apply",
                "--profile-file",
                "docs/drafts/raihan-profile.md",
                "--stale-file",
                "docs/drafts/raihan-stale-rules.txt",
            ])
            .unwrap()
            .command,
            Some(Commands::Profile {
                action: Some(ProfileSubcommand::Apply { apply: false, .. }),
                ..
            })
        ));
        assert!(matches!(
            Cli::try_parse_from([
                "0x1-memory",
                "profile",
                "apply",
                "--profile-file",
                "docs/drafts/raihan-profile.md",
                "--apply",
            ])
            .unwrap()
            .command,
            Some(Commands::Profile {
                action: Some(ProfileSubcommand::Apply { apply: true, .. }),
                ..
            })
        ));
    }
}
