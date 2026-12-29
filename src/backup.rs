#![deny(clippy::string_slice)]

use crate::config::write_atomic_file;
use crate::db::MemoryDb;
use crate::models::MemoryCorrection;
use crate::project::normalize_remote_url;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub const PORTABLE_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupFileInfo {
    pub filename: String,
    pub path: String,
    pub kind: String,
    pub size_bytes: u64,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupRunResult {
    pub backup: BackupFileInfo,
    pub pruned: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExportFormat {
    Json,
    Jsonl,
}

impl ExportFormat {
    pub fn parse(raw: Option<&str>, path: Option<&Path>) -> Result<Self> {
        if let Some(fmt) = raw.map(|s| s.trim().to_ascii_lowercase())
            && !fmt.is_empty()
        {
            return match fmt.as_str() {
                "json" => Ok(Self::Json),
                "jsonl" | "ndjson" => Ok(Self::Jsonl),
                other => {
                    anyhow::bail!("Unsupported export format '{other}' (expected json or jsonl)")
                }
            };
        }
        if let Some(p) = path
            && p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "jsonl" | "ndjson"))
        {
            return Ok(Self::Jsonl);
        }
        Ok(Self::Json)
    }

    pub fn extension(&self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Jsonl => "jsonl",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortableProject {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub remote_url: Option<String>,
    pub privacy_mode: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortableMemory {
    pub id: String,
    pub scope: String,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub project_remote_url: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    pub source_client: String,
    pub memory_type: String,
    pub title: String,
    pub summary: String,
    pub content: String,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub status: String,
    #[serde(default)]
    pub superseded_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub corrections: Vec<MemoryCorrection>,
    /// When `corrections` last changed; merged separately from `updated_at`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corrected_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub deleted_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortableRecallStat {
    pub memory_id: String,
    pub recall_count: i64,
    #[serde(default)]
    pub last_recalled_at: Option<String>,
    #[serde(default)]
    pub clients: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortableBundle {
    pub schema_version: u32,
    pub exporter: String,
    pub exporter_version: String,
    pub exported_at: String,
    #[serde(default)]
    pub projects: Vec<PortableProject>,
    #[serde(default)]
    pub memories: Vec<PortableMemory>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recall_stats: Vec<PortableRecallStat>,
}

#[derive(Debug, Clone)]
pub struct ExportOptions {
    pub project_id: Option<String>,
    pub include_recall_stats: bool,
    pub include_tombstones: bool,
    pub include_local_only: bool,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            project_id: None,
            include_recall_stats: true,
            include_tombstones: false,
            include_local_only: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ImportOptions {
    pub dry_run: bool,
    pub remap_projects: HashMap<String, String>,
    pub create_safety_backup: bool,
    pub backup_kind: String,
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self {
            dry_run: false,
            remap_projects: HashMap::new(),
            create_safety_backup: true,
            backup_kind: "pre-import".into(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ImportReport {
    pub dry_run: bool,
    pub backup_path: Option<String>,
    pub projects_matched: usize,
    #[serde(default)]
    pub projects_updated_remote: usize,
    pub projects_created: usize,
    pub memories_inserted: usize,
    pub memories_updated: usize,
    pub memories_skipped_older: usize,
    pub memories_tombstoned: usize,
    pub recall_stats_merged: usize,
    #[serde(default)]
    pub corrections_merged: usize,
    pub embeddings_queued_hint: usize,
    #[serde(default)]
    pub unmapped_local_projects: Vec<String>,
}

fn sanitize_backup_kind(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if cleaned.is_empty() {
        "manual".into()
    } else {
        cleaned
    }
}

fn detect_backup_kind(filename: &str) -> String {
    let Some(stem) = filename
        .strip_prefix("memory.db.")
        .and_then(|s| s.strip_suffix(".backup"))
    else {
        return "other".into();
    };
    for prefix in ["pre-import-", "pre-sync-", "pre-rescrub-", "manual-"] {
        if stem.starts_with(prefix) {
            return prefix.trim_end_matches('-').to_string();
        }
    }
    stem.split('-')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("other")
        .to_string()
}

pub fn create_backup(
    db: &MemoryDb,
    backups_dir: &Path,
    custom_output: Option<&Path>,
    kind: &str,
    keep: usize,
) -> Result<BackupRunResult> {
    let clean_kind = sanitize_backup_kind(kind);
    let now = Utc::now();
    let target: PathBuf = match custom_output {
        Some(path) => path.to_path_buf(),
        None => {
            let stamp = now.format("%Y%m%dT%H%M%SZ");
            let base = backups_dir.join(format!("memory.db.{clean_kind}-{stamp}.backup"));
            if base.exists() {
                let mut chosen = backups_dir.join(format!(
                    "memory.db.{clean_kind}-{stamp}-{}.backup",
                    Uuid::now_v7().simple()
                ));
                while chosen.exists() {
                    chosen = backups_dir.join(format!(
                        "memory.db.{clean_kind}-{stamp}-{}.backup",
                        Uuid::now_v7().simple()
                    ));
                }
                chosen
            } else {
                base
            }
        }
    };

    let size_bytes = db.vacuum_backup_to(&target)?;
    let filename = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("memory.db.backup")
        .to_string();
    let backup = BackupFileInfo {
        filename,
        path: target.display().to_string(),
        kind: if custom_output.is_some() {
            clean_kind
        } else {
            detect_backup_kind(
                target
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or_default(),
            )
        },
        size_bytes,
        created_at: now.to_rfc3339(),
    };

    let mut pruned = 0usize;
    if custom_output.is_none() && keep > 0 {
        let existing = list_backups(backups_dir)?;
        for old in existing.into_iter().skip(keep) {
            if std::fs::remove_file(&old.path).is_ok() {
                pruned += 1;
            }
        }
    }

    Ok(BackupRunResult { backup, pruned })
}

pub fn list_backups(backups_dir: &Path) -> Result<Vec<BackupFileInfo>> {
    if !backups_dir.exists() {
        return Ok(Vec::new());
    }
    let mut items = Vec::new();
    for entry in std::fs::read_dir(backups_dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(filename) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !filename.starts_with("memory.db.") || !filename.ends_with(".backup") {
            continue;
        }
        let meta = entry.metadata()?;
        let created_at = meta
            .modified()
            .ok()
            .map(|t| DateTime::<Utc>::from(t).to_rfc3339())
            .unwrap_or_else(|| Utc::now().to_rfc3339());
        items.push(BackupFileInfo {
            filename: filename.to_string(),
            path: path.display().to_string(),
            kind: detect_backup_kind(filename),
            size_bytes: meta.len(),
            created_at,
        });
    }
    items.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.filename.cmp(&a.filename))
    });
    Ok(items)
}

pub(crate) fn is_project_export_allowed(raw_privacy: &str, include_local_only: bool) -> bool {
    let lower = raw_privacy.trim().to_ascii_lowercase();
    match lower.as_str() {
        "paused" | "pause" | "off" | "private" => false,
        "local_only" | "local-only" | "local" => include_local_only,
        _ => true,
    }
}

pub(crate) fn is_safe_record_id(id: &str) -> bool {
    !id.is_empty()
        && !id.contains('/')
        && !id.contains('\\')
        && !id.contains('\0')
        && !id.contains("..")
}

pub(crate) fn opt_normalized_remote(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_remote_url)
        .filter(|s| !s.is_empty())
}

pub fn export_portable_bundle(db: &MemoryDb, opts: &ExportOptions) -> Result<PortableBundle> {
    db.export_portable_bundle_tx(opts)
}

pub fn serialize_bundle(bundle: &PortableBundle, format: ExportFormat) -> Result<String> {
    match format {
        ExportFormat::Json => Ok(format!("{}\n", serde_json::to_string_pretty(bundle)?)),
        ExportFormat::Jsonl => {
            let mut out = String::new();
            let manifest = serde_json::json!({
                "record_type": "manifest",
                "schema_version": bundle.schema_version,
                "exporter": bundle.exporter,
                "exporter_version": bundle.exporter_version,
                "exported_at": bundle.exported_at,
            });
            out.push_str(&serde_json::to_string(&manifest)?);
            out.push('\n');

            for p in &bundle.projects {
                let mut val = serde_json::to_value(p)?;
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("record_type".into(), serde_json::json!("project"));
                }
                out.push_str(&serde_json::to_string(&val)?);
                out.push('\n');
            }
            for m in &bundle.memories {
                let mut val = serde_json::to_value(m)?;
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("record_type".into(), serde_json::json!("memory"));
                }
                out.push_str(&serde_json::to_string(&val)?);
                out.push('\n');
            }
            for rs in &bundle.recall_stats {
                let mut val = serde_json::to_value(rs)?;
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("record_type".into(), serde_json::json!("recall_stat"));
                }
                out.push_str(&serde_json::to_string(&val)?);
                out.push('\n');
            }
            Ok(out)
        }
    }
}

pub fn write_bundle_to_path(
    bundle: &PortableBundle,
    output: &Path,
    format: ExportFormat,
) -> Result<()> {
    let serialized = serialize_bundle(bundle, format)?;
    write_atomic_file(output, &serialized)
}

pub fn parse_portable_payload(raw: &str) -> Result<PortableBundle> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        anyhow::bail!("Export payload is empty");
    }

    if trimmed.starts_with('{')
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed)
        && val.get("record_type").is_none()
        && val.get("schema_version").is_some()
    {
        let bundle: PortableBundle =
            serde_json::from_value(val).context("Invalid JSON bundle structure")?;
        validate_bundle(&bundle)?;
        return Ok(bundle);
    }

    let mut bundle = PortableBundle {
        schema_version: 0,
        exporter: "0x1-memory".into(),
        exporter_version: String::new(),
        exported_at: Utc::now().to_rfc3339(),
        projects: Vec::new(),
        memories: Vec::new(),
        recall_stats: Vec::new(),
    };
    let mut saw_manifest = false;
    for (idx, line) in trimmed.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut val: serde_json::Value = serde_json::from_str(line)
            .with_context(|| format!("Invalid JSONL record at line {}", idx + 1))?;
        let record_type = val
            .get("record_type")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if let Some(obj) = val.as_object_mut() {
            obj.remove("record_type");
        }
        match record_type.as_str() {
            "manifest" => {
                bundle.schema_version = val
                    .get("schema_version")
                    .and_then(|v| v.as_u64())
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(0);
                if let Some(exp) = val.get("exporter").and_then(|v| v.as_str()) {
                    bundle.exporter = exp.to_string();
                }
                if let Some(ver) = val.get("exporter_version").and_then(|v| v.as_str()) {
                    bundle.exporter_version = ver.to_string();
                }
                if let Some(ts) = val.get("exported_at").and_then(|v| v.as_str()) {
                    bundle.exported_at = ts.to_string();
                }
                saw_manifest = true;
            }
            "project" => {
                let p: PortableProject = serde_json::from_value(val)
                    .with_context(|| format!("Invalid project record at line {}", idx + 1))?;
                bundle.projects.push(p);
            }
            "memory" => {
                let m: PortableMemory = serde_json::from_value(val)
                    .with_context(|| format!("Invalid memory record at line {}", idx + 1))?;
                bundle.memories.push(m);
            }
            "recall_stat" => {
                let rs: PortableRecallStat = serde_json::from_value(val)
                    .with_context(|| format!("Invalid recall_stat record at line {}", idx + 1))?;
                bundle.recall_stats.push(rs);
            }
            other => {
                anyhow::bail!(
                    "Unknown or missing record_type '{other}' at line {}",
                    idx + 1
                );
            }
        }
    }
    if !saw_manifest {
        anyhow::bail!("JSONL export is missing required manifest line");
    }
    validate_bundle(&bundle)?;
    Ok(bundle)
}

