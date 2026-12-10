#![deny(clippy::string_slice)]
#![deny(clippy::cognitive_complexity)]

use crate::config::{AppPaths, DEFAULT_PORT, write_atomic_file};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

pub const MACOS_LAUNCHD_LABEL: &str = "com.0x1.memory";
pub const LINUX_SYSTEMD_UNIT: &str = "0x1-memory.service";
pub const SELF_UPDATE_RESTART_EXIT_CODE: u8 = 75;

pub fn current_service_supervisor() -> Option<&'static str> {
    #[cfg(target_os = "macos")]
    {
        if std::env::var("XPC_SERVICE_NAME").ok().as_deref() == Some(MACOS_LAUNCHD_LABEL) {
            return Some("launchd");
        }
    }
    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("INVOCATION_ID").is_some() {
            return Some("systemd");
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AutoStartPlatform {
    MacOs,
    Linux,
    Windows,
    Unsupported,
}

impl AutoStartPlatform {
    pub fn current() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::MacOs
        }
        #[cfg(target_os = "linux")]
        {
            Self::Linux
        }
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            Self::Unsupported
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutoStartStatus {
    pub supported: bool,
    pub enabled: bool,
    pub platform: AutoStartPlatform,
    pub service_path: Option<String>,
    pub note: String,
}

#[derive(Clone)]
pub struct AutoStartManager {
    pub home_dir: PathBuf,
    pub bin_path: PathBuf,
    pub log_path: PathBuf,
    pub port: u16,
    pub platform: AutoStartPlatform,
    invoke_os_tools: bool,
}

impl AutoStartManager {
    pub fn for_current_os(
        home_dir: PathBuf,
        bin_path: PathBuf,
        log_path: PathBuf,
        port: u16,
    ) -> Self {
        Self {
            home_dir,
            bin_path,
            log_path,
            port,
            platform: AutoStartPlatform::current(),
            invoke_os_tools: true,
        }
    }

    pub fn for_testing(
        home_dir: PathBuf,
        bin_path: PathBuf,
        log_path: PathBuf,
        port: u16,
        platform: AutoStartPlatform,
    ) -> Self {
        Self {
            home_dir,
            bin_path,
            log_path,
            port,
            platform,
            invoke_os_tools: false,
        }
    }

    pub fn service_file_path(&self) -> Option<PathBuf> {
        match self.platform {
            AutoStartPlatform::MacOs => Some(
                self.home_dir
                    .join("Library/LaunchAgents")
                    .join(format!("{MACOS_LAUNCHD_LABEL}.plist")),
            ),
            AutoStartPlatform::Linux => Some(
                self.home_dir
                    .join(".config/systemd/user")
                    .join(LINUX_SYSTEMD_UNIT),
            ),
            AutoStartPlatform::Windows | AutoStartPlatform::Unsupported => None,
        }
    }

    pub fn status(&self) -> AutoStartStatus {
        match self.platform {
            AutoStartPlatform::MacOs => {
                let path = self.service_file_path().unwrap();
                let enabled = path.exists();
                AutoStartStatus {
                    supported: true,
                    enabled,
                    platform: self.platform,
                    service_path: Some(path.display().to_string()),
                    note: if enabled {
                        "Enabled via macOS launchd LaunchAgent (restarts only on crash; stays stopped after `0x1-memory stop`).".into()
                    } else {
                        "Opt-in macOS launchd LaunchAgent (starts Daemon automatically on login).".into()
                    },
                }
            }
            AutoStartPlatform::Linux => {
                let path = self.service_file_path().unwrap();
                let enabled = path.exists();
                AutoStartStatus {
                    supported: true,
                    enabled,
                    platform: self.platform,
                    service_path: Some(path.display().to_string()),
                    note: if enabled {
                        "Enabled via Linux systemd --user service (Restart=on-failure).".into()
                    } else {
                        "Opt-in Linux systemd --user service (starts Daemon automatically on login).".into()
                    },
                }
            }
            AutoStartPlatform::Windows => AutoStartStatus {
                supported: false,
                enabled: false,
                platform: self.platform,
                service_path: None,
                note: "Automatic login startup is currently supported on macOS and Linux. On Windows, run `0x1-memory` after login or add a shortcut in shell:startup.".into(),
            },
            AutoStartPlatform::Unsupported => AutoStartStatus {
                supported: false,
                enabled: false,
                platform: self.platform,
                service_path: None,
                note: "Automatic login startup is not supported on this operating system.".into(),
            },
        }
    }

    pub fn set_enabled(&self, enable: bool) -> Result<AutoStartStatus> {
        if enable {
            self.enable()
        } else {
            self.disable()
        }
    }

    pub fn enable(&self) -> Result<AutoStartStatus> {
        match self.platform {
            AutoStartPlatform::MacOs => {
                let path = self.service_file_path().unwrap();
                let plist = self.render_macos_plist();
                write_atomic_file(&path, &plist)?;
                if self.invoke_os_tools
                    && let Some(uid) = current_unix_uid()
                {
                    let service_target = format!("gui/{uid}/{MACOS_LAUNCHD_LABEL}");
                    let _ = Command::new("launchctl")
                        .args(["enable", &service_target])
                        .status();
                    let already_loaded = Command::new("launchctl")
                        .args(["print", &service_target])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                        .is_ok_and(|s| s.success());
                    if !already_loaded {
                        let _ = Command::new("launchctl")
                            .args(["bootstrap", &format!("gui/{uid}")])
                            .arg(&path)
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .status();
                    }
                }
                Ok(self.status())
            }
            AutoStartPlatform::Linux => {
                let path = self.service_file_path().unwrap();
                let unit = self.render_linux_unit();
                write_atomic_file(&path, &unit)?;
                if self.invoke_os_tools {
                    let _ = Command::new("systemctl")
                        .args(["--user", "daemon-reload"])
                        .status();
                    let status = Command::new("systemctl")
                        .args(["--user", "enable", LINUX_SYSTEMD_UNIT])
                        .status()
                        .inspect_err(|_| {
                            let _ = std::fs::remove_file(&path);
                        })
                        .context("Failed to run `systemctl --user enable`")?;
                    if !status.success() {
                        let _ = std::fs::remove_file(&path);
                        bail!(
                            "Failed to enable Auto-Start via `systemctl --user enable` (exit status {status})"
                        );
                    }
                }
                Ok(self.status())
            }
            AutoStartPlatform::Windows | AutoStartPlatform::Unsupported => {
                bail!("Automatic login startup is currently supported on macOS and Linux only.")
            }
        }
    }

    pub fn disable(&self) -> Result<AutoStartStatus> {
        match self.platform {
            AutoStartPlatform::MacOs => {
                let path = self.service_file_path().unwrap();
                if self.invoke_os_tools
                    && let Some(uid) = current_unix_uid()
                {
                    let service_target = format!("gui/{uid}/{MACOS_LAUNCHD_LABEL}");
                    let _ = Command::new("launchctl")
                        .args(["disable", &service_target])
                        .status();
                    // Avoid tearing down ourselves mid-HTTP response when toggled off via Web UI.
                    if current_service_supervisor() != Some("launchd") {
                        let _ = Command::new("launchctl")
                            .args(["bootout", &service_target])
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .status();
                    }
                }
                if path.exists() {
                    std::fs::remove_file(&path)?;
                }
                Ok(self.status())
            }
            AutoStartPlatform::Linux => {
                let path = self.service_file_path().unwrap();
                if self.invoke_os_tools {
                    let _ = Command::new("systemctl")
                        .args(["--user", "disable", LINUX_SYSTEMD_UNIT])
                        .status();
                }
                if path.exists() {
                    std::fs::remove_file(&path)?;
                }
                if self.invoke_os_tools {
                    let _ = Command::new("systemctl")
                        .args(["--user", "daemon-reload"])
                        .status();
                }
                Ok(self.status())
            }
            AutoStartPlatform::Windows | AutoStartPlatform::Unsupported => Ok(self.status()),
        }
    }

    pub fn render_macos_plist(&self) -> String {
        let bin = escape_xml(&self.bin_path.to_string_lossy());
        let log = escape_xml(&self.log_path.to_string_lossy());
        let port = self.port;
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{MACOS_LAUNCHD_LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{bin}</string>
    <string>serve</string>
    <string>--foreground</string>
    <string>--port</string>
    <string>{port}</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <dict>
    <key>SuccessfulExit</key>
    <false/>
  </dict>
  <key>ThrottleInterval</key>
  <integer>2</integer>
  <key>StandardOutPath</key>
  <string>{log}</string>
  <key>StandardErrorPath</key>
  <string>{log}</string>
</dict>
</plist>
"#
        )
    }

    pub fn render_linux_unit(&self) -> String {
        let bin = self
            .bin_path
            .to_string_lossy()
            .replace('\\', "\\\\")
            .replace('"', "\\\"");
        let port = self.port;
        format!(
            "[Unit]\n\
             Description=0x1-ai-memory local persistent AI memory daemon\n\
             After=network.target\n\
             \n\
             [Service]\n\
             Type=simple\n\
             ExecStart=\"{bin}\" serve --foreground --port {port}\n\
             Restart=on-failure\n\
             RestartSec=3\n\
             \n\
             [Install]\n\
             WantedBy=default.target\n"
        )
    }

    pub async fn try_start_managed(&self, paths: &AppPaths) -> Result<Option<(u32, &'static str)>> {
        if !self.invoke_os_tools || is_dev_build_path(&self.bin_path) {
            return Ok(None);
        }
        let Some(service_path) = self.service_file_path() else {
            return Ok(None);
        };
        if !tokio::fs::try_exists(&service_path).await.unwrap_or(false) {
            return Ok(None);
        }

        let existing = tokio::fs::read_to_string(&service_path)
            .await
            .with_context(|| format!("Failed to read {}", service_path.display()))?;
        if parse_service_port(self.platform, &existing).is_some_and(|p| p != self.port) {
            return Ok(None);
        }

        let target_bin = self.resolve_service_bin(&existing).await;
        prepare_daemon_log_dir(paths).await?;

        match self.platform {
            AutoStartPlatform::MacOs => {
                self.start_macos_managed(paths, &service_path, &existing, target_bin)
                    .await
            }
            AutoStartPlatform::Linux => {
                self.start_linux_managed(paths, &service_path, &existing, target_bin)
                    .await
            }
            AutoStartPlatform::Windows | AutoStartPlatform::Unsupported => Ok(None),
        }
    }

    async fn resolve_service_bin(&self, existing: &str) -> PathBuf {
        let Some(existing_bin) = parse_service_bin(self.platform, existing) else {
            return self.bin_path.clone();
        };
        if !tokio::fs::try_exists(&existing_bin).await.unwrap_or(false) {
            return self.bin_path.clone();
        }
        let same_file = match (
            tokio::fs::canonicalize(&existing_bin).await,
            tokio::fs::canonicalize(&self.bin_path).await,
        ) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        };
        if same_file || binary_matches_current_version(&existing_bin).await {
            existing_bin
        } else {
            self.bin_path.clone()
        }
    }

    async fn start_macos_managed(
        &self,
        paths: &AppPaths,
        service_path: &Path,
        existing: &str,
        target_bin: PathBuf,
    ) -> Result<Option<(u32, &'static str)>> {
        let updated_mgr = Self {
            bin_path: target_bin,
            ..self.clone()
        };
        let rendered = updated_mgr.render_macos_plist();
        let plist_changed = rendered != existing;
        if plist_changed {
            write_service_file_async(service_path, &rendered).await?;
        }

        let Some(uid) = current_unix_uid_async().await else {
            return Ok(None);
        };
        let service_target = format!("gui/{uid}/{MACOS_LAUNCHD_LABEL}");
        let domain = format!("gui/{uid}");

        let _ = run_launchctl_quiet(&["enable", &service_target]).await;
        let was_loaded = run_launchctl_quiet(&["print", &service_target]).await;
        if plist_changed && was_loaded {
            let _ = run_launchctl_quiet(&["bootout", &service_target]).await;
            tokio::time::sleep(Duration::from_millis(150)).await;
        }

        let launched_via_bootstrap = if !was_loaded || plist_changed {
            bootstrap_macos_service(&domain, service_path).await
        } else {
            false
        };

        let spawned_pid = if launched_via_bootstrap {
            None
        } else {
            match kickstart_macos_service(&service_target, true).await {
                Ok(pid) => pid,
                Err(err) => {
                    eprintln!("Warning: {err}; falling back to background spawn");
                    return Ok(None);
                }
            }
        };

        let nudge = launched_via_bootstrap.then_some(service_target.as_str());
        let res = wait_for_managed_health(self.port, paths, "launchd", spawned_pid, nudge).await?;
        Ok(Some(res))
    }

    async fn start_linux_managed(
        &self,
        paths: &AppPaths,
        service_path: &Path,
        existing: &str,
        target_bin: PathBuf,
    ) -> Result<Option<(u32, &'static str)>> {
        let updated_mgr = Self {
            bin_path: target_bin,
            ..self.clone()
        };
        let rendered = updated_mgr.render_linux_unit();
        if rendered != existing {
            write_service_file_async(service_path, &rendered).await?;
            let _ = tokio::process::Command::new("systemctl")
                .args(["--user", "daemon-reload"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
        }

        match tokio::process::Command::new("systemctl")
            .args(["--user", "restart", LINUX_SYSTEMD_UNIT])
            .output()
            .await
        {
            Ok(out) if out.status.success() => {}
            Ok(out) => {
                let err = String::from_utf8_lossy(&out.stderr);
                eprintln!(
                    "Warning: systemctl --user restart failed ({}); falling back to background spawn: {}",
                    out.status,
                    err.trim()
                );
                return Ok(None);
            }
            Err(err) => {
                eprintln!(
                    "Warning: systemctl --user restart error ({err}); falling back to background spawn"
                );
                return Ok(None);
            }
        }

        let res = wait_for_managed_health(self.port, paths, "systemd", None, None).await?;
        Ok(Some(res))
    }
}

async fn write_service_file_async(path: &Path, content: &str) -> Result<()> {
    let path_clone = path.to_path_buf();
    let content_clone = content.to_string();
    tokio::task::spawn_blocking(move || write_atomic_file(&path_clone, &content_clone))
        .await
        .context("Failed to join service file write task")?
}

async fn current_unix_uid_async() -> Option<String> {
    let out = tokio::process::Command::new("id")
        .arg("-u")
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let uid = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!uid.is_empty()).then_some(uid)
}

async fn run_launchctl_quiet(args: &[&str]) -> bool {
    tokio::process::Command::new("launchctl")
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .is_ok_and(|s| s.success())
}

async fn bootstrap_macos_service(domain: &str, service_path: &Path) -> bool {
    for attempt in 0..3 {
        let ok = tokio::process::Command::new("launchctl")
            .args(["bootstrap", domain])
            .arg(service_path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .is_ok_and(|s| s.success());
        if ok {
            return true;
        }
        if attempt < 2 {
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }
    false
}

async fn kickstart_macos_service(service_target: &str, kill_existing: bool) -> Result<Option<u32>> {
    let mut cmd = tokio::process::Command::new("launchctl");
    cmd.arg("kickstart");
    if kill_existing {
        cmd.arg("-k");
    }
    cmd.args(["-p", service_target]);
    let out = cmd.output().await.context("launchctl kickstart error")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!(
            "launchctl kickstart failed ({}): {}",
            out.status,
            err.trim()
        );
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    Ok(parse_launchctl_kickstart_pid(&stdout))
}

async fn wait_for_managed_health(
    port: u16,
    paths: &AppPaths,
    supervisor: &'static str,
    mut fallback_pid: Option<u32>,
    nudge_target: Option<&str>,
) -> Result<(u32, &'static str)> {
    for iter in 0..100 {
        if let Some(health) = fetch_daemon_health(port).await {
            return Ok((health.pid.or(fallback_pid).unwrap_or(0), supervisor));
        }
        if iter == 5
            && let Some(target) = nudge_target
            && let Ok(pid) = kickstart_macos_service(target, false).await
        {
            fallback_pid = pid.or(fallback_pid);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let tail = read_log_tail_async(&paths.log_path, 20)
        .await
        .unwrap_or_default();
    bail!(
        "Timed out waiting for {supervisor}-managed Daemon on http://127.0.0.1:{port}/health. Recent log ({}):\n{tail}",
        paths.log_path.display()
    );
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonHealth {
    pub ok: bool,
    pub version: Option<String>,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub supervisor: Option<String>,
}

pub async fn fetch_daemon_health(port: u16) -> Option<DaemonHealth> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(400))
        .build()
        .ok()?;
    let resp = client
        .get(format!("http://127.0.0.1:{port}/health"))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.json::<DaemonHealth>().await.ok().filter(|h| h.ok)
}

pub async fn daemon_is_healthy(port: u16) -> bool {
    fetch_daemon_health(port).await.is_some()
}

pub fn daemon_needs_upgrade(running_version: Option<&str>, current_version: &str) -> bool {
    match running_version {
        Some(v) => v.trim_start_matches('v') != current_version.trim_start_matches('v'),
        None => true,
    }
}

pub async fn fetch_onboarding_completed(port: u16) -> Option<bool> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(500))
        .build()
        .ok()?;
    let val: serde_json::Value = client
        .get(format!("http://127.0.0.1:{port}/api/settings"))
        .send()
        .await
        .ok()?
        .json()
        .await
        .ok()?;
    val.get("onboarding_completed")?.as_bool()
}

pub async fn prepare_daemon_log_dir(paths: &AppPaths) -> Result<()> {
    tokio::fs::create_dir_all(&paths.data_dir).await?;
    tokio::fs::create_dir_all(&paths.backups_dir).await?;
    tokio::fs::create_dir_all(&paths.models_dir).await?;
    // Cap daemon.log size across long uptimes by keeping a single 10 MiB archive rotation.
    if let Ok(meta) = tokio::fs::metadata(&paths.log_path).await
        && meta.len() > 10 * 1024 * 1024
    {
        let rotated = paths.log_path.with_extension("log.1");
        let _ = tokio::fs::rename(&paths.log_path, rotated).await;
    }
    Ok(())
}

async fn binary_matches_current_version(bin: &Path) -> bool {
    let mut cmd = tokio::process::Command::new(bin);
    cmd.arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(3), cmd.output()).await else {
        return false;
    };
    out.status.success() && String::from_utf8_lossy(&out.stdout).contains(env!("CARGO_PKG_VERSION"))
}

pub fn is_dev_build_path(path: &Path) -> bool {
    let normalized = path.to_string_lossy().replace('\\', "/");
    normalized.contains("/target/debug/") || normalized.contains("/target/release/")
}

pub fn parse_service_port(platform: AutoStartPlatform, content: &str) -> Option<u16> {
    match platform {
        AutoStartPlatform::MacOs => {
            let (_, after_flag) = content.split_once("<string>--port</string>")?;
            let (_, after_open) = after_flag.split_once("<string>")?;
            let (raw_port, _) = after_open.split_once("</string>")?;
            raw_port.trim().parse::<u16>().ok()
        }
        AutoStartPlatform::Linux => {
            let exec_line = content
                .lines()
                .map(str::trim)
                .find_map(|l| l.strip_prefix("ExecStart="))?;
            let mut tokens = exec_line.split_whitespace();
            while let Some(tok) = tokens.next() {
                if tok == "--port" {
                    return tokens.next()?.trim_matches('"').parse::<u16>().ok();
                }
                if let Some(val) = tok.strip_prefix("--port=") {
                    return val.trim_matches('"').parse::<u16>().ok();
                }
            }
            None
        }
        AutoStartPlatform::Windows | AutoStartPlatform::Unsupported => None,
    }
}

pub fn parse_service_bin(platform: AutoStartPlatform, content: &str) -> Option<PathBuf> {
    match platform {
        AutoStartPlatform::MacOs => {
            let (_, after_key) = content.split_once("<key>ProgramArguments</key>")?;
            let (_, after_array) = after_key.split_once("<array>")?;
            let (_, after_open) = after_array.split_once("<string>")?;
            let (raw_bin, _) = after_open.split_once("</string>")?;
            let unescaped = unescape_xml(raw_bin.trim());
            (!unescaped.is_empty()).then(|| PathBuf::from(unescaped))
        }
        AutoStartPlatform::Linux => {
            let exec_line = content
                .lines()
                .map(str::trim)
                .find_map(|l| l.strip_prefix("ExecStart="))?
                .trim();
            parse_linux_exec_bin(exec_line)
        }
        AutoStartPlatform::Windows | AutoStartPlatform::Unsupported => None,
    }
}

fn parse_linux_exec_bin(exec_line: &str) -> Option<PathBuf> {
    if let Some(rest) = exec_line.strip_prefix('"') {
        return parse_quoted_systemd_path(rest);
    }
    let first = exec_line.split_whitespace().next()?;
    (!first.is_empty()).then(|| PathBuf::from(first))
}

fn parse_quoted_systemd_path(rest: &str) -> Option<PathBuf> {
    let mut path = String::new();
    let mut chars = rest.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                if let Some(next_ch) = chars.next() {
                    path.push(next_ch);
                }
            }
            '"' => break,
            other => path.push(other),
        }
    }
    (!path.is_empty()).then(|| PathBuf::from(path))
}

