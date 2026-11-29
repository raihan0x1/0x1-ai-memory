#![deny(clippy::string_slice)]

use crate::backup::{
    ExportOptions, ImportOptions, ImportReport, PORTABLE_SCHEMA_VERSION, PortableBundle,
    PortableMemory, PortableProject, PortableRecallStat, export_portable_bundle,
    import_portable_bundle, is_safe_record_id, validate_bundle,
};
use crate::config::{AppPaths, write_atomic_bytes, write_atomic_file};
use crate::db::MemoryDb;
use crate::scrub::redact_secrets;
use age::secrecy::ExposeSecret;
use anyhow::{Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

const META_SYNC_CONFIG_KEY: &str = "sync_config_v1";
const META_SYNC_HASHES_KEY: &str = "sync_hashes_v1";
const GITHUB_API_BASE: &str = "https://api.github.com";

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

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(
                    normalized.components().next_back(),
                    Some(Component::Normal(_))
                ) {
                    normalized.pop();
                } else if !normalized.is_absolute() {
                    normalized.push(comp);
                }
            }
            other => normalized.push(other),
        }
    }
    normalized
}

fn resolve_path_for_comparison(path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let lexical = normalize_lexical(&abs);
    // Canonicalize the deepest existing ancestor after resolving `.` / `..` so symlinks align.
    let mut existing = lexical.as_path();
    let mut suffix_parts = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            break;
        };
        suffix_parts.push(name.to_os_string());
        let Some(parent) = existing.parent() else {
            break;
        };
        existing = parent;
    }
    let mut base = std::fs::canonicalize(existing).unwrap_or_else(|_| existing.to_path_buf());
    for part in suffix_parts.into_iter().rev() {
        base.push(part);
    }
    normalize_lexical(&base)
}

/// Ensures an `age` key file cannot be placed inside the synced vault directory.
pub fn ensure_key_outside_vault(key_path: &Path, vault_dir: &Path) -> Result<()> {
    let norm_key = resolve_path_for_comparison(key_path);
    let norm_vault = resolve_path_for_comparison(vault_dir);
    if norm_key == norm_vault || norm_key.starts_with(&norm_vault) {
        anyhow::bail!(
            "Security error: encryption key path '{}' must be outside the sync vault directory '{}'",
            key_path.display(),
            vault_dir.display()
        );
    }
    Ok(())
}

pub fn parse_github_owner_repo(remote_url: &str) -> Result<Option<(String, String)>> {
    let trimmed = remote_url.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.to_ascii_lowercase().contains("gist.github.com") {
        anyhow::bail!(
            "GitHub Gists are rejected because secret gists are publicly accessible by URL and truncated at 1 MB. Use a private GitHub repository instead."
        );
    }

    let path_part = if let Some(rest) = trimmed.strip_prefix("git@github.com:") {
        Some(rest)
    } else if let Some(rest) = trimmed.strip_prefix("ssh://git@github.com/") {
        Some(rest)
    } else if let Some(rest) = trimmed.strip_prefix("https://github.com/") {
        Some(rest)
    } else if let Some(rest) = trimmed.strip_prefix("http://github.com/") {
        Some(rest)
    } else {
        trimmed.strip_prefix("github.com/")
    };

    let Some(rest) = path_part else {
        return Ok(None);
    };
    let clean = rest.trim_matches('/');
    let clean = clean.strip_suffix(".git").unwrap_or(clean);
    let mut segments = clean.split('/').filter(|s| !s.is_empty());
    let Some(owner) = segments.next() else {
        anyhow::bail!("Could not parse GitHub owner/repo from remote '{trimmed}'");
    };
    let Some(repo) = segments.next() else {
        anyhow::bail!("Could not parse GitHub repository name from remote '{trimmed}'");
    };
    Ok(Some((owner.to_string(), repo.to_string())))
}

pub async fn validate_sync_remote(remote_url: &str) -> Result<RemoteVisibility> {
    validate_sync_remote_with_api_base(remote_url, GITHUB_API_BASE).await
}

pub(crate) async fn validate_sync_remote_with_api_base(
    remote_url: &str,
    api_base: &str,
) -> Result<RemoteVisibility> {
    let trimmed = remote_url.trim();
    if trimmed.is_empty() {
        return Ok(RemoteVisibility::LocalOnly);
    }
    let Some((owner, repo)) = parse_github_owner_repo(trimmed)? else {
        return Ok(RemoteVisibility::NonGitHub);
    };

    let token = std::env::var("GITHUB_TOKEN")
        .ok()
        .filter(|t| !t.trim().is_empty())
        .or_else(|| {
            std::env::var("GH_TOKEN")
                .ok()
                .filter(|t| !t.trim().is_empty())
        });

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?;
    let url = format!("{}/repos/{owner}/{repo}", api_base.trim_end_matches('/'));
    let mut req = client
        .get(&url)
        .header(
            reqwest::header::USER_AGENT,
            concat!("0x1-ai-memory/", env!("CARGO_PKG_VERSION")),
        )
        .header(reqwest::header::ACCEPT, "application/vnd.github+json");
    if let Some(ref tok) = token {
        req = req.bearer_auth(tok);
    }

    let resp = req.send().await.with_context(|| {
        format!(
            "Failed to verify GitHub repository visibility for '{owner}/{repo}'. Check network connectivity."
        )
    })?;

    match resp.status().as_u16() {
        200 => {
            let body: serde_json::Value = resp
                .json()
                .await
                .context("Invalid JSON returned by GitHub repository API")?;
            let is_private = body
                .get("private")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if !is_private {
                anyhow::bail!(
                    "Refusing public GitHub repository '{owner}/{repo}'. AI memory vaults may only sync to private repositories."
                );
            }
            Ok(RemoteVisibility::VerifiedPrivate)
        }
        404 => {
            if token.is_some() {
                anyhow::bail!(
                    "GitHub repository '{owner}/{repo}' was not found or the token cannot access it (HTTP 404)."
                );
            }
            // GitHub returns 404 for private repos when queried unauthenticated; SSH/credential helper handles git transport.
            Ok(RemoteVisibility::PrivateAssumedUnauthenticated)
        }
        code => {
            anyhow::bail!("Could not verify GitHub repository '{owner}/{repo}' (HTTP {code}).");
        }
    }
}

fn parse_age_identity_text(raw: &str) -> Result<age::x25519::Identity> {
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        return trimmed
            .parse::<age::x25519::Identity>()
            .map_err(|e| anyhow::anyhow!("Invalid age X25519 identity key: {e}"));
    }
    anyhow::bail!("No AGE-SECRET-KEY line found in identity input")
}

pub fn load_age_identity(key_path: &Path) -> Result<age::x25519::Identity> {
    if !key_path.exists() {
        anyhow::bail!("Encryption key file not found at {}", key_path.display());
    }
    let raw = std::fs::read_to_string(key_path)
        .with_context(|| format!("Failed to read age key at {}", key_path.display()))?;
    parse_age_identity_text(&raw)
}

pub fn read_age_public_key_if_present(key_path: &Path) -> Option<String> {
    load_age_identity(key_path)
        .ok()
        .map(|id| id.to_public().to_string())
}