pub fn validate_bundle(bundle: &PortableBundle) -> Result<()> {
    if bundle.schema_version != PORTABLE_SCHEMA_VERSION {
        anyhow::bail!(
            "Unsupported export schema_version {} (supported: {PORTABLE_SCHEMA_VERSION})",
            bundle.schema_version
        );
    }
    for proj in &bundle.projects {
        if !is_safe_record_id(&proj.id) {
            anyhow::bail!("Invalid project id '{}' in export bundle", proj.id);
        }
    }
    for mem in &bundle.memories {
        if !is_safe_record_id(&mem.id) {
            anyhow::bail!("Invalid memory id '{}' in export bundle", mem.id);
        }
        if let Some(pid) = mem.project_id.as_deref()
            && !is_safe_record_id(pid)
        {
            anyhow::bail!("Invalid project_id '{pid}' on memory '{}'", mem.id);
        }
    }
    Ok(())
}

pub fn parse_remap_args(entries: &[String]) -> Result<HashMap<String, String>> {
    let mut map = HashMap::new();
    for raw in entries {
        let Some((old_id, new_id)) = raw.split_once('=') else {
            anyhow::bail!("Invalid --remap-project value '{raw}' (expected old_id=new_id)");
        };
        let old_id = old_id.trim();
        let new_id = new_id.trim();
        if !is_safe_record_id(old_id) || !is_safe_record_id(new_id) {
            anyhow::bail!("Invalid project id in --remap-project '{raw}'");
        }
        map.insert(old_id.to_string(), new_id.to_string());
    }
    Ok(map)
}

