#![deny(clippy::string_slice)]

mod crypto;
mod remote;
mod vault;

#[cfg(test)]
mod tests;

pub use crypto::{
    ensure_key_outside_vault, generate_age_key, import_age_key, load_age_identity,
    read_age_public_key_if_present,
};
pub use remote::{
    BoxFuture, GitCliRemote, GitRemotePort, parse_github_owner_repo, validate_sync_remote,
};
pub use vault::verify_vault_at_paths;

use crate::backup::{
    ExportOptions, ImportOptions, ImportReport, export_portable_bundle, import_portable_bundle,
};
use crate::config::AppPaths;
use crate::db::MemoryDb;
use anyhow::Result;
use chrono::Utc;
use crypto::ensure_owner_only_dir;
use remote::{ensure_git_repo_configured, remote_has_branch};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use vault::{
    collect_vault_record_files, inspect_vault_delta_dry_run, materialize_vault_sync,
    read_vault_bundle_sync, vault_has_encrypted_content,
};

const META_SYNC_CONFIG_KEY: &str = "sync_config_v1";
const META_SYNC_HASHES_KEY: &str = "sync_hashes_v1";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncConfig {
    pub enabled: bool,
    pub vault_dir: String,
    pub remote_url: String,
    pub branch: String,
    pub include_recall_stats: bool,
    pub encryption_enabled: bool,
    pub encryption_key_path: String,
    pub encryption_recipient: Option<String>,
    pub last_sync_at: Option<String>,
    pub last_sync_status: Option<String>,
    pub last_sync_message: Option<String>,
}