fn ensure_owner_only_dir(dir: &Path) -> Result<()> {
    let need_create = !dir.exists();
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    if need_create {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

pub fn generate_age_key(key_path: &Path, vault_dir: &Path, force: bool) -> Result<GeneratedAgeKey> {
    ensure_key_outside_vault(key_path, vault_dir)?;
    if key_path.exists() && !force {
        anyhow::bail!(
            "Encryption key already exists at {}. Pass force=true to replace it.",
            key_path.display()
        );
    }
    if let Some(parent) = key_path.parent()
        && !parent.as_os_str().is_empty()
    {
        ensure_owner_only_dir(parent)?;
    }
    let identity = age::x25519::Identity::generate();
    let public_key = identity.to_public().to_string();
    let secret_key = identity.to_string().expose_secret().to_string();
    let formatted = format!(
        "# created: {}\n# public key: {public_key}\n{secret_key}\n",
        Utc::now().to_rfc3339()
    );
    write_atomic_bytes(key_path, formatted.as_bytes())?;
    Ok(GeneratedAgeKey {
        key_path: key_path.display().to_string(),
        public_key,
        secret_key,
    })
}

pub fn import_age_key(key_path: &Path, vault_dir: &Path, secret_key_raw: &str) -> Result<String> {
    ensure_key_outside_vault(key_path, vault_dir)?;
    let identity = parse_age_identity_text(secret_key_raw)?;
    let public_key = identity.to_public().to_string();
    let secret_key = identity.to_string().expose_secret().to_string();
    if let Some(parent) = key_path.parent()
        && !parent.as_os_str().is_empty()
    {
        ensure_owner_only_dir(parent)?;
    }
    let formatted = format!(
        "# imported: {}\n# public key: {public_key}\n{secret_key}\n",
        Utc::now().to_rfc3339()
    );
    write_atomic_bytes(key_path, formatted.as_bytes())?;
    Ok(public_key)
}

fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    format!("{:x}", hasher.finalize())
}

fn digest_tag(encrypted: bool, recipient: Option<&str>, plain_bytes: &[u8]) -> String {
    let sha = sha256_hex(plain_bytes);
    if encrypted {
        format!("enc:{}:{sha}", recipient.unwrap_or(""))
    } else {
        format!("plain:{sha}")
    }
}

fn rel_project_path(proj_id: &str, encrypted: bool) -> Result<String> {
    if !is_safe_record_id(proj_id) {
        anyhow::bail!("Unsafe project id '{proj_id}'");
    }
    let ext = if encrypted { "json.age" } else { "json" };
    Ok(format!("projects/{proj_id}.{ext}"))
}

fn rel_memory_path(mem: &PortableMemory, encrypted: bool) -> Result<String> {
    if !is_safe_record_id(&mem.id) {
        anyhow::bail!("Unsafe memory id '{}'", mem.id);
    }
    let bucket = if mem.scope == "global" {
        "global"
    } else if let Some(pid) = mem.project_id.as_deref() {
        if !is_safe_record_id(pid) {
            anyhow::bail!("Unsafe project_id '{pid}'");
        }
        pid
    } else {
        "global"
    };
    let ext = if encrypted { "json.age" } else { "json" };
    Ok(format!("memories/{bucket}/{}.{ext}", mem.id))
}

fn collect_vault_record_files(dir: &Path, base: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_vault_record_files(&path, base, out)?;
        } else if path.is_file() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if (name.ends_with(".json") || name.ends_with(".json.age"))
                && let Ok(rel) = path.strip_prefix(base)
            {
                out.push(rel.to_path_buf());
            }
        }
    }
    Ok(())
}

fn path_to_slash_rel(rel: &Path) -> String {
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

fn prune_empty_subdirs(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            prune_empty_subdirs(&path);
            let is_empty = std::fs::read_dir(&path)
                .map(|mut rd| rd.next().is_none())
                .unwrap_or(false);
            if is_empty {
                let _ = std::fs::remove_dir(&path);
            }
        }
    }
}

fn desired_vault_records(
    bundle: &PortableBundle,
    encrypted: bool,
    recipient: Option<&str>,
) -> Result<Vec<(String, Vec<u8>, String)>> {
    let mut items = Vec::with_capacity(bundle.projects.len() + bundle.memories.len());
    for proj in &bundle.projects {
        let rel = rel_project_path(&proj.id, encrypted)?;
        let mut json_bytes = serde_json::to_vec_pretty(proj)?;
        json_bytes.push(b'\n');
        let tag = digest_tag(encrypted, recipient, &json_bytes);
        items.push((rel, json_bytes, tag));
    }
    for mem in &bundle.memories {
        let rel = rel_memory_path(mem, encrypted)?;
        let mut json_bytes = serde_json::to_vec_pretty(mem)?;
        json_bytes.push(b'\n');
        let tag = digest_tag(encrypted, recipient, &json_bytes);
        items.push((rel, json_bytes, tag));
    }
    if !bundle.recall_stats.is_empty() {
        let ext = if encrypted { "json.age" } else { "json" };
        let rel = format!("recall_stats.{ext}");
        let mut json_bytes = serde_json::to_vec_pretty(&bundle.recall_stats)?;
        json_bytes.push(b'\n');
        let tag = digest_tag(encrypted, recipient, &json_bytes);
        items.push((rel, json_bytes, tag));
    }
    Ok(items)
}

fn inspect_vault_delta_dry_run(
    vault_dir: &Path,
    bundle: &PortableBundle,
    encrypted: bool,
    recipient: Option<&str>,
    cached_hashes: &HashMap<String, String>,
) -> Result<(usize, usize, usize)> {
    let items = desired_vault_records(bundle, encrypted, recipient)?;
    let mut expected = HashSet::new();
    let mut written = 0usize;
    let mut unchanged = 0usize;
    for (rel, _, tag) in &items {
        expected.insert(rel.clone());
        let target = vault_dir.join(rel);
        if target.exists() && cached_hashes.get(rel) == Some(tag) {
            unchanged += 1;
        } else {
            written += 1;
        }
    }
    let mut existing_files = Vec::new();
    collect_vault_record_files(&vault_dir.join("projects"), vault_dir, &mut existing_files)?;
    collect_vault_record_files(&vault_dir.join("memories"), vault_dir, &mut existing_files)?;
    let mut removed = existing_files
        .into_iter()
        .filter(|rel| !expected.contains(&path_to_slash_rel(rel)))
        .count();
    for rs_name in ["recall_stats.json", "recall_stats.json.age"] {
        if !expected.contains(rs_name) && vault_dir.join(rs_name).exists() {
            removed += 1;
        }
    }
    Ok((written, unchanged, removed))
}