pub fn import_portable_bundle(
    db: &MemoryDb,
    backups_dir: &Path,
    bundle: &PortableBundle,
    opts: &ImportOptions,
) -> Result<ImportReport> {
    validate_bundle(bundle)?;

    // Pass 1: simulate inside a transaction that rolls back cleanly, without mutating disk.
    let preview = db.apply_portable_import_tx(bundle, &opts.remap_projects, false)?;
    if opts.dry_run {
        let mut out = preview;
        out.dry_run = true;
        out.embeddings_queued_hint = db.count_missing_embeddings(false)?;
        return Ok(out);
    }

    let would_mutate = preview.projects_created
        + preview.projects_updated_remote
        + preview.memories_inserted
        + preview.memories_updated
        + preview.memories_tombstoned
        + preview.recall_stats_merged
        + preview.corrections_merged
        > 0;

    let backup_path = if opts.create_safety_backup && would_mutate {
        let res = create_backup(db, backups_dir, None, &opts.backup_kind, 10)?;
        Some(res.backup.path)
    } else {
        None
    };

    let mut report = if would_mutate {
        db.apply_portable_import_tx(bundle, &opts.remap_projects, true)?
    } else {
        preview
    };
    report.dry_run = false;
    report.backup_path = backup_path;
    report.embeddings_queued_hint = db.count_missing_embeddings(false)?;
    Ok(report)
}