impl SyncConfig {
    pub fn default_for_paths(paths: &AppPaths) -> Self {
        Self {
            enabled: false,
            vault_dir: paths.default_vault_dir().display().to_string(),
            remote_url: String::new(),
            branch: "main".into(),
            include_recall_stats: false,
            encryption_enabled: false,
            encryption_key_path: paths.default_sync_key_path().display().to_string(),
            encryption_recipient: None,
            last_sync_at: None,
            last_sync_status: None,
            last_sync_message: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncConfigPatch {
    pub enabled: Option<bool>,
    pub vault_dir: Option<String>,
    pub remote_url: Option<String>,
    pub branch: Option<String>,
    pub include_recall_stats: Option<bool>,
    pub encryption_enabled: Option<bool>,
    pub encryption_key_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncStatusResponse {
    pub config: SyncConfig,
    pub vault_exists: bool,
    pub vault_project_files: usize,
    pub vault_memory_files: usize,
    pub vault_encrypted_files: usize,
    pub key_exists: bool,
    pub key_public: Option<String>,
    pub git_initialized: bool,
    pub git_branch: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VaultManifest {
    pub schema_version: u32,
    pub exporter: String,
    pub exporter_version: String,
    #[serde(default)]
    pub encrypted: bool,
    #[serde(default)]
    pub age_recipient: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeneratedAgeKey {
    pub key_path: String,
    pub public_key: String,
    pub secret_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncInitOptions {
    pub remote_url: Option<String>,
    pub vault_dir: Option<PathBuf>,
    pub branch: String,
    pub encryption_enabled: bool,
    pub key_file: Option<PathBuf>,
    pub include_recall_stats: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncInitResult {
    pub status: SyncStatusResponse,
    pub generated_key: Option<GeneratedAgeKey>,
    pub remote_visibility: String,
}

#[derive(Debug, Clone)]
pub struct SyncRunOptions {
    pub pull: bool,
    pub push: bool,
    pub dry_run: bool,
    pub remap_projects: HashMap<String, String>,
}

impl Default for SyncRunOptions {
    fn default() -> Self {
        Self {
            pull: true,
            push: true,
            dry_run: false,
            remap_projects: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SyncRunReport {
    pub dry_run: bool,
    pub pulled: bool,
    pub pushed: bool,
    pub encrypted: bool,
    pub import_report: Option<ImportReport>,
    pub files_written: usize,
    pub files_unchanged: usize,
    pub files_removed: usize,
    pub git_committed: bool,
    pub git_pushed: bool,
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VaultVerifyReport {
    pub ok: bool,
    pub manifest_present: bool,
    pub encrypted: bool,
    pub key_present: bool,
    pub projects_checked: usize,
    pub memories_checked: usize,
    pub decryption_errors: usize,
    pub parse_errors: usize,
    pub secret_leaks: usize,
    pub private_project_leaks: usize,
    pub issues: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteVisibility {
    LocalOnly,
    NonGitHub,
    VerifiedPrivate,
    PrivateAssumedUnauthenticated,
}

impl RemoteVisibility {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::LocalOnly => "local_only",
            Self::NonGitHub => "non_github",
            Self::VerifiedPrivate => "verified_private",
            Self::PrivateAssumedUnauthenticated => "private_assumed_unauthenticated",
        }
    }
}

/// Serialized coordinator owning the sync mutex, vault materialization, and remote Git port.
#[derive(Clone)]
pub struct VaultSync {
    lock: Arc<tokio::sync::Mutex<()>>,
    remote: Arc<dyn GitRemotePort>,
}

impl Default for VaultSync {
    fn default() -> Self {
        Self::new()
    }
}

impl VaultSync {
    pub fn new() -> Self {
        Self::with_remote(Arc::new(GitCliRemote))
    }

    pub fn with_remote(remote: Arc<dyn GitRemotePort>) -> Self {
        Self {
            lock: Arc::new(tokio::sync::Mutex::new(())),
            remote,
        }
    }

    pub async fn status(&self, db: &MemoryDb, paths: &AppPaths) -> Result<SyncStatusResponse> {
        inspect_sync_status_with_remote(db, paths, self.remote.as_ref()).await
    }

    pub async fn init(
        &self,
        db: &MemoryDb,
        paths: &AppPaths,
        opts: SyncInitOptions,
    ) -> Result<SyncInitResult> {
        let _guard = self.lock.lock().await;
        init_sync_with_remote(db, paths, opts, self.remote.as_ref()).await
    }

    pub async fn update_config(
        &self,
        db: &MemoryDb,
        paths: &AppPaths,
        patch: SyncConfigPatch,
    ) -> Result<SyncStatusResponse> {
        let _guard = self.lock.lock().await;
        update_sync_config_with_remote(db, paths, patch, self.remote.as_ref()).await
    }

    pub async fn run(
        &self,
        db: &MemoryDb,
        paths: &AppPaths,
        opts: SyncRunOptions,
    ) -> Result<SyncRunReport> {
        let _guard = self.lock.lock().await;
        run_sync_with_remote(db, paths, opts, self.remote.as_ref()).await
    }

    pub async fn verify(&self, db: &MemoryDb, paths: &AppPaths) -> Result<VaultVerifyReport> {
        let _guard = self.lock.lock().await;
        verify_vault(db, paths).await
    }

    pub async fn generate_key_and_save(
        &self,
        db: &MemoryDb,
        paths: &AppPaths,
        custom_key: Option<String>,
        force: bool,
    ) -> Result<GeneratedAgeKey> {
        let _guard = self.lock.lock().await;
        let db = db.clone();
        let paths = paths.clone();
        tokio::task::spawn_blocking(move || -> Result<GeneratedAgeKey> {
            let mut cfg = load_sync_config(&db, &paths)?;
            let kp = resolve_key_target(&cfg, custom_key.as_deref());
            let vd = PathBuf::from(&cfg.vault_dir);
            let gen_k = generate_age_key(&kp, &vd, force)?;
            cfg.encryption_key_path = gen_k.key_path.clone();
            cfg.encryption_recipient = Some(gen_k.public_key.clone());
            save_sync_config(&db, &cfg)?;
            Ok(gen_k)
        })
        .await?
    }

    pub async fn import_key_and_save(
        &self,
        db: &MemoryDb,
        paths: &AppPaths,
        secret_key: String,
        custom_key: Option<String>,
    ) -> Result<(String, String)> {
        let _guard = self.lock.lock().await;
        let db = db.clone();
        let paths = paths.clone();
        tokio::task::spawn_blocking(move || -> Result<(String, String)> {
            let mut cfg = load_sync_config(&db, &paths)?;
            let kp = resolve_key_target(&cfg, custom_key.as_deref());
            let vd = PathBuf::from(&cfg.vault_dir);
            let public_key = import_age_key(&kp, &vd, &secret_key)?;
            let kp_str = kp.display().to_string();
            cfg.encryption_key_path = kp_str.clone();
            cfg.encryption_recipient = Some(public_key.clone());
            save_sync_config(&db, &cfg)?;
            Ok((kp_str, public_key))
        })
        .await?
    }
}

fn resolve_key_target(cfg: &SyncConfig, custom_key: Option<&str>) -> PathBuf {
    custom_key
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(&cfg.encryption_key_path))
}

pub fn load_sync_config(db: &MemoryDb, paths: &AppPaths) -> Result<SyncConfig> {
    if let Some(raw) = db.get_meta(META_SYNC_CONFIG_KEY)?
        && let Ok(mut cfg) = serde_json::from_str::<SyncConfig>(&raw)
    {
        if cfg.vault_dir.trim().is_empty() {
            cfg.vault_dir = paths.default_vault_dir().display().to_string();
        }
        if cfg.encryption_key_path.trim().is_empty() {
            cfg.encryption_key_path = paths.default_sync_key_path().display().to_string();
        }
        if cfg.branch.trim().is_empty() {
            cfg.branch = "main".into();
        }
        return Ok(cfg);
    }
    Ok(SyncConfig::default_for_paths(paths))
}

pub fn save_sync_config(db: &MemoryDb, cfg: &SyncConfig) -> Result<()> {
    let json = serde_json::to_string(cfg)?;
    db.set_meta(META_SYNC_CONFIG_KEY, &json)
}

fn load_sync_hashes(db: &MemoryDb) -> Result<HashMap<String, String>> {
    if let Some(raw) = db.get_meta(META_SYNC_HASHES_KEY)?
        && let Ok(map) = serde_json::from_str::<HashMap<String, String>>(&raw)
    {
        return Ok(map);
    }
    Ok(HashMap::new())
}

fn save_sync_hashes(db: &MemoryDb, hashes: &HashMap<String, String>) -> Result<()> {
    let json = serde_json::to_string(hashes)?;
    db.set_meta(META_SYNC_HASHES_KEY, &json)
}

pub async fn inspect_sync_status(db: &MemoryDb, paths: &AppPaths) -> Result<SyncStatusResponse> {
    inspect_sync_status_with_remote(db, paths, &GitCliRemote).await
}

async fn inspect_sync_status_with_remote(
    db: &MemoryDb,
    paths: &AppPaths,
    remote: &dyn GitRemotePort,
) -> Result<SyncStatusResponse> {
    let db_c = db.clone();
    let paths_c = paths.clone();
    let mut status = tokio::task::spawn_blocking(move || -> Result<SyncStatusResponse> {
        let cfg = load_sync_config(&db_c, &paths_c)?;
        let vault = PathBuf::from(&cfg.vault_dir);
        let key = PathBuf::from(&cfg.encryption_key_path);
        let vault_exists = vault.exists();
        let mut proj_files = Vec::new();
        let mut mem_files = Vec::new();
        if vault_exists {
            collect_vault_record_files(&vault.join("projects"), &vault, &mut proj_files)?;
            collect_vault_record_files(&vault.join("memories"), &vault, &mut mem_files)?;
        }
        let encrypted_files = proj_files
            .iter()
            .chain(mem_files.iter())
            .filter(|p| p.to_string_lossy().ends_with(".age"))
            .count();
        let key_public = read_age_public_key_if_present(&key);
        let git_initialized = vault.join(".git").exists();
        Ok(SyncStatusResponse {
            key_exists: key.exists(),
            key_public,
            vault_exists,
            vault_project_files: proj_files.len(),
            vault_memory_files: mem_files.len(),
            vault_encrypted_files: encrypted_files,
            git_initialized,
            git_branch: None,
            config: cfg,
        })
    })
    .await??;

    if status.git_initialized {
        let vault = PathBuf::from(&status.config.vault_dir);
        if let Ok((true, out, _)) = remote
            .run_git(&vault, &["symbolic-ref", "--short", "HEAD"])
            .await
        {
            let b = out.trim();
            if !b.is_empty() {
                status.git_branch = Some(b.to_string());
            }
        }
    }
    Ok(status)
}

pub async fn init_sync(
    db: &MemoryDb,
    paths: &AppPaths,
    opts: SyncInitOptions,
) -> Result<SyncInitResult> {
    init_sync_with_remote(db, paths, opts, &GitCliRemote).await
}

async fn init_sync_with_remote(
    db: &MemoryDb,
    paths: &AppPaths,
    opts: SyncInitOptions,
    remote: &dyn GitRemotePort,
) -> Result<SyncInitResult> {
    let vault_dir = opts.vault_dir.unwrap_or_else(|| paths.default_vault_dir());
    let key_path = opts
        .key_file
        .unwrap_or_else(|| paths.default_sync_key_path());
    let remote_url = opts.remote_url.unwrap_or_default().trim().to_string();
    let branch = if opts.branch.trim().is_empty() {
        "main".into()
    } else {
        opts.branch.trim().to_string()
    };

    let key_chk = key_path.clone();
    let vault_chk = vault_dir.clone();
    tokio::task::spawn_blocking(move || ensure_key_outside_vault(&key_chk, &vault_chk)).await??;
    let visibility = remote.validate_remote(&remote_url).await?;

    let key_p = key_path.clone();
    let vault_c = vault_dir.clone();
    let encrypt = opts.encryption_enabled;
    let (generated_key, recipient) = tokio::task::spawn_blocking(
        move || -> Result<(Option<GeneratedAgeKey>, Option<String>)> {
            if !encrypt {
                return Ok((None, read_age_public_key_if_present(&key_p)));
            }
            if key_p.exists() {
                let id = load_age_identity(&key_p)?;
                return Ok((None, Some(id.to_public().to_string())));
            }
            let generated = generate_age_key(&key_p, &vault_c, false)?;
            let pub_k = generated.public_key.clone();
            Ok((Some(generated), Some(pub_k)))
        },
    )
    .await??;

    if !remote_url.is_empty() {
        ensure_git_repo_configured(remote, &vault_dir, &remote_url, &branch).await?;
        if remote_has_branch(remote, &vault_dir, &branch).await? {
            let (ok, _, err) = remote
                .run_git(&vault_dir, &["fetch", "origin", &branch])
                .await?;
            if !ok {
                anyhow::bail!("git fetch origin {branch} failed: {err}");
            }
            let (has_head, _, _) = remote
                .run_git(&vault_dir, &["rev-parse", "--verify", "HEAD"])
                .await?;
            if !has_head {
                let (co_ok, _, co_err) = remote
                    .run_git(&vault_dir, &["checkout", "-B", &branch, "FETCH_HEAD"])
                    .await?;
                if !co_ok {
                    anyhow::bail!("git checkout FETCH_HEAD failed: {co_err}");
                }
            }
        }
    } else {
        let vault_c = vault_dir.clone();
        tokio::task::spawn_blocking(move || ensure_owner_only_dir(&vault_c)).await??;
    }

    let db_c = db.clone();
    let cfg = SyncConfig {
        enabled: true,
        vault_dir: vault_dir.display().to_string(),
        remote_url,
        branch,
        include_recall_stats: opts.include_recall_stats,
        encryption_enabled: opts.encryption_enabled,
        encryption_key_path: key_path.display().to_string(),
        encryption_recipient: recipient,
        last_sync_at: None,
        last_sync_status: None,
        last_sync_message: None,
    };
    tokio::task::spawn_blocking(move || save_sync_config(&db_c, &cfg)).await??;
    let status = inspect_sync_status_with_remote(db, paths, remote).await?;
    Ok(SyncInitResult {
        status,
        generated_key,
        remote_visibility: visibility.as_str().to_string(),
    })
}

pub async fn update_sync_config(
    db: &MemoryDb,
    paths: &AppPaths,
    patch: SyncConfigPatch,
) -> Result<SyncStatusResponse> {
    update_sync_config_with_remote(db, paths, patch, &GitCliRemote).await
}

async fn update_sync_config_with_remote(
    db: &MemoryDb,
    paths: &AppPaths,
    patch: SyncConfigPatch,
    remote: &dyn GitRemotePort,
) -> Result<SyncStatusResponse> {
    let db_c = db.clone();
    let paths_c = paths.clone();
    let mut cfg = tokio::task::spawn_blocking(move || load_sync_config(&db_c, &paths_c)).await??;

    if let Some(enabled) = patch.enabled {
        cfg.enabled = enabled;
    }
    if let Some(v) = patch.vault_dir {
        let trimmed = v.trim();
        if !trimmed.is_empty() {
            cfg.vault_dir = trimmed.to_string();
        }
    }
    if let Some(r) = patch.remote_url {
        cfg.remote_url = r.trim().to_string();
    }
    if let Some(b) = patch.branch {
        let trimmed = b.trim();
        if !trimmed.is_empty() {
            cfg.branch = trimmed.to_string();
        }
    }
    if let Some(rs) = patch.include_recall_stats {
        cfg.include_recall_stats = rs;
    }
    if let Some(enc) = patch.encryption_enabled {
        cfg.encryption_enabled = enc;
    }
    if let Some(kp) = patch.encryption_key_path {
        let trimmed = kp.trim();
        if !trimmed.is_empty() {
            cfg.encryption_key_path = trimmed.to_string();
        }
    }

    let key_path = PathBuf::from(&cfg.encryption_key_path);
    let vault_dir = PathBuf::from(&cfg.vault_dir);
    let key_chk = key_path.clone();
    let vault_chk = vault_dir.clone();
    tokio::task::spawn_blocking(move || ensure_key_outside_vault(&key_chk, &vault_chk)).await??;

    if !cfg.remote_url.trim().is_empty() {
        let _ = remote.validate_remote(&cfg.remote_url).await?;
    }

    let kp_c = key_path.clone();
    let encrypt_on = cfg.encryption_enabled;
    cfg.encryption_recipient = tokio::task::spawn_blocking(move || -> Result<Option<String>> {
        if encrypt_on && !kp_c.exists() {
            anyhow::bail!(
                "Cannot enable age encryption because key file does not exist at {}. Generate or import a key first.",
                kp_c.display()
            );
        }
        Ok(read_age_public_key_if_present(&kp_c))
    })
    .await??;

    if !cfg.remote_url.trim().is_empty() {
        ensure_git_repo_configured(remote, &vault_dir, &cfg.remote_url, &cfg.branch).await?;
    }

    let db_c = db.clone();
    tokio::task::spawn_blocking(move || save_sync_config(&db_c, &cfg)).await??;
    inspect_sync_status_with_remote(db, paths, remote).await
}

pub async fn run_sync(
    db: &MemoryDb,
    paths: &AppPaths,
    opts: SyncRunOptions,
) -> Result<SyncRunReport> {
    run_sync_with_remote(db, paths, opts, &GitCliRemote).await
}

async fn run_sync_with_remote(
    db: &MemoryDb,
    paths: &AppPaths,
    opts: SyncRunOptions,
    remote: &dyn GitRemotePort,
) -> Result<SyncRunReport> {
    let res = run_sync_inner(db, paths, &opts, remote).await;
    if let Err(ref err) = res
        && !opts.dry_run
    {
        let db_err = db.clone();
        let paths_err = paths.clone();
        let msg = err.to_string();
        let _ = tokio::task::spawn_blocking(move || -> Result<()> {
            let mut cfg = load_sync_config(&db_err, &paths_err)?;
            let vault_exists = Path::new(&cfg.vault_dir).exists();
            if cfg.enabled || !cfg.remote_url.trim().is_empty() || vault_exists {
                cfg.last_sync_at = Some(Utc::now().to_rfc3339());
                cfg.last_sync_status = Some("error".into());
                cfg.last_sync_message = Some(msg);
                save_sync_config(&db_err, &cfg)?;
            }
            Ok(())
        })
        .await;
    }
    res
}

async fn run_sync_inner(
    db: &MemoryDb,
    paths: &AppPaths,
    opts: &SyncRunOptions,
    remote: &dyn GitRemotePort,
) -> Result<SyncRunReport> {
    if !opts.pull && !opts.push {
        anyhow::bail!("At least one of pull or push must be enabled");
    }

    let db_c = db.clone();
    let paths_c = paths.clone();
    let mut cfg = tokio::task::spawn_blocking(move || load_sync_config(&db_c, &paths_c)).await??;
    let vault_dir = PathBuf::from(&cfg.vault_dir);
    let key_path = PathBuf::from(&cfg.encryption_key_path);

    let vault_exists = tokio::fs::try_exists(&vault_dir).await.unwrap_or(false);
    if !cfg.enabled && cfg.remote_url.trim().is_empty() && !vault_exists {
        anyhow::bail!(
            "Sync is not configured yet. Run `0x1-memory sync init` or configure a vault directory first."
        );
    }

    let key_chk = key_path.clone();
    let vault_chk = vault_dir.clone();
    tokio::task::spawn_blocking(move || ensure_key_outside_vault(&key_chk, &vault_chk)).await??;
    if !cfg.remote_url.trim().is_empty() {
        let _ = remote.validate_remote(&cfg.remote_url).await?;
        if !opts.dry_run {
            ensure_git_repo_configured(remote, &vault_dir, &cfg.remote_url, &cfg.branch).await?;
        }
    }

    let mut report = SyncRunReport {
        dry_run: opts.dry_run,
        encrypted: cfg.encryption_enabled,
        ..Default::default()
    };

    // --- PULL ---
    if opts.pull {
        report.pulled = true;
        if !opts.dry_run
            && !cfg.remote_url.trim().is_empty()
            && remote_has_branch(remote, &vault_dir, &cfg.branch).await?
        {
            let (ok, _, err) = remote
                .run_git(&vault_dir, &["fetch", "origin", &cfg.branch])
                .await?;
            if !ok {
                anyhow::bail!("git fetch origin {} failed: {err}", cfg.branch);
            }
            let (has_head, _, _) = remote
                .run_git(&vault_dir, &["rev-parse", "--verify", "HEAD"])
                .await?;
            if has_head {
                let (pull_ok, _, _) = remote
                    .run_git(
                        &vault_dir,
                        &["pull", "--rebase", "--autostash", "origin", &cfg.branch],
                    )
                    .await?;
                if !pull_ok {
                    // Local SQLite DB retains local edits; resetting vault working copy lets LWW import resolve both sides cleanly.
                    let _ = remote.run_git(&vault_dir, &["rebase", "--abort"]).await;
                    let target_ref = format!("origin/{}", cfg.branch);
                    let (reset_ok, _, reset_err) = remote
                        .run_git(&vault_dir, &["reset", "--hard", &target_ref])
                        .await?;
                    if !reset_ok {
                        anyhow::bail!(
                            "git pull --rebase failed and fallback reset failed: {reset_err}"
                        );
                    }
                }
            } else {
                let (co_ok, _, co_err) = remote
                    .run_git(&vault_dir, &["checkout", "-B", &cfg.branch, "FETCH_HEAD"])
                    .await?;
                if !co_ok {
                    anyhow::bail!("git checkout FETCH_HEAD failed: {co_err}");
                }
            }
        }

        let db_pull = db.clone();
        let vault_pull = vault_dir.clone();
        let key_pull = key_path.clone();
        let backups_dir = paths.backups_dir.clone();
        let remap = opts.remap_projects.clone();
        let dry_run = opts.dry_run;
        let (pull_res, vault_enc) =
            tokio::task::spawn_blocking(move || -> Result<(Option<ImportReport>, bool)> {
                if !vault_pull.exists() {
                    return Ok((None, false));
                }
                let kp_opt = key_pull.exists().then_some(key_pull.as_path());
                let (bundle, vault_enc, pulled_hashes) =
                    read_vault_bundle_sync(&vault_pull, kp_opt)?;
                if bundle.projects.is_empty()
                    && bundle.memories.is_empty()
                    && bundle.recall_stats.is_empty()
                {
                    return Ok((
                        Some(ImportReport {
                            dry_run,
                            ..Default::default()
                        }),
                        vault_enc,
                    ));
                }
                let imp = import_portable_bundle(
                    &db_pull,
                    &backups_dir,
                    &bundle,
                    &ImportOptions {
                        dry_run,
                        remap_projects: remap,
                        create_safety_backup: true,
                        backup_kind: "pre-sync".into(),
                    },
                )?;
                if !dry_run {
                    let mut hashes = load_sync_hashes(&db_pull)?;
                    for (k, v) in pulled_hashes {
                        hashes.insert(k, v);
                    }
                    save_sync_hashes(&db_pull, &hashes)?;
                }
                Ok((Some(imp), vault_enc))
            })
            .await??;
        if vault_enc && !cfg.encryption_enabled && opts.push {
            anyhow::bail!(
                "Vault contains age-encrypted records, but local encryption is disabled. Enable age encryption before pushing to avoid downgrading the vault to plaintext."
            );
        }
        report.import_report = pull_res;
    }

    // --- PUSH ---
    if opts.push {
        if !cfg.encryption_enabled {
            let vault_check = vault_dir.clone();
            let already_enc =
                tokio::task::spawn_blocking(move || vault_has_encrypted_content(&vault_check))
                    .await?;
            if already_enc {
                anyhow::bail!(
                    "Vault contains age-encrypted records, but local encryption is disabled. Enable age encryption before pushing to avoid downgrading the vault to plaintext."
                );
            }
        }
        report.pushed = true;
        let db_push = db.clone();
        let vault_push = vault_dir.clone();
        let key_push = key_path.clone();
        let enc = cfg.encryption_enabled;
        let include_rs = cfg.include_recall_stats;
        let dry_run = opts.dry_run;

        let (written, unchanged, removed, pub_str) = tokio::task::spawn_blocking(
            move || -> Result<(usize, usize, usize, Option<String>)> {
                let bundle = export_portable_bundle(
                    &db_push,
                    &ExportOptions {
                        project_id: None,
                        include_recall_stats: include_rs,
                        include_tombstones: true,
                        include_local_only: false, // Hard gate: never sync local_only/paused
                    },
                )?;
                let (recipient, pub_str) = if enc {
                    let id = load_age_identity(&key_push)?;
                    let rec = id.to_public();
                    let rec_str = rec.to_string();
                    (Some(rec), Some(rec_str))
                } else {
                    (None, None)
                };
                let mut hashes = load_sync_hashes(&db_push)?;
                if dry_run {
                    let (w, u, r) = inspect_vault_delta_dry_run(
                        &vault_push,
                        &bundle,
                        enc,
                        pub_str.as_deref(),
                        &hashes,
                    )?;
                    return Ok((w, u, r, pub_str));
                }
                let (w, u, r) = materialize_vault_sync(
                    &vault_push,
                    &bundle,
                    enc,
                    recipient.as_ref(),
                    &mut hashes,
                )?;
                save_sync_hashes(&db_push, &hashes)?;
                Ok((w, u, r, pub_str))
            },
        )
        .await??;

        cfg.encryption_recipient = pub_str;
        report.files_written = written;
        report.files_unchanged = unchanged;
        report.files_removed = removed;

        if !opts.dry_run && !cfg.remote_url.trim().is_empty() {
            let (st_ok, st_out, st_err) = remote
                .run_git(&vault_dir, &["status", "--porcelain"])
                .await?;
            if !st_ok {
                anyhow::bail!("git status failed: {st_err}");
            }
            if !st_out.trim().is_empty() {
                let (add_ok, _, add_err) = remote.run_git(&vault_dir, &["add", "-A"]).await?;
                if !add_ok {
                    anyhow::bail!("git add failed: {add_err}");
                }
                let msg = format!(
                    "0x1-memory sync (+{} ~{} -{})",
                    report.files_written, report.files_unchanged, report.files_removed
                );
                let (commit_ok, _, commit_err) =
                    remote.run_git(&vault_dir, &["commit", "-m", &msg]).await?;
                if !commit_ok {
                    anyhow::bail!("git commit failed: {commit_err}");
                }
                report.git_committed = true;
            }

            let has_head = remote
                .run_git(&vault_dir, &["rev-parse", "--verify", "HEAD"])
                .await
                .map(|r| r.0)
                .unwrap_or(false);
            if has_head {
                let remote_exists = remote_has_branch(remote, &vault_dir, &cfg.branch).await?;
                let needs_push = if !remote_exists {
                    true
                } else {
                    let range = format!("origin/{}..HEAD", cfg.branch);
                    let (rev_ok, rev_out, _) = remote
                        .run_git(&vault_dir, &["rev-list", "--count", &range])
                        .await?;
                    rev_ok && rev_out.trim().parse::<u64>().unwrap_or(0) > 0
                };
                if needs_push {
                    let (push_ok, _, push_err) = remote
                        .run_git(&vault_dir, &["push", "-u", "origin", &cfg.branch])
                        .await?;
                    if !push_ok {
                        anyhow::bail!("git push failed: {push_err}");
                    }
                    report.git_pushed = true;
                }
            }
        }
    }

    let summary = format!(
        "{}pull={}, push={}, written={}, unchanged={}, removed={}, committed={}, pushed={}",
        if opts.dry_run { "[dry-run] " } else { "" },
        report.pulled,
        report.pushed,
        report.files_written,
        report.files_unchanged,
        report.files_removed,
        report.git_committed,
        report.git_pushed
    );
    report.message = summary.clone();

    if !opts.dry_run {
        cfg.last_sync_at = Some(Utc::now().to_rfc3339());
        cfg.last_sync_status = Some("ok".into());
        cfg.last_sync_message = Some(summary);
        let db_save = db.clone();
        tokio::task::spawn_blocking(move || save_sync_config(&db_save, &cfg)).await??;
    }

    Ok(report)
}

pub async fn verify_vault(db: &MemoryDb, paths: &AppPaths) -> Result<VaultVerifyReport> {
    let db_c = db.clone();
    let paths_c = paths.clone();
    tokio::task::spawn_blocking(move || -> Result<VaultVerifyReport> {
        let cfg = load_sync_config(&db_c, &paths_c)?;
        let vault = PathBuf::from(&cfg.vault_dir);
        let key = PathBuf::from(&cfg.encryption_key_path);
        verify_vault_at_paths(&vault, &key)
    })
    .await?
}