fn vault_has_encrypted_content(vault_dir: &Path) -> bool {
    if !vault_dir.exists() {
        return false;
    }
    let manifest_encrypted = std::fs::read_to_string(vault_dir.join("manifest.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<VaultManifest>(&s).ok())
        .is_some_and(|m| m.encrypted);
    if manifest_encrypted || vault_dir.join("recall_stats.json.age").exists() {
        return true;
    }
    let mut files = Vec::new();
    let _ = collect_vault_record_files(&vault_dir.join("projects"), vault_dir, &mut files);
    let _ = collect_vault_record_files(&vault_dir.join("memories"), vault_dir, &mut files);
    files.iter().any(|p| p.to_string_lossy().ends_with(".age"))
}

fn materialize_vault_sync(
    vault_dir: &Path,
    bundle: &PortableBundle,
    encrypted: bool,
    recipient: Option<&age::x25519::Recipient>,
    cached_hashes: &mut HashMap<String, String>,
) -> Result<(usize, usize, usize)> {
    ensure_owner_only_dir(vault_dir)?;
    ensure_owner_only_dir(&vault_dir.join("projects"))?;
    ensure_owner_only_dir(&vault_dir.join("memories"))?;

    let gitignore_path = vault_dir.join(".gitignore");
    let expected_gitignore = "*.ox1-tmp-*\n.DS_Store\n*.key\nsync.age.key\n";
    let write_gitignore = std::fs::read_to_string(&gitignore_path)
        .map(|cur| cur != expected_gitignore)
        .unwrap_or(true);
    if write_gitignore {
        write_atomic_file(&gitignore_path, expected_gitignore)?;
    }

    let recipient_str = recipient.map(|r| r.to_string());
    let items = desired_vault_records(bundle, encrypted, recipient_str.as_deref())?;
    let mut expected = HashSet::new();
    let mut files_written = 0usize;
    let mut files_unchanged = 0usize;

    for (rel, plain_bytes, tag) in items {
        expected.insert(rel.clone());
        let target = vault_dir.join(&rel);
        if target.exists() && cached_hashes.get(&rel) == Some(&tag) {
            files_unchanged += 1;
            continue;
        }
        if let Some(parent) = target.parent() {
            ensure_owner_only_dir(parent)?;
        }
        if encrypted {
            let rec = recipient.context("Missing age recipient while encrypting vault")?;
            let ciphertext = age::encrypt(rec, &plain_bytes)
                .map_err(|e| anyhow::anyhow!("age encryption failed for {rel}: {e}"))?;
            write_atomic_bytes(&target, &ciphertext)?;
        } else {
            write_atomic_bytes(&target, &plain_bytes)?;
        }
        cached_hashes.insert(rel, tag);
        files_written += 1;
    }

    let mut existing_files = Vec::new();
    collect_vault_record_files(&vault_dir.join("projects"), vault_dir, &mut existing_files)?;
    collect_vault_record_files(&vault_dir.join("memories"), vault_dir, &mut existing_files)?;
    let mut files_removed = 0usize;
    for rel_path in existing_files {
        let rel_str = path_to_slash_rel(&rel_path);
        if !expected.contains(&rel_str) {
            let full = vault_dir.join(&rel_path);
            if std::fs::remove_file(&full).is_ok() {
                files_removed += 1;
            }
            cached_hashes.remove(&rel_str);
        }
    }
    for rs_name in ["recall_stats.json", "recall_stats.json.age"] {
        if !expected.contains(rs_name) {
            let full = vault_dir.join(rs_name);
            if full.exists() && std::fs::remove_file(&full).is_ok() {
                files_removed += 1;
            }
            cached_hashes.remove(rs_name);
        }
    }
    cached_hashes.retain(|k, _| expected.contains(k));
    prune_empty_subdirs(&vault_dir.join("memories"));

    let manifest_path = vault_dir.join("manifest.json");
    let existing_manifest = std::fs::read_to_string(&manifest_path)
        .ok()
        .and_then(|s| serde_json::from_str::<VaultManifest>(&s).ok());
    let manifest_mismatch = match existing_manifest {
        None => true,
        Some(ref m) => {
            m.schema_version != PORTABLE_SCHEMA_VERSION
                || m.encrypted != encrypted
                || m.age_recipient != recipient_str
        }
    };
    if manifest_mismatch || files_written > 0 || files_removed > 0 {
        let manifest = VaultManifest {
            schema_version: PORTABLE_SCHEMA_VERSION,
            exporter: "0x1-memory".into(),
            exporter_version: env!("CARGO_PKG_VERSION").into(),
            encrypted,
            age_recipient: recipient_str,
            updated_at: Utc::now().to_rfc3339(),
        };
        let body = format!("{}\n", serde_json::to_string_pretty(&manifest)?);
        write_atomic_file(&manifest_path, &body)?;
    }

    Ok((files_written, files_unchanged, files_removed))
}

fn read_vault_bundle_sync(
    vault_dir: &Path,
    key_path: Option<&Path>,
) -> Result<(PortableBundle, bool, HashMap<String, String>)> {
    let manifest_path = vault_dir.join("manifest.json");
    let manifest = if manifest_path.exists() {
        let raw = std::fs::read_to_string(&manifest_path)
            .with_context(|| format!("Failed to read {}", manifest_path.display()))?;
        let parsed: VaultManifest = serde_json::from_str(&raw)
            .with_context(|| format!("Invalid manifest JSON at {}", manifest_path.display()))?;
        if parsed.schema_version != PORTABLE_SCHEMA_VERSION {
            anyhow::bail!(
                "Unsupported vault schema_version {} (expected {PORTABLE_SCHEMA_VERSION})",
                parsed.schema_version
            );
        }
        Some(parsed)
    } else {
        None
    };

    let mut proj_files = Vec::new();
    let mut mem_files = Vec::new();
    collect_vault_record_files(&vault_dir.join("projects"), vault_dir, &mut proj_files)?;
    collect_vault_record_files(&vault_dir.join("memories"), vault_dir, &mut mem_files)?;
    proj_files.sort();
    mem_files.sort();

    let has_age_files = vault_dir.join("recall_stats.json.age").exists()
        || proj_files
            .iter()
            .chain(mem_files.iter())
            .any(|p| p.to_string_lossy().ends_with(".age"));
    let vault_encrypted = manifest.as_ref().is_some_and(|m| m.encrypted) || has_age_files;

    let identity = if vault_encrypted {
        let kp = key_path
            .context("Vault contains encrypted records, but no encryption key path is set")?;
        let id = load_age_identity(kp)?;
        if let Some(expected_pub) = manifest.as_ref().and_then(|m| m.age_recipient.as_deref()) {
            let actual_pub = id.to_public().to_string();
            if actual_pub != expected_pub {
                anyhow::bail!(
                    "Encryption key mismatch: vault was encrypted for '{expected_pub}', local key is '{actual_pub}'."
                );
            }
        }
        Some(id)
    } else {
        None
    };
    let recipient_str = identity.as_ref().map(|i| i.to_public().to_string());

    let mut projects = Vec::with_capacity(proj_files.len());
    let mut memories = Vec::with_capacity(mem_files.len());
    let mut pulled_hashes = HashMap::new();

    for rel in proj_files {
        let full = vault_dir.join(&rel);
        let raw_bytes = std::fs::read(&full)?;
        let is_enc = rel.to_string_lossy().ends_with(".age");
        let plain = if is_enc {
            let id = identity
                .as_ref()
                .context("Missing age identity to decrypt vault project")?;
            age::decrypt(id, &raw_bytes)
                .map_err(|e| anyhow::anyhow!("Failed to decrypt {}: {e}", rel.display()))?
        } else {
            raw_bytes
        };
        let proj: PortableProject = serde_json::from_slice(&plain)
            .with_context(|| format!("Invalid project JSON in {}", rel.display()))?;
        let rel_str = path_to_slash_rel(&rel);
        pulled_hashes.insert(
            rel_str,
            digest_tag(is_enc, recipient_str.as_deref(), &plain),
        );
        projects.push(proj);
    }

    for rel in mem_files {
        let full = vault_dir.join(&rel);
        let raw_bytes = std::fs::read(&full)?;
        let is_enc = rel.to_string_lossy().ends_with(".age");
        let plain = if is_enc {
            let id = identity
                .as_ref()
                .context("Missing age identity to decrypt vault memory")?;
            age::decrypt(id, &raw_bytes)
                .map_err(|e| anyhow::anyhow!("Failed to decrypt {}: {e}", rel.display()))?
        } else {
            raw_bytes
        };
        let mem: PortableMemory = serde_json::from_slice(&plain)
            .with_context(|| format!("Invalid memory JSON in {}", rel.display()))?;
        let rel_str = path_to_slash_rel(&rel);
        pulled_hashes.insert(
            rel_str,
            digest_tag(is_enc, recipient_str.as_deref(), &plain),
        );
        memories.push(mem);
    }

    let mut recall_stats = Vec::new();
    for (rs_name, is_enc) in [
        ("recall_stats.json.age", true),
        ("recall_stats.json", false),
    ] {
        let rs_path = vault_dir.join(rs_name);
        if !rs_path.exists() {
            continue;
        }
        let raw_bytes = std::fs::read(&rs_path)?;
        let plain = if is_enc {
            let id = identity
                .as_ref()
                .context("Missing age identity to decrypt vault recall_stats")?;
            age::decrypt(id, &raw_bytes)
                .map_err(|e| anyhow::anyhow!("Failed to decrypt {rs_name}: {e}"))?
        } else {
            raw_bytes
        };
        let parsed: Vec<PortableRecallStat> = serde_json::from_slice(&plain)
            .with_context(|| format!("Invalid recall_stats JSON in {rs_name}"))?;
        pulled_hashes.insert(
            rs_name.into(),
            digest_tag(is_enc, recipient_str.as_deref(), &plain),
        );
        recall_stats = parsed;
        break;
    }

    let bundle = PortableBundle {
        schema_version: PORTABLE_SCHEMA_VERSION,
        exporter: manifest
            .as_ref()
            .map(|m| m.exporter.clone())
            .unwrap_or_else(|| "0x1-memory".into()),
        exporter_version: manifest
            .as_ref()
            .map(|m| m.exporter_version.clone())
            .unwrap_or_default(),
        exported_at: manifest
            .as_ref()
            .map(|m| m.updated_at.clone())
            .unwrap_or_else(|| Utc::now().to_rfc3339()),
        projects,
        memories,
        recall_stats,
    };
    validate_bundle(&bundle)?;
    Ok((bundle, vault_encrypted, pulled_hashes))
}

async fn run_git(cwd: &Path, args: &[&str]) -> Result<(bool, String, String)> {
    let output = tokio::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .await
        .with_context(|| format!("Failed to invoke `git {}`", args.join(" ")))?;
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    Ok((output.status.success(), stdout, stderr))
}

async fn ensure_git_identity(vault_dir: &Path) -> Result<()> {
    let (ok, out, _) = run_git(vault_dir, &["config", "--get", "user.name"]).await?;
    if !ok || out.trim().is_empty() {
        let _ = run_git(vault_dir, &["config", "user.name", "0x1-memory"]).await?;
    }
    let (ok, out, _) = run_git(vault_dir, &["config", "--get", "user.email"]).await?;
    if !ok || out.trim().is_empty() {
        let _ = run_git(
            vault_dir,
            &["config", "user.email", "sync@0x1-memory.local"],
        )
        .await?;
    }
    Ok(())
}

async fn ensure_git_repo_configured(
    vault_dir: &Path,
    remote_url: &str,
    branch: &str,
) -> Result<()> {
    let dir_clone = vault_dir.to_path_buf();
    tokio::task::spawn_blocking(move || ensure_owner_only_dir(&dir_clone)).await??;

    let git_dir_exists = tokio::fs::try_exists(vault_dir.join(".git"))
        .await
        .unwrap_or(false);
    if !git_dir_exists {
        let (init_ok, _, init_err) = run_git(vault_dir, &["init", "-b", branch]).await?;
        if !init_ok {
            let (fallback_ok, _, fallback_err) = run_git(vault_dir, &["init"]).await?;
            if !fallback_ok {
                anyhow::bail!("git init failed: {init_err} / {fallback_err}");
            }
            let head_ref = format!("refs/heads/{branch}");
            let _ = run_git(vault_dir, &["symbolic-ref", "HEAD", &head_ref]).await;
        }
    }

    ensure_git_identity(vault_dir).await?;
    if !remote_url.trim().is_empty() {
        let (has_origin, current_origin, _) =
            run_git(vault_dir, &["remote", "get-url", "origin"]).await?;
        if has_origin {
            if current_origin.trim() != remote_url.trim() {
                let (ok, _, err) = run_git(
                    vault_dir,
                    &["remote", "set-url", "origin", remote_url.trim()],
                )
                .await?;
                if !ok {
                    anyhow::bail!("git remote set-url failed: {err}");
                }
            }
        } else {
            let (ok, _, err) =
                run_git(vault_dir, &["remote", "add", "origin", remote_url.trim()]).await?;
            if !ok {
                anyhow::bail!("git remote add failed: {err}");
            }
        }
    }
    Ok(())
}

async fn remote_has_branch(vault_dir: &Path, branch: &str) -> Result<bool> {
    let ref_name = format!("refs/heads/{branch}");
    let (ok, out, err) = run_git(vault_dir, &["ls-remote", "--heads", "origin", &ref_name]).await?;
    if !ok {
        anyhow::bail!("git ls-remote origin failed: {}", err.trim());
    }
    Ok(!out.trim().is_empty())
}

pub async fn inspect_sync_status(db: &MemoryDb, paths: &AppPaths) -> Result<SyncStatusResponse> {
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
        if let Ok((true, out, _)) = run_git(&vault, &["symbolic-ref", "--short", "HEAD"]).await {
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

    ensure_key_outside_vault(&key_path, &vault_dir)?;
    let visibility = validate_sync_remote(&remote_url).await?;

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
        ensure_git_repo_configured(&vault_dir, &remote_url, &branch).await?;
        if remote_has_branch(&vault_dir, &branch).await? {
            let (ok, _, err) = run_git(&vault_dir, &["fetch", "origin", &branch]).await?;
            if !ok {
                anyhow::bail!("git fetch origin {branch} failed: {err}");
            }
            let (has_head, _, _) = run_git(&vault_dir, &["rev-parse", "--verify", "HEAD"]).await?;
            if !has_head {
                let (co_ok, _, co_err) =
                    run_git(&vault_dir, &["checkout", "-B", &branch, "FETCH_HEAD"]).await?;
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
    let status = inspect_sync_status(db, paths).await?;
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
    ensure_key_outside_vault(&key_path, &vault_dir)?;

    if !cfg.remote_url.trim().is_empty() {
        let _ = validate_sync_remote(&cfg.remote_url).await?;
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
        ensure_git_repo_configured(&vault_dir, &cfg.remote_url, &cfg.branch).await?;
    }

    let db_c = db.clone();
    tokio::task::spawn_blocking(move || save_sync_config(&db_c, &cfg)).await??;
    inspect_sync_status(db, paths).await
}

pub async fn run_sync(
    db: &MemoryDb,
    paths: &AppPaths,
    opts: SyncRunOptions,
) -> Result<SyncRunReport> {
    let res = run_sync_inner(db, paths, &opts).await;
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
) -> Result<SyncRunReport> {
    if !opts.pull && !opts.push {
        anyhow::bail!("At least one of pull or push must be enabled");
    }

    let db_c = db.clone();
    let paths_c = paths.clone();
    let mut cfg = tokio::task::spawn_blocking(move || load_sync_config(&db_c, &paths_c)).await??;
    let vault_dir = PathBuf::from(&cfg.vault_dir);
    let key_path = PathBuf::from(&cfg.encryption_key_path);

    if !cfg.enabled && cfg.remote_url.trim().is_empty() && !vault_dir.exists() {
        anyhow::bail!(
            "Sync is not configured yet. Run `0x1-memory sync init` or configure a vault directory first."
        );
    }

    ensure_key_outside_vault(&key_path, &vault_dir)?;
    if !cfg.remote_url.trim().is_empty() {
        let _ = validate_sync_remote(&cfg.remote_url).await?;
        if !opts.dry_run {
            ensure_git_repo_configured(&vault_dir, &cfg.remote_url, &cfg.branch).await?;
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
            && remote_has_branch(&vault_dir, &cfg.branch).await?
        {
            let (ok, _, err) = run_git(&vault_dir, &["fetch", "origin", &cfg.branch]).await?;
            if !ok {
                anyhow::bail!("git fetch origin {} failed: {err}", cfg.branch);
            }
            let (has_head, _, _) = run_git(&vault_dir, &["rev-parse", "--verify", "HEAD"]).await?;
            if has_head {
                let (pull_ok, _, _) = run_git(
                    &vault_dir,
                    &["pull", "--rebase", "--autostash", "origin", &cfg.branch],
                )
                .await?;
                if !pull_ok {
                    // Local SQLite DB retains local edits; resetting vault working copy lets LWW import resolve both sides cleanly.
                    let _ = run_git(&vault_dir, &["rebase", "--abort"]).await;
                    let target_ref = format!("origin/{}", cfg.branch);
                    let (reset_ok, _, reset_err) =
                        run_git(&vault_dir, &["reset", "--hard", &target_ref]).await?;
                    if !reset_ok {
                        anyhow::bail!(
                            "git pull --rebase failed and fallback reset failed: {reset_err}"
                        );
                    }
                }
            } else {
                let (co_ok, _, co_err) =
                    run_git(&vault_dir, &["checkout", "-B", &cfg.branch, "FETCH_HEAD"]).await?;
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
            let (st_ok, st_out, st_err) = run_git(&vault_dir, &["status", "--porcelain"]).await?;
            if !st_ok {
                anyhow::bail!("git status failed: {st_err}");
            }
            if !st_out.trim().is_empty() {
                let (add_ok, _, add_err) = run_git(&vault_dir, &["add", "-A"]).await?;
                if !add_ok {
                    anyhow::bail!("git add failed: {add_err}");
                }
                let msg = format!(
                    "0x1-memory sync (+{} ~{} -{})",
                    report.files_written, report.files_unchanged, report.files_removed
                );
                let (commit_ok, _, commit_err) =
                    run_git(&vault_dir, &["commit", "-m", &msg]).await?;
                if !commit_ok {
                    anyhow::bail!("git commit failed: {commit_err}");
                }
                report.git_committed = true;
            }

            let has_head = run_git(&vault_dir, &["rev-parse", "--verify", "HEAD"])
                .await
                .map(|r| r.0)
                .unwrap_or(false);
            if has_head {
                let remote_exists = remote_has_branch(&vault_dir, &cfg.branch).await?;
                let needs_push = if !remote_exists {
                    true
                } else {
                    let range = format!("origin/{}..HEAD", cfg.branch);
                    let (rev_ok, rev_out, _) =
                        run_git(&vault_dir, &["rev-list", "--count", &range]).await?;
                    rev_ok && rev_out.trim().parse::<u64>().unwrap_or(0) > 0
                };
                if needs_push {
                    let (push_ok, _, push_err) =
                        run_git(&vault_dir, &["push", "-u", "origin", &cfg.branch]).await?;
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

pub fn verify_vault_at_paths(vault_dir: &Path, key_path: &Path) -> Result<VaultVerifyReport> {
    let mut rep = VaultVerifyReport {
        key_present: key_path.exists(),
        ..Default::default()
    };

    if !vault_dir.exists() {
        rep.issues.push(format!(
            "Vault directory does not exist: {}",
            vault_dir.display()
        ));
        return Ok(rep);
    }

    if let Err(err) = ensure_key_outside_vault(key_path, vault_dir) {
        rep.issues.push(err.to_string());
    }

    // Check for accidental key files inside the vault directory.
    scan_vault_for_stray_keys(vault_dir, vault_dir, &mut rep)?;

    let manifest_path = vault_dir.join("manifest.json");
    let manifest = if manifest_path.exists() {
        rep.manifest_present = true;
        match std::fs::read_to_string(&manifest_path)
            .ok()
            .and_then(|s| serde_json::from_str::<VaultManifest>(&s).ok())
        {
            Some(m) => {
                rep.encrypted = m.encrypted;
                if m.schema_version != PORTABLE_SCHEMA_VERSION {
                    rep.issues.push(format!(
                        "Unsupported manifest schema_version {}",
                        m.schema_version
                    ));
                }
                Some(m)
            }
            None => {
                rep.parse_errors += 1;
                rep.issues.push("manifest.json is corrupt JSON".into());
                None
            }
        }
    } else {
        rep.issues.push("manifest.json missing".into());
        None
    };

    let mut proj_files = Vec::new();
    let mut mem_files = Vec::new();
    collect_vault_record_files(&vault_dir.join("projects"), vault_dir, &mut proj_files)?;
    collect_vault_record_files(&vault_dir.join("memories"), vault_dir, &mut mem_files)?;
    proj_files.sort();
    mem_files.sort();

    let has_age = vault_dir.join("recall_stats.json.age").exists()
        || proj_files
            .iter()
            .chain(mem_files.iter())
            .any(|p| p.to_string_lossy().ends_with(".age"));
    let needs_decrypt = rep.encrypted || has_age;
    rep.encrypted = needs_decrypt;

    let identity = if needs_decrypt {
        match load_age_identity(key_path) {
            Ok(id) => {
                if let Some(exp) = manifest.as_ref().and_then(|m| m.age_recipient.as_deref()) {
                    let act = id.to_public().to_string();
                    if act != exp {
                        rep.decryption_errors += 1;
                        rep.issues.push(format!(
                            "Key mismatch: manifest recipient is {exp}, key public is {act}"
                        ));
                    }
                }
                Some(id)
            }
            Err(e) => {
                rep.decryption_errors += 1;
                rep.issues.push(e.to_string());
                None
            }
        }
    } else {
        None
    };

    for rel in proj_files {
        let rel_str = path_to_slash_rel(&rel);
        let is_enc = rel_str.ends_with(".age");
        if rep.encrypted && !is_enc {
            rep.issues.push(format!(
                "Plaintext project file '{rel_str}' found inside encrypted vault"
            ));
        }
        rep.projects_checked += 1;
        let bytes = match std::fs::read(vault_dir.join(&rel)) {
            Ok(b) => b,
            Err(e) => {
                rep.parse_errors += 1;
                rep.issues.push(format!("Read error on {rel_str}: {e}"));
                continue;
            }
        };
        let plain = if is_enc {
            let Some(ref id) = identity else {
                rep.decryption_errors += 1;
                continue;
            };
            match age::decrypt(id, &bytes) {
                Ok(p) => p,
                Err(e) => {
                    rep.decryption_errors += 1;
                    rep.issues
                        .push(format!("Decryption failed on {rel_str}: {e}"));
                    continue;
                }
            }
        } else {
            bytes
        };
        match serde_json::from_slice::<PortableProject>(&plain) {
            Ok(p) => {
                let pm = p.privacy_mode.trim().to_ascii_lowercase();
                if matches!(
                    pm.as_str(),
                    "local_only" | "local-only" | "paused" | "private"
                ) {
                    rep.private_project_leaks += 1;
                    rep.issues.push(format!(
                        "Privacy leak: project '{}' in vault has privacy_mode '{}'",
                        p.id, p.privacy_mode
                    ));
                }
            }
            Err(e) => {
                rep.parse_errors += 1;
                rep.issues.push(format!("Parse error on {rel_str}: {e}"));
            }
        }
    }

    for rel in mem_files {
        let rel_str = path_to_slash_rel(&rel);
        let is_enc = rel_str.ends_with(".age");
        if rep.encrypted && !is_enc {
            rep.issues.push(format!(
                "Plaintext memory file '{rel_str}' found inside encrypted vault"
            ));
        }
        rep.memories_checked += 1;
        let bytes = match std::fs::read(vault_dir.join(&rel)) {
            Ok(b) => b,
            Err(e) => {
                rep.parse_errors += 1;
                rep.issues.push(format!("Read error on {rel_str}: {e}"));
                continue;
            }
        };
        let plain = if is_enc {
            let Some(ref id) = identity else {
                rep.decryption_errors += 1;
                continue;
            };
            match age::decrypt(id, &bytes) {
                Ok(p) => p,
                Err(e) => {
                    rep.decryption_errors += 1;
                    rep.issues
                        .push(format!("Decryption failed on {rel_str}: {e}"));
                    continue;
                }
            }
        } else {
            bytes
        };
        match serde_json::from_slice::<PortableMemory>(&plain) {
            Ok(m) => {
                let secret_found = [&m.title, &m.summary, &m.content]
                    .iter()
                    .any(|s| redact_secrets(s) != **s)
                    || m.files.iter().any(|f| redact_secrets(f) != *f)
                    || m.tags.iter().any(|t| redact_secrets(t) != *t);
                if secret_found {
                    rep.secret_leaks += 1;
                    rep.issues.push(format!(
                        "Unredacted secret pattern detected in {rel_str} (memory '{}')",
                        m.id
                    ));
                }
            }
            Err(e) => {
                rep.parse_errors += 1;
                rep.issues.push(format!("Parse error on {rel_str}: {e}"));
            }
        }
    }

    for (rs_name, is_enc) in [
        ("recall_stats.json.age", true),
        ("recall_stats.json", false),
    ] {
        let rs_path = vault_dir.join(rs_name);
        if !rs_path.exists() {
            continue;
        }
        if rep.encrypted && !is_enc {
            rep.issues.push(format!(
                "Plaintext recall stats file '{rs_name}' found inside encrypted vault"
            ));
        }
        let bytes = match std::fs::read(&rs_path) {
            Ok(b) => b,
            Err(e) => {
                rep.parse_errors += 1;
                rep.issues.push(format!("Read error on {rs_name}: {e}"));
                continue;
            }
        };
        let plain = if is_enc {
            let Some(ref id) = identity else {
                rep.decryption_errors += 1;
                continue;
            };
            match age::decrypt(id, &bytes) {
                Ok(p) => p,
                Err(e) => {
                    rep.decryption_errors += 1;
                    rep.issues
                        .push(format!("Decryption failed on {rs_name}: {e}"));
                    continue;
                }
            }
        } else {
            bytes
        };
        if let Err(e) = serde_json::from_slice::<Vec<PortableRecallStat>>(&plain) {
            rep.parse_errors += 1;
            rep.issues.push(format!("Parse error on {rs_name}: {e}"));
        }
    }

    rep.ok = rep.manifest_present
        && rep.decryption_errors == 0
        && rep.parse_errors == 0
        && rep.secret_leaks == 0
        && rep.private_project_leaks == 0
        && rep.issues.is_empty();
    Ok(rep)
}

fn scan_vault_for_stray_keys(
    dir: &Path,
    vault_root: &Path,
    rep: &mut VaultVerifyReport,
) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name == ".git" {
            continue;
        }
        if path.is_dir() {
            scan_vault_for_stray_keys(&path, vault_root, rep)?;
        } else if path.is_file() {
            let rel = path.strip_prefix(vault_root).unwrap_or(&path);
            if name.ends_with(".key") || name == "sync.age.key" {
                rep.issues.push(format!(
                    "Key filename '{}' must never exist inside vault",
                    rel.display()
                ));
            } else if !name.ends_with(".age")
                && let Ok(text) = std::fs::read_to_string(&path)
                && text.contains("AGE-SECRET-KEY-1")
            {
                rep.secret_leaks += 1;
                rep.issues.push(format!(
                    "AGE-SECRET-KEY material detected inside '{}'",
                    rel.display()
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{NewMemoryInput, UpdateMemoryInput};
    use crate::project::ProjectIdentity;
    use tempfile::tempdir;

    fn proj(id: &str, name: &str, remote: Option<&str>, root: &str) -> ProjectIdentity {
        ProjectIdentity {
            id: id.into(),
            name: name.into(),
            remote_url: remote.map(Into::into),
            root_path: root.into(),
            branch: Some("main".into()),
        }
    }

    async fn run_git_test(args: &[&str]) {
        let out = tokio::process::Command::new("git")
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .await
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[tokio::test]
    async fn rejects_gist_and_public_github_repo_and_allows_private_via_mock_api() {
        use axum::{Router, extract::Path as AxumPath, http::StatusCode, routing::get};

        assert!(parse_github_owner_repo("https://gist.github.com/user/abc").is_err());
        assert_eq!(
            parse_github_owner_repo("git@github.com:Alice/Vault.git").unwrap(),
            Some(("Alice".into(), "Vault".into()))
        );
        assert_eq!(
            parse_github_owner_repo("https://github.com/Alice/Vault.git").unwrap(),
            Some(("Alice".into(), "Vault".into()))
        );
        assert_eq!(parse_github_owner_repo("/tmp/bare.git").unwrap(), None);

        let router = Router::new().route(
            "/repos/{owner}/{repo}",
            get(
                |AxumPath((owner, repo)): AxumPath<(String, String)>| async move {
                    match (owner.as_str(), repo.as_str()) {
                        ("alice", "public-vault") => (
                            StatusCode::OK,
                            axum::Json(serde_json::json!({ "private": false })),
                        ),
                        ("alice", "private-vault") => (
                            StatusCode::OK,
                            axum::Json(serde_json::json!({ "private": true })),
                        ),
                        _ => (StatusCode::NOT_FOUND, axum::Json(serde_json::json!({}))),
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let base = format!("http://{addr}");

        assert!(
            validate_sync_remote_with_api_base("https://github.com/alice/public-vault.git", &base)
                .await
                .is_err()
        );
        assert_eq!(
            validate_sync_remote_with_api_base("git@github.com:alice/private-vault.git", &base)
                .await
                .unwrap(),
            RemoteVisibility::VerifiedPrivate
        );
        if std::env::var("GITHUB_TOKEN").is_err() && std::env::var("GH_TOKEN").is_err() {
            assert_eq!(
                validate_sync_remote_with_api_base(
                    "https://github.com/alice/unauth-private",
                    &base
                )
                .await
                .unwrap(),
                RemoteVisibility::PrivateAssumedUnauthenticated
            );
        }
        server.abort();
    }

    #[test]
    fn rejects_age_key_inside_vault_directory() {
        let tmp = tempdir().unwrap();
        let vault = tmp.path().join("vault");
        std::fs::create_dir_all(&vault).unwrap();

        assert!(ensure_key_outside_vault(&vault.join("sync.age.key"), &vault).is_err());
        assert!(ensure_key_outside_vault(&vault.join("sub/../k.key"), &vault).is_err());
        assert!(generate_age_key(&vault.join("inside.key"), &vault, false).is_err());
        assert!(ensure_key_outside_vault(&tmp.path().join("sync.age.key"), &vault).is_ok());
    }

    #[tokio::test]
    async fn two_laptop_git_bare_repo_sync_tombstones_lww_and_local_only_gate() {
        let tmp = tempdir().unwrap();
        let bare = tmp.path().join("remote.git");
        let bare_str = bare.to_string_lossy().to_string();
        run_git_test(&["init", "--bare", "-b", "main", &bare_str]).await;

        let dir_a = tmp.path().join("laptop-a");
        let dir_b = tmp.path().join("laptop-b");
        let paths_a = AppPaths::from_dir(dir_a.clone());
        let paths_b = AppPaths::from_dir(dir_b.clone());
        let (db_a, db_b) = tokio::task::spawn_blocking(move || {
            let a = MemoryDb::open(&paths_a.db_path).unwrap();
            let b = MemoryDb::open(&paths_b.db_path).unwrap();
            (a, b)
        })
        .await
        .unwrap();
        let paths_a = AppPaths::from_dir(dir_a);
        let paths_b = AppPaths::from_dir(dir_b);

        let (m1, m2) = tokio::task::spawn_blocking({
            let db_a = db_a.clone();
            move || {
                db_a.upsert_project(&proj(
                    "proj_shared",
                    "shared",
                    Some("github.com/u/shared"),
                    "/Users/a/shared",
                ))
                .unwrap();
                db_a.upsert_project(&proj(
                    "proj_local_a",
                    "local-a",
                    Some("github.com/u/local-a"),
                    "/Users/a/local-a",
                ))
                .unwrap();
                db_a.set_project_privacy("proj_local_a", "local_only")
                    .unwrap();

                let m1 = db_a
                    .create_memory(
                        NewMemoryInput {
                            scope: Some("project".into()),
                            project_id: Some("proj_shared".into()),
                            session_id: None,
                            source_client: Some("claude-code".into()),
                            memory_type: "decision".into(),
                            title: "M1 delete target".into(),
                            summary: "Will be tombstoned".into(),
                            content: "Body 1".into(),
                            files: None,
                            tags: None,
                            status: None,
                            supersedes_id: None,
                        },
                        None,
                    )
                    .unwrap();
                let m2 = db_a
                    .create_memory(
                        NewMemoryInput {
                            scope: Some("project".into()),
                            project_id: Some("proj_shared".into()),
                            session_id: None,
                            source_client: Some("codex".into()),
                            memory_type: "architecture".into(),
                            title: "M2 conflict test".into(),
                            summary: "Summary v1".into(),
                            content: "Initial body".into(),
                            files: None,
                            tags: None,
                            status: None,
                            supersedes_id: None,
                        },
                        None,
                    )
                    .unwrap();
                db_a.create_memory(
                    NewMemoryInput {
                        scope: Some("project".into()),
                        project_id: Some("proj_local_a".into()),
                        session_id: None,
                        source_client: Some("codex".into()),
                        memory_type: "pattern".into(),
                        title: "Private local_only memory".into(),
                        summary: "Never leaves laptop A".into(),
                        content: "Secret local only body".into(),
                        files: None,
                        tags: None,
                        status: None,
                        supersedes_id: None,
                    },
                    None,
                )
                .unwrap();
                (m1, m2)
            }
        })
        .await
        .unwrap();

        init_sync(
            &db_a,
            &paths_a,
            SyncInitOptions {
                remote_url: Some(bare_str.clone()),
                vault_dir: None,
                branch: "main".into(),
                encryption_enabled: false,
                key_file: None,
                include_recall_stats: false,
            },
        )
        .await
        .unwrap();
        let rep_a1 = run_sync(&db_a, &paths_a, SyncRunOptions::default())
            .await
            .unwrap();
        assert!(rep_a1.git_pushed);

        init_sync(
            &db_b,
            &paths_b,
            SyncInitOptions {
                remote_url: Some(bare_str.clone()),
                vault_dir: None,
                branch: "main".into(),
                encryption_enabled: false,
                key_file: None,
                include_recall_stats: false,
            },
        )
        .await
        .unwrap();
        let rep_b1 = run_sync(&db_b, &paths_b, SyncRunOptions::default())
            .await
            .unwrap();
        assert_eq!(rep_b1.import_report.unwrap().memories_inserted, 2);

        // Laptop A deletes M1 (tombstone) & creates M3; Laptop B edits M2 & creates M4 offline.
        // Also ensure deterministic LWW ordering on M2: A edits M2 first, then B edits M2 later.
        let (m3, m4) = tokio::task::spawn_blocking({
            let db_a = db_a.clone();
            let db_b = db_b.clone();
            let m1_id = m1.id.clone();
            let m2_id = m2.id.clone();
            move || {
                db_a.delete_memory(&m1_id).unwrap();
                db_a.update_memory(
                    &m2_id,
                    UpdateMemoryInput {
                        status: None,
                        title: Some("M2 from A (older)".into()),
                        summary: None,
                        content: None,
                        files: None,
                        tags: None,
                        superseded_by: None,
                    },
                )
                .unwrap();
                let m3 = db_a
                    .create_memory(
                        NewMemoryInput {
                            scope: Some("global".into()),
                            project_id: None,
                            session_id: None,
                            source_client: Some("antigravity".into()),
                            memory_type: "preference".into(),
                            title: "M3 from laptop A".into(),
                            summary: "Parallel insert A".into(),
                            content: "No conflict".into(),
                            files: None,
                            tags: None,
                            status: None,
                            supersedes_id: None,
                        },
                        None,
                    )
                    .unwrap();
                std::thread::sleep(std::time::Duration::from_millis(20));
                db_b.update_memory(
                    &m2_id,
                    UpdateMemoryInput {
                        status: Some("pinned".into()),
                        title: Some("M2 from B (newer wins)".into()),
                        summary: None,
                        content: None,
                        files: None,
                        tags: None,
                        superseded_by: None,
                    },
                )
                .unwrap();
                let m4 = db_b
                    .create_memory(
                        NewMemoryInput {
                            scope: Some("global".into()),
                            project_id: None,
                            session_id: None,
                            source_client: Some("opencode".into()),
                            memory_type: "preference".into(),
                            title: "M4 from laptop B".into(),
                            summary: "Parallel insert B".into(),
                            content: "No conflict".into(),
                            files: None,
                            tags: None,
                            status: None,
                            supersedes_id: None,
                        },
                        None,
                    )
                    .unwrap();
                (m3, m4)
            }
        })
        .await
        .unwrap();

        run_sync(&db_a, &paths_a, SyncRunOptions::default())
            .await
            .unwrap();
        // B pushes & pulls against A's tombstone + M2 older edit -> LWW conflict auto-resolves cleanly!
        run_sync(&db_b, &paths_b, SyncRunOptions::default())
            .await
            .unwrap();
        // A pulls B's M4 & newer M2.
        run_sync(&db_a, &paths_a, SyncRunOptions::default())
            .await
            .unwrap();

        tokio::task::spawn_blocking({
            let db_a = db_a.clone();
            let db_b = db_b.clone();
            let m1_id = m1.id.clone();
            let m2_id = m2.id.clone();
            let m3_id = m3.id.clone();
            let m4_id = m4.id.clone();
            move || {
                // Tombstone prevented resurrection on BOTH laptops!
                assert!(
                    db_a.get_memories_by_ids(std::slice::from_ref(&m1_id))
                        .unwrap()
                        .is_empty()
                );
                assert!(
                    db_b.get_memories_by_ids(std::slice::from_ref(&m1_id))
                        .unwrap()
                        .is_empty()
                );

                // Both parallel global memories and newer M2 present on BOTH laptops!
                let a_m2 = db_a
                    .get_memories_by_ids(std::slice::from_ref(&m2_id))
                    .unwrap();
                let b_m2 = db_b
                    .get_memories_by_ids(std::slice::from_ref(&m2_id))
                    .unwrap();
                assert_eq!(a_m2[0].title, "M2 from B (newer wins)");
                assert_eq!(b_m2[0].title, "M2 from B (newer wins)");
                assert_eq!(db_b.get_memories_by_ids(&[m3_id]).unwrap().len(), 1);
                assert_eq!(db_a.get_memories_by_ids(&[m4_id]).unwrap().len(), 1);

                // Toggle proj_shared on Laptop A to local_only -> pruning removes it from vault!
                db_a.set_project_privacy("proj_shared", "local_only")
                    .unwrap();
            }
        })
        .await
        .unwrap();

        let prune_rep = run_sync(&db_a, &paths_a, SyncRunOptions::default())
            .await
            .unwrap();
        assert!(prune_rep.files_removed >= 2);
        let leaked_proj_exists = tokio::fs::try_exists(
            paths_a
                .default_vault_dir()
                .join("projects/proj_shared.json"),
        )
        .await
        .unwrap();
        assert!(!leaked_proj_exists);
    }

    #[tokio::test]
    async fn phase3_age_e2ee_sync_dirty_tracking_and_verify() {
        let tmp = tempdir().unwrap();
        let bare = tmp.path().join("remote-e2ee.git");
        let bare_str = bare.to_string_lossy().to_string();
        run_git_test(&["init", "--bare", "-b", "main", &bare_str]).await;

        let dir_a = tmp.path().join("laptop-a");
        let dir_b = tmp.path().join("laptop-b");
        let dir_c = tmp.path().join("laptop-c-wrong-key");
        let paths_a = AppPaths::from_dir(dir_a);
        let paths_b = AppPaths::from_dir(dir_b);
        let paths_c = AppPaths::from_dir(dir_c);

        let (db_a, db_b, db_c) = tokio::task::spawn_blocking({
            let pa = paths_a.clone();
            let pb = paths_b.clone();
            let pc = paths_c.clone();
            move || {
                let a = MemoryDb::open(&pa.db_path).unwrap();
                let b = MemoryDb::open(&pb.db_path).unwrap();
                let c = MemoryDb::open(&pc.db_path).unwrap();
                a.create_memory(
                    NewMemoryInput {
                        scope: Some("global".into()),
                        project_id: None,
                        session_id: None,
                        source_client: Some("opencode".into()),
                        memory_type: "decision".into(),
                        title: "Encrypted E2EE Sentinel Title".into(),
                        summary: "Confidential architecture summary".into(),
                        content: "Confidential E2EE payload text".into(),
                        files: None,
                        tags: None,
                        status: None,
                        supersedes_id: None,
                    },
                    None,
                )
                .unwrap();
                (a, b, c)
            }
        })
        .await
        .unwrap();

        let init_a = init_sync(
            &db_a,
            &paths_a,
            SyncInitOptions {
                remote_url: Some(bare_str.clone()),
                vault_dir: None,
                branch: "main".into(),
                encryption_enabled: true,
                key_file: None,
                include_recall_stats: false,
            },
        )
        .await
        .unwrap();
        let gen_key = init_a.generated_key.unwrap();

        let push1 = run_sync(&db_a, &paths_a, SyncRunOptions::default())
            .await
            .unwrap();
        assert_eq!(push1.files_written, 1);
        assert!(push1.encrypted);

        // Verify raw file on disk contains ciphertext and zero plaintext.
        let mut mem_files = Vec::new();
        let vault_a = paths_a.default_vault_dir();
        tokio::task::spawn_blocking({
            let vault_a = vault_a.clone();
            move || {
                collect_vault_record_files(&vault_a.join("memories"), &vault_a, &mut mem_files)
                    .unwrap();
                assert_eq!(mem_files.len(), 1);
                assert!(mem_files[0].to_string_lossy().ends_with(".json.age"));
                let cipher_bytes = std::fs::read(vault_a.join(&mem_files[0])).unwrap();
                let lossy = String::from_utf8_lossy(&cipher_bytes);
                assert!(!lossy.contains("Encrypted E2EE Sentinel Title"));
                assert!(!lossy.contains("Confidential E2EE payload text"));
            }
        })
        .await
        .unwrap();

        // Second no-op sync must write 0 files & make 0 Git commits (dirty-hash tracking!).
        let push2 = run_sync(&db_a, &paths_a, SyncRunOptions::default())
            .await
            .unwrap();
        assert_eq!(push2.files_written, 0);
        assert_eq!(push2.files_unchanged, 1);
        assert!(!push2.git_committed);

        let verify_ok = verify_vault(&db_a, &paths_a).await.unwrap();
        assert!(verify_ok.ok, "issues: {:?}", verify_ok.issues);
        assert!(verify_ok.encrypted);
        assert_eq!(verify_ok.memories_checked, 1);

        // Laptop B imports shared secret key and decrypts synced memories cleanly.
        tokio::task::spawn_blocking({
            let kb = paths_b.default_sync_key_path();
            let vb = paths_b.default_vault_dir();
            let sec = gen_key.secret_key.clone();
            move || {
                import_age_key(&kb, &vb, &sec).unwrap();
            }
        })
        .await
        .unwrap();

        init_sync(
            &db_b,
            &paths_b,
            SyncInitOptions {
                remote_url: Some(bare_str.clone()),
                vault_dir: None,
                branch: "main".into(),
                encryption_enabled: true,
                key_file: None,
                include_recall_stats: false,
            },
        )
        .await
        .unwrap();
        let sync_b = run_sync(&db_b, &paths_b, SyncRunOptions::default())
            .await
            .unwrap();
        assert_eq!(sync_b.import_report.unwrap().memories_inserted, 1);

        // Laptop C generates a DIFFERENT key -> pulling encrypted vault must fail clearly!
        init_sync(
            &db_c,
            &paths_c,
            SyncInitOptions {
                remote_url: Some(bare_str),
                vault_dir: None,
                branch: "main".into(),
                encryption_enabled: true,
                key_file: None,
                include_recall_stats: false,
            },
        )
        .await
        .unwrap();
        assert!(
            run_sync(&db_c, &paths_c, SyncRunOptions::default())
                .await
                .is_err()
        );

        // Disabling encryption and trying to push into an encrypted vault must fail cleanly!
        update_sync_config(
            &db_a,
            &paths_a,
            SyncConfigPatch {
                enabled: None,
                vault_dir: None,
                remote_url: None,
                branch: None,
                include_recall_stats: None,
                encryption_enabled: Some(false),
                encryption_key_path: None,
            },
        )
        .await
        .unwrap();
        assert!(
            run_sync(
                &db_a,
                &paths_a,
                SyncRunOptions {
                    pull: false,
                    push: true,
                    dry_run: false,
                    remap_projects: HashMap::new(),
                }
            )
            .await
            .is_err()
        );

        // Stray plaintext leak inside encrypted vault fails verify_vault!
        tokio::fs::write(
            vault_a.join("memories/global/mem_leak.json"),
            b"{\"title\":\"oops\"}",
        )
        .await
        .unwrap();
        let verify_leaked = verify_vault(&db_a, &paths_a).await.unwrap();
        assert!(!verify_leaked.ok);
    }
}