pub fn restore_hint_for_backup(backup_path: &Path, db_path: &Path) -> String {
    format!(
        "0x1-memory stop && cp '{}' '{}' && 0x1-memory start",
        backup_path.display(),
        db_path.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Settings;
    use crate::models::{NewMemoryInput, UpdateMemoryInput};
    use crate::project::ProjectIdentity;
    use rusqlite::params;
    use tempfile::tempdir;

    fn sample_proj(id: &str, name: &str, remote: Option<&str>, root: &str) -> ProjectIdentity {
        ProjectIdentity {
            id: id.into(),
            name: name.into(),
            remote_url: remote.map(Into::into),
            root_path: root.into(),
            branch: Some("main".into()),
        }
    }

    fn unit_vec(idx: usize) -> Vec<f32> {
        let mut v = vec![0.0f32; crate::config::EMBEDDING_DIM];
        v[idx % crate::config::EMBEDDING_DIM] = 1.0;
        v
    }

    #[test]
    fn vacuum_backup_creates_0600_snapshot_and_rotates_old_backups() {
        let tmp = tempdir().unwrap();
        let db_path = tmp.path().join("memory.db");
        let backups_dir = tmp.path().join("backups");
        let db = MemoryDb::open(&db_path).unwrap();

        db.upsert_project(&sample_proj(
            "proj_b1",
            "alpha",
            Some("github.com/u/alpha"),
            "/tmp/alpha",
        ))
        .unwrap();
        let created = db
            .create_memory(
                NewMemoryInput {
                    scope: Some("project".into()),
                    project_id: Some("proj_b1".into()),
                    session_id: None,
                    source_client: Some("codex".into()),
                    memory_type: "architecture".into(),
                    title: "VACUUM INTO test".into(),
                    summary: "Verify consistent sqlite backup".into(),
                    content: "SQLite WAL backup test payload".into(),
                    files: None,
                    tags: None,
                    status: None,
                    supersedes_id: None,
                },
                None,
            )
            .unwrap();

        // Unrelated client config backup must never be touched by rotation.
        std::fs::create_dir_all(&backups_dir).unwrap();
        let client_backup = backups_dir.join("claude-code-2026.backup");
        std::fs::write(&client_backup, "keep-me").unwrap();

        let b1 = create_backup(&db, &backups_dir, None, "manual", 2).unwrap();
        let b2 = create_backup(&db, &backups_dir, None, "manual", 2).unwrap();
        let b3 = create_backup(&db, &backups_dir, None, "manual", 2).unwrap();
        assert_eq!(b1.pruned, 0);
        assert_eq!(b2.pruned, 0);
        assert_eq!(b3.pruned, 1);
        assert!(client_backup.exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&b3.backup.path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        let listed = list_backups(&backups_dir).unwrap();
        assert_eq!(listed.len(), 2);

        // Snapshot opens cleanly as a full standalone SQLite DB with our memory.
        let restored = MemoryDb::open(Path::new(&b3.backup.path)).unwrap();
        let loaded = restored.get_memories_by_ids(&[created.id]).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].title, "VACUUM INTO test");
    }

    #[test]
    fn export_privacy_gate_strips_paths_settings_and_rescrubs_secrets() {
        let tmp = tempdir().unwrap();
        let db = MemoryDb::open(&tmp.path().join("memory.db")).unwrap();

        let mut settings = Settings::for_testing();
        settings.api_key = format!("{}real_user_api_key_99999", "sk-proj-");
        db.save_settings(&settings).unwrap();

        db.upsert_project(&sample_proj(
            "proj_full",
            "public-proj",
            Some("https://github.com/U/FullRepo.git"),
            "/Users/alice/secret-home/FullRepo",
        ))
        .unwrap();
        db.upsert_project(&sample_proj(
            "proj_local",
            "local-proj",
            Some("github.com/u/local"),
            "/Users/alice/local",
        ))
        .unwrap();
        db.set_project_privacy("proj_local", "local_only").unwrap();
        db.upsert_project(&sample_proj(
            "proj_paused",
            "paused-proj",
            Some("github.com/u/paused"),
            "/Users/alice/paused",
        ))
        .unwrap();
        db.set_project_privacy("proj_paused", "paused").unwrap();

        let m_full = db
            .create_memory(
                NewMemoryInput {
                    scope: Some("project".into()),
                    project_id: Some("proj_full".into()),
                    session_id: None,
                    source_client: Some("claude-code".into()),
                    memory_type: "pattern".into(),
                    title: "Auth config".into(),
                    summary: "Summary".into(),
                    content: "Clean initially".into(),
                    files: None,
                    tags: None,
                    status: None,
                    supersedes_id: None,
                },
                None,
            )
            .unwrap();
        // Inject raw secret directly via SQLite (simulating data captured before a scrub rule existed).
        let raw_tok = format!("{}0123456789abcdefghij", "ghp_");
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE memories SET content = ?2 WHERE id = ?1",
                params![m_full.id, format!("leak={raw_tok}")],
            )?;
            Ok(())
        })
        .unwrap();

        db.create_memory(
            NewMemoryInput {
                scope: Some("project".into()),
                project_id: Some("proj_local".into()),
                session_id: None,
                source_client: Some("codex".into()),
                memory_type: "decision".into(),
                title: "Local-only secret project note".into(),
                summary: "Should stay local by default".into(),
                content: "Local-only body".into(),
                files: None,
                tags: None,
                status: None,
                supersedes_id: None,
            },
            None,
        )
        .unwrap();

        db.create_memory(
            NewMemoryInput {
                scope: Some("project".into()),
                project_id: Some("proj_paused".into()),
                session_id: None,
                source_client: Some("codex".into()),
                memory_type: "decision".into(),
                title: "Paused note".into(),
                summary: "Paused".into(),
                content: "Paused body".into(),
                files: None,
                tags: None,
                status: None,
                supersedes_id: None,
            },
            None,
        )
        .unwrap();

        let default_bundle = export_portable_bundle(&db, &ExportOptions::default()).unwrap();
        assert_eq!(default_bundle.projects.len(), 1);
        assert_eq!(default_bundle.projects[0].id, "proj_full");
        assert_eq!(
            default_bundle.projects[0].remote_url.as_deref(),
            Some("github.com/u/fullrepo")
        );
        assert_eq!(default_bundle.memories.len(), 1);
        assert!(!default_bundle.memories[0].content.contains(&raw_tok));
        assert!(
            default_bundle.memories[0]
                .content
                .contains("[REDACTED_TOKEN]")
        );

        let serialized = serialize_bundle(&default_bundle, ExportFormat::Json).unwrap();
        assert!(!serialized.contains(&settings.api_key));
        assert!(!serialized.contains("root_paths"));
        assert!(!serialized.contains("/Users/alice"));

        let with_local = export_portable_bundle(
            &db,
            &ExportOptions {
                include_local_only: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(with_local.projects.len(), 2);
        assert_eq!(with_local.memories.len(), 2);
        // Paused remains blocked even when include_local_only=true.
        assert!(!with_local.projects.iter().any(|p| p.id == "proj_paused"));
    }

    #[test]
    fn json_and_jsonl_roundtrip_remote_remapping_and_lww_merge() {
        let tmp_a = tempdir().unwrap();
        let db_a = MemoryDb::open(&tmp_a.path().join("db_a.db")).unwrap();

        db_a.upsert_project(&sample_proj(
            "proj_ssh_a",
            "app",
            Some("git@github.com:Team/App.git"),
            "/Users/laptopA/work/app",
        ))
        .unwrap();
        db_a.upsert_project(&sample_proj(
            "proj_nongit_old",
            "notes",
            None,
            "/Users/laptopA/notes",
        ))
        .unwrap();

        let vec0 = unit_vec(0);
        let m1 = db_a
            .create_memory(
                NewMemoryInput {
                    scope: Some("project".into()),
                    project_id: Some("proj_ssh_a".into()),
                    session_id: None,
                    source_client: Some("claude-code".into()),
                    memory_type: "architecture".into(),
                    title: "Initial SSH title".into(),
                    summary: "Summary v1".into(),
                    content: "Content v1".into(),
                    files: Some(vec!["src/main.rs".into()]),
                    tags: Some(vec!["sync".into()]),
                    status: Some("active".into()),
                    supersedes_id: None,
                },
                Some(&vec0),
            )
            .unwrap();
        db_a.create_memory(
            NewMemoryInput {
                scope: Some("project".into()),
                project_id: Some("proj_nongit_old".into()),
                session_id: None,
                source_client: Some("opencode".into()),
                memory_type: "preference".into(),
                title: "Personal non-git note".into(),
                summary: "Notes summary".into(),
                content: "Remap target check".into(),
                files: None,
                tags: None,
                status: None,
                supersedes_id: None,
            },
            None,
        )
        .unwrap();
        db_a.record_memory_recalls(std::slice::from_ref(&m1.id), "claude-code")
            .unwrap();

        let bundle = export_portable_bundle(&db_a, &ExportOptions::default()).unwrap();
        let json_str = serialize_bundle(&bundle, ExportFormat::Json).unwrap();
        let jsonl_str = serialize_bundle(&bundle, ExportFormat::Jsonl).unwrap();
        assert_eq!(parse_portable_payload(&json_str).unwrap().memories.len(), 2);
        assert_eq!(
            parse_portable_payload(&jsonl_str).unwrap().memories.len(),
            2
        );

        let bad_schema = serde_json::json!({
            "schema_version": 99,
            "exporter": "0x1-memory",
            "exporter_version": "9.9.9",
            "exported_at": "2026-11-29T00:00:00Z"
        })
        .to_string();
        assert!(parse_portable_payload(&bad_schema).is_err());

        // DB B cloned same repo via HTTPS and has a different existing non-git target project.
        let tmp_b = tempdir().unwrap();
        let backups_b = tmp_b.path().join("backups");
        let db_b = MemoryDb::open(&tmp_b.path().join("db_b.db")).unwrap();
        db_b.upsert_project(&sample_proj(
            "proj_https_b",
            "app",
            Some("https://github.com/team/app"),
            "/home/laptopB/src/app",
        ))
        .unwrap();
        db_b.upsert_project(&sample_proj(
            "proj_nongit_new",
            "notes-b",
            None,
            "/home/laptopB/notes",
        ))
        .unwrap();

        let mut remap = HashMap::new();
        remap.insert("proj_nongit_old".into(), "proj_nongit_new".into());

        // Dry run creates zero backups and mutates nothing.
        let dry = import_portable_bundle(
            &db_b,
            &backups_b,
            &parse_portable_payload(&jsonl_str).unwrap(),
            &ImportOptions {
                dry_run: true,
                remap_projects: remap.clone(),
                create_safety_backup: true,
                backup_kind: "pre-import".into(),
            },
        )
        .unwrap();
        assert!(dry.dry_run);
        assert_eq!(dry.memories_inserted, 2);
        assert!(list_backups(&backups_b).unwrap().is_empty());

        // Real import writes safety backup and remaps projects.
        let applied = import_portable_bundle(
            &db_b,
            &backups_b,
            &parse_portable_payload(&jsonl_str).unwrap(),
            &ImportOptions {
                dry_run: false,
                remap_projects: remap.clone(),
                create_safety_backup: true,
                backup_kind: "pre-import".into(),
            },
        )
        .unwrap();
        assert!(!applied.dry_run);
        assert_eq!(applied.memories_inserted, 2);
        assert_eq!(applied.projects_matched, 2);
        assert!(applied.backup_path.is_some());
        assert_eq!(list_backups(&backups_b).unwrap().len(), 1);

        let b_projs = db_b.list_projects().unwrap();
        let app_b = b_projs.iter().find(|p| p.id == "proj_https_b").unwrap();
        // Local root_paths must NEVER be overwritten by incoming bundle.
        assert_eq!(app_b.root_paths, vec!["/home/laptopB/src/app"]);

        let loaded_b = db_b
            .get_memories_by_ids(std::slice::from_ref(&m1.id))
            .unwrap();
        assert_eq!(loaded_b[0].project_id.as_deref(), Some("proj_https_b"));
        assert_eq!(loaded_b[0].recall_count, 1);

        // Give m1 a stale vector in DB B, then advance m1 on DB A -> LWW updates & drops stale vector.
        db_b.set_memory_embedding(&m1.id, &vec0).unwrap();
        assert!(
            !db_b
                .memories_missing_embeddings(10, false)
                .unwrap()
                .iter()
                .any(|(id, _, _)| id == &m1.id)
        );

        std::thread::sleep(std::time::Duration::from_millis(15));
        db_a.update_memory(
            &m1.id,
            UpdateMemoryInput {
                status: Some("pinned".into()),
                title: Some("Newer LWW title".into()),
                summary: None,
                content: None,
                files: None,
                tags: None,
                superseded_by: None,
                dismiss_correction_by: None,
            },
        )
        .unwrap();
        db_a.record_memory_recalls(std::slice::from_ref(&m1.id), "codex")
            .unwrap();
        let newer_bundle = export_portable_bundle(&db_a, &ExportOptions::default()).unwrap();
        let merge_newer = import_portable_bundle(
            &db_b,
            &backups_b,
            &newer_bundle,
            &ImportOptions {
                dry_run: false,
                remap_projects: remap.clone(),
                create_safety_backup: false,
                backup_kind: "pre-import".into(),
            },
        )
        .unwrap();
        assert_eq!(merge_newer.memories_updated, 1);
        assert_eq!(merge_newer.recall_stats_merged, 1);
        assert!(
            db_b.memories_missing_embeddings(10, false)
                .unwrap()
                .iter()
                .any(|(id, _, _)| id == &m1.id)
        );

        // Older incoming bundle must be skipped cleanly.
        let merge_older = import_portable_bundle(
            &db_b,
            &backups_b,
            &bundle,
            &ImportOptions {
                dry_run: false,
                remap_projects: remap.clone(),
                create_safety_backup: false,
                backup_kind: "pre-import".into(),
            },
        )
        .unwrap();
        assert_eq!(merge_older.memories_skipped_older, 1);
        assert_eq!(
            db_b.get_memories_by_ids(std::slice::from_ref(&m1.id))
                .unwrap()[0]
                .title,
            "Newer LWW title"
        );

        // Equal-timestamp tie-breaker: archived beats active.
        let mut eq_bundle = export_portable_bundle(&db_a, &ExportOptions::default()).unwrap();
        eq_bundle.memories.retain(|m| m.id == m1.id);
        eq_bundle.memories[0].status = "archived".into();
        let tie_res = import_portable_bundle(
            &db_b,
            &backups_b,
            &eq_bundle,
            &ImportOptions {
                dry_run: false,
                remap_projects: remap,
                create_safety_backup: false,
                backup_kind: "pre-import".into(),
            },
        )
        .unwrap();
        assert_eq!(tie_res.memories_updated, 1);
        assert_eq!(
            db_b.get_memories_by_ids(std::slice::from_ref(&m1.id))
                .unwrap()[0]
                .status,
            "archived"
        );
    }
}