pub fn parse_launchctl_kickstart_pid(stdout: &str) -> Option<u32> {
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(pid) = trimmed.parse::<u32>()
            && pid > 0
        {
            return Some(pid);
        }
        if let Some(last) = trimmed.split_whitespace().last()
            && let Ok(pid) = last
                .trim_matches(|c: char| !c.is_ascii_digit())
                .parse::<u32>()
            && pid > 0
        {
            return Some(pid);
        }
    }
    None
}

/// Spawns `0x1-memory serve --foreground --port <port>` detached from the terminal
/// and waits until `/health` responds OK.
pub async fn spawn_background(paths: &AppPaths, bin_path: &Path, port: u16) -> Result<u32> {
    prepare_daemon_log_dir(paths).await?;
    let stdout_file = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&paths.log_path)
        .await
        .with_context(|| format!("Failed to open log file {}", paths.log_path.display()))?
        .into_std()
        .await;
    let stderr_file = stdout_file
        .try_clone()
        .context("Failed to clone daemon log handle")?;

    let mut cmd = Command::new(bin_path);
    cmd.args(["serve", "--foreground", "--port", &port.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file));

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Detach from caller's process group so closing the terminal or Ctrl-C won't kill the Daemon.
        cmd.process_group(0);
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS);
    }

    let mut child = cmd.spawn().with_context(|| {
        format!(
            "Failed to spawn background Daemon from {}",
            bin_path.display()
        )
    })?;
    let pid = child.id();

    for _ in 0..100 {
        if daemon_is_healthy(port).await {
            return Ok(pid);
        }
        if let Ok(Some(status)) = child.try_wait() {
            let tail = read_log_tail_async(&paths.log_path, 20)
                .await
                .unwrap_or_default();
            bail!(
                "Daemon exited early with {status}. Recent log ({}):\n{tail}",
                paths.log_path.display()
            );
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let tail = read_log_tail_async(&paths.log_path, 20)
        .await
        .unwrap_or_default();
    bail!(
        "Timed out waiting for Daemon on http://127.0.0.1:{port}/health. Recent log ({}):\n{tail}",
        paths.log_path.display()
    );
}

async fn wait_until_stopped(port: u16, attempts: usize) -> bool {
    for _ in 0..attempts {
        if !daemon_is_healthy(port).await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

/// Stops a running Daemon cleanly via HTTP `/api/daemon/stop`, falling back to PID termination.
/// Returns `Ok(true)` if a running Daemon was stopped, `Ok(false)` if none was running.
pub async fn stop_daemon(paths: &AppPaths, port: u16) -> Result<bool> {
    let mut stopped_any = false;

    if daemon_is_healthy(port).await {
        stopped_any = true;
        if let Ok(client) = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
        {
            let _ = client
                .post(format!("http://127.0.0.1:{port}/api/daemon/stop"))
                .send()
                .await;
        }
        if wait_until_stopped(port, 30).await {
            let _ = tokio::fs::remove_file(&paths.pid_path).await;
            return Ok(true);
        }
    }

    if let Ok(raw_pid) = tokio::fs::read_to_string(&paths.pid_path).await
        && let Some((pid, pid_port)) = parse_pid_entry(&raw_pid)
        && pid_port == port
    {
        if is_ox1_memory_pid(pid).await && signal_pid_terminate(pid) {
            stopped_any = true;
            let _ = wait_until_stopped(port, 20).await;
        }
        let _ = tokio::fs::remove_file(&paths.pid_path).await;
    }

    Ok(stopped_any)
}

async fn read_log_tail_async(log_path: &Path, lines: usize) -> Result<String> {
    let path = log_path.to_path_buf();
    tokio::task::spawn_blocking(move || read_log_tail(&path, lines))
        .await
        .context("Failed to read daemon log tail")?
}

pub fn format_pid_entry(pid: u32, port: u16) -> String {
    format!("{pid}:{port}")
}

/// Parses `pid:port` (current format) or bare `pid` (legacy v0.1.2 format, scoped to `DEFAULT_PORT`).
pub fn parse_pid_entry(raw: &str) -> Option<(u32, u16)> {
    let trimmed = raw.trim();
    if let Some((pid_s, port_s)) = trimmed.split_once(':') {
        let pid = pid_s.trim().parse::<u32>().ok()?;
        let port = port_s.trim().parse::<u16>().ok()?;
        Some((pid, port))
    } else {
        let pid = trimmed.parse::<u32>().ok()?;
        Some((pid, DEFAULT_PORT))
    }
}

pub fn read_log_tail(log_path: &Path, lines: usize) -> Result<String> {
    use std::io::{Read, Seek, SeekFrom};

    if !log_path.exists() {
        return Ok(String::new());
    }
    let mut file = std::fs::File::open(log_path)?;
    let len = file.metadata()?.len();
    let tail_window = 64 * 1024;
    let start_pos = len.saturating_sub(tail_window);
    file.seek(SeekFrom::Start(start_pos))?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)?;
    let text = String::from_utf8_lossy(&buf);
    let body = if start_pos > 0 {
        text.split_once('\n').map(|(_, rest)| rest).unwrap_or(&text)
    } else {
        &text
    };
    let all: Vec<&str> = body.lines().collect();
    let start = all.len().saturating_sub(lines);
    Ok(all[start..].join("\n"))
}

async fn is_ox1_memory_pid(pid: u32) -> bool {
    #[cfg(unix)]
    {
        tokio::process::Command::new("ps")
            .args(["-p", &pid.to_string(), "-o", "comm="])
            .output()
            .await
            .ok()
            .filter(|out| out.status.success())
            .map(|out| {
                let name = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
                name.contains("0x1-memory")
            })
            .unwrap_or(false)
    }
    #[cfg(windows)]
    {
        tokio::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .output()
            .await
            .ok()
            .filter(|out| out.status.success())
            .map(|out| {
                let name = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
                name.contains("0x1-memory")
            })
            .unwrap_or(false)
    }
}

fn signal_pid_terminate(pid: u32) -> bool {
    #[cfg(unix)]
    {
        Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
    #[cfg(windows)]
    {
        Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
}

fn current_unix_uid() -> Option<String> {
    let out = Command::new("id").arg("-u").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let uid = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if uid.is_empty() { None } else { Some(uid) }
}

fn unescape_xml(raw: &str) -> String {
    raw.replace("&apos;", "'")
        .replace("&quot;", "\"")
        .replace("&gt;", ">")
        .replace("&lt;", "<")
        .replace("&amp;", "&")
}

fn escape_xml(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn pid_entry_scopes_fallback_signal_to_matching_port() {
        assert_eq!(
            parse_pid_entry(&format_pid_entry(4242, 10199)),
            Some((4242, 10199))
        );
        assert_eq!(parse_pid_entry("4242\n"), Some((4242, DEFAULT_PORT)));
        assert_eq!(parse_pid_entry("bad"), None);
    }

    #[test]
    fn daemon_upgrade_check_detects_version_mismatch() {
        assert!(!daemon_needs_upgrade(Some("0.3.0"), "0.3.0"));
        assert!(!daemon_needs_upgrade(Some("v0.3.0"), "0.3.0"));
        assert!(daemon_needs_upgrade(Some("0.2.3"), "0.3.0"));
        assert!(daemon_needs_upgrade(None, "0.3.0"));
    }

    #[test]
    fn macos_autostart_generates_crash_only_keepalive_plist_and_toggles_cleanly() {
        let tmp = tempdir().unwrap();
        let mgr = AutoStartManager::for_testing(
            tmp.path().join("home"),
            PathBuf::from("/Users/test/.0x1-memory/bin/0x1-memory"),
            tmp.path().join("daemon.log"),
            10101,
            AutoStartPlatform::MacOs,
        );
        assert!(mgr.status().supported);
        assert!(!mgr.status().enabled);

        let enabled = mgr.enable().unwrap();
        assert!(enabled.enabled);
        let plist_path = mgr.service_file_path().unwrap();
        let xml = std::fs::read_to_string(&plist_path).unwrap();
        assert!(xml.contains(MACOS_LAUNCHD_LABEL));
        assert!(xml.contains("<string>--foreground</string>"));
        assert!(xml.contains("<string>10101</string>"));
        assert!(xml.contains("<key>SuccessfulExit</key>"));
        assert!(xml.contains("<false/>"));
        assert!(xml.contains("<key>ThrottleInterval</key>"));
        assert!(xml.contains("<integer>2</integer>"));

        let disabled = mgr.disable().unwrap();
        assert!(!disabled.enabled);
        assert!(!plist_path.exists());
    }

    #[test]
    fn linux_autostart_generates_systemd_user_unit_and_windows_reports_unsupported() {
        let tmp = tempdir().unwrap();
        let linux = AutoStartManager::for_testing(
            tmp.path().join("home"),
            PathBuf::from("/home/u/.0x1-memory/bin/0x1-memory"),
            tmp.path().join("daemon.log"),
            10101,
            AutoStartPlatform::Linux,
        );
        assert!(linux.enable().unwrap().enabled);
        let unit = std::fs::read_to_string(linux.service_file_path().unwrap()).unwrap();
        assert!(unit.contains(
            "ExecStart=\"/home/u/.0x1-memory/bin/0x1-memory\" serve --foreground --port 10101"
        ));
        assert!(unit.contains("Restart=on-failure"));
        assert!(!linux.disable().unwrap().enabled);

        let win = AutoStartManager::for_testing(
            tmp.path().join("home"),
            PathBuf::from("C:\\0x1-memory.exe"),
            tmp.path().join("daemon.log"),
            10101,
            AutoStartPlatform::Windows,
        );
        assert!(!win.status().supported);
        assert!(win.enable().is_err());
    }

    #[test]
    fn log_tail_reads_last_lines_without_panicking() {
        let tmp = tempdir().unwrap();
        let log = tmp.path().join("daemon.log");
        assert_eq!(read_log_tail(&log, 10).unwrap(), "");
        std::fs::write(&log, "line 1\nline 2\nline 3\nline 4\n").unwrap();
        assert_eq!(read_log_tail(&log, 2).unwrap(), "line 3\nline 4");
    }

    #[test]
    fn service_file_parsers_and_dev_build_guard_work_across_platforms() {
        assert!(is_dev_build_path(Path::new(
            "/tmp/repo/target/debug/0x1-memory"
        )));
        assert!(is_dev_build_path(Path::new(
            "C:\\repo\\target\\release\\0x1-memory.exe"
        )));
        assert!(!is_dev_build_path(Path::new(
            "/Users/test/.0x1-memory/bin/0x1-memory"
        )));

        let tmp = tempdir().unwrap();
        let mac = AutoStartManager::for_testing(
            tmp.path().join("home"),
            PathBuf::from("/Users/test/.0x1-memory/bin/0x1-memory & Co"),
            tmp.path().join("daemon.log"),
            10123,
            AutoStartPlatform::MacOs,
        );
        let plist = mac.render_macos_plist();
        assert_eq!(
            parse_service_port(AutoStartPlatform::MacOs, &plist),
            Some(10123)
        );
        assert_eq!(
            parse_service_bin(AutoStartPlatform::MacOs, &plist),
            Some(PathBuf::from("/Users/test/.0x1-memory/bin/0x1-memory & Co"))
        );

        let linux = AutoStartManager::for_testing(
            tmp.path().join("home"),
            PathBuf::from("/home/u/.0x1-memory/bin/0x1-memory"),
            tmp.path().join("daemon.log"),
            10456,
            AutoStartPlatform::Linux,
        );
        let unit = linux.render_linux_unit();
        assert_eq!(
            parse_service_port(AutoStartPlatform::Linux, &unit),
            Some(10456)
        );
        assert_eq!(
            parse_service_bin(AutoStartPlatform::Linux, &unit),
            Some(PathBuf::from("/home/u/.0x1-memory/bin/0x1-memory"))
        );

        assert_eq!(
            parse_launchctl_kickstart_pid("service spawned: 98765\n"),
            Some(98765)
        );
        assert_eq!(parse_launchctl_kickstart_pid("43210\n"), Some(43210));
        assert_eq!(parse_launchctl_kickstart_pid("no pid here"), None);
    }

    #[tokio::test]
    async fn try_start_managed_returns_none_when_disabled_mismatched_or_dev_build() {
        let tmp = tempdir().unwrap();
        let paths = AppPaths {
            data_dir: tmp.path().join("data"),
            db_path: tmp.path().join("data/memory.db"),
            log_path: tmp.path().join("data/daemon.log"),
            pid_path: tmp.path().join("data/daemon.pid"),
            backups_dir: tmp.path().join("data/backups"),
            models_dir: tmp.path().join("data/models"),
        };

        // 1. Auto-Start disabled (no service file) -> None
        let mgr_disabled = AutoStartManager::for_current_os(
            tmp.path().join("home"),
            PathBuf::from("/usr/local/bin/0x1-memory"),
            paths.log_path.clone(),
            10101,
        );
        assert!(
            mgr_disabled
                .try_start_managed(&paths)
                .await
                .unwrap()
                .is_none()
        );

        // 2. Dev build path -> None even if service file exists
        let dev_mgr = AutoStartManager::for_current_os(
            tmp.path().join("home"),
            PathBuf::from("/tmp/repo/target/release/0x1-memory"),
            paths.log_path.clone(),
            10101,
        );
        assert!(dev_mgr.try_start_managed(&paths).await.unwrap().is_none());

        // 3. Port mismatch in existing service file -> None without calling launchctl/systemctl
        let seeded = AutoStartManager::for_testing(
            tmp.path().join("home"),
            PathBuf::from("/usr/local/bin/0x1-memory"),
            paths.log_path.clone(),
            19999,
            AutoStartPlatform::current(),
        );
        if let Some(svc_path) = seeded.service_file_path() {
            seeded.enable().unwrap();
            assert!(svc_path.exists());
            assert!(
                mgr_disabled
                    .try_start_managed(&paths)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    }
}
